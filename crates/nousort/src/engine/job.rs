//! What the user started: processing Review, cleaning up, removing duplicates.
//! Such a list can have many thousand files, so it is done in slices of
//! [`WORK_BUDGET`]: commands, watched folders and the state go on in between,
//! and "Stop" works. A file being copied to another drive is finished first.
//! What the user says in the meantime counts from the next file on: commands
//! are looked at before every step.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::Instant;

use crate::core::{request, JobKind, RemoveMode};
use crate::{folders, fsops};

use super::{fold, now_unix, Engine, EngineCmd, PickedFile, WORK_BUDGET};

/// What the user said yes to in the dialog, for one file.
#[derive(Debug, Clone, Copy)]
pub(super) struct Yes {
    /// It may be deleted for good.
    pub delete: bool,
    /// It may go although no rule asks for it.
    pub clean_up: bool,
    /// The Recycle Bin, although the settings say permanently.
    recycle_instead: bool,
}

impl Yes {
    pub fn mode(self, setting: RemoveMode) -> RemoveMode {
        if self.recycle_instead {
            RemoveMode::RecycleBin
        } else {
            setting
        }
    }
}

#[derive(Debug)]
pub(super) enum Step {
    Review(PathBuf, Yes),
    CleanFile(PickedFile),
    CleanFolder(PathBuf),
    Duplicate {
        path: PathBuf,
        keep: PathBuf,
        yes: Yes,
    },
}

impl Step {
    /// The file it is about.
    fn file(&self) -> &Path {
        match self {
            Step::Review(path, _) | Step::CleanFolder(path) | Step::Duplicate { path, .. } => path,
            Step::CleanFile(f) => &f.path,
        }
    }
}

fn folded(paths: &[PathBuf]) -> HashSet<String> {
    paths.iter().map(|p| fold(&fsops::canonical(p))).collect()
}

impl Engine {
    /// `delete`, `clean_up`: the files the dialog listed.
    pub(super) fn start_review(&mut self, paths: &[PathBuf], delete: &[PathBuf], clean_up: &[PathBuf], recycle_instead: bool) {
        let (delete, clean_up) = (folded(delete), folded(clean_up));
        let step = |p: &PathBuf| {
            let path = fsops::canonical(p);
            let key = fold(&path);
            Step::Review(path, Yes { delete: delete.contains(&key), clean_up: clean_up.contains(&key), recycle_instead })
        };
        self.start_job(JobKind::Review, paths.iter().map(step).collect());
    }

    /// Files of the Review list the user wants to stay where they are. That
    /// counts at once, also for a job that has not come to them yet.
    pub(super) fn leave(&mut self, paths: &[PathBuf]) {
        let mut left = HashSet::new();
        for p in paths {
            let path = if self.review.contains(p) { p.clone() } else { fsops::canonical(p) };
            if self.review.contains(&path) {
                self.remove_from_review(&path);
                self.count_skip();
                log::info!("review: skipped {}", path.display());
                left.insert(fold(&path));
                self.leaving.insert(path);
            }
        }
        if !left.is_empty() {
            self.jobs.leave_out(|s| left.contains(&fold(s.file())));
        }
    }

    /// Note how the files in `leaving` are now, so that they stay until they are
    /// changed; `true` if there is more to do.
    pub(super) fn keep_leaving(&mut self) -> bool {
        let started = Instant::now();
        while let Some(path) = self.leaving.pop_first() {
            self.keep(&path);
            if started.elapsed() > WORK_BUDGET {
                break;
            }
        }
        !self.leaving.is_empty()
    }

    /// Copies picked in the duplicate scan, each with the one to keep.
    pub(super) fn start_duplicates(&mut self, pairs: &[(PathBuf, PathBuf)], delete: &[PathBuf], recycle_instead: bool) {
        let delete = folded(delete);
        let step = |(path, keep): &(PathBuf, PathBuf)| {
            let (path, keep) = (fsops::canonical(path), fsops::canonical(keep));
            let yes = Yes { delete: delete.contains(&fold(&path)), clean_up: false, recycle_instead };
            Step::Duplicate { path, keep, yes }
        };
        self.start_job(JobKind::Duplicates, pairs.iter().map(step).collect());
    }

    /// Files and empty folders the user picked. Each is looked at again first;
    /// whatever is not as it was shown stays.
    pub(super) fn start_clean_up(&mut self, files: Vec<PickedFile>, dirs: Vec<PathBuf>, confirmed: bool) {
        if !confirmed {
            self.refuse_clean_up(files.iter().map(|f| f.path.as_path()).chain(dirs.iter().map(|d| d.as_path())));
            return;
        }
        let dirs = request::outermost(dirs.iter().map(|d| fsops::canonical(d)).collect());
        let files = files.into_iter().map(|f| Step::CleanFile(PickedFile { path: fsops::canonical(&f.path), ..f }));
        self.start_job(JobKind::CleanUp, files.chain(dirs.into_iter().map(Step::CleanFolder)).collect());
    }

    fn start_job(&mut self, kind: JobKind, steps: Vec<Step>) {
        let session = self.clock.new_explicit(now_unix());
        self.end_auto_session();
        log::info!("{kind:?}: {} item(s) (session {session})", steps.len());
        self.jobs.start(kind, session, steps);
    }

    pub(super) fn stop_jobs(&mut self) {
        if self.jobs.is_idle() {
            return;
        }
        // Not in the log line: what is in there is not done when nothing is logged.
        let left_out = self.jobs.stop();
        log::info!("stopped; {left_out} item(s) left out");
    }

    /// Go on with an undo or the running job until a command comes in, which is put in
    /// `next_cmd`; `true` if there is more to do.
    pub(super) fn work(&mut self, commands: &Receiver<EngineCmd>) -> bool {
        if self.jobs.is_idle() && self.undoing.is_none() && self.undo_next.is_empty() {
            return false;
        }
        self.state_dirty = true; // it shows how far this is
        let started = Instant::now();
        let mut protect = None;
        loop {
            if self.next_cmd.is_none() {
                self.next_cmd = commands.try_recv().ok();
            }
            if self.next_cmd.is_some() {
                return true;
            }
            if !self.undo_step() {
                let Some((session, step)) = self.jobs.take() else { return false };
                match step {
                    Step::Review(path, yes) => self.process_item(&path, yes, session),
                    Step::CleanFile(f) => {
                        let protect = protect.get_or_insert_with(|| folders::protection(&self.config, &self.opts.known));
                        self.clean_up_file(&f, protect, session);
                    }
                    Step::CleanFolder(dir) => {
                        let protect = protect.get_or_insert_with(|| folders::protection(&self.config, &self.opts.known));
                        self.clean_up_folder(&dir, protect, session);
                    }
                    Step::Duplicate { path, keep, yes } => self.remove_scan_duplicate(path, keep, yes, session),
                }
            }
            if started.elapsed() > WORK_BUDGET {
                return true;
            }
        }
    }
}
