//! Files the user wants left where they are (`kept.json`): put back by an
//! undo, or kept / skipped in Review. Each entry holds the file's size and
//! write time when it was kept; a file that changes since qualifies again.
//! An entry stays as long as its file is there and unchanged; one whose file is
//! gone is forgotten after [`KEPT_DAYS`] days.
//!
//! A long list is not written at every change, but what was kept must not be
//! sorted again when nousort is killed: it goes to the end of a small file next
//! to it (`kept.json.new`, a line for each entry) at once, until the list is
//! written the next time.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::statefile;

/// How long a file that is gone is remembered (it may come back as it was).
pub const KEPT_DAYS: i64 = 30;
const DAY: i64 = 86_400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptEntry {
    /// Canonical path.
    pub path: PathBuf,
    pub size: u64,
    /// Last-write time, unix seconds.
    pub modified: i64,
    /// When it was kept, unix seconds.
    pub at: i64,
}

/// What is at a kept path now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    File { size: u64, modified: i64 },
    Gone,
    /// Cannot tell: the drive is missing, or no access.
    Unknown,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct KeptFile {
    items: Vec<KeptEntry>,
}

/// The kept set, keyed by the case-folded path (Windows names ignore case).
#[derive(Debug, Clone, Default)]
pub struct KeptSet {
    items: HashMap<String, KeptEntry>,
    /// Kept since the last write, and in neither file yet.
    news: Vec<KeptEntry>,
    /// All that is in the small file is in `items` too. Before that it is never
    /// deleted.
    news_read: bool,
}

impl PartialEq for KeptSet {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
    }
}

fn key(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

impl KeptSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Keep `path` with its current size and write time.
    pub fn insert(&mut self, path: &Path, size: u64, modified: i64, now: i64) {
        let entry = KeptEntry { path: path.to_path_buf(), size, modified, at: now };
        self.news.push(entry.clone());
        self.items.insert(key(path), entry);
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        self.items.remove(&key(path)).is_some()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.items.contains_key(&key(path))
    }

    /// Is `path` kept with exactly this size and write time? An entry whose
    /// fingerprint no longer matches is dropped (`changed` is set): the file
    /// was changed and is looked at again.
    pub fn check(&mut self, path: &Path, size: u64, modified: i64, changed: &mut bool) -> bool {
        let k = key(path);
        match self.items.get(&k) {
            Some(e) if e.size == size && e.modified == modified => true,
            Some(_) => {
                self.items.remove(&k);
                *changed = true;
                false
            }
            None => false,
        }
    }

    /// Forget entries kept more than [`KEPT_DAYS`] days ago whose file is gone
    /// or was changed (`look` says what is there now). A file that is still
    /// there as it was stays kept, however long ago that was. Returns whether
    /// any entry went.
    pub fn expire(&mut self, now: i64, look: &dyn Fn(&Path) -> Seen) -> bool {
        let before = self.items.len();
        self.items.retain(|_, e| {
            now - e.at <= KEPT_DAYS * DAY
                || match look(&e.path) {
                    Seen::File { size, modified } => size == e.size && modified == e.modified,
                    Seen::Gone => false,
                    Seen::Unknown => true,
                }
        });
        self.items.len() != before
    }

    /// Read `kept.json`; a missing file is an empty set. A corrupt one is set
    /// aside like `review.json` ([`crate::ReviewQueue::load`]) and its new path
    /// returned.
    pub fn load(path: &Path) -> io::Result<(KeptSet, Option<PathBuf>)> {
        let (file, bad) = statefile::load_json::<KeptFile>(path)?;
        Ok((KeptSet::from(file.unwrap_or_default(), path), bad))
    }

    fn from(file: KeptFile, path: &Path) -> KeptSet {
        let items = file.items.into_iter().map(|e| (key(&e.path), e)).collect();
        let mut set = KeptSet { items, ..KeptSet::default() };
        let _ = set.read_news(path); // else with the next save
        set
    }

    /// Add what is in the small file. Usually that is newer than the list; not if
    /// it could not be deleted after the last write.
    fn read_news(&mut self, path: &Path) -> io::Result<()> {
        let news = statefile::read(&Self::news_file(path))?.unwrap_or_default();
        for e in news.split(|&b| b == b'\n').filter_map(|line| serde_json::from_slice::<KeptEntry>(line).ok()) {
            if self.items.get(&key(&e.path)).is_none_or(|old| e.at >= old.at) {
                self.items.insert(key(&e.path), e);
            }
        }
        self.news_read = true;
        Ok(())
    }

    /// What `kept.json` holds, for looking only: a file that cannot be read
    /// is left as it is and counts as empty.
    pub fn read_only(path: &Path) -> KeptSet {
        KeptSet::from(statefile::peek_json(path).unwrap_or_default(), path)
    }

    /// Where [`KeptSet::save_news`] writes to, next to the list at `path`.
    pub fn news_file(path: &Path) -> PathBuf {
        statefile::sibling(path, ".new")
    }

    /// Write `kept.json` atomically (temp file + rename). It is an error too when
    /// the small file cannot be read, so that this is tried again: it stays then.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        let read = if self.news_read { Ok(()) } else { self.read_news(path) };
        let mut items: Vec<KeptEntry> = self.items.values().cloned().collect();
        items.sort_by(|a, b| a.path.cmp(&b.path));
        statefile::write_atomic(path, &serde_json::to_vec_pretty(&KeptFile { items }).map_err(io::Error::other)?)?;
        self.news.clear();
        let news = Self::news_file(path);
        read.map_err(|e| io::Error::new(e.kind(), format!("{} cannot be read: {e}", news.display())))?;
        let _ = fs::remove_file(news);
        Ok(())
    }

    /// Is something kept that is in no file yet?
    pub fn has_news(&self) -> bool {
        !self.news.is_empty()
    }

    /// Write down what was kept since the last write, and nothing else: quick,
    /// however long the list at `path` is.
    pub fn save_news(&mut self, path: &Path) -> io::Result<()> {
        if self.news.is_empty() {
            return Ok(());
        }
        // The last write may have been cut short: a new line costs only that one.
        let mut lines = vec![b'\n'];
        for e in &self.news {
            serde_json::to_writer(&mut lines, e).map_err(io::Error::other)?;
            lines.push(b'\n');
        }
        statefile::append(&Self::news_file(path), &lines, true)?;
        self.news.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_matches_fingerprint_and_ignores_case() {
        let mut k = KeptSet::new();
        k.insert(Path::new(r"C:\dl\A.txt"), 5, 100, 1_000);
        let mut changed = false;
        assert!(k.check(Path::new(r"c:\DL\a.txt"), 5, 100, &mut changed));
        assert!(!changed);
        // Changed since: no longer kept.
        assert!(!k.check(Path::new(r"C:\dl\A.txt"), 6, 100, &mut changed));
        assert!(changed);
        assert!(k.is_empty());
    }

    #[test]
    fn unchanged_files_stay_kept_for_good() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nousort").join("kept.json");
        assert_eq!(KeptSet::load(&path).unwrap(), (KeptSet::new(), None));
        let mut k = KeptSet::new();
        for name in ["same", "changed", "gone", "unplugged"] {
            k.insert(Path::new(name), 1, 1, 0);
        }
        k.insert(Path::new("gone-lately"), 2, 2, 29 * DAY);
        k.save(&path).unwrap();
        let (mut loaded, bad) = KeptSet::load(&path).unwrap();
        assert_eq!((&loaded, bad), (&k, None));
        let look = |p: &Path| match p.to_str().unwrap() {
            "same" => Seen::File { size: 1, modified: 1 },
            "changed" => Seen::File { size: 1, modified: 9 },
            "unplugged" => Seen::Unknown,
            _ => Seen::Gone,
        };
        // Nothing is looked at, let alone dropped, within the first 30 days.
        assert!(!loaded.expire(30 * DAY, &|_| panic!("too early")));
        assert!(loaded.expire(31 * DAY, &look));
        assert!(!loaded.expire(400 * DAY, &|p| if p == Path::new("gone-lately") { Seen::Unknown } else { look(p) }));
        let left: Vec<&str> = ["same", "changed", "gone", "unplugged", "gone-lately"]
            .into_iter()
            .filter(|n| loaded.contains(Path::new(n)))
            .collect();
        assert_eq!(left, ["same", "unplugged", "gone-lately"]);
    }

    #[test]
    fn what_was_kept_last_is_there_after_a_kill() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kept.json");
        let mut k = KeptSet::new();
        for i in 0..20_000 {
            k.insert(Path::new(&format!(r"C:\dl\{i}.txt")), 1, 1, 100);
        }
        k.save(&path).unwrap();
        assert!(!k.has_news());
        // The long list is not written again, and nousort is killed.
        for (name, at) in [("a", 200), ("b", 201), ("a", 202)] {
            k.insert(Path::new(name), 5, at, at);
            k.save_news(&path).unwrap();
        }
        let news = KeptSet::news_file(&path);
        assert!(fs::metadata(&news).unwrap().len() < 1_000);
        for mut now in [KeptSet::read_only(&path), KeptSet::load(&path).unwrap().0] {
            assert_eq!(now, k);
            assert!(now.check(Path::new("A"), 5, 202, &mut false), "the last one counts");
        }
        // Once the list is written the small file goes.
        k.save(&path).unwrap();
        assert!(!news.exists());
        assert_eq!(KeptSet::load(&path).unwrap(), (k, None));
    }

    #[test]
    fn a_damaged_line_costs_itself_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kept.json");
        let mut k = KeptSet::new();
        k.insert(Path::new("a"), 5, 1, 100);
        k.save_news(&path).unwrap();
        let news = KeptSet::news_file(&path);
        let cut = [&fs::read(&news).unwrap()[..], br#"{"path":"b","si"#].concat();
        fs::write(&news, cut).unwrap();
        k.insert(Path::new("c"), 5, 1, 100);
        k.save_news(&path).unwrap();
        assert_eq!(KeptSet::load(&path).unwrap(), (k.clone(), None), "there is no list at all yet");
        // Left over although the list was written since: the newer entry counts.
        let old = fs::read(&news).unwrap();
        k.insert(Path::new("a"), 6, 2, 300);
        k.save(&path).unwrap();
        fs::write(&news, old).unwrap();
        assert_eq!(KeptSet::load(&path).unwrap(), (k, None));
    }

    /// Another program holds the small file, so what is in it is not known yet.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_cannot_be_read_now_is_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kept.json");
        let news = KeptSet::news_file(&path);
        let mut k = KeptSet::new();
        k.insert(Path::new("list"), 5, 1, 100);
        k.save(&path).unwrap();
        k.insert(Path::new("a"), 5, 1, 100);
        k.insert(Path::new("b"), 5, 1, 100);
        k.save_news(&path).unwrap();
        let bytes = fs::read(&news).unwrap();
        // A link to a folder: reading fails, deleting would work.
        let hold = || {
            fs::remove_file(&news).unwrap();
            std::os::unix::fs::symlink(dir.path(), &news).unwrap();
        };
        // The list itself may be impossible to read as well.
        for list_too in [false, true] {
            hold();
            let mut now = if list_too { KeptSet::new() } else { KeptSet::load(&path).unwrap().0 };
            assert!(!now.contains(Path::new("a")));
            now.insert(Path::new("b"), 6, 2, 200);
            let saved = now.save(&path);
            assert!(fs::symlink_metadata(&news).is_ok(), "it stays");
            assert!(saved.is_err(), "so that it is tried again");
            assert!(KeptSet::load(&path).unwrap().0.contains(Path::new("b")), "the list is written anyway");
            // The next save finds it readable.
            fs::remove_file(&news).unwrap();
            fs::write(&news, &bytes).unwrap();
            now.save(&path).unwrap();
            assert!(!news.exists());
            for mut all in [KeptSet::load(&path).unwrap().0, now] {
                assert!(all.check(Path::new("a"), 5, 1, &mut false));
                assert!(all.check(Path::new("b"), 6, 2, &mut false), "the later one counts");
            }
            fs::write(&news, &bytes).unwrap();
        }
    }

    #[test]
    fn corrupt_file_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kept.json");
        fs::write(&path, "{ nope").unwrap();
        let (k, bad) = KeptSet::load(&path).unwrap();
        assert!(k.is_empty());
        assert_eq!(fs::read_to_string(bad.unwrap()).unwrap(), "{ nope");
        assert!(!path.exists());
    }

    #[test]
    fn kept_file_of_0_1_0_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kept.json");
        fs::write(&path, r#"{ "items": [ { "path": "C:\\dl\\a.txt", "size": 5, "modified": 100, "at": 1000 } ] }"#).unwrap();
        let (mut k, bad) = KeptSet::load(&path).unwrap();
        assert_eq!(bad, None);
        assert!(k.check(Path::new(r"C:\dl\A.txt"), 5, 100, &mut false));
    }
}
