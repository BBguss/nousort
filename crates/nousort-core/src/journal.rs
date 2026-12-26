//! The undo journal (`journal.jsonl`): one JSON object per line, plus the
//! session clock. A line is one of these; lines a version does not know are
//! ignored.
//!
//! - an [`Entry`]; with `"settled"` it was only found out about at a later start
//!   and has its place among the entries by session and time (`"not_known"`: the
//!   file is gone, but whether nousort removed it cannot be said);
//! - `{"undone": <session>}`;
//! - `{"restored": <file>, "time": <time>, "session": <session>}` for one undone
//!   action of a session whose others are still to come;
//! - `{"passed": <session>}`: the last undo of it put nothing back and trying
//!   again is no use, so "Undo" goes on with the session before;
//! - `{"intent": <entry>, "modified": <time>}` before an action. The entry for
//!   the same file closes it, or `{"cancelled": <file>}` when nothing was done.
//!   One that is open at the start is settled by looking at the disk.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::kept::Seen;
use crate::statefile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Moved,
    /// Copied by a rule; the original stayed where it was.
    Copied,
    /// A duplicate sent to the Recycle Bin.
    Recycled,
    Deleted,
    /// An old file sent to the Recycle Bin from a clean-up suggestion.
    CleanedUp,
    /// An empty folder sent to the Recycle Bin.
    FolderRemoved,
}

impl Action {
    /// Did this free disk space (once the Recycle Bin is emptied)?
    pub fn frees_space(self) -> bool {
        matches!(self, Action::Recycled | Action::Deleted | Action::CleanedUp)
    }
}

/// One file action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub session: u64,
    /// Unix seconds.
    pub time: i64,
    pub action: Action,
    pub from: PathBuf,
    /// The new path, for [`Action::Moved`] and [`Action::Copied`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<PathBuf>,
    pub size: u64,
}

impl Entry {
    /// What names this action within its session: when it was done, and the
    /// place nousort put the file (its old path when it was removed).
    fn key(&self) -> (i64, PathBuf) {
        (self.time, self.place().to_path_buf())
    }

    /// Where the file was right after the action: its new path, or the old
    /// one when it was removed.
    pub fn place(&self) -> &Path {
        self.to.as_ref().filter(|_| matches!(self.action, Action::Moved | Action::Copied)).unwrap_or(&self.from)
    }

    /// What undoing this action takes.
    pub fn undo_step(&self) -> UndoStep {
        match (self.action, &self.to) {
            (Action::Moved, Some(to)) => UndoStep::MoveBack { from: to.clone(), to: self.from.clone() },
            (Action::Copied, Some(to)) => UndoStep::RemoveCopy { copy: to.clone(), original: self.from.clone() },
            (Action::Moved | Action::Copied, None) => UndoStep::Impossible { path: self.from.clone(), reason: "new location not recorded" },
            (Action::Recycled | Action::CleanedUp, _) => {
                UndoStep::Restore { original: self.from.clone(), deleted_at: self.time }
            }
            (Action::FolderRemoved, _) => UndoStep::RestoreFolder { path: self.from.clone(), deleted_at: self.time },
            (Action::Deleted, _) => UndoStep::Impossible { path: self.from.clone(), reason: "deleted permanently" },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RestoredMarker {
    restored: PathBuf,
    time: i64,
    session: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct UndoneMarker {
    undone: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct PassedMarker {
    passed: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CancelledMarker {
    cancelled: PathBuf,
}

/// An entry the way it is written.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct EntryLine {
    #[serde(flatten)]
    entry: Entry,
    /// Only for one that comes from [`Journal::settle`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settled: Option<Outcome>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Line {
    Entry(EntryLine),
    Undone(UndoneMarker),
    Restored(RestoredMarker),
    Passed(PassedMarker),
    Intent(Intent),
    Cancelled(CancelledMarker),
}

fn to_line(value: &impl Serialize) -> io::Result<String> {
    serde_json::to_string(value).map_err(io::Error::other)
}

/// The same path as Windows sees it.
fn fold(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || fold(a) == fold(b)
}

/// What undoing one entry takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoStep {
    /// Move the file at `from` (where nousort put it) back to `to`.
    MoveBack { from: PathBuf, to: PathBuf },
    /// Send `copy` to the Recycle Bin, but only while `original` is still
    /// there with the same content: a copy that is the last one stays.
    RemoveCopy { copy: PathBuf, original: PathBuf },
    /// Restore `original` from the Recycle Bin (item deleted at `deleted_at`).
    Restore { original: PathBuf, deleted_at: i64 },
    /// Bring the empty folder at `path` back, from the Recycle Bin or by
    /// making it again.
    RestoreFolder { path: PathBuf, deleted_at: i64 },
    Impossible { path: PathBuf, reason: &'static str },
}

/// Can an undo step that failed with `e` still work later? Yes for anything
/// about the drive, the folder or another program (busy, no access, disk full,
/// drive or network gone, I/O errors); no when the file itself is gone or its
/// name is the problem.
pub fn undo_can_retry(e: &io::Error) -> bool {
    /// ERROR_INVALID_DRIVE, ERROR_NOT_READY, ERROR_BAD_NETPATH, ERROR_BAD_NET_NAME:
    /// std reports some of these as "not found".
    const NO_DRIVE: [i32; 4] = [15, 21, 53, 67];
    if e.raw_os_error().is_some_and(|c| NO_DRIVE.contains(&c)) {
        return true;
    }
    !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData)
}

pub struct Journal {
    path: PathBuf,
    entries: Vec<Entry>,
    undone: BTreeSet<u64>,
    /// Actions already undone in sessions that are not undone completely.
    restored: BTreeMap<u64, BTreeSet<(i64, PathBuf)>>,
    /// Sessions "Undo" goes past ([`Journal::pass_over`]).
    passed: BTreeSet<u64>,
    /// Entries with [`Outcome::NotKnown`]: the session and [`Entry::key`].
    unsure: BTreeSet<(u64, (i64, PathBuf))>,
    /// Actions without a result yet.
    open: Vec<Intent>,
    /// Lines in the file about actions that are finished.
    spent_lines: usize,
    /// The file ends in a torn line (crash mid-write); start the next one fresh.
    needs_newline: bool,
    /// Memory only: nothing is ever written (the file could not be read).
    detached: bool,
    set_aside: Option<PathBuf>,
}

const DAY: i64 = 86_400;
/// So many lines of finished actions are cleared away by [`Journal::prune`].
const SPENT_LINES: usize = 1_000;

impl Journal {
    fn empty(path: &Path, detached: bool) -> Journal {
        Journal {
            path: path.to_path_buf(),
            entries: Vec::new(),
            undone: BTreeSet::new(),
            restored: BTreeMap::new(),
            passed: BTreeSet::new(),
            unsure: BTreeSet::new(),
            open: Vec::new(),
            spent_lines: 0,
            needs_newline: false,
            detached,
            set_aside: None,
        }
    }

    /// Read the journal at `path`; a missing file is an empty journal and
    /// unreadable lines are ignored, the others still count. A file without
    /// one usable line is set aside ([`Journal::set_aside`]).
    pub fn load(path: &Path) -> io::Result<Journal> {
        let (mut j, unusable) = Self::parse(path)?;
        if unusable {
            j.set_aside = Some(statefile::set_aside(path)?);
            j.needs_newline = false;
        }
        Ok(j)
    }

    /// The journal at `path` for looking only: the file is never changed or
    /// set aside, and what is recorded in the result stays in memory.
    pub fn read_only(path: &Path) -> io::Result<Journal> {
        let (j, _) = Self::parse(path)?;
        Ok(Journal { detached: true, ..j })
    }

    /// The journal at `path`, and whether the file has no usable line at all.
    fn parse(path: &Path) -> io::Result<(Journal, bool)> {
        let bytes = statefile::read(path)?.unwrap_or_default();
        let mut j = Journal::empty(path, false);
        j.needs_newline = !bytes.is_empty() && !bytes.ends_with(b"\n");
        let (mut usable, mut damaged) = (false, false);
        // By line, not as one text: a damaged byte costs its line only.
        for line in bytes.split(|&b| b == b'\n').filter(|l| !l.trim_ascii().is_empty()) {
            let parsed = serde_json::from_slice::<Line>(line);
            usable |= parsed.is_ok();
            match parsed {
                Ok(Line::Entry(EntryLine { entry, settled })) => {
                    j.close(&entry.from);
                    match settled {
                        Some(outcome) => j.insert(entry, outcome),
                        None => j.entries.push(entry),
                    }
                }
                Ok(Line::Undone(m)) => {
                    j.undone.insert(m.undone);
                }
                Ok(Line::Restored(m)) => {
                    j.restored.entry(m.session).or_default().insert((m.time, m.restored));
                }
                Ok(Line::Passed(m)) => {
                    j.passed.insert(m.passed);
                }
                Ok(Line::Intent(i)) => {
                    j.close(&i.intent.from);
                    j.open.push(i);
                }
                Ok(Line::Cancelled(m)) => {
                    j.close(&m.cancelled);
                    j.spent_lines += 1;
                }
                Err(_) => damaged = true,
            }
        }
        Ok((j, damaged && !usable))
    }

    /// An empty journal kept in memory only, for when the file at `path`
    /// cannot be read: undo works for this run, and the file is left alone.
    pub fn detached(path: &Path) -> Journal {
        Journal::empty(path, true)
    }

    /// No action on the file at `from` is open any more.
    fn close(&mut self, from: &Path) {
        let before = self.open.len();
        self.open.retain(|i| i.intent.from != from);
        self.spent_lines += before - self.open.len();
    }

    /// Write down that `e` is about to be done, before anything happens to the
    /// file: if nousort is stopped in between, the next start finds out what
    /// became of it ([`Journal::settle`]). `modified` is the file's last-write
    /// time. Then comes [`Journal::append`], or [`Journal::cancel`].
    /// Nothing brings back what is deleted for good, so that is on the disk even
    /// if the power fails right afterwards.
    pub fn begin(&mut self, e: &Entry, modified: i64) -> io::Result<()> {
        if self.detached {
            return Ok(());
        }
        let intent = Intent { intent: e.clone(), modified };
        self.write_line(to_line(&intent)?, e.action == Action::Deleted)?;
        self.close(&e.from);
        self.open.push(intent);
        Ok(())
    }

    /// The action begun for the file at `from` was not done. Does nothing when
    /// none is open. (When this cannot be written the next start finds the file
    /// where it was.)
    pub fn cancel(&mut self, from: &Path) -> io::Result<()> {
        if !self.open.iter().any(|i| i.intent.from == from) {
            return Ok(());
        }
        self.close(from);
        self.spent_lines += 1;
        self.append_line(to_line(&CancelledMarker { cancelled: from.to_path_buf() })?)
    }

    /// Find out about actions that were begun when nousort was stopped: what
    /// was done gets its entry, what was not is forgotten. Those on a drive that
    /// is away stay open until the next time.
    pub fn settle(&mut self, look: &dyn Fn(&Path) -> Seen) -> io::Result<Vec<Settled>> {
        let mut out = Vec::new();
        let mut saved = Ok(());
        for i in self.open.clone() {
            let Some(outcome) = i.outcome(look) else { continue };
            let result = if outcome == Outcome::NotDone { self.cancel(&i.intent.from) } else { self.append_settled(&i.intent, outcome) };
            saved = saved.and(result);
            out.push(Settled { entry: i.intent, outcome });
        }
        saved.map(|()| out)
    }

    /// Like [`Journal::append`], for an action of an earlier run. It can be
    /// undone in this one even if it cannot be written.
    fn append_settled(&mut self, e: &Entry, outcome: Outcome) -> io::Result<()> {
        let line = to_line(&EntryLine { entry: e.clone(), settled: Some(outcome) });
        let written = line.and_then(|l| self.append_line(l));
        if written.is_ok() {
            self.close(&e.from);
        }
        self.insert(e.clone(), outcome);
        written
    }

    /// Put an action of an earlier run in its place, by time. If its session was
    /// undone or passed over since, it can be undone once more: this one is left.
    fn insert(&mut self, e: Entry, outcome: Outcome) {
        if outcome == Outcome::NotKnown {
            self.unsure.insert((e.session, e.key()));
        }
        if self.undone.remove(&e.session) {
            let back = self.entries.iter().filter(|x| x.session == e.session).map(Entry::key);
            self.restored.entry(e.session).or_default().extend(back);
        }
        self.passed.remove(&e.session);
        let at = self.entries.iter().rposition(|x| (x.time, x.session) <= (e.time, e.session)).map_or(0, |i| i + 1);
        self.entries.insert(at, e);
    }

    /// Where a journal that could not be used at all was put by [`Journal::load`].
    pub fn set_aside(&self) -> Option<&Path> {
        self.set_aside.as_deref()
    }

    /// Is this a memory-only journal ([`Journal::detached`])?
    pub fn is_detached(&self) -> bool {
        self.detached
    }

    /// Keep `e` in memory without writing it (after [`Journal::append`]
    /// failed), so it can still be undone in this run.
    pub fn push_unsaved(&mut self, e: Entry) {
        self.entries.push(e);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_undone(&self, session: u64) -> bool {
        self.undone.contains(&session)
    }

    /// Is `e` undone, with its whole session or on its own?
    pub fn is_restored(&self, e: &Entry) -> bool {
        self.is_undone(e.session) || self.restored_alone(e)
    }

    fn restored_alone(&self, e: &Entry) -> bool {
        self.restored.get(&e.session).is_some_and(|r| r.contains(&e.key()))
    }

    /// Was `e` interrupted, so that nobody can say whether it was done?
    pub fn is_unsure(&self, e: &Entry) -> bool {
        !self.unsure.is_empty() && self.unsure.contains(&(e.session, e.key()))
    }

    fn append_line(&mut self, json: String) -> io::Result<()> {
        self.write_line(json, false)
    }

    /// `sync`: not only handed to Windows, but on the disk.
    fn write_line(&mut self, json: String, sync: bool) -> io::Result<()> {
        let mut buf = String::with_capacity(json.len() + 2);
        if self.needs_newline {
            buf.push('\n');
        }
        buf.push_str(&json);
        buf.push('\n');
        // A write that stops halfway (disk full) leaves a torn line: the next
        // one must not be glued to it.
        self.needs_newline = true;
        statefile::append(&self.path, buf.as_bytes(), sync)?;
        self.needs_newline = false;
        Ok(())
    }

    /// Record one action (written to disk immediately).
    pub fn append(&mut self, e: &Entry) -> io::Result<()> {
        if self.detached {
            self.entries.push(e.clone());
            return Ok(());
        }
        self.append_line(to_line(e)?)?;
        self.close(&e.from);
        self.entries.push(e.clone());
        Ok(())
    }

    /// Drop entries older than `days` days. Rewrites the file only if anything
    /// went, or many lines are of no use any more.
    pub fn prune(&mut self, now: i64, days: u32) -> io::Result<()> {
        let cutoff = now - i64::from(days) * DAY;
        if self.detached {
            return Ok(());
        }
        let before = self.entries.len();
        self.entries.retain(|e| e.time >= cutoff);
        let live: BTreeSet<u64> = self.entries.iter().map(|e| e.session).collect();
        let undone_before = self.undone.len();
        self.undone.retain(|s| live.contains(s));
        let undone = &self.undone;
        self.restored.retain(|s, _| live.contains(s) && !undone.contains(s));
        self.passed.retain(|s| live.contains(s) && !undone.contains(s));
        if !self.unsure.is_empty() {
            let kept: BTreeSet<_> = self.entries.iter().map(|e| (e.session, e.key())).collect();
            self.unsure.retain(|k| kept.contains(k));
        }
        self.open.retain(|i| i.intent.time >= cutoff);
        if self.entries.len() == before && self.undone.len() == undone_before && self.spent_lines < SPENT_LINES {
            return Ok(());
        }
        let mut lines = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            let settled = self.is_unsure(e).then_some(Outcome::NotKnown);
            lines.push(if settled.is_some() { to_line(&EntryLine { entry: e.clone(), settled })? } else { to_line(e)? });
        }
        for &undone in &self.undone {
            lines.push(to_line(&UndoneMarker { undone })?);
        }
        for (&session, files) in &self.restored {
            for (time, restored) in files.iter().cloned() {
                lines.push(to_line(&RestoredMarker { restored, time, session })?);
            }
        }
        for &passed in &self.passed {
            lines.push(to_line(&PassedMarker { passed })?);
        }
        for i in &self.open {
            lines.push(to_line(i)?);
        }
        lines.push(String::new());
        statefile::write_atomic(&self.path, lines.join("\n").as_bytes())?;
        self.needs_newline = false;
        self.spent_lines = 0;
        Ok(())
    }

    /// The session "Undo" is about: the one with the latest action, of those that
    /// have not been undone or passed over. Not the one that began last: a file
    /// can be sorted on its own while "Tidy up now" is at work.
    pub fn last_session(&self) -> Option<u64> {
        self.last_session_where(&|_| true)
    }

    /// The same among those that pass `want`.
    pub fn last_session_where(&self, want: &dyn Fn(u64) -> bool) -> Option<u64> {
        let open = |s: &u64| !self.undone.contains(s) && !self.passed.contains(s) && want(*s);
        self.entries.iter().rev().map(|e| e.session).find(open)
    }

    /// Actions left to undo in `session`, newest first.
    pub fn left_to_undo(&self, session: u64) -> Vec<&Entry> {
        self.entries.iter().rev().filter(|e| e.session == session && !self.restored_alone(e)).collect()
    }

    /// Steps left to undo `session`, newest action first.
    pub fn undo_plan(&self, session: u64) -> Vec<UndoStep> {
        self.left_to_undo(session).into_iter().map(Entry::undo_step).collect()
    }

    /// Record that `session` was undone, so the next undo goes one further back.
    /// The mark holds in memory even when writing it fails (the error is returned).
    pub fn mark_undone(&mut self, session: u64) -> io::Result<()> {
        if !self.undone.insert(session) || self.detached {
            return Ok(());
        }
        self.append_line(to_line(&UndoneMarker { undone: session })?)
    }

    /// `session` counts as undone when nothing of it is left
    /// ([`Journal::mark_restored`] was called for what was put back).
    pub fn finish_undo(&mut self, session: u64) -> io::Result<()> {
        if self.left_to_undo(session).is_empty() {
            self.mark_undone(session)
        } else {
            Ok(())
        }
    }

    /// Nothing more of `session` can be put back as things are: "Undo" goes on
    /// with the one before. It is not undone, and can still be tried by itself.
    pub fn pass_over(&mut self, session: u64) -> io::Result<()> {
        if !self.passed.insert(session) || self.detached {
            return Ok(());
        }
        self.append_line(to_line(&PassedMarker { passed: session })?)
    }

    /// There are files at `paths` again: sessions that were passed over because
    /// a file they put there was gone are worth another try (until nousort
    /// quits).
    pub fn came_back(&mut self, paths: &[PathBuf]) {
        if self.passed.is_empty() {
            return;
        }
        let back: HashSet<String> = paths.iter().map(|p| fold(p)).collect();
        let left = self.entries.iter().filter(|e| self.passed.contains(&e.session) && !self.restored_alone(e));
        let again: BTreeSet<u64> = left.filter(|e| back.contains(&fold(e.place()))).map(|e| e.session).collect();
        self.passed.retain(|s| !again.contains(s));
    }

    /// The later action that took the file away from where `e` had put it, if
    /// that is still to be undone.
    pub fn moved_on(&self, e: &Entry) -> Option<&Entry> {
        let at = self.entries.iter().position(|x| x == e)?;
        self.entries[at + 1..]
            .iter()
            .find(|x| x.action != Action::Copied && same_path(&x.from, e.place()) && !self.is_restored(x))
    }

    /// Record that `e` was undone while others of its session are still to
    /// come: it is left out of the next [`Journal::undo_plan`], also after a
    /// restart. Holds in memory even when writing it fails.
    pub fn mark_restored(&mut self, e: &Entry) -> io::Result<()> {
        let (time, restored) = e.key();
        if !self.restored.entry(e.session).or_default().insert((time, restored.clone())) || self.detached {
            return Ok(());
        }
        let marker = RestoredMarker { restored, time, session: e.session };
        self.append_line(to_line(&marker)?)
    }
}

/// What became of an action that was begun before nousort stopped
/// ([`Journal::settle`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settled {
    pub entry: Entry,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It is in the journal now.
    Done,
    NotDone,
    /// A file that was to be removed is gone, by nousort or by somebody else. It
    /// is in the journal, so that undo can look for it in the Recycle Bin.
    NotKnown,
}

/// An action that was begun, without a result yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Intent {
    intent: Entry,
    /// Last-write time of the file, unix seconds.
    modified: i64,
}

impl Intent {
    /// Was it done, as far as the disk tells? `None` = a drive is away, so
    /// that cannot be said yet.
    fn outcome(&self, look: &dyn Fn(&Path) -> Seen) -> Option<Outcome> {
        use Outcome::{Done, NotDone, NotKnown};
        enum At {
            Ours,
            Other,
            Gone,
            Unknown,
        }
        let at = |p: &Path| match look(p) {
            // FAT drives count in steps of two seconds.
            Seen::File { size, modified } if size == self.intent.size && (modified - self.modified).abs() <= 2 => At::Ours,
            Seen::File { .. } => At::Other,
            Seen::Gone => At::Gone,
            Seen::Unknown => At::Unknown,
        };
        let from = at(&self.intent.from);
        match (self.intent.action, &self.intent.to) {
            (Action::Moved, Some(to)) => match (from, at(to)) {
                (At::Ours, _) => Some(NotDone),
                (At::Unknown, _) | (At::Other, At::Unknown) => None,
                (_, At::Ours) | (At::Gone, At::Unknown) => Some(Done),
                _ => Some(NotDone),
            },
            (Action::Copied, Some(to)) => match at(to) {
                At::Unknown => None,
                At::Ours => Some(Done),
                At::Other | At::Gone => Some(NotDone),
            },
            (Action::Moved | Action::Copied, None) => Some(NotDone),
            _ => match from {
                At::Unknown => None,
                At::Gone => Some(NotKnown),
                At::Ours | At::Other => Some(NotDone),
            },
        }
    }
}

/// Hands out session ids (the session's start, unix secs). An automatic session
/// lasts while moves keep arriving at most `idle_secs` apart.
#[derive(Debug, Clone)]
pub struct SessionClock {
    pub idle_secs: u32,
    current: Option<u64>,
    last_move: i64,
    last_issued: u64,
}

impl Default for SessionClock {
    fn default() -> Self {
        SessionClock { idle_secs: 120, current: None, last_move: 0, last_issued: 0 }
    }
}

impl SessionClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// A clock whose ids are all greater than `after` (the largest session id
    /// already in the journal, undone ones included), so a restart within the
    /// same second never reuses an id.
    pub fn seeded(after: u64) -> Self {
        SessionClock { last_issued: after, ..Self::default() }
    }

    /// A fresh id: `now`, bumped if needed so ids never repeat.
    fn issue(&mut self, now: i64) -> u64 {
        let id = u64::try_from(now).unwrap_or(0).max(self.last_issued + 1);
        self.last_issued = id;
        id
    }

    /// Session for an automatic move at `now`.
    pub fn session_for(&mut self, now: i64) -> u64 {
        match self.current {
            Some(id) if now - self.last_move <= i64::from(self.idle_secs) => {
                self.last_move = now;
                id
            }
            _ => {
                let id = self.issue(now);
                self.current = Some(id);
                self.last_move = now;
                id
            }
        }
    }

    /// The session [`SessionClock::session_for`] would give now.
    pub fn peek(&self, now: i64) -> u64 {
        self.clone().session_for(now)
    }

    /// A one-off session (Review "Process", Tidy up now, duplicate removal).
    /// It also ends the running automatic session.
    pub fn new_explicit(&mut self, now: i64) -> u64 {
        self.current = None;
        self.issue(now)
    }

    /// End the running automatic session (after it was undone): the next
    /// automatic move starts a fresh one.
    pub fn close(&mut self) {
        self.current = None;
    }

    /// The running automatic session, if any.
    pub fn current(&self) -> Option<u64> {
        self.current
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn moved(session: u64, time: i64, from: &str, to: &str) -> Entry {
        Entry { session, time, action: Action::Moved, from: from.into(), to: Some(to.into()), size: 1 }
    }

    #[test]
    fn journal_undo_stack() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nousort").join("journal.jsonl");
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.last_session(), None);
        j.append(&moved(100, 100, r"C:\dl\a.jpg", r"C:\Pictures\a.jpg")).unwrap();
        j.append(&moved(300, 300, r"C:\dl\b.jpg", r"C:\Pictures\b.jpg")).unwrap();
        j.append(&moved(300, 301, r"C:\dl\c.jpg", r"C:\Pictures\c.jpg")).unwrap();

        let first = j.last_session().unwrap();
        assert_eq!(first, 300);
        assert_eq!(
            j.undo_plan(first),
            vec![
                UndoStep::MoveBack { from: r"C:\Pictures\c.jpg".into(), to: r"C:\dl\c.jpg".into() },
                UndoStep::MoveBack { from: r"C:\Pictures\b.jpg".into(), to: r"C:\dl\b.jpg".into() },
            ]
        );
        j.mark_undone(first).unwrap();

        // The stack survives a restart.
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.entries().len(), 3);
        let second = j.last_session().unwrap();
        assert_eq!(second, 100);
        assert_eq!(
            j.undo_plan(second),
            vec![UndoStep::MoveBack { from: r"C:\Pictures\a.jpg".into(), to: r"C:\dl\a.jpg".into() }]
        );
        j.mark_undone(second).unwrap();
        assert_eq!(j.last_session(), None);
        assert_eq!(Journal::load(&path).unwrap().last_session(), None);
    }

    #[test]
    fn partly_undone_session_keeps_only_the_open_steps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        j.append(&moved(5, 5, "in/old", "out/old")).unwrap();
        j.append(&moved(9, 90, "in/a", "out/a")).unwrap();
        j.append(&moved(9, 91, "in/b", "usb/b")).unwrap();
        j.append(&Entry { session: 9, time: 92, action: Action::Recycled, from: "in/c".into(), to: None, size: 1 }).unwrap();
        for e in j.left_to_undo(9).into_iter().cloned().collect::<Vec<_>>() {
            if e.from != Path::new("in/b") {
                j.mark_restored(&e).unwrap();
            }
        }
        // Still the session to undo, with one step left, also after a restart.
        for mut j in [Journal::load(&path).unwrap(), j] {
            assert_eq!(j.last_session(), Some(9));
            assert_eq!(j.undo_plan(9), vec![UndoStep::MoveBack { from: "usb/b".into(), to: "in/b".into() }]);
            let open: Vec<&Path> = j.entries().iter().filter(|e| !j.is_restored(e)).map(|e| e.from.as_path()).collect();
            assert_eq!(open, [Path::new("in/old"), Path::new("in/b")]);
            // Passing over it reaches the session before.
            assert_eq!(j.last_session_where(&|s| s != 9), Some(5));
            // Pruning keeps the marks of what is left.
            j.prune(DAY + 50, 1).unwrap();
            assert_eq!(j.undo_plan(9).len(), 1);
        }
        let mut j = Journal::load(&path).unwrap();
        assert_eq!((j.entries().len(), j.undo_plan(9).len()), (3, 1));
        j.mark_undone(9).unwrap();
        assert_eq!(j.last_session(), None);
    }

    /// Two sessions moved the same file on: a → b, then b → c.
    fn moved_twice(path: &Path) -> Journal {
        let mut j = Journal::load(path).unwrap();
        j.append(&moved(1, 10, "in/a", "b/a")).unwrap();
        j.append(&moved(1, 11, "in/x", "b/x")).unwrap();
        j.append(&moved(2, 20, "B/a", "c/a")).unwrap();
        j
    }

    #[test]
    fn a_session_is_undone_only_when_nothing_of_it_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = moved_twice(&path);
        // Session 1 is put back first: only "x" can go back, "a" is elsewhere.
        let (a, x) = (j.entries()[0].clone(), j.entries()[1].clone());
        assert_eq!(j.moved_on(&a).map(|e| e.session), Some(2));
        assert_eq!(j.moved_on(&x), None);
        let put_back = |j: &mut Journal, e: &Entry| {
            j.mark_restored(e).unwrap();
            j.finish_undo(e.session).unwrap();
        };
        put_back(&mut j, &x);
        for j in [Journal::load(&path).unwrap(), j] {
            assert!(!j.is_undone(1) && !j.is_restored(&a) && j.is_restored(&x));
            assert_eq!(j.left_to_undo(1), [&a]);
        }
        // Once session 2 is undone the rest of session 1 can go back too.
        let mut j = Journal::load(&path).unwrap();
        let second = j.entries()[2].clone();
        put_back(&mut j, &second);
        assert!(j.is_undone(2));
        assert_eq!(j.moved_on(&a), None);
        put_back(&mut j, &a);
        let j = Journal::load(&path).unwrap();
        assert!(j.is_undone(1));
        assert_eq!(j.last_session(), None);
    }

    #[test]
    fn undo_goes_past_a_session_that_cannot_go_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = moved_twice(&path);
        j.pass_over(2).unwrap();
        assert_eq!((j.last_session(), j.is_undone(2)), (Some(1), false));
        // Also after a restart and after pruning rewrote the file.
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.last_session(), Some(1));
        j.append(&moved(0, -DAY, "old", "old2")).unwrap();
        j.prune(100, 1).unwrap();
        let mut j = Journal::load(&path).unwrap();
        assert_eq!((j.entries().len(), j.last_session()), (3, Some(1)));
        // Its file came back to where the session had put it: worth a try again.
        j.came_back(&["d/a".into()]);
        assert_eq!(j.last_session(), Some(1));
        j.came_back(&["x".into(), "C/a".into()]);
        assert_eq!(j.last_session(), Some(2));
    }

    fn there(size: u64, modified: i64) -> Seen {
        Seen::File { size, modified }
    }

    /// The disk after a crash: the named paths, everything else is gone.
    fn disk(now: &[(&str, Seen)]) -> impl Fn(&Path) -> Seen {
        let now: Vec<(PathBuf, Seen)> = now.iter().map(|(p, s)| (p.into(), *s)).collect();
        move |p| now.iter().find(|(q, _)| q == p).map_or(Seen::Gone, |(_, s)| *s)
    }

    /// nousort stopped after `begin`, before the result was written.
    fn settled(e: &Entry, now: &[(&str, Seen)]) -> (Vec<Outcome>, Journal, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        j.append(&moved(1, 1, "in/before", "out/before")).unwrap();
        j.begin(e, 50).unwrap();
        assert_eq!(j.entries().len(), 1, "an intent is no entry yet");
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.entries().len(), 1);
        let done = j.settle(&disk(now)).unwrap().iter().map(|s| s.outcome).collect();
        // What was settled is settled for good.
        let mut again = Journal::load(&path).unwrap();
        assert_eq!(again.entries(), j.entries());
        if !now.iter().any(|(_, s)| *s == Seen::Unknown) {
            assert_eq!(again.settle(&|_| panic!("nothing is open")).unwrap(), []);
        }
        (done, again, dir)
    }

    #[test]
    fn an_open_move_is_settled_by_where_the_file_is() {
        let e = Entry { size: 7, ..moved(9, 90, "in/a", "out/a") };
        let done = |now: &[(&str, Seen)]| {
            let (done, j, _dir) = settled(&e, now);
            assert_eq!(j.entries().get(1), done.contains(&Outcome::Done).then_some(&e));
            assert!(!j.is_unsure(&e));
            done.into_iter().map(|o| o == Outcome::Done).collect::<Vec<_>>()
        };
        // At the destination: the move is recorded and can be undone.
        assert_eq!(done(&[("out/a", there(7, 50))]), [true]);
        assert_eq!(done(&[("out/a", there(7, 52))]), [true], "FAT counts in steps of two seconds");
        // A new file has the old name already.
        assert_eq!(done(&[("out/a", there(7, 50)), ("in/a", there(3, 99))]), [true]);
        // Still at the source, whatever is at the destination (a finished copy
        // whose original was not removed yet, or somebody else's file).
        assert_eq!(done(&[("in/a", there(7, 50))]), [false]);
        assert_eq!(done(&[("in/a", there(7, 50)), ("out/a", there(7, 50))]), [false]);
        // Neither here nor there: nothing to undo.
        assert_eq!(done(&[]), [false]);
        assert_eq!(done(&[("out/a", there(8, 50))]), [false], "another file");
        // Gone from here, and its new drive is away: it was moved.
        assert_eq!(done(&[("out/a", Seen::Unknown)]), [true]);
        // The drive it came from is away: decided when it is back.
        assert_eq!(done(&[("in/a", Seen::Unknown), ("out/a", there(7, 50))]), [] as [bool; 0]);
    }

    #[test]
    fn open_copies_and_removals_are_settled_too() {
        let copy = Entry { size: 7, action: Action::Copied, ..moved(9, 90, "in/a", "out/a") };
        assert_eq!(settled(&copy, &[("in/a", there(7, 50)), ("out/a", there(7, 50))]).0, [Outcome::Done]);
        assert_eq!(settled(&copy, &[("in/a", there(7, 50))]).0, [Outcome::NotDone]);
        assert_eq!(settled(&copy, &[("in/a", there(7, 50)), ("out/a", Seen::Unknown)]).0, []);
        for action in [Action::Recycled, Action::Deleted, Action::CleanedUp, Action::FolderRemoved] {
            let e = Entry { action, to: None, ..copy.clone() };
            assert_eq!(settled(&e, &[("in/a", there(7, 50))]).0, [Outcome::NotDone]);
            assert_eq!(settled(&e, &[("in/a", there(8, 99))]).0, [Outcome::NotDone]);
            assert_eq!(settled(&e, &[("in/a", Seen::Unknown)]).0, []);
            // Gone, but it may have been the user: nousort does not claim it. In
            // the journal it is, so that undo can look in the Recycle Bin.
            let (outcome, mut j, _dir) = settled(&e, &[]);
            assert_eq!((outcome, j.entries().last()), (vec![Outcome::NotKnown], Some(&e)));
            assert!(j.is_unsure(&e) && !j.is_unsure(&j.entries()[0]));
            // Also after the file was written anew.
            j.append(&moved(0, -2 * DAY, "old", "old2")).unwrap();
            j.prune(95, 1).unwrap();
            assert_eq!(j.entries().len(), 2);
            let j = Journal::load(j.path()).unwrap();
            assert!(j.is_unsure(&e) && !j.is_unsure(&j.entries()[0]));
        }
    }

    /// The drive of a session was away at one start, and is back at a later one.
    #[test]
    fn what_is_settled_late_takes_its_own_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        j.append(&moved(100, 100, "in/a", "usb/a")).unwrap();
        j.begin(&moved(100, 101, "in/late", "usb/late"), 50).unwrap();
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.settle(&|_| Seen::Unknown).unwrap(), []);
        j.append(&moved(200, 200, "in/b", "out/b")).unwrap();
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.settle(&disk(&[("usb/late", there(1, 50))])).unwrap().len(), 1);
        for j in [Journal::load(&path).unwrap(), j] {
            let order: Vec<&Path> = j.entries().iter().map(|e| e.from.as_path()).collect();
            assert_eq!(order, ["in/a", "in/late", "in/b"].map(Path::new));
            assert_eq!(j.last_session(), Some(200), "the newest session is the one to undo");
        }
    }

    /// "Tidy up now" is at work (100) when a new file is sorted on its own (200).
    #[test]
    fn undo_takes_the_session_with_the_latest_action() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        j.append(&moved(100, 100, "in/a", "out/a")).unwrap();
        j.append(&moved(200, 110, "in/new", "out/new")).unwrap();
        assert_eq!(j.last_session(), Some(200));
        j.append(&moved(100, 120, "in/b", "out/b")).unwrap();
        for j in [Journal::load(&path).unwrap(), j] {
            assert_eq!(j.last_session(), Some(100));
        }
        // The same when nousort was stopped before the last one was recorded.
        let mut j = Journal::load(&path).unwrap();
        j.append(&moved(200, 130, "in/new2", "out/new2")).unwrap();
        j.begin(&moved(100, 140, "in/c", "out/c"), 50).unwrap();
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.last_session(), Some(200));
        assert_eq!(j.settle(&disk(&[("out/c", there(1, 50))])).unwrap().len(), 1);
        for mut j in [Journal::load(&path).unwrap(), j] {
            assert_eq!(j.last_session(), Some(100));
            j.mark_undone(100).unwrap();
            assert_eq!(j.last_session(), Some(200));
        }
    }

    #[test]
    fn what_is_settled_after_its_session_was_undone_can_go_back_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        let (a, late) = (moved(100, 100, "in/a", "out/a"), moved(100, 101, "in/late", "usb/late"));
        j.append(&a).unwrap();
        j.begin(&late, 50).unwrap();
        j.append(&moved(200, 200, "in/b", "out/b")).unwrap();
        j.mark_undone(100).unwrap();
        j.mark_undone(200).unwrap();
        j.settle(&disk(&[("usb/late", there(1, 50))])).unwrap();
        for j in [Journal::load(&path).unwrap(), j] {
            assert!(j.is_restored(&a) && !j.is_restored(&late));
            assert_eq!((j.last_session(), j.left_to_undo(100)), (Some(100), vec![&late]));
        }
        // Undone once more, and that is that.
        let mut j = Journal::load(&path).unwrap();
        j.mark_restored(&late).unwrap();
        j.finish_undo(100).unwrap();
        for j in [Journal::load(&path).unwrap(), j] {
            assert_eq!((j.last_session(), j.is_undone(100)), (None, true));
        }
    }

    #[test]
    fn the_result_closes_the_intent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        let (a, b, c) = (moved(1, 1, "in/a", "out/a"), moved(1, 2, "in/b", "out/b"), moved(1, 3, "in/c", "out/c"));
        j.begin(&a, 50).unwrap();
        j.append(&Entry { to: Some("out/a (2)".into()), time: 5, ..a.clone() }).unwrap(); // the name it really got
        j.begin(&b, 50).unwrap();
        j.cancel(&b.from).unwrap(); // in use after all
        j.begin(&c, 50).unwrap(); // and here the result was not written
        j.begin(&moved(1, 4, "in/d", "out/d"), 50).unwrap();
        j.append(&moved(1, 4, "in/d", "out/d")).unwrap();
        assert_eq!(j.entries().len(), 2);
        // Half a line at the end, cut off by the crash, closes nothing.
        fs::write(&path, [&fs::read(&path).unwrap()[..], br#"{"session":1,"time":3,"action":"mo"#].concat()).unwrap();
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.settle(&disk(&[("out/c", there(1, 50))])).unwrap(), [Settled { entry: c.clone(), outcome: Outcome::Done }]);
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.settle(&disk(&[])).unwrap(), []);
        assert!(j.entries().contains(&c));
        assert_eq!(j.entries().len(), 3);
    }

    #[test]
    fn looking_ignores_open_intents_and_pruning_keeps_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        j.append(&moved(1, 1, "old", "old2")).unwrap();
        let e = moved(2, 5 * DAY, "in/a", "out/a");
        j.begin(&e, 50).unwrap();
        assert_eq!(Journal::read_only(&path).unwrap().entries().len(), 1);
        let mut j = Journal::load(&path).unwrap();
        j.prune(5 * DAY, 1).unwrap();
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.settle(&disk(&[("out/a", there(1, 50))])).unwrap(), [Settled { entry: e, outcome: Outcome::Done }]);
        // The lines of finished actions do not pile up for ever.
        for n in 0..3_000 {
            let e = moved(3, 5 * DAY, &format!("in/{n}"), "out/a");
            j.begin(&e, 50).unwrap();
            j.cancel(&e.from).unwrap();
        }
        j.prune(5 * DAY, 1).unwrap();
        assert!(fs::metadata(&path).unwrap().len() < 1_000);
    }

    /// The lines 0.1.0 knows, as it reads them.
    #[derive(Deserialize)]
    #[serde(untagged)]
    #[allow(dead_code)]
    enum LineOf010 {
        Entry { session: u64, time: i64, action: ActionOf010, from: PathBuf, #[serde(default)] to: Option<PathBuf>, size: u64 },
        Undone { undone: u64 },
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum ActionOf010 {
        Moved,
        Recycled,
        Deleted,
    }

    #[test]
    fn version_0_1_0_reads_the_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        for n in 1..=3 {
            let e = moved(n, 9, &format!("in/{n}"), "out/a");
            j.begin(&e, 50).unwrap();
            if n == 1 {
                j.cancel(&e.from).unwrap();
            } else {
                j.append(&e).unwrap();
            }
        }
        j.pass_over(2).unwrap();
        j.mark_undone(3).unwrap();
        j.begin(&moved(4, 9, "in/4", "out/a"), 50).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        // Lines it cannot read are ignored: it sees the two moves and the undo.
        let seen: Vec<LineOf010> = text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        let sessions: Vec<u64> = seen.iter().filter_map(|l| if let LineOf010::Entry { session, .. } = l { Some(*session) } else { None }).collect();
        let undone: Vec<u64> = seen.iter().filter_map(|l| if let LineOf010::Undone { undone } = l { Some(*undone) } else { None }).collect();
        assert_eq!((sessions, undone), (vec![2, 3], vec![3]));
    }

    #[test]
    fn same_name_recycled_twice_is_restored_twice() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal::load(&dir.path().join("j.jsonl")).unwrap();
        for time in [10, 20] {
            j.append(&Entry { session: 1, time, action: Action::Recycled, from: "in/a".into(), to: None, size: 1 }).unwrap();
        }
        let newest = j.left_to_undo(1)[0].clone();
        j.mark_restored(&newest).unwrap();
        assert_eq!(j.undo_plan(1), vec![UndoStep::Restore { original: "in/a".into(), deleted_at: 10 }]);
    }

    #[test]
    fn undo_errors_worth_a_retry() {
        use io::ErrorKind::*;
        for kind in [NotFound, InvalidInput, InvalidData] {
            assert!(!undo_can_retry(&io::Error::from(kind)), "{kind:?}");
        }
        for kind in [PermissionDenied, ResourceBusy, StorageFull, TimedOut, NetworkUnreachable, Other] {
            assert!(undo_can_retry(&io::Error::from(kind)), "{kind:?}");
        }
        // The drive or share is not there, whatever kind std gives it.
        for code in [15, 21, 53, 67] {
            assert!(undo_can_retry(&io::Error::from_raw_os_error(code)), "{code}");
        }
    }

    #[test]
    fn journal_of_0_1_0_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.jsonl");
        let text = concat!(
            r#"{"session":1794735072,"time":1794735072,"action":"moved","from":"C:\\dl\\a.jpg","to":"C:\\Pictures\\a.jpg","size":7}"#, "\n",
            r#"{"session":1794735072,"time":1794735073,"action":"recycled","from":"C:\\dl\\b.jpg","size":8}"#, "\n",
            r#"{"undone":1794735072}"#, "\n",
            r#"{"session":1794739999,"time":1794739999,"action":"deleted","from":"C:\\dl\\c.jpg","size":9}"#, "\n",
        );
        fs::write(&path, text).unwrap();
        let j = Journal::load(&path).unwrap();
        assert_eq!(j.entries().len(), 3);
        assert!(j.is_undone(1_794_735_072));
        assert_eq!(j.last_session(), Some(1_794_739_999));
        assert_eq!(j.undo_plan(1_794_735_072).len(), 2);
    }

    #[test]
    fn undoing_a_copy_removes_the_copy_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        j.append(&Entry { action: Action::Copied, ..moved(3, 30, r"C:\dl\a.pdf", r"D:\Backup\a.pdf") }).unwrap();
        let j = Journal::load(&path).unwrap();
        assert_eq!(
            j.undo_plan(3),
            vec![UndoStep::RemoveCopy { copy: r"D:\Backup\a.pdf".into(), original: r"C:\dl\a.pdf".into() }]
        );
        // The same file copied and moved in one second: two different actions.
        let (copied, went) = (j.entries()[0].clone(), moved(3, 30, r"C:\dl\a.pdf", r"C:\Docs\a.pdf"));
        assert_ne!(copied.key(), went.key());
    }

    #[test]
    fn looking_never_changes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.jsonl");
        fs::write(&path, "garbage").unwrap();
        let mut j = Journal::read_only(&path).unwrap();
        j.append(&moved(1, 1, "a", "b")).unwrap();
        j.mark_undone(1).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "garbage");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn removed_things_come_back_from_the_bin() {
        let e = |action| Entry { session: 1, time: 9, action, from: "x".into(), to: None, size: 0 };
        assert_eq!(e(Action::CleanedUp).undo_step(), UndoStep::Restore { original: "x".into(), deleted_at: 9 });
        assert_eq!(e(Action::FolderRemoved).undo_step(), UndoStep::RestoreFolder { path: "x".into(), deleted_at: 9 });
    }

    #[test]
    fn deleted_is_impossible() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal::load(&dir.path().join("j.jsonl")).unwrap();
        j.append(&Entry { session: 5, time: 50, action: Action::Recycled, from: "r.txt".into(), to: None, size: 1 }).unwrap();
        j.append(&Entry { session: 5, time: 51, action: Action::Deleted, from: "d.txt".into(), to: None, size: 1 }).unwrap();
        assert_eq!(
            j.undo_plan(5),
            vec![
                UndoStep::Impossible { path: "d.txt".into(), reason: "deleted permanently" },
                UndoStep::Restore { original: "r.txt".into(), deleted_at: 50 },
            ]
        );
    }

    #[test]
    fn prune_drops_old() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        let now = 100 * DAY;
        j.append(&moved(1, now - 31 * DAY, "old", "x")).unwrap();
        j.mark_undone(1).unwrap();
        j.append(&moved(2, now - 29 * DAY, "new", "y")).unwrap();
        j.prune(now, 30).unwrap();
        assert_eq!(j.entries().len(), 1);
        assert_eq!(j.entries()[0].session, 2);
        let reloaded = Journal::load(&path).unwrap();
        assert_eq!(reloaded.entries(), j.entries());
        assert!(!reloaded.is_undone(1));
    }

    #[test]
    fn torn_and_corrupt_lines_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let good = serde_json::to_string(&moved(7, 7, "a", "b")).unwrap();
        fs::write(&path, format!("{good}\nnot json\n{{\"session\":8,\"ti")).unwrap();
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.entries().len(), 1);
        j.append(&moved(9, 9, "c", "d")).unwrap();
        let j = Journal::load(&path).unwrap();
        assert_eq!(j.entries().iter().map(|e| e.session).collect::<Vec<_>>(), vec![7, 9]);
    }

    #[test]
    fn damaged_bytes_cost_one_line_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let line = |s: u64| serde_json::to_vec(&moved(s, 7, "a", "b")).unwrap();
        let mut bad = line(2);
        bad[40] = 0xff; // not UTF-8
        fs::write(&path, [line(1), bad, vec![0; 64], line(3)].join(&b'\n')).unwrap();
        let mut j = Journal::load(&path).unwrap();
        assert_eq!(j.entries().iter().map(|e| e.session).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(j.set_aside(), None);
        j.append(&moved(4, 8, "c", "d")).unwrap();
        assert_eq!(Journal::load(&path).unwrap().entries().len(), 3);
    }

    #[test]
    fn useless_journal_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        fs::write(&path, [0u8; 128]).unwrap();
        let mut j = Journal::load(&path).unwrap();
        let bad = j.set_aside().unwrap().to_path_buf();
        assert_eq!(fs::read(bad).unwrap(), [0u8; 128]);
        // Undo works from here on, also after a restart.
        j.append(&moved(4, 8, "c", "d")).unwrap();
        let j = Journal::load(&path).unwrap();
        assert_eq!((j.last_session(), j.set_aside()), (Some(4), None));
    }

    /// A disk that fills up in the middle of a line.
    #[cfg(target_os = "linux")]
    #[test]
    fn line_after_a_failed_write_starts_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let mut j = Journal::load(&path).unwrap();
        j.path = "/dev/full".into();
        assert!(j.append(&moved(1, 1, "a", "b")).is_err());
        // Half a line made it to the disk.
        j.path = path.clone();
        fs::write(&path, r#"{"session":1,"ti"#).unwrap();
        j.append(&moved(2, 2, "a", "b")).unwrap();
        assert_eq!(Journal::load(&path).unwrap().last_session(), Some(2));
    }

    #[test]
    fn session_rolls_after_idle() {
        // Spec: a session closes after 2 minutes with no new move.
        let mut c = SessionClock::new();
        assert_eq!(c.idle_secs, 120);
        let s = c.session_for(0);
        assert_eq!(c.session_for(60), s);
        assert_eq!(c.session_for(170), s); // 110 s after the previous move
        let next = c.session_for(300); // 130 s idle
        assert_ne!(next, s);
        assert_eq!(next, 300);
    }

    #[test]
    fn peeking_changes_nothing() {
        let mut c = SessionClock::new();
        assert_eq!(c.peek(100), 100);
        let s = c.session_for(100);
        assert_eq!((c.peek(150), c.peek(100)), (s, s));
        // Looking did not make the session last longer.
        assert_eq!(c.peek(300), 300);
        assert_ne!(c.session_for(230), s);
    }

    #[test]
    fn explicit_sessions_are_separate() {
        let mut c = SessionClock::new();
        let auto = c.session_for(1_000);
        let review = c.new_explicit(1_000);
        assert_ne!(review, auto);
        let again = c.session_for(1_010);
        assert_ne!(again, auto);
        assert_ne!(again, review);
    }

    #[test]
    fn close_starts_a_fresh_session() {
        let mut c = SessionClock::new();
        let s = c.session_for(1_000);
        c.close();
        assert_eq!(c.current(), None);
        let next = c.session_for(1_030); // well within the idle window
        assert_ne!(next, s);
        assert!(next > s);
    }

    #[test]
    fn detached_journal_keeps_entries_in_memory_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.jsonl");
        let mut j = Journal::detached(&path);
        assert!(j.is_detached());
        let e = Entry { session: 7, time: 100, action: Action::Moved, from: "a".into(), to: Some("b".into()), size: 1 };
        j.append(&e).unwrap();
        j.push_unsaved(Entry { session: 7, ..e.clone() });
        assert_eq!(j.entries().len(), 2);
        assert_eq!(j.last_session(), Some(7));
        j.mark_undone(7).unwrap();
        assert!(j.is_undone(7));
        j.prune(1_000_000, 1).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn seeded_clock_never_reuses_ids() {
        let mut c = SessionClock::seeded(5_000);
        assert_eq!(c.session_for(1_000), 5_001);
        assert_eq!(c.new_explicit(9_000), 9_000);
        assert_eq!(SessionClock::seeded(0).session_for(42), 42);
    }
}
