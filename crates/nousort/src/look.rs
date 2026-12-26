//! Looks at the watched folders for the settings window, on a background
//! thread. It only ever reads: names, sizes and dates, and the contents of
//! files that may be copies of each other. What counts as "in a watched
//! folder" here must stay the same as in [`crate::engine`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::core::editor::{DryRun, Overview, Survey, Trial};
use crate::core::plan::{Disk, FolderKey, Incoming, Planner};
use crate::core::{
    is_key_file, route, should_skip, Config, DateTime, KeptSet, KnownHashes, Observation, PathSpec, Probe, Route, Rule, ScanHasher,
    Subject, WatchedFolder,
};
use crate::preview::Now;
use crate::probe::Look;
use crate::{fsops, known, localtime, paths};

/// A preview stops here and says it has not seen everything.
const MAX_FILES: usize = 20_000;
const MAX_TIME: Duration = Duration::from_secs(10);

pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Paths compare without case, like Windows compares them.
pub fn fold(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

// ---------------------------------------------------------------- the watched folders

struct Root {
    cfg: WatchedFolder,
    path: PathBuf,
    /// The folded path with `\` at the end.
    prefix: String,
}

/// The watched folders and the files in them that sorting looks at.
pub struct Watched<'a> {
    config: &'a Config,
    roots: Vec<Root>,
    destinations: Vec<PathBuf>,
    projects: RefCell<HashMap<PathBuf, bool>>,
}

/// One file in a watched folder.
pub struct Found<'a> {
    pub path: PathBuf,
    pub seen: Observation,
    pub folder: &'a WatchedFolder,
}

fn with_separator(p: &Path) -> String {
    let mut t = fold(p);
    if !t.ends_with('\\') {
        t.push('\\');
    }
    t
}

/// The part of a destination before its first token.
fn static_part(p: &Path) -> PathBuf {
    p.components().take_while(|c| !c.as_os_str().to_string_lossy().contains('{')).collect()
}

impl<'a> Watched<'a> {
    /// `rules`: whose destinations are never sorted themselves.
    pub fn new(config: &'a Config, rules: &[Rule]) -> Watched<'a> {
        let canonical = |s: &PathSpec| fsops::canonical(&static_part(&s.resolve(&known::folder)));
        let roots = config.folders.iter().map(|f| {
            let path = fsops::canonical(&f.path.resolve(&known::folder));
            Root { cfg: f.clone(), prefix: with_separator(&path), path }
        });
        Watched {
            config,
            roots: roots.collect(),
            destinations: rules.iter().filter_map(|r| r.dest.as_ref()).map(canonical).collect(),
            projects: RefCell::default(),
        }
    }

    fn root_of(&self, path: &Path) -> Option<&Root> {
        let text = fold(path);
        let r = self.roots.iter().filter(|r| text.starts_with(&r.prefix)).max_by_key(|r| r.prefix.len())?;
        let direct = path.parent().is_some_and(|p| with_separator(p) == r.prefix);
        (r.cfg.subfolders || direct).then_some(r)
    }

    /// The watched folder that takes the file at `path`.
    pub fn folder_of(&self, path: &Path) -> Option<&WatchedFolder> {
        self.root_of(path).map(|r| &r.cfg)
    }

    fn is_project(&self, dir: &Path) -> bool {
        let known = self.projects.borrow().get(dir).copied();
        known.unwrap_or_else(|| {
            let v = fsops::is_project_root(dir, &self.config.settings.project_markers);
            self.projects.borrow_mut().insert(dir.to_path_buf(), v);
            v
        })
    }

    fn descend(&self, dir: &Path) -> bool {
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if name.starts_with('.') || name.eq_ignore_ascii_case("AppData") {
            return false;
        }
        let text = with_separator(dir);
        // Another watched folder is walked on its own terms.
        !self.roots.iter().any(|r| r.prefix == text)
            && !self.destinations.iter().any(|d| text.starts_with(&with_separator(d)))
            && !(self.config.settings.skip_projects && self.is_project(dir))
    }

    /// The file at `path`, if sorting looks at it.
    fn file(&self, path: PathBuf) -> Option<Found<'_>> {
        let root = self.root_of(&path)?;
        let name = path.file_name()?;
        if name.to_str().is_some_and(fsops::is_partial) || fsops::is_undo_leftover(name) {
            return None;
        }
        let facts = fsops::attrs(&path).ok().filter(|f| !f.directory)?;
        let project = |d: &Path| self.is_project(d);
        if should_skip(&facts.facts(), &self.config.settings, &project, &self.destinations, &root.path).is_some() {
            return None;
        }
        let seen = fsops::observe(&path).ok()?;
        Some(Found { path, seen, folder: &root.cfg })
    }

    /// Hand every file to `each` until it says `false`.
    pub fn walk(&self, each: &mut dyn FnMut(Found) -> bool) {
        for root in &self.roots {
            let mut stack = vec![root.path.clone()];
            while let Some(dir) = stack.pop() {
                let Ok(entries) = fs::read_dir(fsops::verbatim(&dir)) else { continue };
                for e in entries.filter_map(Result::ok) {
                    let Ok(kind) = e.file_type() else { continue };
                    if kind.is_symlink() {
                        continue;
                    }
                    let path = fsops::canonical(&dir.join(e.file_name()));
                    if kind.is_dir() {
                        if root.cfg.subfolders && self.descend(&path) {
                            stack.push(path);
                        }
                    } else if self.file(path).is_some_and(|f| !each(f)) {
                        return;
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------- the disk, for a dry run

/// The destination folders as they are now; each is listed once.
#[derive(Default)]
pub struct WinDisk {
    listed: RefCell<HashMap<PathBuf, Vec<(String, u64)>>>,
}

impl WinDisk {
    fn list<T>(&self, dir: &Path, pick: impl FnOnce(&[(String, u64)]) -> T) -> T {
        let mut listed = self.listed.borrow_mut();
        pick(listed.entry(dir.to_path_buf()).or_insert_with(|| {
            let Ok(entries) = fs::read_dir(fsops::verbatim(dir)) else { return Vec::new() };
            let size = |e: &fs::DirEntry| e.metadata().ok().filter(|m| m.is_file()).map_or(u64::MAX, |m| m.len());
            entries.filter_map(Result::ok).map(|e| (e.file_name().to_string_lossy().into_owned(), size(&e))).collect()
        }))
    }
}

impl Disk for WinDisk {
    fn names(&self, dir: &Path) -> Vec<String> {
        self.list(dir, |l| l.iter().map(|(n, _)| n.clone()).collect())
    }

    fn files_of_size(&self, dir: &Path, size: u64) -> Vec<PathBuf> {
        self.list(dir, |l| l.iter().filter(|(_, s)| *s == size).map(|(n, _)| dir.join(n)).collect())
    }

    fn drive_missing(&self, dir: &Path) -> bool {
        fsops::drive_missing(dir)
    }

    fn can_recycle(&self, file: &Path, size: u64) -> bool {
        fsops::can_recycle(file, size)
    }

    fn folder_key(&self, dir: &Path) -> Option<FolderKey> {
        fsops::file_key(dir)
    }
}

// ---------------------------------------------------------------- the rule editor

/// A file of which only the name is known, in the local calendar.
pub struct NameOnly;

impl Probe for NameOnly {
    fn local(&self, unix: i64) -> DateTime {
        localtime::local(unix)
    }
}

/// What the rule at `index` of `rules` would do with the files there are.
/// `review`: the files waiting in Review, which follow the rules too.
pub fn try_rule(config: &Config, rules: &[Rule], index: usize, review: &[PathBuf], stop: &AtomicBool) -> Option<DryRun> {
    let hasher = hasher(stop);
    let disk = Now::read();
    let mut trial = Trial::new(rules, index, Planner::new(&config.settings, &disk, &hasher), &known::folder)?;
    let partial = each_file(config, rules, review, stop, &mut |s, f, kept| trial.look(s, f, kept));
    Some(trial.finish(partial))
}

/// The same for all rules together.
pub fn try_all(config: &Config, rules: &[Rule], review: &[PathBuf], stop: &AtomicBool) -> Overview {
    let hasher = hasher(stop);
    let disk = Now::read();
    let mut survey = Survey::new(rules, Planner::new(&config.settings, &disk, &hasher), &known::folder);
    let partial = each_file(config, rules, review, stop, &mut |s, f, kept| survey.look(s, f, kept));
    survey.finish(partial)
}

fn hasher(stop: &AtomicBool) -> ScanHasher<'_> {
    ScanHasher { cancel: stop, stamp: &fsops::file_stamp, known: RefCell::new(KnownHashes::default()), now: now_unix() }
}

/// Hand every file in the watched folders to `look`, with whether the user put
/// or left it where it is. `true`: it stopped before the last file.
fn each_file(
    config: &Config,
    rules: &[Rule],
    review: &[PathBuf],
    stop: &AtomicBool,
    look: &mut dyn FnMut(&Subject, &Incoming, bool),
) -> bool {
    let started = Instant::now();
    let now = now_unix();
    let mut kept = KeptSet::read_only(&paths::kept_file());
    let review: HashSet<String> = review.iter().map(|p| fold(p)).collect();
    let (mut files, mut partial) = (0, false);
    Watched::new(config, rules).walk(&mut |f| {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        if files == MAX_FILES || started.elapsed() > MAX_TIME {
            partial = true;
            return false;
        }
        files += 1;
        let (size, modified) = (f.seen.size, f.seen.modified);
        let seen = Look::new(&f.path, size, modified, Some(f.folder.path.clone()), now);
        let route = if review.contains(&fold(&f.path)) {
            Route::Review
        } else {
            route(f.folder, seen.created(), is_key_file(&seen.facts()))
        };
        let backlog = seen.created() < f.folder.added_at;
        let is_kept = kept.check(&f.path, size, modified, &mut false);
        look(&seen.subject(), &Incoming { path: &f.path, size, route, backlog }, is_kept);
        true
    });
    partial
}
