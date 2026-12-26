//! The engine: watches the configured folders and runs every file through the
//! spec's pipeline (detect → filter → stabilise → classify → duplicate check →
//! act → log). It runs on its own thread; the UI talks to it with
//! [`EngineCmd`]s and listens to [`EngineEvent`]s.
//!
//! Safety rules kept here:
//! - Nothing is permanently deleted in the background. Permanent mode plus an
//!   Automatic duplicate goes to Review, and so does a duplicate on a drive
//!   without a usable Recycle Bin (the shell would otherwise show a prompt).
//! - A file that disappears, changes or is locked between detection and the
//!   move is skipped (or retried) with a logged reason and no journal entry.
//! - Destination drive missing or full → the rule waits, with a warning; the
//!   file stays where it is. When the drive is back or has room again the rule
//!   goes on by itself and the folders are rescanned.
//! - While the undo journal cannot be written, Automatic duplicates go to
//!   Review instead of the Recycle Bin and clean-up removes nothing (moves go
//!   on and stay undoable for the session from memory).
//! - Every action is written to the journal before and after it is done. What
//!   was only begun when nousort was stopped is settled at the next start.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::core::hours::HoldKind;
use crate::core::plan::{same_folder, Stay, Verdict};
use crate::core::{
    behind_link, is_duplicate_in_dir, is_stable, recheck, should_skip, tr, undo_can_retry, Action, Blake3Hasher, Config, Conflict, CopiedSet, Copies,
    DupAction, Entry, EntryRef, Hasher as _, JobState, Jobs, Journal, KeptSet, KnownFolder, Mode, Observation, Outcome, Recheck, RemoveMode, ReviewAction,
    ReviewChanges, ReviewItem, ReviewQueue, SaveTimer, Seen, SessionClock, UndoStep, WaitReason, WaitingRules, WatchedFolder,
};
use crate::fsops;
use crate::watch::{WatchEvent, Watcher};
use undo::{Undoing, Wanted};

mod cleaning;
mod features;
mod job;
mod once;
mod undo;
pub(crate) use once::files_behind;

use features::Want;
use job::Yes;

/// How often pending files are looked at again.
const TICK: Duration = Duration::from_secs(1);
/// Longest stretch of file work before commands are looked at again.
const WORK_BUDGET: Duration = Duration::from_millis(150);
/// Longest wait between two looks at the command queue.
const IDLE_WAIT: Duration = Duration::from_millis(50);
/// State updates are sent at most this often.
const STATE_EVERY: Duration = Duration::from_millis(200);
/// Failed moves of one file are retried on later rescans up to this many times.
const MAX_FAILURES: u32 = 3;
/// Longest backoff for a file that is open in another program.
const MAX_BACKOFF_SECS: u64 = 60;
/// Files named in [`ToastKind::Undone`].
pub const MAX_NOT_BACK: usize = 100;
/// Activity items kept for the Home screen.
const RECENT: usize = 50;
/// "N files waiting" is announced once Review has been quiet this long.
const REVIEW_TOAST_QUIET: Duration = Duration::from_secs(3);
/// Review is compared with the disk this long after something vanished.
const RECHECK_QUIET: Duration = Duration::from_secs(2);
/// Project-root answers are reused for this long.
const PROJECT_CACHE_TTL: Duration = Duration::from_secs(10);
/// First and longest wait before a broken watch is set up again.
const REARM_MIN: Duration = Duration::from_secs(2);
const REARM_MAX: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------- public API

/// Commands for the engine thread.
#[derive(Debug, Clone)]
pub enum EngineCmd {
    /// New settings from the UI. The engine is the only writer of
    /// `config.toml`: it keeps its own `paused_until`, applies and saves them,
    /// and answers with [`EngineEvent::ConfigSaved`] carrying the same number.
    ConfigChanged(Config, u64),
    /// Rescan every watched folder now (ignores Pause, keeps the stability check).
    Tidy,
    /// Pause for N minutes, or until resumed.
    Pause(Option<u32>),
    Resume,
    /// Process these Review items (move them, or remove confirmed duplicates).
    /// In permanent mode a duplicate is deleted only when it is in `delete`:
    /// the files the user saw and said yes to. Any other one stays in Review
    /// with a reason, whatever became a duplicate since. `recycle_instead`
    /// sends duplicates to the Recycle Bin even in permanent mode (the user
    /// chose that in the dialog). Clean-up suggestions go to the Recycle Bin
    /// only when they are in `clean_up`.
    ReviewProcess { paths: Vec<PathBuf>, delete: Vec<PathBuf>, clean_up: Vec<PathBuf>, recycle_instead: bool },
    /// Drop these items from Review and leave the files where they are.
    ReviewSkip(Vec<PathBuf>),
    /// Change where a Review item goes: (item path, destination folder).
    ReviewSetDest(PathBuf, PathBuf),
    /// Sort these files, and the files directly in these folders, now and only
    /// this once; the folders are not watched. Whatever the mode of a watched
    /// folder says, except that key files still go to Review.
    SortOnce(Vec<PathBuf>),
    /// Leave out what is still to do of processing Review, cleaning up,
    /// removing duplicates and undoing. What was done stays done; what was not
    /// can still be undone.
    Stop,
    /// Undo the most recent session that has not been undone. While something is
    /// being done that is the one: it stops, and what was done is taken back.
    /// While this is going on another one does nothing.
    Undo,
    /// Undo this session (a toast's Undo button), whatever came after it. When
    /// nothing of it is left: [`ToastKind::UndoStale`] and nothing changes.
    UndoSession(u64),
    /// Put single files back, whatever was done since (History).
    PutBack(Vec<EntryRef>),
    /// Undo a whole session that need not be the latest (History).
    PutBackSession(u64),
    /// Remove copies found by the duplicate scan as one session:
    /// (copy to remove, copy that stays). A copy is removed only when fresh
    /// hashes confirm it is still identical to the one that stays. Recycle
    /// Bin, or permanently in permanent mode, but only the copies in `delete`:
    /// those the user saw and said yes to. `recycle_instead` uses the Recycle
    /// Bin even in permanent mode.
    RemoveDuplicates { pairs: Vec<(PathBuf, PathBuf)>, delete: Vec<PathBuf>, recycle_instead: bool },
    /// Send these files and empty folders to the Recycle Bin as one session,
    /// never permanently, and nothing at all unless `confirmed` (the user said
    /// yes in the UI). Each is looked at again first: a file must be as it was
    /// listed, a folder still empty, and neither in a place nousort leaves alone.
    CleanUp { files: Vec<PickedFile>, folders: Vec<PathBuf>, confirmed: bool },
    /// A drive was added or removed: look at waiting rules and broken watches now.
    DrivesChanged,
    Quit,
    /// Feed a watcher event straight in (tests).
    #[doc(hidden)]
    Watch(WatchEvent),
}

/// A file the user picked from a list, as it was when listed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PickedFile {
    pub path: PathBuf,
    pub size: u64,
    /// Last-write time, unix seconds.
    pub modified: i64,
}

/// What the engine reports.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "type", content = "data")]
pub enum EngineEvent {
    State(StateSnapshot),
    Activity(ActivityItem),
    Toast(ToastKind),
    /// Answer to [`EngineCmd::ConfigChanged`]: `error` is `None` when
    /// `config.toml` was written (or the engine has no config file).
    ConfigSaved { seq: u64, error: Option<String> },
}

/// Everything the Home screen and the tray show.
#[derive(Debug, Clone, Default, Serialize)]
pub struct StateSnapshot {
    pub moved_today: u32,
    /// Folders the files moved today came from.
    pub moved_from_today: u32,
    pub dupes_today: u32,
    pub freed_today: u64,
    pub review_count: usize,
    pub skipped_today: u32,
    /// Unix seconds; `i64::MAX` = until resumed.
    pub paused_until: Option<i64>,
    /// Sorting waits for the schedule, mains power or a full-screen app.
    pub hold: Option<HoldState>,
    pub folders: Vec<FolderStatus>,
    /// Newest first, at most 50.
    pub recent: Vec<ActivityItem>,
    pub warnings: Vec<String>,
    /// Rules that wait for their drive.
    pub waiting: Vec<WaitingRule>,
    /// What changed in the Review queue since the state before this one, to
    /// [`ReviewQueue::apply`] to a queue of one's own. The first state has the
    /// whole list. Not part of the serialized state: it can be long.
    #[serde(skip)]
    pub review: ReviewChanges,
    /// Goes up with every change of the queue.
    pub review_rev: u64,
    /// What the user started and is being done now ([`EngineCmd::Stop`]).
    pub job: Option<JobState>,
}

/// A rule that moves nothing until its drive is back or has room again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaitingRule {
    pub rule: u32,
    pub dest: PathBuf,
    /// The drive is there, but full.
    pub full: bool,
}

/// Why sorting waits although it is not paused ([`crate::core::Hold`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HoldState {
    pub kind: HoldKind,
    pub message: String,
    /// Unix seconds, if the times decide it.
    pub until: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FolderStatus {
    pub path: PathBuf,
    pub mode: Mode,
    pub subfolders: bool,
    pub watching: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ActivityItem {
    /// Unix seconds.
    pub time: i64,
    pub name: String,
    pub from: PathBuf,
    pub to: Option<PathBuf>,
    pub result: ActivityResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "reason")]
pub enum ActivityResult {
    Moved,
    /// Copied by a rule; the file itself stayed.
    Copied,
    /// Identical to a file in the destination; sent to the Recycle Bin.
    Duplicate,
    /// Permanently deleted (Review, after the user confirmed).
    Deleted,
    /// An old installer or archive the user let go (Review); in the Recycle Bin.
    CleanedUp,
    /// An empty folder, in the Recycle Bin.
    FolderRemoved,
    Review(String),
    Skipped(String),
    Failed(String),
    Undone,
    NotUndone(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ToastKind {
    /// Notifications = every move.
    Moved { name: String, dest: PathBuf, session: u64 },
    /// An automatic session ended (Notifications = summary).
    Summary { session: u64, moved: u32, dupes: u32 },
    /// Files are waiting in Review.
    ReviewWaiting { count: usize },
    /// "Tidy up now" finished.
    TidyDone { session: u64, moved: u32, review: usize },
    /// `waiting` of the `failed` ones may still work later; the next undo
    /// tries them again. `not_back` names the failed ones, [`MAX_NOT_BACK`] at
    /// most.
    Undone { restored: u32, failed: u32, waiting: u32, not_back: Vec<NotBack> },
    /// A toast's Undo was pressed for a session of which nothing is left to undo.
    UndoStale,
}

/// A file an undo could not put back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotBack {
    /// Where the file is, or was when nousort last had to do with it.
    pub path: PathBuf,
    pub why: String,
    /// It may work later: the next undo tries again.
    pub later: bool,
}

/// Where the engine keeps its files; [`EngineOptions::default`] uses the real
/// app-data locations (or the `NOUSORT_CONFIG_DIR` sandbox).
#[derive(Debug, Clone)]
pub struct EngineOptions {
    /// Written on settings changes and Pause/Resume (the engine is its only
    /// writer); `None` = never written.
    pub config_file: Option<PathBuf>,
    pub review_file: PathBuf,
    pub journal_file: PathBuf,
    /// Files the user wants left where they are ([`crate::core::KeptSet`]).
    pub kept_file: PathBuf,
    /// What copy rules already copied ([`crate::core::CopiedSet`]).
    pub copied_file: PathBuf,
    /// Counts by day, for longer than the journal goes back ([`crate::core::Stats`]).
    pub stats_file: PathBuf,
    pub known: fn(KnownFolder) -> PathBuf,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            config_file: Some(crate::paths::config_file()),
            review_file: crate::paths::review_file(),
            journal_file: crate::paths::journal_file(),
            kept_file: crate::paths::kept_file(),
            copied_file: crate::paths::copied_file(),
            stats_file: crate::paths::stats_file(),
            known: crate::known::folder,
        }
    }
}

/// The running engine. Dropping it stops the engine and waits for it.
pub struct EngineHandle {
    tx: Sender<EngineCmd>,
    thread: Option<JoinHandle<()>>,
}

impl EngineHandle {
    /// A sender for other threads (tray, settings window, controller window).
    pub fn sender(&self) -> Sender<EngineCmd> {
        self.tx.clone()
    }

    /// `false` once the engine has stopped.
    pub fn send(&self, cmd: EngineCmd) -> bool {
        self.tx.send(cmd).is_ok()
    }

    /// Stop the engine and wait for it to save its state.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let _ = self.tx.send(EngineCmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start the engine thread with `config`.
pub fn start(config: Config, opts: EngineOptions, events: Sender<EngineEvent>) -> EngineHandle {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("nousort-engine".into())
        .spawn(move || Engine::new(config, opts, events).run(rx))
        .expect("spawn engine thread");
    EngineHandle { tx, thread: Some(thread) }
}

// ---------------------------------------------------------------- helpers

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// A local calendar date (year, month, day).
type LocalDate = (u16, u16, u16);

/// Today's local date and the unix time its local midnight was, which is
/// right on DST days too (those last 23 or 25 hours).
fn local_today(now: i64) -> (LocalDate, i64) {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let date = (t.wYear, t.wMonth, t.wDay);
    let midnight = SYSTEMTIME { wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0, ..t };
    let mut utc = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    let converted = unsafe {
        TzSpecificLocalTimeToSystemTime(None, &midnight, &mut utc).is_ok() && SystemTimeToFileTime(&utc, &mut ft).is_ok()
    };
    let start = if converted {
        let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
        (ticks / 10_000_000) as i64 - 11_644_473_600
    } else {
        now - (i64::from(t.wHour) * 3600 + i64::from(t.wMinute) * 60 + i64::from(t.wSecond))
    };
    (date, start)
}

fn exists(p: &Path) -> bool {
    fsops::verbatim(p).exists()
}

/// Is `path` a link, or behind one below `root`?
fn is_behind_link(root: &Path, path: &Path) -> bool {
    behind_link(root, path, &|p| fs::symlink_metadata(fsops::verbatim(p)).is_ok_and(|m| m.file_type().is_symlink()))
}

/// Is `path` directly in `dir`, also when `dir` is a link to its folder?
fn is_in(path: &Path, dir: &Path) -> bool {
    path.parent().is_some_and(|p| same_folder(p, dir, fsops::file_key))
}

/// To be asked before anything is removed because it is the same as another file.
fn copies(a: &Path, b: &Path) -> Copies {
    Copies::of(fsops::file_key(a), fsops::file_key(b))
}

/// What is at a kept file's path now (for [`KeptSet::expire`]).
fn look_at(p: &Path) -> Seen {
    if fsops::drive_missing(p) {
        return Seen::Unknown;
    }
    match fsops::observe(p) {
        Ok(o) => Seen::File { size: o.size, modified: o.modified },
        // "Not found" with the drive there; anything else may work later.
        Err(e) if !undo_can_retry(&e) => Seen::Gone,
        Err(_) => Seen::Unknown,
    }
}

/// Write a list to `file` when it is time to. After a failure it is tried again later.
fn save_if_due(timer: &mut SaveTimer, force: bool, entries: usize, file: &Path, save: impl FnOnce(&Path) -> io::Result<()>) {
    if !(force && timer.is_dirty() || timer.due(Instant::now(), entries)) {
        return;
    }
    let saved = save(file);
    if let Err(e) = &saved {
        log::warn!("cannot save {}: {e}", file.display());
    }
    timer.done(Instant::now(), saved.is_ok());
}

/// Find out what became of the actions nousort was at when it was stopped.
fn settle_begun(j: &mut Journal) {
    match j.settle(&look_at) {
        Ok(settled) => {
            for s in settled {
                let what = match s.outcome {
                    Outcome::Done => "was done and can be undone",
                    Outcome::NotDone => "was not done",
                    Outcome::NotKnown => "is gone, but not known whether nousort removed it",
                };
                log::info!("begun before nousort stopped, {what}: {:?} {}", s.entry.action, s.entry.from.display());
            }
        }
        Err(e) => log::warn!("cannot record in the journal what was begun before: {e}"),
    }
}

fn identical_there() -> String {
    tr!("Identical file already in the destination", "File identik sudah ada di tujuan")
}

fn needs_confirmation() -> String {
    tr!("Permanent delete needs your confirmation", "Hapus permanen perlu konfirmasi Anda")
}

/// Folded parent folder, for counting the folders moves came from.
fn parent_key(p: &Path) -> String {
    p.parent().map(fold).unwrap_or_default()
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Lowercase text of a canonical path, for case-insensitive prefix tests.
fn fold(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// The part of a destination before any `{token}` component: the folder that
/// is never watched (`Pictures\Screenshots\{yyyy-MM}` → `Pictures\Screenshots`).
fn static_part(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        if c.as_os_str().to_string_lossy().contains('{') {
            break;
        }
        out.push(c.as_os_str());
    }
    out
}

const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_LOCK_VIOLATION: i32 = 33;

fn is_busy(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::ResourceBusy
        || matches!(e.raw_os_error(), Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION))
}

// ---------------------------------------------------------------- duplicate check support

/// What a destination folder holds, so the per-file duplicate check does not
/// re-list and re-hash big folders for every arrival (a burst of thousands of
/// files into one destination stays linear). Rebuilt whenever the folder's
/// write time changes behind our back. Content hashes are filled per size on
/// first need; a hit is always confirmed with fresh hashes before anything is
/// removed, so a stale entry can only cause a missed duplicate, never a wrong one.
#[derive(Default)]
struct DirIndex {
    mtime: Option<SystemTime>,
    names: fsops::NameSet,
    by_size: HashMap<u64, Vec<PathBuf>>,
    /// Sizes whose files all have their hash in `by_hash`.
    hashed_sizes: HashSet<u64>,
    by_hash: HashMap<(u64, [u8; 32]), PathBuf>,
}

impl DirIndex {
    fn build(dir: &Path) -> DirIndex {
        let mut idx = DirIndex { mtime: dir_mtime(dir), ..DirIndex::default() };
        if let Ok(rd) = fs::read_dir(fsops::verbatim(dir)) {
            for e in rd.filter_map(|e| e.ok()) {
                idx.names.insert(&e.file_name());
                let Ok(m) = e.metadata() else { continue };
                // Cloud placeholders and offline files are never read (that
                // would download them), so they cannot be duplicate partners.
                use std::os::windows::fs::MetadataExt;
                if m.file_attributes() & fsops::PLACEHOLDER_ATTRS != 0 {
                    continue;
                }
                if m.is_file() && !e.file_name().to_str().is_some_and(fsops::is_partial) {
                    idx.insert(dir.join(e.file_name()), m.len(), None);
                }
            }
        }
        idx
    }

    /// Record a file; `hash` is its full content hash if known.
    fn insert(&mut self, p: PathBuf, size: u64, hash: Option<[u8; 32]>) {
        if self.hashed_sizes.contains(&size) {
            match hash {
                Some(h) => {
                    self.by_hash.entry((size, h)).or_insert_with(|| p.clone());
                }
                None => {
                    self.hashed_sizes.remove(&size);
                }
            }
        }
        self.by_size.entry(size).or_default().push(p);
    }

    /// Make sure every file of `size` is in `by_hash`.
    fn hash_size(&mut self, size: u64) {
        if !self.hashed_sizes.insert(size) {
            return;
        }
        for p in self.by_size.get(&size).into_iter().flatten() {
            if let Ok(h) = Blake3Hasher.full(p) {
                self.by_hash.entry((size, h)).or_insert_with(|| p.clone());
            }
        }
    }

    /// Forget hashes of `size` (one turned out stale).
    fn forget_size(&mut self, size: u64) {
        self.hashed_sizes.remove(&size);
        self.by_hash.retain(|(s, _), _| *s != size);
    }
}

fn dir_mtime(dir: &Path) -> Option<SystemTime> {
    fs::metadata(fsops::verbatim(dir)).and_then(|m| m.modified()).ok()
}

// ---------------------------------------------------------------- engine state

struct Folder {
    cfg: WatchedFolder,
    /// Canonical root.
    root: PathBuf,
    /// Lowercase root text with a trailing `\`.
    prefix: String,
    watcher: Option<Watcher>,
    /// When a broken watch is tried again, and the wait after that.
    rearm_at: Instant,
    rearm_wait: Duration,
    /// The watch error last put in the state, to notice a change.
    shown_error: Option<String>,
}

/// A file waiting to become stable.
#[derive(Debug, Clone)]
struct Pending {
    /// Index of the watched folder it is in; `None` = the user asked for it once.
    folder: Option<usize>,
    first: Observation,
    due: Instant,
    /// Times it was found open in another program.
    busy: u32,
    /// Session of a "Tidy up now"; `None` = automatic session.
    session: Option<u64>,
    /// Acts even while paused (Tidy up now).
    forced: bool,
}

/// Counters of the current automatic session, for the summary toast.
struct AutoSession {
    id: u64,
    moved: u32,
    dupes: u32,
    last: Instant,
}

/// Sorting the user asked for, until its last file is done.
struct TidyRun {
    session: u64,
    /// Only chosen files or folders ([`EngineCmd::SortOnce`]).
    once: bool,
    moved: u32,
    review_before: usize,
}

#[derive(Default)]
struct Today {
    date: LocalDate,
    moved: u32,
    /// Folded parent folders of today's moves.
    moved_from: HashSet<String>,
    dupes: u32,
    freed: u64,
    skipped: u32,
}

struct Engine {
    config: Config,
    opts: EngineOptions,
    events: Sender<EngineEvent>,
    review: ReviewQueue,
    review_save: SaveTimer,
    /// The revision of the queue the last state led to.
    review_sent: u64,
    /// Review items to look at again (`recheck_item`).
    recheck: BTreeSet<PathBuf>,
    /// Look at all of them then: something vanished from a watched folder.
    recheck_all_at: Option<Instant>,
    /// Always present; memory-only ([`Journal::is_detached`]) when the file
    /// could not be read.
    journal: Journal,
    /// The last write to the journal failed.
    journal_failing: bool,
    journal_warned: bool,
    /// Sessions whose last undo put nothing back but may work later (drive
    /// missing, file busy). When that happens again, the undo goes on with the
    /// session before, so one stuck session never blocks the older ones.
    undo_stuck: HashSet<u64>,
    /// Leftover undo files already warned about.
    leftovers: HashSet<PathBuf>,
    clock: SessionClock,
    hold: Option<HoldState>,
    folders: Vec<Folder>,
    watch_tx: Sender<WatchEvent>,
    watch_rx: Receiver<WatchEvent>,
    pending: HashMap<PathBuf, Pending>,
    /// Files looked at and left alone by the rules (no match, name taken),
    /// with the size and write time they had; ignored until changed. Cleared
    /// when the config changes, since new rules may match them.
    settled: HashMap<PathBuf, (u64, i64)>,
    /// Files the user put or left somewhere (undone, skipped in Review);
    /// ignored until changed, whatever the config.
    /// Persisted in `kept.json` as long as the file is there.
    kept: KeptSet,
    kept_save: SaveTimer,
    /// The same for what is new in it ([`KeptSet::save_news`]).
    news_save: SaveTimer,
    copied: CopiedSet,
    copied_save: SaveTimer,
    /// Local date the journal was last pruned.
    pruned_on: LocalDate,
    /// Local date old files were last looked for ([`crate::core::CleanUp`]).
    cleaned_on: Option<LocalDate>,
    /// Old files that search came across before the rules had looked at them:
    /// one the rules leave where it is, is suggested right after that.
    clean_up_later: HashSet<PathBuf>,
    failures: HashMap<PathBuf, u32>,
    /// Rule destinations (static part), canonical: never watched.
    destinations: Vec<PathBuf>,
    /// Rules that wait for their destination (drive missing / full).
    waiting: WaitingRules,
    /// Warnings that are not about rules (review.json, journal).
    notes: Vec<String>,
    dir_index: HashMap<PathBuf, DirIndex>,
    project_cache: RefCell<HashMap<PathBuf, (bool, Instant)>>,
    today: Today,
    recent: VecDeque<ActivityItem>,
    auto_session: Option<AutoSession>,
    tidy: Vec<TidyRun>,
    /// The latest [`EngineCmd::SortOnce`] session, and when it was asked for.
    once: Option<(u64, Instant)>,
    jobs: Jobs<job::Step>,
    undoing: Option<Undoing>,
    /// What the user wants back after that.
    undo_next: VecDeque<Wanted>,
    /// A command that came in while a job was running.
    next_cmd: Option<EngineCmd>,
    /// Files the user just left in Review, on their way to `kept`. They are not
    /// in Review any more, and not sorted either.
    leaving: BTreeSet<PathBuf>,
    review_added: usize,
    review_last_add: Instant,
    state_dirty: bool,
    last_state: Instant,
}

impl Engine {
    fn new(config: Config, opts: EngineOptions, events: Sender<EngineEvent>) -> Engine {
        let mut notes = Vec::new();
        let review = match ReviewQueue::load(&opts.review_file) {
            Ok((q, None)) => q,
            Ok((q, Some(bad))) => {
                log::warn!("review queue was unreadable; kept as {}", bad.display());
                notes.push(tr!(
                    "The Review list could not be read and was reset; the old file is kept as {}",
                    "Daftar Tinjau tidak dapat dibaca dan diatur ulang; file lama disimpan sebagai {}",
                    bad.display()
                ));
                q
            }
            Err(e) => {
                log::warn!("cannot read review queue {}: {e}", opts.review_file.display());
                notes.push(tr!("The Review list could not be read: {}", "Daftar Tinjau tidak dapat dibaca: {}", e));
                ReviewQueue::new()
            }
        };
        let now = now_unix();
        let journal = match Journal::load(&opts.journal_file) {
            Ok(mut j) => {
                if let Some(bad) = j.set_aside() {
                    log::warn!("journal was unreadable; kept as {}", bad.display());
                    notes.push(tr!(
                        "The undo journal was damaged and starts empty: earlier moves cannot be undone; the old file is kept as {}",
                        "Jurnal pembatalan rusak dan dimulai kosong: pemindahan lama tidak dapat dibatalkan; file lama disimpan sebagai {}",
                        bad.display()
                    ));
                }
                settle_begun(&mut j);
                features::roll_stats(&opts.stats_file, &j, now, config.settings.journal_days);
                if let Err(e) = j.prune(now, config.settings.journal_days) {
                    log::warn!("cannot prune journal: {e}");
                }
                j
            }
            Err(e) => {
                log::warn!("cannot read journal {}: {e}", opts.journal_file.display());
                notes.push(tr!(
                    "The undo journal could not be read: earlier moves cannot be undone, new ones only until nousort quits, and duplicates go to Review: {}",
                    "Jurnal pembatalan tidak dapat dibaca: pemindahan lama tidak dapat dibatalkan, yang baru hanya sampai nousort ditutup, dan duplikat masuk Tinjau: {}",
                    e
                ));
                Journal::detached(&opts.journal_file)
            }
        };
        // Session ids must stay above every id in the journal, undone ones included.
        let last = journal.entries().iter().map(|e| e.session).max().max(journal.last_session());
        let clock = SessionClock::seeded(last.unwrap_or(0));
        let mut had_kept_file = opts.kept_file.exists();
        // Kept last, and not in the list yet.
        let mut news_left = KeptSet::news_file(&opts.kept_file).exists();
        let mut kept = match KeptSet::load(&opts.kept_file) {
            Ok((k, None)) => k,
            Ok((k, Some(bad))) => {
                log::warn!("kept list was unreadable; kept as {}", bad.display());
                notes.push(tr!(
                    "The list of files you left in place could not be read and was reset, so they may be sorted again; the old file is kept as {}",
                    "Daftar file yang Anda biarkan di tempatnya tidak dapat dibaca dan diatur ulang, jadi file itu bisa dirapikan lagi; file lama disimpan sebagai {}",
                    bad.display()
                ));
                had_kept_file = false;
                k
            }
            Err(e) => {
                log::warn!("cannot read kept list {}: {e}", opts.kept_file.display());
                notes.push(tr!(
                    "The list of files you left in place could not be read, so they may be sorted again: {}",
                    "Daftar file yang Anda biarkan di tempatnya tidak dapat dibaca, jadi file itu bisa dirapikan lagi: {}",
                    e
                ));
                news_left = false;
                KeptSet::new()
            }
        };
        let kept_dirty = kept.expire(now, &look_at) || news_left;
        let (copied, copied_dirty) = features::load_copied(&opts.copied_file, &mut notes);
        let (watch_tx, watch_rx) = mpsc::channel();
        let mut e = Engine {
            config,
            opts,
            events,
            review,
            review_save: SaveTimer::default(),
            review_sent: 0,
            recheck: BTreeSet::new(),
            recheck_all_at: None,
            journal,
            journal_failing: false,
            journal_warned: false,
            undo_stuck: HashSet::new(),
            leftovers: HashSet::new(),
            clock,
            hold: None,
            folders: Vec::new(),
            watch_tx,
            watch_rx,
            pending: HashMap::new(),
            settled: HashMap::new(),
            kept,
            kept_save: SaveTimer::new(kept_dirty),
            news_save: SaveTimer::default(),
            copied,
            copied_save: SaveTimer::new(copied_dirty),
            pruned_on: local_today(now).0,
            cleaned_on: None,
            clean_up_later: HashSet::new(),
            failures: HashMap::new(),
            destinations: Vec::new(),
            waiting: WaitingRules::default(),
            notes,
            dir_index: HashMap::new(),
            project_cache: RefCell::new(HashMap::new()),
            today: Today::default(),
            recent: VecDeque::new(),
            auto_session: None,
            tidy: Vec::new(),
            once: None,
            jobs: Jobs::default(),
            undoing: None,
            undo_next: VecDeque::new(),
            next_cmd: None,
            leaving: BTreeSet::new(),
            review_added: 0,
            review_last_add: Instant::now(),
            state_dirty: true,
            last_state: Instant::now() - STATE_EVERY,
        };
        if !had_kept_file {
            // First run with kept.json (or it was lost): carry over files put back by undo.
            e.settle_undone();
        }
        e.recount_today(now);
        e.recheck_review();
        e
    }

    // ------------------------------------------------------------ loop

    fn run(mut self, rx: Receiver<EngineCmd>) {
        use RecvTimeoutError::{Disconnected, Timeout};
        self.refresh_hold(now_unix());
        self.apply_config();
        self.sweep_leftovers();
        let mut next_tick = Instant::now() + TICK;
        'run: loop {
            let mut flooded = false;
            for _ in 0..10_000 {
                match self.watch_rx.try_recv() {
                    Ok(ev) => self.on_watch(ev),
                    Err(_) => break,
                }
                flooded = true;
            }
            if Instant::now() >= next_tick {
                self.tick();
                next_tick = Instant::now() + TICK;
            }
            // Automatic sorting waits for what the user started, so that the
            // two are not mixed up in the journal.
            let more = self.keep_leaving() || self.work(&rx) || self.process_due();
            self.flush(false);
            let mut wait = if more || flooded {
                Duration::ZERO
            } else {
                IDLE_WAIT.min(next_tick.saturating_duration_since(Instant::now()))
            };
            let started = Instant::now();
            loop {
                match self.next_cmd.take().map_or_else(|| rx.recv_timeout(wait), Ok) {
                    Ok(EngineCmd::Quit) | Err(Disconnected) => break 'run,
                    Ok(cmd) => self.on_cmd(cmd),
                    Err(Timeout) => break,
                }
                if started.elapsed() > WORK_BUDGET {
                    break;
                }
                wait = Duration::ZERO;
            }
        }
        self.stop_undo();
        self.stop_jobs();
        self.stop_watchers();
        while self.keep_leaving() {}
        self.flush(true);
        log::info!("engine stopped");
    }

    fn on_cmd(&mut self, cmd: EngineCmd) {
        match cmd {
            EngineCmd::ConfigChanged(c, seq) => {
                // The engine owns the pause state: a settings copy never overrides it.
                let paused_until = self.config.paused_until;
                let rerouted = c.rules != self.config.rules || c.settings.cleanup != self.config.settings.cleanup;
                self.config = c;
                self.config.paused_until = paused_until;
                let error = self.save_config().err();
                if let Some(e) = &error {
                    log::warn!("cannot save config: {e}");
                }
                self.emit(EngineEvent::ConfigSaved { seq, error });
                self.waiting.clear();
                self.settled.clear();
                self.failures.clear();
                self.refresh_hold(now_unix());
                self.apply_config();
                if rerouted {
                    self.cleaned_on = None;
                    self.recheck_review();
                }
            }
            EngineCmd::Tidy => self.tidy(),
            EngineCmd::SortOnce(paths) => self.sort_once(paths),
            EngineCmd::Pause(minutes) => {
                let until = minutes.map_or(i64::MAX, |m| now_unix() + i64::from(m) * 60);
                log::info!("paused {}", minutes.map_or("until resumed".to_string(), |m| format!("for {m} min")));
                self.config.paused_until = Some(until);
                if let Err(e) = self.save_config() {
                    log::warn!("cannot save config: {e}");
                }
            }
            EngineCmd::Resume => self.resume(),
            EngineCmd::ReviewProcess { paths, delete, clean_up, recycle_instead } => {
                self.start_review(&paths, &delete, &clean_up, recycle_instead)
            }
            EngineCmd::ReviewSkip(paths) => self.leave(&paths),
            EngineCmd::ReviewSetDest(path, dest) => {
                let (path, dest) = (fsops::canonical(&path), fsops::canonical(&dest));
                if self.review.set_dest(&path, Some(dest)) {
                    self.review_changed();
                }
            }
            EngineCmd::Stop => {
                self.stop_undo();
                self.stop_jobs();
            }
            EngineCmd::Undo => {
                // What is being done now, or else the last thing that was.
                let running = self.jobs.session();
                self.stop_jobs();
                if running.is_some_and(|s| self.journal.left_to_undo(s).is_empty()) {
                    self.nothing_to_undo();
                } else if self.is_undoing_newest() {
                    log::info!("undo: already at it");
                } else {
                    self.want_back(Wanted::Newest);
                }
            }
            EngineCmd::UndoSession(id) => self.want_back(Wanted::FromToast(id)),
            EngineCmd::PutBack(refs) => self.want_back(Wanted::Files(refs)),
            EngineCmd::PutBackSession(id) => self.want_back(Wanted::Session(id)),
            EngineCmd::RemoveDuplicates { pairs, delete, recycle_instead } => self.start_duplicates(&pairs, &delete, recycle_instead),
            EngineCmd::CleanUp { files, folders, confirmed } => self.start_clean_up(files, folders, confirmed),
            EngineCmd::DrivesChanged => {
                self.waiting.hurry(Instant::now());
                for f in &mut self.folders {
                    f.rearm_at = Instant::now();
                    f.rearm_wait = REARM_MIN;
                }
                self.rearm_watchers();
                self.retry_waiting_rules();
            }
            EngineCmd::Watch(ev) => self.on_watch(ev),
            EngineCmd::Quit => {}
        }
        self.state_dirty = true;
    }

    fn tick(&mut self) {
        let now = now_unix();
        if let Some(until) = self.config.paused_until {
            if until <= now {
                self.resume();
            }
        }
        self.refresh_hold(now);
        if local_today(now).0 != self.today.date {
            self.recount_today(now);
        }
        let date = local_today(now).0;
        if date != self.pruned_on {
            self.pruned_on = date;
            features::roll_stats(&self.opts.stats_file, &self.journal, now, self.config.settings.journal_days);
            if let Err(e) = self.journal.prune(now, self.config.settings.journal_days) {
                log::warn!("cannot prune journal: {e}");
            }
            if self.kept.expire(now, &look_at) {
                self.kept_save.touch();
            }
            if self.copied.prune(&look_at) {
                self.copied_save.touch();
            }
            if self.config.rules.iter().any(|r| r.enabled && r.has_age_condition()) {
                // Files get older without changing: look at all of them again.
                self.settled.clear();
                for i in 0..self.folders.len() {
                    self.rescan_folder(i, None, false);
                }
            }
        }
        self.suggest_clean_up(now);
        let idle = Duration::from_secs(u64::from(self.clock.idle_secs));
        if self.auto_session.as_ref().is_some_and(|s| s.last.elapsed() > idle) {
            self.end_auto_session();
        }
        if self.review_added > 0 && self.review_last_add.elapsed() >= REVIEW_TOAST_QUIET && self.tidy.is_empty() {
            self.review_added = 0;
            if self.config.settings.notify != crate::core::Notify::Off && !self.review.is_empty() {
                self.emit(EngineEvent::Toast(ToastKind::ReviewWaiting { count: self.review.len() }));
            }
        }
        self.rearm_watchers();
        self.retry_waiting_rules();
        if self.recheck_all_at.is_some_and(|t| t <= Instant::now()) {
            self.recheck_review();
        }
    }

    /// Rules whose destination is back (or has room again) go on: every
    /// folder is rescanned for the files they left behind.
    fn retry_waiting_rules(&mut self) {
        let freed = self.waiting.retry(Instant::now(), &|dest, why| match why {
            WaitReason::DriveMissing => !fsops::drive_missing(dest),
            WaitReason::Full(size) => fsops::has_room(dest, size),
        });
        if freed.is_empty() {
            return;
        }
        log::info!("rules {freed:?} go on: their destination is back");
        self.state_dirty = true;
        for i in 0..self.folders.len() {
            self.rescan_folder(i, None, false);
        }
    }

    /// Watches that failed to start or died (folder deleted, drive removed,
    /// wait failed) are set up again with growing waits; the folder shows as
    /// not watched, with the reason, meanwhile.
    fn rearm_watchers(&mut self) {
        for i in 0..self.folders.len() {
            let error = self.folders[i].watcher.as_ref().and_then(|w| w.error());
            if error != self.folders[i].shown_error {
                self.folders[i].shown_error = error.clone();
                self.state_dirty = true;
            }
            if error.is_none() {
                self.folders[i].rearm_wait = REARM_MIN;
                continue;
            }
            let f = &mut self.folders[i];
            if Instant::now() < f.rearm_at {
                continue;
            }
            f.rearm_at = Instant::now() + f.rearm_wait;
            f.rearm_wait = (f.rearm_wait * 2).min(REARM_MAX);
            if !exists(&f.root) {
                continue;
            }
            self.start_watcher(i);
            let error = self.folders[i].watcher.as_ref().and_then(|w| w.error());
            if error.is_none() {
                log::info!("watching {} again", self.folders[i].root.display());
                self.folders[i].rearm_wait = REARM_MIN;
                self.rescan_folder(i, None, false);
            }
            self.folders[i].shown_error = error;
            self.state_dirty = true;
        }
    }

    /// Send state / save the lists if due (or now, when `force`).
    fn flush(&mut self, force: bool) {
        let (review, kept, copied, o) = (&self.review, &mut self.kept, &self.copied, &self.opts);
        save_if_due(&mut self.kept_save, force, kept.len(), &o.kept_file, |p| kept.save(p));
        if kept.has_news() {
            // Soon, however long the list is: these files are not to be sorted again.
            self.news_save.touch();
            save_if_due(&mut self.news_save, force, 0, &o.kept_file, |p| kept.save_news(p));
        }
        // Files that were kept leave this list only once they are in the other one.
        if force || self.leaving.is_empty() && !kept.has_news() {
            save_if_due(&mut self.review_save, force, review.len(), &o.review_file, |p| review.save(p));
        }
        save_if_due(&mut self.copied_save, force, copied.len(), &o.copied_file, |p| copied.save(p));
        if self.state_dirty && (force || self.last_state.elapsed() >= STATE_EVERY) {
            self.state_dirty = false;
            self.last_state = Instant::now();
            let s = self.snapshot();
            self.emit(EngineEvent::State(s));
        }
        if !self.tidy.is_empty() {
            let busy: HashSet<u64> = self.pending.values().filter_map(|p| p.session).collect();
            for t in self.tidy.extract_if(.., |t| !busy.contains(&t.session)).collect::<Vec<_>>() {
                let review = self.review.len().saturating_sub(t.review_before);
                log::info!("tidy up done: {} moved, {review} new in Review", t.moved);
                if self.config.settings.notify != crate::core::Notify::Off {
                    self.emit(EngineEvent::Toast(ToastKind::TidyDone { session: t.session, moved: t.moved, review: self.review.len() }));
                }
                self.review_added = 0;
            }
        }
    }

    fn emit(&self, ev: EngineEvent) {
        let _ = self.events.send(ev);
    }

    fn snapshot(&mut self) -> StateSnapshot {
        let review = self.review.changes_since(self.review_sent);
        self.review_sent = review.rev;
        StateSnapshot {
            moved_today: self.today.moved,
            moved_from_today: self.today.moved_from.len() as u32,
            dupes_today: self.today.dupes,
            freed_today: self.today.freed,
            review_count: self.review.len(),
            skipped_today: self.today.skipped,
            paused_until: self.config.paused_until,
            hold: self.hold.clone(),
            folders: self
                .folders
                .iter()
                .map(|f| {
                    let error = f.watcher.as_ref().and_then(|w| w.error());
                    FolderStatus {
                        path: f.root.clone(),
                        mode: f.cfg.mode,
                        subfolders: f.cfg.subfolders,
                        watching: f.watcher.is_some() && error.is_none(),
                        error,
                    }
                })
                .collect(),
            recent: self.recent.iter().cloned().collect(),
            warnings: self.notes.clone(),
            waiting: self
                .waiting
                .iter()
                .map(|(rule, dest, why)| WaitingRule { rule, dest: dest.to_path_buf(), full: matches!(why, WaitReason::Full(_)) })
                .collect(),
            review_rev: review.rev,
            review,
            job: self.undoing.as_ref().map(Undoing::state).or_else(|| self.jobs.state()),
        }
    }

    fn activity(&mut self, path: &Path, to: Option<PathBuf>, result: ActivityResult) {
        let item = ActivityItem { time: now_unix(), name: file_name(path), from: path.to_path_buf(), to, result };
        self.recent.push_front(item.clone());
        self.recent.truncate(RECENT);
        self.emit(EngineEvent::Activity(item));
        self.state_dirty = true;
    }

    /// Write `config.toml` (this thread is its only writer).
    fn save_config(&self) -> Result<(), String> {
        match &self.opts.config_file {
            Some(path) => self.config.save(path).map_err(|e| e.to_string()),
            None => Ok(()),
        }
    }

    fn paused(&self) -> bool {
        self.config.paused_until.is_some_and(|t| t > now_unix())
    }

    fn resume(&mut self) {
        if self.config.paused_until.take().is_some() {
            log::info!("resumed");
            if let Err(e) = self.save_config() {
                log::warn!("cannot save config: {e}");
            }
            self.state_dirty = true;
        }
    }

    // ------------------------------------------------------------ config / watchers

    fn apply_config(&mut self) {
        self.stop_watchers();
        let known = self.opts.known;
        self.destinations = self
            .config
            .rules
            .iter()
            .filter_map(|r| r.dest.as_ref())
            .map(|d| fsops::canonical(&static_part(&d.resolve(&known))))
            .collect();
        self.folders = self
            .config
            .folders
            .iter()
            .map(|f| {
                let root = fsops::canonical(&f.path.resolve(&known));
                let mut prefix = fold(&root);
                if !prefix.ends_with('\\') {
                    prefix.push('\\');
                }
                Folder {
                    cfg: f.clone(),
                    root,
                    prefix,
                    watcher: None,
                    rearm_at: Instant::now() + REARM_MIN,
                    rearm_wait: REARM_MIN,
                    shown_error: None,
                }
            })
            .collect();
        // Pending files keep a "Tidy up now" session (and acting while
        // paused) across a config change, if they are still pending after it.
        let (once, carried): (Vec<_>, Vec<_>) =
            self.pending.drain().filter(|(_, p)| p.forced).partition(|(_, p)| {
                p.folder.is_none() || self.tidy.iter().any(|t| t.once && Some(t.session) == p.session)
            });
        self.dir_index.clear();
        // Watch first, then rescan, so nothing that arrives in between is missed.
        for i in 0..self.folders.len() {
            self.start_watcher(i);
        }
        for i in 0..self.folders.len() {
            self.rescan_folder(i, None, false);
        }
        for (path, was) in carried {
            if let Some(p) = self.pending.get_mut(&path) {
                p.session = was.session;
                p.forced = was.forced;
            }
        }
        for (path, was) in once {
            let folder = self.folder_for(&path);
            self.pending.insert(path, Pending { folder, ..was });
        }
        self.state_dirty = true;
    }

    fn start_watcher(&mut self, i: usize) {
        let f = &mut self.folders[i];
        if let Some(mut w) = f.watcher.take() {
            w.stop();
        }
        f.watcher = Some(Watcher::start(f.root.clone(), f.cfg.subfolders, self.watch_tx.clone()));
    }

    fn stop_watchers(&mut self) {
        for f in &mut self.folders {
            if let Some(mut w) = f.watcher.take() {
                w.stop();
            }
        }
    }

    /// The watched folder `path` belongs to: the one with the deepest root
    /// holding it, and only if that folder takes the file (Subfolders on, or
    /// a direct child). A folder nested in another watched folder keeps its
    /// own mode and date, even when it does not take the file itself.
    fn folder_for(&self, path: &Path) -> Option<usize> {
        let text = fold(path);
        let (i, f) =
            self.folders.iter().enumerate().filter(|(_, f)| text.starts_with(&f.prefix)).max_by_key(|(_, f)| f.prefix.len())?;
        let parent = path.parent().map(fold).unwrap_or_default();
        let direct = format!("{}\\", parent.trim_end_matches('\\')) == f.prefix;
        (f.cfg.subfolders || direct).then_some(i)
    }

    /// Is `dir` the root of a watched folder other than `i`?
    fn other_root(&self, i: usize, dir: &Path) -> bool {
        let mut text = fold(dir);
        if !text.ends_with('\\') {
            text.push('\\');
        }
        self.folders.iter().enumerate().any(|(j, f)| j != i && f.prefix == text)
    }

    fn on_watch(&mut self, ev: WatchEvent) {
        match ev {
            WatchEvent::Changed(p) => {
                let p = fsops::canonical(&p);
                if !self.review.is_empty() && !self.review.contains(&p) && !exists(&p) {
                    // Perhaps a folder that held Review items: look once it is quiet.
                    self.recheck_all_at = Some(Instant::now() + RECHECK_QUIET);
                }
                if let Some(i) = self.folder_for(&p) {
                    // An item in Review is only looked at again.
                    if self.review.contains(&p) || !self.behind_link(i, &p) {
                        self.detect(i, p, None, false);
                    }
                }
            }
            WatchEvent::Overflow(root) => {
                let root = fold(&fsops::canonical(&root));
                let hit: Vec<usize> = (0..self.folders.len()).filter(|&i| fold(&self.folders[i].root) == root).collect();
                for i in hit {
                    log::info!("rescanning {} after lost watch events", self.folders[i].root.display());
                    self.rescan_folder(i, None, false);
                }
            }
        }
    }

    /// What is behind a link in watched folder `i` belongs to another place and
    /// stays there. The walk does not follow links either.
    fn behind_link(&self, i: usize, path: &Path) -> bool {
        let behind = is_behind_link(&self.folders[i].root, path);
        if behind {
            log::debug!("{} is a link or behind one", path.display());
        }
        behind
    }

    fn is_project_root(&self, dir: &Path) -> bool {
        if let Some((v, at)) = self.project_cache.borrow().get(dir) {
            if at.elapsed() < PROJECT_CACHE_TTL {
                return *v;
            }
        }
        let v = fsops::is_project_root(dir, &self.config.settings.project_markers);
        self.project_cache.borrow_mut().insert(dir.to_path_buf(), (v, Instant::now()));
        v
    }

    /// Should the walk go into this subfolder?
    fn descend(&self, dir: &Path) -> bool {
        let name = file_name(dir);
        if name.starts_with('.') || name.eq_ignore_ascii_case("AppData") {
            return false;
        }
        let text = fold(dir);
        if self.destinations.iter().any(|d| {
            let d = fold(d);
            text == d || text.starts_with(&format!("{d}\\"))
        }) {
            return false;
        }
        !(self.config.settings.skip_projects && self.is_project_root(dir))
    }

    /// Walk a watched folder (and its subfolders if enabled) and detect every file.
    fn rescan_folder(&mut self, i: usize, session: Option<u64>, forced: bool) {
        let root = self.folders[i].root.clone();
        let recursive = self.folders[i].cfg.subfolders;
        self.walk(i, &root, recursive, session, forced);
    }

    fn walk(&mut self, i: usize, dir: &Path, recursive: bool, session: Option<u64>, forced: bool) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = fs::read_dir(fsops::verbatim(&d)) else { continue };
            for e in rd.filter_map(|e| e.ok()) {
                let Ok(ft) = e.file_type() else { continue };
                let p = fsops::canonical(&d.join(e.file_name()));
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    // Another watched folder is walked on its own terms.
                    if recursive && self.descend(&p) && !self.other_root(i, &p) {
                        stack.push(p);
                    }
                } else if let Some(j) = self.folder_for(&p) {
                    self.detect(j, p, session, forced);
                }
            }
        }
    }

    /// Pipeline steps 1–2: a path showed up; filter it and start watching its stability.
    fn detect(&mut self, i: usize, path: PathBuf, session: Option<u64>, forced: bool) {
        if let Some(p) = self.pending.get_mut(&path) {
            if forced {
                p.forced = true;
                p.session = session;
            }
            return;
        }
        if self.review.contains(&path) {
            self.recheck.insert(path); // changed, renamed or deleted
            return;
        }
        if self.leaving.contains(&path) {
            return;
        }
        if path.file_name().and_then(|n| n.to_str()).is_some_and(fsops::is_partial) {
            return; // a copy nousort is writing (or left by a crash): never sorted
        }
        if path.file_name().is_some_and(fsops::is_undo_leftover) {
            // A file an undo could not put back: never sort it, tell the user.
            self.warn_leftover(&path);
            return;
        }
        let Ok(facts) = fsops::attrs(&path) else { return }; // gone again
        if facts.directory {
            // A folder moved in or created: with Subfolders on, look inside.
            if self.folders[i].cfg.subfolders && self.descend(&path) && !self.other_root(i, &path) {
                self.walk(i, &path, true, session, forced);
            }
            return;
        }
        let root = self.folders[i].root.clone();
        let skip = should_skip(
            &facts.facts(),
            &self.config.settings,
            &|d: &Path| self.is_project_root(d),
            &self.destinations,
            &root,
        );
        if let Some(why) = skip {
            log::debug!("skip {}: {why:?}", path.display());
            return;
        }
        if self.failures.get(&path).is_some_and(|&n| n >= MAX_FAILURES) {
            return;
        }
        let Ok(obs) = fsops::observe(&path) else { return };
        if let Some(&(size, modified)) = self.settled.get(&path) {
            if size == obs.size && modified == obs.modified {
                return;
            }
            self.settled.remove(&path);
        }
        let mut changed = false;
        let kept = self.kept.check(&path, obs.size, obs.modified, &mut changed);
        if changed {
            self.kept_save.touch();
        }
        if kept {
            return;
        }
        self.pending.insert(
            path,
            Pending { folder: Some(i), first: obs, due: Instant::now() + TICK, busy: 0, session, forced },
        );
    }

    /// Warn (once per path) about a leftover `*.nousort-undo` file.
    fn warn_leftover(&mut self, path: &Path) {
        if !exists(path) || !self.leftovers.insert(path.to_path_buf()) {
            return;
        }
        log::warn!("leftover from an interrupted undo: {}", path.display());
        self.notes.push(tr!(
            "A file an undo moved aside is still at {}; rename it back if you need it",
            "File yang disisihkan saat pembatalan masih ada di {}; ganti namanya kembali jika perlu",
            path.display()
        ));
        self.state_dirty = true;
    }

    /// Startup check for `*.nousort-undo` files in watched folders (the
    /// rescan finds them below the root) and destinations. Only warns.
    fn sweep_leftovers(&mut self) {
        let dirs: Vec<PathBuf> = self.destinations.iter().chain(self.folders.iter().map(|f| &f.root)).cloned().collect();
        for d in dirs {
            for p in fsops::undo_leftovers(&d) {
                self.warn_leftover(&p);
            }
            for p in fsops::partial_leftovers(&d) {
                if self.leftovers.insert(p.clone()) {
                    log::warn!("leftover from an interrupted copy: {}", p.display());
                    self.notes.push(tr!(
                        "An unfinished copy from an interrupted move is at {}; the original was not removed, so you can delete it",
                        "Salinan yang belum selesai dari pemindahan yang terputus ada di {}; file aslinya tidak dihapus, jadi Anda bisa menghapusnya",
                        p.display()
                    ));
                    self.state_dirty = true;
                }
            }
        }
    }

    fn settle(&mut self, path: &Path) {
        if let Ok(o) = fsops::observe(path) {
            self.settled.insert(path.to_path_buf(), (o.size, o.modified));
        }
    }

    fn keep(&mut self, path: &Path) {
        if let Ok(o) = fsops::observe(path) {
            self.kept.insert(path, o.size, o.modified, now_unix());
            self.kept_save.touch();
        }
    }

    /// Files put back by an undo stay where the user wanted them after a restart.
    fn settle_undone(&mut self) {
        let j = &self.journal;
        let back: Vec<PathBuf> = j.entries().iter().filter(|e| j.is_restored(e)).map(|e| e.from.clone()).collect();
        for p in back {
            self.keep(&p);
        }
    }

    /// Today's tiles from the journal (sessions not undone).
    fn recount_today(&mut self, now: i64) {
        let (date, start) = local_today(now);
        let skipped = if date == self.today.date { self.today.skipped } else { 0 };
        let mut t = Today { date, skipped, ..Today::default() };
        let j = &self.journal;
        for e in j.entries().iter().filter(|e| e.time >= start && !j.is_restored(e) && !j.is_unsure(e)) {
            match e.action {
                Action::Moved | Action::Copied => {
                    t.moved += 1;
                    t.moved_from.insert(parent_key(&e.from));
                }
                Action::Recycled | Action::Deleted => {
                    t.dupes += 1;
                    t.freed += e.size;
                }
                Action::CleanedUp => t.freed += e.size,
                Action::FolderRemoved => {}
            }
        }
        self.today = t;
        self.state_dirty = true;
    }

    // ------------------------------------------------------------ steps 3–7

    /// Look at due pending files; `true` if the work budget ran out.
    fn process_due(&mut self) -> bool {
        let now = Instant::now();
        let due: Vec<PathBuf> = self.pending.iter().filter(|(_, p)| p.due <= now).map(|(k, _)| k.clone()).collect();
        let started = Instant::now();
        for path in due {
            if started.elapsed() > WORK_BUDGET {
                return true;
            }
            let old = self.clean_up_later.contains(&path).then(|| path.clone());
            self.check(path);
            if let Some(path) = old.filter(|p| !self.pending.contains_key(p)) {
                self.clean_up_later.remove(&path);
                self.suggest_late(&path);
            }
        }
        while let Some(path) = self.recheck.pop_first() {
            self.recheck_item(&path);
            if started.elapsed() > WORK_BUDGET {
                return true;
            }
        }
        false
    }

    /// Look at every Review item again, bit by bit (`process_due`).
    fn recheck_review(&mut self) {
        self.recheck_all_at = None;
        self.recheck.extend(self.review.iter().map(|i| i.path.clone()));
    }

    /// Bring one Review item in line with the disk and the rules: gone files
    /// leave the list, and a destination the user did not pick follows the rules.
    fn recheck_item(&mut self, path: &Path) {
        let Some(item) = self.review.get(path).cloned() else { return };
        let obs = match look_at(path) {
            Seen::File { size, modified } => Observation { size, modified, seen_at: now_unix() },
            Seen::Unknown => return,
            Seen::Gone => {
                log::info!("review: {} is gone", path.display());
                self.remove_from_review(path);
                return;
            }
        };
        if is_behind_link(&item.source_folder, path) {
            log::info!("review: {} is behind a link now", path.display());
            self.remove_from_review(path);
            return;
        }
        let mut changed = false;
        if self.kept.check(path, obs.size, obs.modified, &mut changed) {
            // Decided just before nousort was stopped, and only this list was
            // not written any more.
            log::info!("review: {} was kept", path.display());
            self.remove_from_review(path);
            return;
        }
        if changed {
            self.kept_save.touch();
        }
        let folder = self.folder_for(path);
        let look = self.look(path, &obs, folder);
        let want = self.want(&look);
        if item.action == ReviewAction::CleanUp {
            self.recheck_clean_up(item, &obs, folder, &look, want);
            return;
        }
        // The rule may give it another name or copy it now, to the same place.
        let same_way = want.as_ref().is_none_or(|w| w.name == item.name && w.review_action() == item.action);
        let here = path.parent().unwrap_or(path);
        let to = want.as_ref().map(|w| if is_in(path, &w.dest) { here.to_path_buf() } else { w.dest.clone() });
        let next = match recheck(&item, to, obs.size) {
            Recheck::Keep { dest_by_user: false } if !same_way => Recheck::Reroute { dest: item.dest.clone().unwrap_or_default() },
            other => other,
        };
        match next {
            Recheck::Keep { dest_by_user } => {
                if item.dest_by_user != Some(dest_by_user) || item.size != obs.size {
                    self.review.update(ReviewItem { size: obs.size, dest_by_user: Some(dest_by_user), ..item });
                    self.review_changed();
                }
            }
            Recheck::Drop => {
                log::info!("review: no rule moves {} any more", path.display());
                self.remove_from_review(path);
                self.settle(path);
            }
            Recheck::Reroute { dest } => {
                let dup = if fsops::drive_missing(&dest) { None } else { self.look_for_duplicate(path, obs.size, &dest).0 };
                let action = want.as_ref().map(Want::review_action).unwrap_or_default();
                if action == ReviewAction::Copy && dup.is_some() {
                    log::info!("review: {} is in {} already", path.display(), dest.display());
                    self.remove_from_review(path);
                    self.note_copied(path, &obs, &dest);
                    return;
                }
                let why = self.why_review(folder, &look);
                log::info!("review: {} goes to {} now", path.display(), dest.display());
                self.review.update(ReviewItem {
                    size: obs.size,
                    dest: Some(dest),
                    name: want.and_then(|w| w.name),
                    action,
                    reason: why.or_else(|| dup.as_ref().map(|_| identical_there())),
                    duplicate_of: dup,
                    dest_by_user: Some(false),
                    ..item
                });
                self.review_changed();
            }
        }
    }

    /// The Review list was changed: save it, and send it with the next state.
    fn review_changed(&mut self) {
        self.review_save.touch();
        self.state_dirty = true;
    }

    /// Step 3 (stabilise), then act.
    fn check(&mut self, path: PathBuf) {
        let Some(mut p) = self.pending.remove(&path) else { return };
        let later = |p: &mut Pending, after: Duration| p.due = Instant::now() + after;
        if !p.forced && (self.paused() || self.hold.is_some()) {
            later(&mut p, TICK);
            self.pending.insert(path, p);
            return;
        }
        let Ok(obs) = fsops::observe(&path) else {
            log::debug!("{} is gone", path.display());
            return;
        };
        if obs.size != p.first.size || obs.modified != p.first.modified {
            p.first = obs;
            later(&mut p, TICK);
            self.pending.insert(path, p);
            return;
        }
        if !is_stable(&p.first, &obs, self.config.settings.stable_secs) {
            later(&mut p, TICK);
            self.pending.insert(path, p);
            return;
        }
        if self.config.settings.skip_open && !fsops::can_open_exclusive(&path) {
            p.busy += 1;
            let secs = (1u64 << p.busy.min(6)).min(MAX_BACKOFF_SECS);
            log::debug!("{} is open elsewhere; retry in {secs}s", path.display());
            later(&mut p, Duration::from_secs(secs));
            self.pending.insert(path, p);
            return;
        }
        // A folder on the way may have become a link since the file was found.
        if p.folder.is_some_and(|i| !self.asked_once(p.session) && self.behind_link(i, &path)) {
            return;
        }
        self.act(path, p, obs);
    }

    fn hold_rule(&mut self, id: u32, dest: &Path, why: WaitReason) {
        if self.waiting.hold(id, dest, why, Instant::now()) {
            log::warn!("rule {id} waits for {}: {why:?}", dest.display());
            self.state_dirty = true;
        }
    }

    /// Steps 4–7 for a stable file.
    fn act(&mut self, path: PathBuf, p: Pending, obs: Observation) {
        let once = p.folder.is_none() || self.asked_once(p.session);
        let look = self.look(&path, &obs, p.folder);
        let Some(want) = self.want(&look) else {
            self.settle(&path); // no rule / leave in place
            if once {
                self.stays(&path, Stay::NoRule);
            }
            return;
        };
        if self.waiting.is_held(want.rule_id) {
            if once {
                self.stays(&path, Stay::DriveMissing);
            }
            return; // stays put; the rescan when the rule goes on finds it
        }
        let dest = want.dest.clone();
        // Already in its destination (a watched folder that is also a rule's
        // destination): nothing to do, no duplicate check, no Review.
        if is_in(&path, &dest) {
            self.settle(&path);
            if once {
                self.stays(&path, Stay::InPlace);
            }
            return;
        }
        if fsops::drive_missing(&dest) {
            self.hold_rule(want.rule_id, &dest, WaitReason::DriveMissing);
            self.activity(&path, Some(dest), ActivityResult::Skipped(tr!("Destination drive missing", "Drive tujuan tidak ada")));
            return;
        }
        if want.copy() && self.copied.has(&path, obs.size, obs.modified, &dest) {
            self.settle(&path);
            if once {
                self.stays(&path, Stay::Copied);
            }
            return;
        }
        let (dup, hash) = self.look_for_duplicate(&path, obs.size, &dest);
        // What the dry run says too ([`crate::core::plan`]). Never a permanent
        // delete, and no removal that could not be undone, in the background.
        let folder = p.folder.filter(|_| !once);
        let mut verdict = self.verdict(folder, &look, &want, dup.is_some());
        if let (Verdict::Remove, Some(d)) = (&verdict, &dup) {
            if self.recycle_duplicate(&path, d, &obs, p.session) {
                return;
            }
            verdict = self.verdict(folder, &look, &want, true); // the journal just failed
        }
        match (verdict, dup) {
            (Verdict::Nothing, _) => self.note_copied(&path, &obs, &dest),
            (Verdict::Review(why), dup) => {
                let here = || path.parent().unwrap_or(&path).to_path_buf();
                let source = folder.map_or_else(here, |i| self.folders[i].root.clone());
                self.queue_review(&path, &source, obs.size, &want, dup, why.message());
            }
            (Verdict::Act | Verdict::Remove, _) => self.move_file(&path, &want, obs, hash, p.session),
        }
    }

    /// [`Engine::find_duplicate`], if the settings ask for it.
    fn look_for_duplicate(&mut self, path: &Path, size: u64, dest: &Path) -> (Option<PathBuf>, Option<[u8; 32]>) {
        let s = &self.config.settings;
        if s.check_dest_dupes && s.dup_action != DupAction::KeepBoth {
            self.find_duplicate(path, size, dest)
        } else {
            (None, None)
        }
    }

    /// Step 5: a byte-identical file already in `dest`, if any, plus the
    /// incoming file's hash when it was computed (for the folder index).
    fn find_duplicate(&mut self, path: &Path, size: u64, dest: &Path) -> (Option<PathBuf>, Option<[u8; 32]>) {
        let idx = self.index(dest);
        if idx.by_size.get(&size).is_none_or(|v| v.is_empty()) {
            return (None, None);
        }
        let incoming = match Blake3Hasher.full(path) {
            Ok(h) => h,
            Err(e) => {
                log::debug!("cannot hash {}: {e}", path.display());
                return (None, None);
            }
        };
        idx.hash_size(size);
        let Some(hit) = idx.by_hash.get(&(size, incoming)).cloned() else { return (None, Some(incoming)) };
        // Never report the file as a duplicate of itself (same path, or the
        // same file under another name: hard link, 8.3 alias), nor of one that
        // may be itself.
        let me = fsops::file_key(path);
        let other = |c: &Path| fold(c) != fold(path) && Copies::of(me, fsops::file_key(c)) == Copies::Separate;
        let candidates: Vec<PathBuf> = if other(&hit) {
            vec![hit]
        } else {
            idx.by_size.get(&size).into_iter().flatten().filter(|c| other(c)).cloned().collect()
        };
        if candidates.is_empty() {
            return (None, Some(incoming));
        }
        // Confirm with fresh hashes of both files before anything is removed.
        match is_duplicate_in_dir(path, size, &candidates, &Blake3Hasher) {
            Ok(Some(d)) => (Some(d), Some(incoming)),
            _ => {
                idx.forget_size(size);
                (None, Some(incoming))
            }
        }
    }

    /// The destination folder's index, rebuilt if the folder changed behind our back.
    fn index(&mut self, dest: &Path) -> &mut DirIndex {
        let fresh = dir_mtime(dest);
        let idx = self.dir_index.entry(dest.to_path_buf()).or_default();
        if idx.mtime != fresh || idx.mtime.is_none() {
            *idx = DirIndex::build(dest);
        }
        idx
    }

    fn note_dest_file(&mut self, dest: &Path, file: &Path, size: u64, hash: Option<[u8; 32]>) {
        if let Some(idx) = self.dir_index.get_mut(dest) {
            idx.insert(file.to_path_buf(), size, hash);
            idx.mtime = dir_mtime(dest);
        }
    }

    fn queue_review(
        &mut self,
        path: &Path,
        source: &Path,
        size: u64,
        want: &Want,
        duplicate_of: Option<PathBuf>,
        reason: Option<String>,
    ) {
        let reason = reason.or_else(|| duplicate_of.as_ref().map(|_| identical_there()));
        let item = ReviewItem {
            path: path.to_path_buf(),
            source_folder: source.to_path_buf(),
            size,
            dest: Some(want.dest.clone()),
            name: want.name.clone(),
            action: want.review_action(),
            duplicate_of,
            checked: true,
            reason: reason.clone(),
            dest_by_user: Some(false),
        };
        if self.review.add(item) {
            self.review_changed();
            self.review_added += 1;
            self.review_last_add = Instant::now();
            log::info!("review: {}{}", path.display(), reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default());
            self.activity(path, Some(want.dest.clone()), ActivityResult::Review(reason.unwrap_or_default()));
        }
    }

    fn session_for(&mut self, explicit: Option<u64>) -> u64 {
        match explicit {
            Some(s) => s,
            None => {
                let mut id = self.clock.session_for(now_unix());
                if self.journal.is_undone(id) {
                    // Never add to a session that was undone.
                    self.clock.close();
                    id = self.clock.session_for(now_unix());
                }
                if self.auto_session.as_ref().is_some_and(|s| s.id != id) {
                    self.end_auto_session();
                }
                let s = self.auto_session.get_or_insert(AutoSession { id, moved: 0, dupes: 0, last: Instant::now() });
                s.last = Instant::now();
                id
            }
        }
    }

    fn end_auto_session(&mut self) {
        if let Some(s) = self.auto_session.take() {
            if self.config.settings.notify == crate::core::Notify::Summary && s.moved + s.dupes > 0 {
                self.emit(EngineEvent::Toast(ToastKind::Summary { session: s.id, moved: s.moved, dupes: s.dupes }));
            }
        }
    }

    /// The session [`Engine::session_for`] is going to give.
    fn next_session(&self, explicit: Option<u64>) -> u64 {
        explicit.unwrap_or_else(|| {
            let mut clock = self.clock.clone();
            let id = clock.session_for(now_unix());
            if !self.journal.is_undone(id) {
                return id;
            }
            clock.close();
            clock.session_for(now_unix())
        })
    }

    /// Can removals be recorded for a later undo?
    fn journal_ok(&self) -> bool {
        !self.journal.is_detached() && !self.journal_failing
    }

    /// Write down what is about to be done, so that the next start can find
    /// out what became of it if nousort is stopped in between. Afterwards comes
    /// `journal_append` or `journal_cancel`. `false`: this cannot be recorded.
    fn journal_begin(&mut self, entry: &Entry, modified: i64) -> bool {
        if self.journal.is_detached() {
            return false;
        }
        match self.journal.begin(entry, modified) {
            Ok(()) => self.journal_failing = false,
            Err(e) => self.journal_failed(&e),
        }
        !self.journal_failing
    }

    /// What was begun for the file at `from` was not done.
    fn journal_cancel(&mut self, from: &Path) {
        if let Err(e) = self.journal.cancel(from) {
            self.journal_failed(&e);
        }
    }

    /// Record an action. When the file cannot be written the entry is kept in
    /// memory (undo works until nousort quits) and a warning shows, once.
    fn journal_append(&mut self, entry: Entry) {
        match self.journal.append(&entry) {
            Ok(()) => self.journal_failing = false,
            Err(e) => {
                log::warn!("kept in memory: {:?} {}", entry.action, entry.from.display());
                self.journal.push_unsaved(entry);
                self.journal_failed(&e);
            }
        }
    }

    fn journal_failed(&mut self, e: &io::Error) {
        log::warn!("cannot write journal: {e}");
        self.journal_failing = true;
        if !self.journal_warned {
            self.journal_warned = true;
            self.notes.push(tr!(
                "The undo journal cannot be written ({}): moves can be undone only until nousort quits, duplicates go to Review, and clean-up removes nothing",
                "Jurnal pembatalan tidak dapat ditulis ({}): pemindahan hanya dapat dibatalkan sampai nousort ditutup, duplikat masuk Tinjau, dan pembersihan tidak menghapus apa pun",
                e
            ));
        }
        self.state_dirty = true;
    }

    /// Move the file at `path` into `dest`, or copy it there, and record that.
    fn place(
        &mut self,
        path: &Path,
        way: &Way,
        obs: &Observation,
        session: Option<u64>,
    ) -> io::Result<Placed> {
        if is_in(path, way.dest) {
            return Ok(Placed::Here); // nothing to write down
        }
        let entry = |session: u64, to: PathBuf| Entry {
            session,
            time: now_unix(),
            action: if way.copy { Action::Copied } else { Action::Moved },
            from: path.to_path_buf(),
            to: Some(to),
            size: obs.size,
        };
        let name = way.name.map_or_else(|| file_name(path), str::to_string);
        let to = way.dest.join(self.index(way.dest).names.free(&name));
        // Without a journal, moves go on and can be undone from memory.
        self.journal_begin(&entry(self.next_session(session), to), obs.modified);
        let names = &mut self.index(way.dest).names;
        match fsops::place_into(path, way.dest, way.name, way.copy, way.conflict, names) {
            Ok(Some(new)) if fold(&new) != fold(path) => {
                let id = self.session_for(session);
                self.journal_append(entry(id, new.clone()));
                Ok(Placed::Done { new, session: id })
            }
            other => {
                self.journal_cancel(path);
                other.map(|new| if new.is_some() { Placed::Here } else { Placed::NameTaken })
            }
        }
    }

    /// Remove the file or folder in `entry` (its session and time are set
    /// here) and record that. `must_record`: not without a journal.
    /// `Err`: it is still there.
    fn remove(&mut self, mut entry: Entry, modified: i64, session: Option<u64>, must_record: bool) -> Result<(), NotRemoved> {
        entry.session = self.next_session(session);
        entry.time = now_unix();
        if !self.journal_begin(&entry, modified) && must_record {
            return Err(NotRemoved::NoJournal);
        }
        let paths = std::slice::from_ref(&entry.from);
        let result = if entry.action == Action::Deleted { fsops::delete_permanent(paths) } else { fsops::recycle(paths) };
        let why = match result {
            Ok(()) if !exists(&entry.from) => {
                entry.session = self.session_for(session);
                entry.time = now_unix();
                self.journal_append(entry);
                return Ok(());
            }
            Ok(()) => NotRemoved::StillThere,
            Err(e) => NotRemoved::Error(e),
        };
        self.journal_cancel(&entry.from);
        Err(why)
    }

    fn count_skip(&mut self) {
        self.today.skipped += 1;
        self.state_dirty = true;
    }

    /// Step 6 (Automatic) + 7: move the file, or copy it if the rule says so.
    fn move_file(&mut self, path: &Path, want: &Want, obs: Observation, hash: Option<[u8; 32]>, session: Option<u64>) {
        let (dest, rule_id, copy) = (want.dest.as_path(), want.rule_id, want.copy());
        let way = Way { dest, name: want.name.as_deref(), copy, conflict: want.conflict };
        match self.place(path, &way, &obs, session) {
            Ok(Placed::Here) => self.settle(path), // already in its destination
            Ok(Placed::Done { new, session: id }) => {
                self.failures.remove(path);
                self.waiting.worked(rule_id);
                log::info!("{} {} -> {}", if copy { "copied" } else { "moved" }, path.display(), new.display());
                self.after_placing(path, &obs, dest, &new, copy);
                self.today.moved += 1;
                self.today.moved_from.insert(parent_key(path));
                if session.is_none() {
                    if let Some(s) = &mut self.auto_session {
                        s.moved += 1;
                    }
                }
                if let Some(t) = self.tidy.iter_mut().find(|t| Some(t.session) == session) {
                    t.moved += 1;
                }
                self.note_dest_file(dest, &new, obs.size, hash);
                if self.config.settings.notify == crate::core::Notify::Every {
                    self.emit(EngineEvent::Toast(ToastKind::Moved { name: file_name(&new), dest: dest.to_path_buf(), session: id }));
                }
                self.activity(path, Some(new), if copy { ActivityResult::Copied } else { ActivityResult::Moved });
            }
            Ok(Placed::NameTaken) => {
                log::info!("skip {}: name taken in {} (rule says skip)", path.display(), dest.display());
                self.settle(path);
                self.count_skip();
                let why = tr!("A file with this name is already there", "File dengan nama ini sudah ada");
                self.activity(path, Some(dest.to_path_buf()), ActivityResult::Skipped(why));
            }
            Err(e) if fsops::is_source_not_removed(&e) => {
                // Copied to the other drive but the original could not be
                // removed: the copy was taken back. Counts as a failure (no
                // endless retries) and shows why.
                let n = self.failures.entry(path.to_path_buf()).or_insert(0);
                *n += 1;
                log::warn!("move of {} failed (attempt {n}): {e}", path.display());
                self.count_skip();
                let why = tr!(
                    "Copied, but the original could not be removed (the copy was taken back): {}",
                    "Tersalin, tetapi file asli tidak dapat dihapus (salinan ditarik kembali): {}",
                    e
                );
                self.activity(path, Some(dest.to_path_buf()), ActivityResult::Failed(why));
            }
            Err(_) if !exists(path) => {
                log::info!("skip {}: gone before the move", path.display());
            }
            Err(e) if fsops::is_disk_full(&e) => {
                self.hold_rule(rule_id, dest, WaitReason::Full(obs.size));
                self.count_skip();
                self.activity(path, Some(dest.to_path_buf()), ActivityResult::Failed(tr!("Destination is full", "Tujuan penuh")));
            }
            Err(e) if fsops::drive_missing(dest) => {
                // The drive went away during the move; the original is still here.
                log::info!("move of {} stopped, its destination drive is gone: {e}", path.display());
                self.hold_rule(rule_id, dest, WaitReason::DriveMissing);
                self.count_skip();
                let why = tr!("Destination drive missing", "Drive tujuan tidak ada");
                self.activity(path, Some(dest.to_path_buf()), ActivityResult::Skipped(why));
            }
            Err(e) if is_busy(&e) => {
                // Opened between the check and the move: try again later.
                log::info!("{} is busy ({e}); retrying", path.display());
                let folder = self.folder_for(path);
                if folder.is_some() || self.asked_once(session) {
                    let first = fsops::observe(path).unwrap_or(obs);
                    let due = Instant::now() + Duration::from_secs(5);
                    self.pending
                        .insert(path.to_path_buf(), Pending { folder, first, due, busy: 1, session, forced: session.is_some() });
                }
            }
            Err(e) => {
                let n = self.failures.entry(path.to_path_buf()).or_insert(0);
                *n += 1;
                log::warn!("move of {} failed (attempt {n}): {e}", path.display());
                self.count_skip();
                self.activity(path, Some(dest.to_path_buf()), ActivityResult::Failed(e.to_string()));
            }
        }
    }

    /// Duplicate in an Automatic folder: to the Recycle Bin (checked
    /// beforehand). `false`: not without a journal, nothing was done.
    fn recycle_duplicate(&mut self, path: &Path, dup_of: &Path, obs: &Observation, session: Option<u64>) -> bool {
        let size = obs.size;
        match self.remove(removal(Action::Recycled, path, size), obs.modified, session, true) {
            Err(NotRemoved::NoJournal) => return false,
            Ok(()) => {
                log::info!("duplicate of {}: {} -> Recycle Bin", dup_of.display(), path.display());
                self.today.dupes += 1;
                self.today.freed += size;
                if session.is_none() {
                    if let Some(s) = &mut self.auto_session {
                        s.dupes += 1;
                    }
                }
                self.activity(path, Some(dup_of.to_path_buf()), ActivityResult::Duplicate);
            }
            Err(NotRemoved::StillThere) => {
                log::warn!("recycle of {} reported success but the file is still there", path.display());
                self.count_skip();
                self.activity(path, None, ActivityResult::Failed(tr!("Could not recycle", "Tidak dapat dibuang")));
            }
            Err(NotRemoved::Error(e)) => {
                *self.failures.entry(path.to_path_buf()).or_insert(0) += 1;
                log::warn!("recycle of {} failed: {e}", path.display());
                self.count_skip();
                self.activity(path, None, ActivityResult::Failed(e.to_string()));
            }
        }
        true
    }

    // ------------------------------------------------------------ commands

    fn tidy(&mut self) {
        let session = self.clock.new_explicit(now_unix());
        self.end_auto_session();
        log::info!("tidy up now (session {session})");
        self.tidy.retain(|t| t.once);
        self.tidy.push(TidyRun { session, once: false, moved: 0, review_before: self.review.len() });
        // The user asked: look at waiting rules now, not when their wait is over.
        self.waiting.hurry(Instant::now());
        self.retry_waiting_rules();
        for i in 0..self.folders.len() {
            self.rescan_folder(i, Some(session), true);
        }
        self.recheck_review();
    }

    fn remove_from_review(&mut self, path: &Path) {
        if self.review.remove(path).is_some() {
            self.review_changed();
        }
    }

    fn set_review_reason(&mut self, path: &Path, reason: String) {
        if self.review.set_reason(path, Some(reason)) {
            self.review_changed();
        }
    }

    /// One file of a Review list the user processed.
    fn process_item(&mut self, path: &Path, yes: Yes, session: u64) {
        if self.recheck.remove(path) {
            self.recheck_item(path); // the rules changed a moment ago
        }
        let Some(item) = self.review.get(path).cloned() else { return };
        let Ok(obs) = fsops::observe(path) else {
            log::info!("review: {} is gone", path.display());
            self.remove_from_review(path);
            self.activity(path, None, ActivityResult::Skipped(tr!("File is gone", "File sudah tidak ada")));
            return;
        };
        if is_behind_link(&item.source_folder, path) {
            log::info!("review: {} is behind a link now; it stays", path.display());
            self.remove_from_review(path);
            let why = tr!("Its folder is a link to another place now; the file stays", "Foldernya kini tautan ke tempat lain; file dibiarkan");
            self.activity(path, None, ActivityResult::Skipped(why));
            return;
        }
        if item.action == ReviewAction::CleanUp {
            self.clean_up(path, &obs, session, yes.clean_up);
            return;
        }
        // A copy leaves the file here, whatever is already there.
        if let Some(d) = item.duplicate_of.as_ref().filter(|d| item.action == ReviewAction::Move && exists(d)) {
            if let Some(why) = copies(path, d).problem() {
                log::info!("review: {} stays, not a copy of {}: {why}", path.display(), d.display());
                self.set_review_reason(path, why);
                return;
            }
            let still = matches!(is_duplicate_in_dir(path, obs.size, std::slice::from_ref(d), &Blake3Hasher), Ok(Some(_)));
            if still {
                self.remove_duplicate(path, d, &obs, session, yes);
                return;
            }
            // No longer identical: move it like any other file.
        }
        let Some(dest) = item.dest.clone() else {
            self.set_review_reason(path, tr!("Choose a destination first", "Pilih tujuan dulu"));
            return;
        };
        if now_unix() - obs.modified < i64::from(self.config.settings.stable_secs) {
            self.set_review_reason(path, tr!("Still changing; try again in a moment", "Masih berubah; coba lagi sebentar lagi"));
            return;
        }
        if self.config.settings.skip_open && !fsops::can_open_exclusive(path) {
            self.set_review_reason(path, tr!("File is in use", "File sedang dipakai"));
            return;
        }
        let look = self.look(path, &obs, self.folder_for(path));
        let (conflict, rule_id) = self.want(&look).map_or_else(Default::default, |w| (w.conflict, w.rule_id));
        let copy = item.action == ReviewAction::Copy;
        if fsops::drive_missing(&dest) {
            self.set_review_reason(path, tr!("Destination drive missing", "Drive tujuan tidak ada"));
            return;
        }
        let way = Way { dest: &dest, name: item.name.as_deref(), copy, conflict };
        match self.place(path, &way, &obs, Some(session)) {
            Ok(Placed::Here) => self.remove_from_review(path),
            Ok(Placed::Done { new, .. }) => {
                self.remove_from_review(path);
                self.today.moved += 1;
                self.today.moved_from.insert(parent_key(path));
                self.note_dest_file(&dest, &new, obs.size, None);
                if self.folder_for(&new).is_some() {
                    // Moved into a watched folder: leave it there.
                    self.keep(&new);
                }
                if copy {
                    self.keep(path); // done with it, whatever the rules say later
                }
                log::info!("review: {} {} -> {}", if copy { "copied" } else { "moved" }, path.display(), new.display());
                self.activity(path, Some(new), if copy { ActivityResult::Copied } else { ActivityResult::Moved });
            }
            Ok(Placed::NameTaken) => {
                self.set_review_reason(path, tr!("A file with this name is already there", "File dengan nama ini sudah ada"));
            }
            Err(e) => {
                log::warn!("review: move of {} failed: {e} (rule {rule_id})", path.display());
                self.set_review_reason(path, e.to_string());
                self.activity(path, Some(dest), ActivityResult::Failed(e.to_string()));
            }
        }
    }

    /// A confirmed duplicate from Review: Recycle Bin, or permanently in
    /// permanent mode if the user said yes to this one.
    fn remove_duplicate(&mut self, path: &Path, dup_of: &Path, obs: &Observation, session: u64, yes: Yes) {
        let size = obs.size;
        let action = match yes.mode(self.config.settings.remove) {
            RemoveMode::RecycleBin => {
                if !fsops::can_recycle(path, size) {
                    self.set_review_reason(
                        path,
                        tr!("This drive has no usable Recycle Bin", "Drive ini tidak punya Recycle Bin yang bisa dipakai"),
                    );
                    return;
                }
                Action::Recycled
            }
            RemoveMode::Permanent if !yes.delete => {
                log::info!("review: {} kept, permanent delete not confirmed", path.display());
                self.set_review_reason(path, needs_confirmation());
                return;
            }
            RemoveMode::Permanent => Action::Deleted,
        };
        match self.remove(removal(action, path, size), obs.modified, Some(session), false) {
            Ok(()) => {
                self.remove_from_review(path);
                self.today.dupes += 1;
                self.today.freed += size;
                log::info!("review: duplicate of {} removed ({action:?}): {}", dup_of.display(), path.display());
                let r = if action == Action::Deleted { ActivityResult::Deleted } else { ActivityResult::Duplicate };
                self.activity(path, Some(dup_of.to_path_buf()), r);
            }
            Err(why) => {
                log::warn!("review: removing {} failed: {why:?}", path.display());
                self.set_review_reason(path, why.message());
            }
        }
    }

    /// A copy picked in the duplicate scan. It is checked again (still there, not
    /// the same file as the keeper, still identical by full hash) right before
    /// it is removed.
    fn remove_scan_duplicate(&mut self, path: PathBuf, keep: PathBuf, yes: Yes, session: u64) {
        let permanent = yes.mode(self.config.settings.remove) == RemoveMode::Permanent;
        if fold(&path) == fold(&keep) {
            return;
        }
        let Ok(obs) = fsops::observe(&path) else {
            self.activity(&path, None, ActivityResult::Skipped(tr!("File is gone", "File sudah tidak ada")));
            return;
        };
        if permanent && !yes.delete {
            log::info!("scan removal: {} kept, permanent delete not confirmed", path.display());
            self.activity(&path, Some(keep), ActivityResult::Skipped(needs_confirmation()));
            return;
        }
        if !exists(&keep) {
            // Also covers (A, B) followed by (B, A): once A is gone, B is the last copy.
            log::info!("scan removal: kept copy {} is gone; {} stays", keep.display(), path.display());
            let why = tr!("The copy to keep is gone", "Salinan yang disimpan sudah tidak ada");
            self.activity(&path, Some(keep), ActivityResult::Skipped(why));
            return;
        }
        // A hard link to the copy that stays frees nothing, and what cannot be
        // told apart is never risked.
        if let Some(why) = copies(&path, &keep).problem() {
            log::info!("scan removal: {} stays, not a copy of {}: {why}", path.display(), keep.display());
            self.activity(&path, Some(keep), ActivityResult::Skipped(why));
            return;
        }
        let same = matches!(is_duplicate_in_dir(&path, obs.size, std::slice::from_ref(&keep), &Blake3Hasher), Ok(Some(_)));
        if !same {
            log::info!("scan removal: {} no longer identical to {}", path.display(), keep.display());
            self.activity(&path, Some(keep), ActivityResult::Skipped(tr!("No longer identical", "Sudah tidak identik")));
            return;
        }
        let action = if permanent { Action::Deleted } else { Action::Recycled };
        if !permanent && !fsops::can_recycle(&path, obs.size) {
            let why = tr!("This drive has no usable Recycle Bin", "Drive ini tidak punya Recycle Bin yang bisa dipakai");
            self.activity(&path, None, ActivityResult::Skipped(why));
            return;
        }
        match self.remove(removal(action, &path, obs.size), obs.modified, Some(session), false) {
            Ok(()) => {
                self.today.dupes += 1;
                self.today.freed += obs.size;
                log::info!("scan removal ({action:?}): {} (kept {})", path.display(), keep.display());
                let r = if action == Action::Deleted { ActivityResult::Deleted } else { ActivityResult::Duplicate };
                self.activity(&path, Some(keep), r);
            }
            Err(why) => {
                log::warn!("scan removal of {} failed: {why:?}", path.display());
                self.activity(&path, None, ActivityResult::Failed(why.message()));
            }
        }
    }

    /// Take one action back; returns whether that worked, and `tally` has it too.
    fn undo_entry(&mut self, e: &Entry, tally: &mut UndoTally) -> bool {
        let outcome = match e.undo_step() {
            UndoStep::MoveBack { from, to } => self.undo_move(&from, &to, e.size),
            UndoStep::RemoveCopy { copy, original } => self.undo_copy(&copy, &original, e.size),
            UndoStep::Restore { original, deleted_at } => self.undo_recycle(&original, deleted_at),
            UndoStep::RestoreFolder { path, deleted_at } => self.undo_folder(&path, deleted_at),
            UndoStep::Impossible { path, reason } => Err(UndoFail { path, why: reason.to_string(), retry: false }),
        };
        match outcome {
            Ok(back) => {
                if e.action != Action::FolderRemoved {
                    self.keep(&back);
                }
                self.activity(&back, None, ActivityResult::Undone);
                tally.back.push(back);
                true
            }
            Err(mut f) => {
                let named = tally.not_back.len() < MAX_NOT_BACK;
                if named && !f.retry {
                    if let Some(next) = self.journal.moved_on(e) {
                        f.why = went_on(next);
                    }
                }
                log::warn!("could not undo {}: {}{}", f.path.display(), f.why, if f.retry { " (can retry)" } else { "" });
                self.activity(&f.path, None, ActivityResult::NotUndone(f.why.clone()));
                tally.failed += 1;
                tally.waiting += u32::from(f.retry);
                if named {
                    tally.not_back.push(NotBack { path: f.path, why: f.why, later: f.retry });
                }
                false
            }
        }
    }

    fn undo_move(&mut self, from: &Path, to: &Path, size: u64) -> Result<PathBuf, UndoFail> {
        let fail = |why: String| Err(UndoFail { path: from.to_path_buf(), why, retry: false });
        for p in [from, to] {
            if fsops::drive_missing(p) {
                return Err(UndoFail::no_drive(from, p));
            }
        }
        let obs = match fsops::observe(from) {
            Ok(obs) => obs,
            Err(e) if undo_can_retry(&e) => return Err(UndoFail::from_err(from, &e)),
            Err(_) => return fail(tr!("The file is no longer where nousort put it", "File tidak lagi di tempat nousort menaruhnya")),
        };
        if size != obs.size {
            return fail(tr!("The file was changed since it was moved", "File sudah berubah sejak dipindahkan"));
        }
        let (Some(dir), Some(name)) = (to.parent(), to.file_name().and_then(|n| n.to_str())) else {
            return fail("bad original path".to_string());
        };
        // Original spot taken → " (2)", " (3)"…
        match fsops::move_unique_as(from, dir, name, Conflict::Number) {
            Ok(Some(back)) => {
                log::info!("undo: {} -> {}", from.display(), back.display());
                Ok(back)
            }
            Ok(None) => fail("no free name".to_string()),
            Err(e) => Err(UndoFail::from_err(from, &e)),
        }
    }

    fn undo_recycle(&mut self, original: &Path, deleted_at: i64) -> Result<PathBuf, UndoFail> {
        if fsops::drive_missing(original) {
            // Its Recycle Bin is away with it.
            return Err(UndoFail::no_drive(original, original));
        }
        let gone = || UndoFail {
            path: original.to_path_buf(),
            why: tr!("No longer in the Recycle Bin", "Sudah tidak ada di Recycle Bin"),
            retry: false,
        };
        let result = match fsops::restore_from_recycle(original, deleted_at) {
            // Original spot taken: restore next to it as " (2)".
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => fsops::restore_from_recycle_unique(original, deleted_at),
            other => other.map(|ok| ok.then(|| original.to_path_buf())),
        };
        match result {
            Ok(Some(p)) => Ok(p),
            Ok(None) => Err(gone()),
            Err(e) => {
                log::warn!("undo: {} left in the Recycle Bin: {e}", original.display());
                // An occupant that could not be put back is named in `e`; warn
                // about it where the user looks too.
                if let Some(dir) = original.parent() {
                    for p in fsops::undo_leftovers(dir) {
                        self.warn_leftover(&p);
                    }
                }
                Err(UndoFail::from_err(original, &e))
            }
        }
    }
}

/// Where a file goes, and how.
struct Way<'a> {
    dest: &'a Path,
    /// `None` = it keeps its own.
    name: Option<&'a str>,
    copy: bool,
    conflict: Conflict,
}

/// What became of a file that was to go somewhere.
enum Placed {
    /// It was there already.
    Here,
    /// Another file has the name, and the rule says to leave it then.
    NameTaken,
    Done { new: PathBuf, session: u64 },
}

/// For [`Engine::remove`].
fn removal(action: Action, path: &Path, size: u64) -> Entry {
    Entry { session: 0, time: 0, action, from: path.to_path_buf(), to: None, size }
}

/// Why a file or folder was not removed.
#[derive(Debug)]
enum NotRemoved {
    /// It could not be undone.
    NoJournal,
    StillThere,
    Error(io::Error),
}

impl NotRemoved {
    fn message(&self) -> String {
        match self {
            NotRemoved::NoJournal => tr!(
                "The undo journal cannot be written, so this could not be undone; nothing was removed",
                "Jurnal pembatalan tidak dapat ditulis, jadi ini tidak dapat diurungkan; tidak ada yang dihapus"
            ),
            NotRemoved::StillThere => tr!("Could not remove the file", "Tidak dapat menghapus file"),
            NotRemoved::Error(e) => e.to_string(),
        }
    }
}

/// The file is not where it was put because of a later action, `next`.
fn went_on(next: &Entry) -> String {
    match &next.to {
        Some(to) => tr!(
            "nousort moved it on to {}; put it back from there first",
            "nousort memindahkannya lagi ke {}; kembalikan dulu dari sana",
            to.display()
        ),
        None => tr!("nousort removed it later; put that back first", "nousort menghapusnya kemudian; kembalikan itu dulu"),
    }
}

/// How an undo goes.
#[derive(Default)]
struct UndoTally {
    /// Where the files are again.
    back: Vec<PathBuf>,
    failed: u32,
    /// Of the failed ones, those that may work later.
    waiting: u32,
    not_back: Vec<NotBack>,
}

impl UndoTally {
    fn toast(self) -> ToastKind {
        ToastKind::Undone { restored: self.back.len() as u32, failed: self.failed, waiting: self.waiting, not_back: self.not_back }
    }
}

/// Why one undo step failed; `retry` = it may work later ([`undo_can_retry`]),
/// so the session stays undoable.
struct UndoFail {
    path: PathBuf,
    why: String,
    retry: bool,
}

impl UndoFail {
    fn from_err(path: &Path, e: &io::Error) -> UndoFail {
        UndoFail { path: path.to_path_buf(), why: e.to_string(), retry: undo_can_retry(e) }
    }

    /// The drive of `missing` is not there, so `path` has to wait.
    fn no_drive(path: &Path, missing: &Path) -> UndoFail {
        let why = tr!("The drive of {} is not connected", "Drive {} tidak terhubung", missing.display());
        UndoFail { path: path.to_path_buf(), why, retry: true }
    }
}
