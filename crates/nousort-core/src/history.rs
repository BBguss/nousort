//! Looking things up in the undo journal: every action with its state, by
//! text, type, date and session, and the actions a "put back" is about.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::classify::{self, Category};
use crate::journal::{Action, Entry, Journal};

/// Names one journal entry, for the page and the command line.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EntryRef {
    pub session: u64,
    pub time: i64,
    /// [`Entry::place`].
    pub place: PathBuf,
}

impl EntryRef {
    pub fn of(e: &Entry) -> EntryRef {
        EntryRef { session: e.session, time: e.time, place: e.place().to_path_buf() }
    }
}

/// What to look for; everything left out matches.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryQuery {
    /// Part of the old or new path, ignoring case.
    pub text: String,
    pub actions: Vec<Action>,
    pub category: Option<Category>,
    /// Unix seconds, included.
    pub since: Option<i64>,
    /// Unix seconds, not included.
    pub until: Option<i64>,
    pub session: Option<u64>,
    /// Leave out what was already put back.
    pub hide_undone: bool,
    /// Only what was already put back.
    pub only_undone: bool,
    pub offset: usize,
    /// 0 = no limit.
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoryRow {
    pub id: EntryRef,
    pub action: Action,
    pub from: PathBuf,
    pub to: Option<PathBuf>,
    pub size: u64,
    pub category: Option<Category>,
    /// Already put back.
    pub undone: bool,
    /// "Put back" can be tried (not undone, not deleted for good).
    pub can_undo: bool,
    /// The file is gone, but whether nousort removed it is not known.
    pub unsure: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct HistoryPage {
    /// Matches in all, before `offset` and `limit`.
    pub total: usize,
    /// Newest first.
    pub rows: Vec<HistoryRow>,
}

/// One session in short.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SessionSummary {
    pub session: u64,
    pub first: i64,
    pub last: i64,
    pub moved: u32,
    pub copied: u32,
    /// Files and folders removed, to the Recycle Bin or for good.
    pub removed: u32,
    pub bytes: u64,
    /// Actions already put back.
    pub undone: u32,
    /// Actions "Put back" would try.
    pub left: u32,
}

fn category(e: &Entry) -> Option<Category> {
    let name = e.from.to_string_lossy();
    let name = name.rsplit(['\\', '/']).next().unwrap_or(&name);
    classify::extension(name).and_then(Category::of_ext).filter(|_| e.action != Action::FolderRemoved)
}

fn can_undo(j: &Journal, e: &Entry) -> bool {
    e.action != Action::Deleted && !j.is_restored(e)
}

impl HistoryQuery {
    fn matches(&self, j: &Journal, e: &Entry, text: &str) -> bool {
        (self.actions.is_empty() || self.actions.contains(&e.action))
            && self.since.is_none_or(|t| e.time >= t)
            && self.until.is_none_or(|t| e.time < t)
            && self.session.is_none_or(|s| e.session == s)
            && self.category.is_none_or(|c| category(e) == Some(c))
            && !(self.hide_undone && j.is_restored(e))
            && (!self.only_undone || j.is_restored(e))
            && (text.is_empty()
                || [Some(&e.from), e.to.as_ref()].into_iter().flatten().any(|p| p.to_string_lossy().to_lowercase().contains(text)))
    }
}

impl HistoryRow {
    fn of(j: &Journal, e: &Entry) -> HistoryRow {
        HistoryRow {
            id: EntryRef::of(e),
            action: e.action,
            from: e.from.clone(),
            to: e.to.clone(),
            size: e.size,
            category: category(e),
            undone: j.is_restored(e),
            can_undo: can_undo(j, e),
            unsure: j.is_unsure(e),
        }
    }

    /// Would "put back" work for it as the disk is now? `look` tells about one
    /// path. Whether a file is still in the Recycle Bin is not looked up.
    pub fn now(&self, look: &mut dyn FnMut(&Path) -> PathNow) -> RowNow {
        if !self.can_undo {
            return RowNow::Ok;
        }
        let copied = self.action == Action::Copied;
        let place = self.to.as_deref().filter(|_| copied || self.action == Action::Moved);
        let (from, place) = (look(&self.from), place.map(look));
        match (from, place) {
            (PathNow::NoDrive, _) | (_, Some(PathNow::NoDrive)) => RowNow::NoDrive,
            (_, Some(PathNow::Gone)) => RowNow::Gone,
            (_, Some(PathNow::File(size))) if size != self.size => RowNow::Changed,
            (PathNow::Gone, Some(_)) if copied => RowNow::NoOriginal,
            _ => RowNow::Ok,
        }
    }
}

/// What is at a path now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathNow {
    /// The drive is not connected.
    NoDrive,
    Gone,
    /// A file of this size.
    File(u64),
    Unknown,
}

/// Why an action cannot be put back at the moment ([`HistoryRow::now`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RowNow {
    /// Nothing known against it.
    Ok,
    NoDrive,
    /// The file is no longer where nousort put it.
    Gone,
    /// It has another size than it had then.
    Changed,
    /// The original of a copy is gone, so the copy stays.
    NoOriginal,
}

/// The journal entries `q` asks for, newest first.
pub fn query(j: &Journal, q: &HistoryQuery) -> HistoryPage {
    let text = q.text.trim().to_lowercase();
    let hits: Vec<&Entry> = j.entries().iter().rev().filter(|e| q.matches(j, e, &text)).collect();
    let limit = if q.limit == 0 { usize::MAX } else { q.limit };
    HistoryPage { total: hits.len(), rows: hits.iter().skip(q.offset).take(limit).map(|e| HistoryRow::of(j, e)).collect() }
}

/// One session, with the actions in it that were asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionHits {
    #[serde(flatten)]
    pub summary: SessionSummary,
    /// All of them, listed or not.
    pub matches: usize,
    /// Newest first.
    pub rows: Vec<HistoryRow>,
    /// The folder they came from, if it is the same for all.
    pub from: Option<PathBuf>,
    /// The folder they went to, if it is the same for all.
    pub to: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Book {
    /// Newest first.
    pub sessions: Vec<SessionHits>,
    /// Sessions and actions that match, before `offset` and `limit`.
    pub session_count: usize,
    pub total: usize,
}

/// The folder all of `paths` are in.
fn one_folder<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Option<PathBuf> {
    let mut found: Option<String> = None;
    for p in paths {
        let p = p.to_string_lossy();
        let dir = p.rsplit_once(['\\', '/']).map_or("", |(d, _)| d);
        match &found {
            Some(f) if f.to_lowercase() != dir.to_lowercase() => return None,
            Some(_) => {}
            None => found = Some(dir.to_string()),
        }
    }
    found.map(PathBuf::from)
}

/// Actions one [`book`] lists in all.
pub const BOOK_ROWS: usize = 1_000;

/// The same by session, newest first, with at most `rows` actions listed for
/// each and [`BOOK_ROWS`] in all; the newest sessions come first here too.
/// `offset` and `limit` count sessions.
pub fn book(j: &Journal, q: &HistoryQuery, rows: usize) -> Book {
    let text = q.text.trim().to_lowercase();
    let mut hits: BTreeMap<u64, Vec<&Entry>> = BTreeMap::new();
    for e in j.entries().iter().rev().filter(|e| q.matches(j, e, &text)) {
        hits.entry(e.session).or_default().push(e);
    }
    let total = hits.values().map(Vec::len).sum();
    let limit = if q.limit == 0 { usize::MAX } else { q.limit };
    let mut room = BOOK_ROWS;
    let sessions = sessions(j)
        .into_iter()
        .filter_map(|summary| hits.remove(&summary.session).map(|h| (summary, h)))
        .collect::<Vec<_>>();
    Book {
        session_count: sessions.len(),
        total,
        sessions: sessions
            .into_iter()
            .skip(q.offset)
            .take(limit)
            .map(|(summary, h)| {
                let listed: Vec<HistoryRow> = h.iter().take(rows.min(room)).map(|e| HistoryRow::of(j, e)).collect();
                room -= listed.len();
                SessionHits {
                    summary,
                    matches: h.len(),
                    rows: listed,
                    from: one_folder(h.iter().map(|e| &e.from)),
                    to: one_folder(h.iter().filter_map(|e| e.to.as_ref())),
                }
            })
            .collect(),
    }
}

/// Every session in the journal, newest first.
pub fn sessions(j: &Journal) -> Vec<SessionSummary> {
    let mut all: BTreeMap<u64, SessionSummary> = BTreeMap::new();
    for e in j.entries() {
        let s = all.entry(e.session).or_insert_with(|| SessionSummary { session: e.session, first: e.time, ..Default::default() });
        s.first = s.first.min(e.time);
        s.last = s.last.max(e.time);
        s.bytes += e.size;
        match e.action {
            Action::Moved => s.moved += 1,
            Action::Copied => s.copied += 1,
            Action::Recycled | Action::Deleted | Action::CleanedUp | Action::FolderRemoved => s.removed += 1,
        }
        s.undone += u32::from(j.is_restored(e));
        s.left += u32::from(can_undo(j, e));
    }
    let mut out: Vec<SessionSummary> = all.into_values().collect();
    out.sort_by_key(|s| std::cmp::Reverse((s.last, s.session)));
    out
}

/// The entries `refs` name that can still be put back, newest first (later
/// actions on a file have to be taken back before earlier ones).
pub fn to_put_back(j: &Journal, refs: &[EntryRef]) -> Vec<Entry> {
    let refs: HashSet<&EntryRef> = refs.iter().collect();
    j.entries().iter().rev().filter(|e| can_undo(j, e) && refs.contains(&EntryRef::of(e))).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(session: u64, time: i64, action: Action, from: &str, to: Option<&str>) -> Entry {
        Entry { session, time, action, from: from.into(), to: to.map(PathBuf::from), size: 10 }
    }

    fn journal() -> Journal {
        let mut j = Journal::detached(Path::new("j"));
        for e in [
            entry(1, 100, Action::Moved, r"C:\dl\Report.pdf", Some(r"C:\Docs\PDF\Report.pdf")),
            entry(1, 101, Action::Recycled, r"C:\dl\photo.jpg", None),
            entry(2, 200, Action::Copied, r"C:\dl\photo.jpg", Some(r"D:\Backup\photo.jpg")),
            entry(2, 201, Action::Deleted, r"C:\dl\old.zip", None),
            entry(3, 300, Action::FolderRemoved, r"C:\dl\empty.zip", None),
        ] {
            j.append(&e).unwrap();
        }
        j
    }

    fn froms(p: &HistoryPage) -> Vec<i64> {
        p.rows.iter().map(|r| r.id.time).collect()
    }

    #[test]
    fn filters() {
        let j = journal();
        let q = |q: HistoryQuery| froms(&query(&j, &q));
        let all = HistoryQuery::default;
        assert_eq!(q(all()), [300, 201, 200, 101, 100]);
        assert_eq!(q(HistoryQuery { text: " PHOTO ".into(), ..all() }), [200, 101]);
        assert_eq!(q(HistoryQuery { text: "backup".into(), ..all() }), [200], "the new path counts too");
        assert_eq!(q(HistoryQuery { actions: vec![Action::Moved, Action::Deleted], ..all() }), [201, 100]);
        assert_eq!(q(HistoryQuery { category: Some(Category::Images), ..all() }), [200, 101]);
        assert_eq!(q(HistoryQuery { category: Some(Category::Archives), ..all() }), [201], "folders have no type");
        assert_eq!(q(HistoryQuery { since: Some(101), until: Some(201), ..all() }), [200, 101]);
        assert_eq!(q(HistoryQuery { session: Some(1), ..all() }), [101, 100]);
    }

    #[test]
    fn pages() {
        let j = journal();
        let p = query(&j, &HistoryQuery { offset: 1, limit: 2, ..Default::default() });
        assert_eq!((p.total, froms(&p)), (5, vec![201, 200]));
        assert_eq!(query(&j, &HistoryQuery { offset: 9, ..Default::default() }).rows, []);
    }

    #[test]
    fn undone_entries_are_marked() {
        let mut j = journal();
        let first = j.entries()[0].clone();
        j.mark_restored(&first).unwrap();
        j.mark_undone(3).unwrap();
        let p = query(&j, &HistoryQuery::default());
        let states: Vec<(bool, bool)> = p.rows.iter().map(|r| (r.undone, r.can_undo)).collect();
        assert_eq!(states, [(true, false), (false, false), (false, true), (false, true), (true, false)]);
        assert_eq!(froms(&query(&j, &HistoryQuery { hide_undone: true, ..Default::default() })), [201, 200, 101]);
    }

    #[test]
    fn a_removal_that_was_interrupted_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal::load(&dir.path().join("j.jsonl")).unwrap();
        j.begin(&entry(1, 100, Action::Deleted, "a", None), 0).unwrap();
        j.begin(&entry(1, 101, Action::Recycled, "b", None), 0).unwrap();
        j.settle(&|_| crate::Seen::Gone).unwrap();
        j.append(&entry(1, 102, Action::Recycled, "c", None)).unwrap();
        let rows = query(&j, &HistoryQuery::default()).rows;
        let states: Vec<_> = rows.iter().map(|r| (r.id.time, r.unsure, r.can_undo)).collect();
        assert_eq!(states, [(102, false, true), (101, true, true), (100, true, false)]);
    }

    #[test]
    fn by_session() {
        let mut j = journal();
        let first = j.entries()[0].clone();
        j.mark_restored(&first).unwrap();
        let ids = |b: &Book| b.sessions.iter().map(|s| (s.summary.session, s.matches, s.rows.len())).collect::<Vec<_>>();
        let all = book(&j, &HistoryQuery::default(), 1);
        assert_eq!((ids(&all), all.session_count, all.total), (vec![(3, 1, 1), (2, 2, 1), (1, 2, 1)], 3, 5));
        assert_eq!(all.sessions[1].rows[0].id.time, 201, "newest first");
        assert_eq!(all.sessions[1].summary.copied, 1, "the summary is about the whole session");
        assert_eq!(all.sessions[2].from.as_deref(), Some(Path::new(r"C:\dl")));
        assert_eq!(all.sessions[2].to.as_deref(), Some(Path::new(r"C:\Docs\PDF")));
        let found = book(&j, &HistoryQuery { text: "photo".into(), offset: 1, limit: 1, ..Default::default() }, 9);
        assert_eq!((ids(&found), found.session_count, found.total), (vec![(1, 1, 1)], 2, 2));
        let undone = book(&j, &HistoryQuery { only_undone: true, ..Default::default() }, 9);
        assert_eq!(ids(&undone), [(1, 1, 1)]);
    }

    #[test]
    fn a_long_history_lists_the_newest_files_only() {
        let e = |s: u64| entry(s, s as i64, Action::Moved, r"C:\dl\a.pdf", Some(r"C:\Docs\a.pdf"));
        let mut j = Journal::detached(Path::new("j"));
        for s in 1..=BOOK_ROWS as u64 / 2 + 5 {
            for _ in 0..3 {
                j.append(&e(s)).unwrap();
            }
        }
        let b = book(&j, &HistoryQuery::default(), 2);
        let listed: Vec<usize> = b.sessions.iter().map(|s| s.rows.len()).collect();
        assert_eq!(listed.iter().sum::<usize>(), BOOK_ROWS);
        assert_eq!((listed[0], listed.last()), (2, Some(&0)));
        assert!(b.sessions.iter().all(|s| s.matches == 3));
    }

    #[test]
    fn the_folder_of_several_files() {
        let of = |l: &[&str]| one_folder(l.iter().map(PathBuf::from).collect::<Vec<_>>().iter());
        assert_eq!(of(&[r"C:\a\1", r"c:\A\2"]), Some(PathBuf::from(r"C:\a")));
        assert_eq!(of(&[r"C:\a\1", r"C:\b\2"]), None);
        assert_eq!(of(&[]), None);
    }

    #[test]
    fn what_keeps_a_file_from_going_back() {
        let j = journal();
        let rows = query(&j, &HistoryQuery::default()).rows;
        let row = |time: i64| rows.iter().find(|r| r.id.time == time).unwrap();
        let now = |time: i64, from: PathNow, to: PathNow| row(time).now(&mut |p| if p == row(time).from { from } else { to });
        use PathNow::*;
        // Moved: only the new place counts, the old one is free again.
        assert_eq!(now(100, Gone, File(10)), RowNow::Ok);
        assert_eq!(now(100, Gone, File(11)), RowNow::Changed);
        assert_eq!(now(100, Gone, Gone), RowNow::Gone);
        assert_eq!(now(100, NoDrive, File(10)), RowNow::NoDrive);
        assert_eq!(now(100, Gone, NoDrive), RowNow::NoDrive);
        assert_eq!(now(100, Unknown, Unknown), RowNow::Ok);
        // A copy goes only while the original is there.
        assert_eq!(now(200, File(10), File(10)), RowNow::Ok);
        assert_eq!(now(200, Gone, File(10)), RowNow::NoOriginal);
        // Removed: its old place is empty, as it should be.
        assert_eq!(now(101, Gone, Unknown), RowNow::Ok);
        assert_eq!(now(101, NoDrive, Unknown), RowNow::NoDrive);
        assert_eq!(now(201, NoDrive, Unknown), RowNow::Ok, "deleted for good, nothing to put back");
    }

    #[test]
    fn session_summaries() {
        let mut j = journal();
        let first = j.entries()[0].clone();
        j.mark_restored(&first).unwrap();
        let s = sessions(&j);
        assert_eq!(s.iter().map(|s| s.session).collect::<Vec<_>>(), [3, 2, 1]);
        assert_eq!((s[1].copied, s[1].removed, s[1].left, s[1].undone), (1, 1, 1, 0));
        assert_eq!((s[2].moved, s[2].removed, s[2].left, s[2].undone), (1, 1, 1, 1));
        assert_eq!((s[2].first, s[2].last, s[2].bytes), (100, 101, 20));
    }

    #[test]
    fn putting_back_picks_exactly_the_named_entries() {
        let mut j = journal();
        let refs: Vec<EntryRef> = query(&j, &HistoryQuery::default()).rows.into_iter().map(|r| r.id).collect();
        let times = |j: &Journal, r: &[EntryRef]| to_put_back(j, r).iter().map(|e| e.time).collect::<Vec<_>>();
        assert_eq!(times(&j, &refs), [300, 200, 101, 100], "not the one deleted for good");
        assert_eq!(times(&j, &refs[4..]), [100]);
        let e = j.entries()[0].clone();
        j.mark_restored(&e).unwrap();
        assert_eq!(times(&j, &refs[4..]), [0i64; 0], "never twice");
    }
}
