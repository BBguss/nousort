//! The dry run: what would happen to every file in the watched folders now,
//! with the saved rules or others. Nothing is moved, and nothing of nousort's
//! own files is changed. Backs `nousortctl preview` and the settings window.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::core::plan::{Disk, FolderKey, Incoming, Planned, Planner, Stay, Step};
use crate::core::suggest::MAX_FILES;
use crate::core::{
    decision, first_match, is_key_file, route, Config, CopiedSet, KeptSet, KnownHashes, Mode, ReviewQueue, Route, Rule, ScanHasher,
};
use crate::engine::files_behind;
use crate::look::{fold, Watched, WinDisk};
use crate::probe::Look;
use crate::{fsops, known, localtime, paths};

/// How far a dry run goes before it stops and says so.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub files: usize,
    pub time: Duration,
    /// Files listed one by one; the others are only counted.
    pub rows: usize,
}

impl Limits {
    /// For a window somebody is waiting in front of.
    pub const PAGE: Limits = Limits { files: 20_000, time: Duration::from_secs(15), rows: 1_000 };
    /// For the command line.
    pub const ALL: Limits = Limits { files: usize::MAX, time: Duration::MAX, rows: usize::MAX };
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Count {
    pub step: Step,
    pub files: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Preview {
    /// Files something would happen to first, in the order of [`Step`].
    pub files: Vec<Planned>,
    /// All files, by what would happen to them; nothing for a step without any.
    pub counts: Vec<Count>,
    /// Not every file was looked at.
    pub partial: bool,
    /// Chosen files no rule is for (a few of them, see [`chosen`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unmatched: Vec<PathBuf>,
}

const ORDER: [Step; 5] = [Step::Move, Step::Copy, Step::RemoveDuplicate, Step::Review, Step::Stay];

impl Preview {
    fn add(&mut self, p: Planned) {
        match self.counts.iter_mut().find(|c| c.step == p.step) {
            Some(c) => (c.files, c.bytes) = (c.files + 1, c.bytes + p.size),
            None => self.counts.push(Count { step: p.step, files: 1, bytes: p.size }),
        }
        self.files.push(p);
    }

    fn finish(mut self, rows: usize) -> Preview {
        let place = |s: Step| ORDER.iter().position(|o| *o == s);
        self.counts.sort_by_key(|c| place(c.step));
        self.files.sort_by_cached_key(|p| (place(p.step), fold(&p.path)));
        self.files.truncate(rows);
        self
    }
}

/// The disk as it is, and what copy rules did already.
pub(crate) struct Now {
    disk: WinDisk,
    copied: CopiedSet,
}

impl Now {
    pub(crate) fn read() -> Self {
        Now { disk: WinDisk::default(), copied: CopiedSet::read_only(&paths::copied_file()) }
    }
}

impl Disk for Now {
    fn names(&self, dir: &Path) -> Vec<String> {
        self.disk.names(dir)
    }
    fn files_of_size(&self, dir: &Path, size: u64) -> Vec<PathBuf> {
        self.disk.files_of_size(dir, size)
    }
    fn drive_missing(&self, dir: &Path) -> bool {
        self.disk.drive_missing(dir)
    }
    fn can_recycle(&self, file: &Path, size: u64) -> bool {
        self.disk.can_recycle(file, size)
    }
    fn folder_key(&self, dir: &Path) -> Option<FolderKey> {
        self.disk.folder_key(dir)
    }
    fn copied(&self, file: &Path, dest: &Path) -> bool {
        fsops::observe(file).is_ok_and(|o| self.copied.has(file, o.size, o.modified, dest))
    }
}

/// What the first rule that matches does with the file.
fn plan_one(planner: &mut Planner, rules: &[Rule], look: &Look, incoming: &Incoming) -> Planned {
    let subject = look.subject();
    let rule = first_match(rules, &subject);
    let decision = rule.and_then(|r| decision(r, &subject));
    let dest = decision.as_ref().map(|d| fsops::canonical(&d.dest.resolve(&known::folder)));
    planner.plan(incoming, rule, decision.as_ref().zip(dest.as_deref()))
}

/// What "Sort with nousort" would do with the files behind `paths`.
pub fn chosen(config: &Config, paths: &[PathBuf], limits: Limits, stop: &AtomicBool) -> Preview {
    let started = Instant::now();
    let now = localtime::now();
    let disk = Now::read();
    let hasher = ScanHasher { cancel: stop, stamp: &fsops::file_stamp, known: RefCell::new(KnownHashes::default()), now };
    let mut planner = Planner::new(&config.settings, &disk, &hasher);
    let review = in_review();
    let watched = Watched::new(config, &config.rules);
    let mut seen = HashSet::new();
    let mut out = Preview::default();
    let stays = |path: PathBuf, size: u64, why: String| Planned {
        path,
        size,
        step: Step::Stay,
        rule: None,
        to: None,
        duplicate_of: None,
        why: Some(why),
    };
    for chosen in paths.iter().map(|p| fsops::canonical(p)) {
        let files = files_behind(&chosen, &config.settings).unwrap_or_else(|why| vec![(chosen, Err(why))]);
        for (path, fits) in files {
            if stop.load(Ordering::Relaxed) || seen.len() == limits.files || started.elapsed() > limits.time {
                out.partial = true;
                return out.finish(limits.rows);
            }
            if !seen.insert(fold(&path)) {
                continue;
            }
            let there = fsops::observe(&path);
            let size = there.as_ref().map_or(0, |o| o.size);
            let planned = match (fits, there) {
                (Err(why), _) => stays(path, size, why),
                (_, Err(e)) => stays(path, size, e.to_string()),
                _ if review.contains(&fold(&path)) => stays(path, size, Stay::InReview.message()),
                (Ok(()), Ok(o)) => {
                    let folder = watched.folder_of(&path).map(|f| f.path.clone());
                    let look = Look::new(&path, size, o.modified, folder, now);
                    let key = is_key_file(&look.facts());
                    if out.unmatched.len() < MAX_FILES && first_match(&config.rules, &look.subject()).is_none() {
                        out.unmatched.push(path.clone());
                    }
                    let route = if key { Route::Review } else { Route::Act(Mode::Automatic) };
                    plan_one(&mut planner, &config.rules, &look, &Incoming { path: &path, size, route, backlog: false })
                }
            };
            out.add(planned);
        }
    }
    out.finish(limits.rows)
}

fn in_review() -> HashSet<String> {
    ReviewQueue::read_only(&paths::review_file()).iter().map(|i| fold(&i.path)).collect()
}

/// Plan every file in the folders `config` watches with `rules`.
pub fn run(config: &Config, rules: &[Rule], limits: Limits, stop: &AtomicBool) -> Preview {
    let started = Instant::now();
    let now = localtime::now();
    let disk = Now::read();
    let hasher = ScanHasher { cancel: stop, stamp: &fsops::file_stamp, known: RefCell::new(KnownHashes::default()), now };
    let mut planner = Planner::new(&config.settings, &disk, &hasher);
    let mut kept = KeptSet::read_only(&paths::kept_file());
    let review = in_review();
    let (mut out, mut seen) = (Preview::default(), 0);
    Watched::new(config, rules).walk(&mut |f| {
        if stop.load(Ordering::Relaxed) || seen == limits.files || started.elapsed() > limits.time {
            out.partial = true;
            return false;
        }
        seen += 1;
        let (size, modified) = (f.seen.size, f.seen.modified);
        let look = Look::new(&f.path, size, modified, Some(f.folder.path.clone()), now);
        let incoming = Incoming {
            path: &f.path,
            size,
            route: route(f.folder, look.created(), is_key_file(&look.facts())),
            backlog: look.created() < f.folder.added_at,
        };
        let stays = if review.contains(&fold(&f.path)) {
            Some(Stay::InReview)
        } else {
            kept.check(&f.path, size, modified, &mut false).then_some(Stay::Kept)
        };
        out.add(match stays {
            Some(why) => Planner::stay(&incoming, first_match(rules, &look.subject()).map(|r| r.id), why),
            None => plan_one(&mut planner, rules, &look, &incoming),
        });
        true
    });
    out.finish(limits.rows)
}
