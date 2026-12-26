//! Full-drive duplicate scan: walk the chosen drives on a background thread
//! (`FindFirstFileExW` with large fetch, low I/O priority), then group
//! byte-identical files with [`crate::core::find_groups`].
//!
//! Skipped while walking: reparse points (junctions, symlinks, cloud
//! placeholders), offline files, folders matching an exclusion, and files under
//! 1 KiB. Always skipped too: folders whose name starts with `.`, hidden or
//! system folders, the operating system's folders (`Windows`, `Program Files`,
//! `ProgramData`, `$Recycle.Bin`, …) and, with "skip project folders" on,
//! project roots. A group with a copy under such a folder is dropped. The last
//! result is cached in `scan.json` ([`crate::paths::scan_file`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetDiskFreeSpaceExW,
    GetDriveTypeW, GetFileAttributesW, GetLogicalDrives, GetVolumeInformationW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM, FIND_FIRST_EX_LARGE_FETCH, INVALID_FILE_ATTRIBUTES,
    WIN32_FIND_DATAW,
};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOVABLE};

use crate::core::statefile::write_atomic;
use crate::core::{find_groups, is_excluded_dir, is_project_dir, Candidate, KnownHashes, ScanHasher, Settings};
use crate::fsops;
use crate::paths;
use crate::util::wide;

/// Files smaller than this are not worth reporting.
pub const MIN_SIZE: u64 = 1024;

/// What the scan is doing, in order: list files, compare sizes, hash
/// candidates, group copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Phase {
    /// Listing files (`files` counts files seen so far): `dirs_done` folders
    /// listed, `dirs_left` found but not listed yet.
    Walking { dirs_done: usize, dirs_left: usize },
    /// Comparing sizes and identifying files: `done` of `total` files that
    /// share a size with another file.
    Sizing { done: usize, total: usize },
    /// Comparing contents: `done` of `total` same-size candidates.
    Hashing { done: usize, total: usize },
    /// Grouping identical copies and dropping groups in skipped folders.
    Grouping,
}

fn fraction(done: usize, total: usize) -> f64 {
    if total == 0 {
        1.0
    } else {
        (done.min(total) as f64) / (total as f64)
    }
}

impl Phase {
    /// 0-based position in the list of phases shown on the page.
    pub fn step(&self) -> u8 {
        match self {
            Phase::Walking { .. } => 0,
            Phase::Sizing { .. } => 1,
            Phase::Hashing { .. } => 2,
            Phase::Grouping => 3,
        }
    }

    /// Rough overall progress, 0..=99 (100 is only reached when the scan is
    /// done). Listing has no known total, so it counts folders listed against
    /// folders found so far; hashing is the bulk of the work.
    pub fn percent(&self) -> u8 {
        let (start, span, f) = match *self {
            Phase::Walking { dirs_done, dirs_left } => (0.0, 30.0, fraction(dirs_done, dirs_done + dirs_left)),
            Phase::Sizing { done, total } => (30.0, 10.0, fraction(done, total)),
            Phase::Hashing { done, total } => (40.0, 56.0, fraction(done, total)),
            Phase::Grouping => (97.0, 0.0, 0.0),
        };
        ((start + span * f).floor() as u8).min(99)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanEvent {
    Progress { files: usize, phase: Phase },
    /// Groups of identical files, largest wasted space first.
    Done(Vec<Vec<Candidate>>),
    Cancelled,
}

/// A running scan; dropping it does not stop it, [`ScanHandle::cancel`] does.
pub struct ScanHandle {
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ScanHandle {
    /// Ask the scan to stop; it ends with [`ScanEvent::Cancelled`].
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Wait for the scan thread to end.
    pub fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What the scan skips besides the always-skipped folders.
#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    /// Folder names / paths from the settings ([`excluded`] syntax).
    pub exclusions: Vec<String>,
    /// Project markers; a folder holding one is skipped with everything in it
    /// (empty = project folders are scanned).
    pub project_markers: Vec<String>,
    /// Remember the hashes of large files here from scan to scan (`None` = do not).
    pub hashes: Option<PathBuf>,
}

impl ScanOptions {
    pub fn from_settings(s: &Settings) -> ScanOptions {
        ScanOptions {
            exclusions: s.scan_exclusions.clone(),
            project_markers: if s.skip_projects { s.project_markers.clone() } else { Vec::new() },
            hashes: Some(paths::hashes_file()),
        }
    }
}

/// Scan `drives` (any folders, usually drive roots) in the background and
/// cache the result in `scan.json`.
pub fn start(drives: Vec<PathBuf>, opts: ScanOptions, tx: Sender<ScanEvent>) -> ScanHandle {
    start_with_cache(drives, opts, Some(paths::scan_file()), tx)
}

/// [`start`] with an explicit cache file (`None` = do not cache).
pub fn start_with_cache(drives: Vec<PathBuf>, opts: ScanOptions, cache: Option<PathBuf>, tx: Sender<ScanEvent>) -> ScanHandle {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let thread = std::thread::Builder::new()
        .name("nousort-scan".into())
        .spawn(move || {
            unsafe {
                // Low CPU and I/O priority for the whole scan.
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            }
            let event = run(&drives, &opts, &flag, &tx);
            if let (ScanEvent::Done(groups), Some(path)) = (&event, &cache) {
                if let Err(e) = ScanCache::new(&drives, groups).save(path) {
                    log::warn!("cannot save scan result to {}: {e}", path.display());
                }
            }
            let _ = tx.send(event);
        })
        .ok();
    ScanHandle { cancel, thread }
}

/// A folder name the scan never enters: dot folders and the operating
/// system's folders (see [`crate::core::is_excluded_dir`]).
pub fn is_skipped_name(name: &str) -> bool {
    name.starts_with('.') || is_excluded_dir(name) || name.eq_ignore_ascii_case("Windows.old")
}

/// Folders of `path` strictly below the scan root holding it (the deepest
/// of `roots` it is under, else its volume root), outermost first.
fn ancestors_below_root(path: &Path, roots: &[PathBuf]) -> Vec<PathBuf> {
    let lower = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    let text = lower(path);
    let root = roots
        .iter()
        .filter(|r| text.starts_with(&format!("{}\\", lower(r))))
        .map(|r| r.components().count())
        .max()
        .or_else(|| fsops::volume_root(path).map(|r| r.components().count()))
        .unwrap_or(0);
    let mut out: Vec<PathBuf> = path.ancestors().skip(1).filter(|a| a.components().count() > root).map(Path::to_path_buf).collect();
    out.reverse();
    out
}

/// Is `path` inside a folder the scan skips? By name only (cheap, no disk
/// access), or `deep` also by hidden/system attribute and project markers.
/// Only folders below the scan root (`roots`) count: a scan of a folder the
/// user picked is never dropped because of where that folder lives.
pub fn in_skipped_folder(
    path: &Path,
    roots: &[PathBuf],
    markers: &[String],
    deep: bool,
    memo: &mut HashMap<PathBuf, bool>,
) -> bool {
    ancestors_below_root(path, roots).into_iter().any(|dir| {
        if let Some(&v) = memo.get(&dir) {
            return v;
        }
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut v = is_skipped_name(&name);
        if !v && deep {
            let a = unsafe { GetFileAttributesW(PCWSTR(fsops::long(&dir).as_ptr())) };
            v = a != INVALID_FILE_ATTRIBUTES && a & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0) != 0;
            v = v || (!markers.is_empty() && fsops::is_project_root(&dir, markers));
        }
        memo.insert(dir, v);
        v
    })
}

/// Groups from an older cached result, without those that have a copy in a
/// folder the scan now skips (checked by folder name).
pub fn safe_groups(roots: &[PathBuf], groups: Vec<Vec<CachedFile>>) -> Vec<Vec<CachedFile>> {
    let mut memo = HashMap::new();
    groups.into_iter().filter(|g| !g.iter().any(|f| in_skipped_folder(&f.path, roots, &[], false, &mut memo))).collect()
}

/// Does the folder `name` (at `path`) match one of the exclusions? Plain
/// patterns (`node_modules`, `Program Files*`) match folder names ignoring
/// case; patterns with `\` or `:` match a full path and everything below it.
fn excluded(path: &Path, name: &str, exclusions: &[String]) -> bool {
    let (by_path, by_name): (Vec<&String>, Vec<&String>) =
        exclusions.iter().partition(|x| x.contains('\\') || x.contains(':'));
    let names: Vec<String> = by_name.into_iter().cloned().collect();
    // `is_project_dir` is the case-insensitive `*`/`?` name matcher of core.
    if !names.is_empty() && is_project_dir(&[name.to_string()], &names) {
        return true;
    }
    let p = path.to_string_lossy().to_lowercase();
    by_path.iter().any(|x| {
        let x = x.trim_end_matches('\\').to_lowercase();
        p == x || p.starts_with(&format!("{x}\\"))
    })
}

struct FindHandle(HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = FindClose(self.0);
        }
    }
}

fn filetime_unix(high: u32, low: u32) -> i64 {
    let ticks = (u64::from(high) << 32) | u64::from(low);
    (ticks / 10_000_000) as i64 - 11_644_473_600
}

/// One file found by the walk.
pub(crate) struct Found {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
}

/// What [`list`] found in one folder.
pub(crate) struct Listing {
    pub dirs: Vec<PathBuf>,
    pub files: Vec<Found>,
    /// Every entry name (for the project-marker check).
    pub names: Vec<String>,
}

/// List `dir` with `FindFirstFileExW`: subfolders the scan enters, files
/// ≥ MIN_SIZE, and all entry names. Dot, hidden, system and OS folders are
/// left out (see [`is_skipped_name`]).
pub(crate) fn list(dir: &Path, exclusions: &[String]) -> Listing {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut names = Vec::new();
    let pattern = fsops::long(&dir.join("*"));
    let mut data = WIN32_FIND_DATAW::default();
    let h = unsafe {
        FindFirstFileExW(
            PCWSTR(pattern.as_ptr()),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    let Ok(h) = h else { return Listing { dirs, files, names } };
    let h = FindHandle(h);
    loop {
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let name = OsString::from_wide(&data.cFileName[..len]);
        let attrs = data.dwFileAttributes;
        let has = |flag: u32| attrs & flag != 0;
        let skip = name == "." || name == ".." || has(FILE_ATTRIBUTE_REPARSE_POINT.0);
        if name != "." && name != ".." {
            names.push(name.to_string_lossy().into_owned());
        }
        if !skip {
            let path = dir.join(&name);
            if has(FILE_ATTRIBUTE_DIRECTORY.0) {
                let text = name.to_string_lossy();
                let hidden = has(FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0);
                if !hidden && !is_skipped_name(&text) && !excluded(&path, &text, exclusions) {
                    dirs.push(path);
                }
            } else if !has(FILE_ATTRIBUTE_OFFLINE.0 | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 | FILE_ATTRIBUTE_RECALL_ON_OPEN.0)
            {
                let size = (u64::from(data.nFileSizeHigh) << 32) | u64::from(data.nFileSizeLow);
                if size >= MIN_SIZE {
                    let modified = filetime_unix(data.ftLastWriteTime.dwHighDateTime, data.ftLastWriteTime.dwLowDateTime);
                    files.push(Found { path, size, modified });
                }
            }
        }
        if unsafe { FindNextFileW(h.0, &mut data) }.is_err() {
            break;
        }
    }
    Listing { dirs, files, names }
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// How often progress is reported at most.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

fn run(drives: &[PathBuf], opts: &ScanOptions, cancel: &AtomicBool, tx: &Sender<ScanEvent>) -> ScanEvent {
    let started = Instant::now();
    let roots: Vec<PathBuf> = drives.iter().map(|d| fsops::canonical(d)).collect();
    let mut stack = roots.clone();
    let mut found: Vec<Found> = Vec::new();
    let mut seen = 0usize;
    let mut dirs_done = 0usize;
    let mut last = Instant::now();
    let _ = tx.send(ScanEvent::Progress { files: 0, phase: Phase::Walking { dirs_done: 0, dirs_left: stack.len() } });
    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return ScanEvent::Cancelled;
        }
        let Listing { dirs, files, names } = list(&dir, &opts.exclusions);
        dirs_done += 1;
        // A project root is skipped with everything below it (scan roots
        // themselves are always scanned).
        if !opts.project_markers.is_empty() && !roots.contains(&dir) && is_project_dir(&names, &opts.project_markers) {
            continue;
        }
        seen += files.len();
        stack.extend(dirs);
        found.extend(files);
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            let _ = tx.send(ScanEvent::Progress { files: seen, phase: Phase::Walking { dirs_done, dirs_left: stack.len() } });
        }
    }
    let files = seen;
    let _ = tx.send(ScanEvent::Progress { files, phase: Phase::Walking { dirs_done, dirs_left: 0 } });

    // Only files sharing a size with another file can be duplicates; only
    // those pay for a file-key lookup (hard links are one file, not copies).
    let mut by_size: HashMap<u64, usize> = HashMap::new();
    for f in &found {
        *by_size.entry(f.size).or_default() += 1;
    }
    let same_size: Vec<Found> = found.into_iter().filter(|f| by_size[&f.size] > 1).collect();
    let total = same_size.len();
    let mut cands = Vec::with_capacity(total);
    let mut last = Instant::now();
    let _ = tx.send(ScanEvent::Progress { files, phase: Phase::Sizing { done: 0, total } });
    for f in same_size {
        if cancel.load(Ordering::Relaxed) {
            return ScanEvent::Cancelled;
        }
        let file_key = fsops::file_key(&f.path);
        cands.push(Candidate { id: cands.len(), path: f.path, size: f.size, modified: f.modified, file_key });
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            let _ = tx.send(ScanEvent::Progress { files, phase: Phase::Sizing { done: cands.len(), total } });
        }
    }

    let last = std::cell::Cell::new(Instant::now() - PROGRESS_EVERY);
    let progress = |done: usize, total: usize| {
        if done == total || last.get().elapsed() >= PROGRESS_EVERY {
            last.set(Instant::now());
            let _ = tx.send(ScanEvent::Progress { files, phase: Phase::Hashing { done, total } });
        }
    };
    // Damaged or not there: every file is read again.
    let known: KnownHashes =
        opts.hashes.as_ref().and_then(|p| serde_json::from_slice(&fs::read(p).ok()?).ok()).unwrap_or_default();
    let hasher = ScanHasher { cancel, stamp: &fsops::file_stamp, known: RefCell::new(known), now: now_unix() };
    let groups = find_groups(cands, &hasher, cancel, &progress);
    // Also after a cancel: the next scan goes on from here.
    if let Some(p) = &opts.hashes {
        let mut known = hasher.known.into_inner();
        known.prune(hasher.now);
        let saved = serde_json::to_vec(&known).map_err(io::Error::other).and_then(|b| write_atomic(p, &b));
        if let Err(e) = saved {
            log::warn!("cannot save {}: {e}", p.display());
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return ScanEvent::Cancelled;
    }
    let _ = tx.send(ScanEvent::Progress { files, phase: Phase::Grouping });
    // Belt and braces: drop any group with a copy under a skipped folder
    // (hidden/system ancestors, OS folders, project roots).
    let mut memo = HashMap::new();
    let groups: Vec<Vec<Candidate>> = groups
        .into_iter()
        .filter(|g| !g.iter().any(|c| in_skipped_folder(&c.path, &roots, &opts.project_markers, true, &mut memo)))
        .collect();
    log::info!("duplicate scan: {files} files, {} groups in {:.1}s", groups.len(), started.elapsed().as_secs_f32());
    ScanEvent::Done(groups)
}

// ---------------------------------------------------------------- cache

/// One file of a cached group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
}

/// `scan.json`: the last finished scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanCache {
    /// When the scan finished, unix seconds.
    pub time: i64,
    pub drives: Vec<PathBuf>,
    pub groups: Vec<Vec<CachedFile>>,
}

impl ScanCache {
    pub fn new(drives: &[PathBuf], groups: &[Vec<Candidate>]) -> ScanCache {
        ScanCache {
            time: now_unix(),
            drives: drives.to_vec(),
            groups: groups
                .iter()
                .map(|g| g.iter().map(|c| CachedFile { path: c.path.clone(), size: c.size, modified: c.modified }).collect())
                .collect(),
        }
    }

    /// Atomic write (temp file + rename).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_atomic(path, &serde_json::to_vec_pretty(self).map_err(io::Error::other)?)
    }

    /// The cached result, if there is a readable one.
    pub fn load(path: &Path) -> Option<ScanCache> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }
}

/// The last scan result from `scan.json`.
pub fn load_cache() -> Option<ScanCache> {
    ScanCache::load(&paths::scan_file())
}

// ---------------------------------------------------------------- drives

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DriveKind {
    Fixed,
    Removable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveInfo {
    /// `C:\`
    pub root: PathBuf,
    /// Volume label (may be empty).
    pub label: String,
    pub kind: DriveKind,
    pub used_bytes: u64,
}

/// Fixed and removable drives with a letter (network and optical drives are left out).
pub fn list_drives() -> Vec<DriveInfo> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", char::from(b'A' + i as u8));
        let w = wide(&root);
        let kind = match unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } {
            DRIVE_FIXED => DriveKind::Fixed,
            DRIVE_REMOVABLE => DriveKind::Removable,
            _ => continue,
        };
        let mut label = [0u16; 261];
        let label = match unsafe { GetVolumeInformationW(PCWSTR(w.as_ptr()), Some(&mut label), None, None, None, None) } {
            Ok(()) => {
                let len = label.iter().position(|&c| c == 0).unwrap_or(label.len());
                String::from_utf16_lossy(&label[..len])
            }
            Err(_) => String::new(),
        };
        let (mut total, mut free) = (0u64, 0u64);
        let used_bytes =
            match unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), None, Some(&mut total), Some(&mut free)) } {
                Ok(()) => total.saturating_sub(free),
                Err(_) => 0,
            };
        out.push(DriveInfo { root: PathBuf::from(root), label, kind, used_bytes });
    }
    out
}
