//! Content hashes of large files, remembered from one duplicate scan to the
//! next, so that a scheduled scan does not read every big file again.
//!
//! A hash is used only for a file with the same identity, size and last-write
//! time. It decides what the report shows; before a copy is removed, both files
//! are read and compared again.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::dupes::{hash_file, Hasher, PARTIAL_LEN};

/// Smaller files are read again: that costs little more than looking them up.
pub const MIN_REMEMBERED: u64 = 1024 * 1024;
/// Hashes no scan asked for in this time are forgotten.
const FORGET_AFTER: i64 = 100 * 86_400;

/// Which file it is, and in which state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    /// (volume serial, file index).
    pub key: (u64, u64),
    pub size: u64,
    /// Last-write time as exact as the file system has it, in any fixed unit.
    pub written: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Known {
    key: (u64, u64),
    size: u64,
    written: u64,
    /// 64 hex digits.
    hash: String,
    /// Last scan that asked for it, unix seconds.
    used: i64,
}

/// `hashes.json`. It holds no file names.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<Known>", into = "Vec<Known>")]
pub struct KnownHashes {
    files: HashMap<(u64, u64), Known>,
}

impl From<Vec<Known>> for KnownHashes {
    fn from(v: Vec<Known>) -> Self {
        KnownHashes { files: v.into_iter().map(|k| (k.key, k)).collect() }
    }
}

impl From<KnownHashes> for Vec<Known> {
    fn from(h: KnownHashes) -> Self {
        let mut v: Vec<Known> = h.files.into_values().collect();
        v.sort_by_key(|k| k.key);
        v
    }
}

impl KnownHashes {
    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The hash of the file in exactly this state, if it is known.
    pub fn get(&mut self, s: &FileStamp, now: i64) -> Option<[u8; 32]> {
        let k = self.files.get_mut(&s.key).filter(|k| k.size == s.size && k.written == s.written)?;
        let hash = blake3::Hash::from_hex(&k.hash).ok()?;
        k.used = now;
        Some(*hash.as_bytes())
    }

    pub fn put(&mut self, s: &FileStamp, hash: [u8; 32], now: i64) {
        let hash = blake3::Hash::from(hash).to_hex().to_string();
        self.files.insert(s.key, Known { key: s.key, size: s.size, written: s.written, hash, used: now });
    }

    /// Forget what no scan needed for a long time (deleted files, old drives).
    pub fn prune(&mut self, now: i64) {
        self.files.retain(|_, k| now - k.used < FORGET_AFTER);
    }
}

/// The [`Hasher`] of a scan: stops in the middle of a file when `cancel` is
/// set (the file then counts as unreadable), and remembers large files.
pub struct ScanHasher<'a> {
    pub cancel: &'a AtomicBool,
    /// State of a file on the disk now; `None` if it cannot be told.
    pub stamp: &'a dyn Fn(&Path) -> Option<FileStamp>,
    pub known: RefCell<KnownHashes>,
    /// Unix seconds.
    pub now: i64,
}

impl Hasher for ScanHasher<'_> {
    fn partial(&self, p: &Path) -> io::Result<[u8; 32]> {
        hash_file(p, PARTIAL_LEN, Some(self.cancel))
    }

    fn full(&self, p: &Path) -> io::Result<[u8; 32]> {
        let before = (self.stamp)(p).filter(|s| s.size >= MIN_REMEMBERED);
        if let Some(hash) = before.as_ref().and_then(|s| self.known.borrow_mut().get(s, self.now)) {
            return Ok(hash);
        }
        let hash = hash_file(p, u64::MAX, Some(self.cancel))?;
        // Written to while it was read: the hash belongs to neither state.
        if let Some(s) = before.filter(|s| (self.stamp)(p).as_ref() == Some(s)) {
            self.known.borrow_mut().put(&s, hash, self.now);
        }
        Ok(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;
    use std::sync::atomic::Ordering;

    fn stamp(size: u64, written: u64) -> FileStamp {
        FileStamp { key: (7, 42), size, written }
    }

    #[test]
    fn hash_is_used_only_for_the_same_state() {
        let mut h = KnownHashes::default();
        h.put(&stamp(10, 5), [9; 32], 100);
        assert_eq!(h.get(&stamp(10, 5), 200), Some([9; 32]));
        assert_eq!(h.get(&stamp(11, 5), 200), None);
        assert_eq!(h.get(&stamp(10, 6), 200), None);
        assert_eq!(h.get(&FileStamp { key: (7, 43), ..stamp(10, 5) }, 200), None);

        let text = serde_json::to_vec(&h).unwrap();
        assert_eq!(serde_json::from_slice::<KnownHashes>(&text).unwrap(), h);

        h.prune(200 + FORGET_AFTER - 1); // counted from the last use
        assert_eq!(h.len(), 1);
        h.prune(200 + FORGET_AFTER);
        assert!(h.is_empty());
    }

    #[test]
    fn second_scan_does_not_read_large_files_again() {
        let dir = tempfile::tempdir().unwrap();
        let (big, small) = (dir.path().join("big"), dir.path().join("small"));
        fs::write(&big, vec![1; MIN_REMEMBERED as usize]).unwrap();
        fs::write(&small, vec![1; MIN_REMEMBERED as usize - 1]).unwrap();
        let cancel = AtomicBool::new(false);
        let at = |p: &Path| {
            let size = fs::metadata(p).ok()?.len();
            Some(FileStamp { key: (1, u64::from(p.ends_with("big"))), size, written: 1 })
        };
        let first = ScanHasher { cancel: &cancel, stamp: &at, known: RefCell::default(), now: 1 };
        let hash = first.full(&big).unwrap();
        let small_hash = first.full(&small).unwrap();
        let known = first.known.into_inner();
        assert_eq!(known.len(), 1);

        // Same size and time, other bytes: shows that the file is not read.
        fs::write(&big, vec![2; MIN_REMEMBERED as usize]).unwrap();
        fs::write(&small, vec![2; MIN_REMEMBERED as usize - 1]).unwrap();
        let second = ScanHasher { cancel: &cancel, stamp: &at, known: RefCell::new(known.clone()), now: 2 };
        assert_eq!(second.full(&big).unwrap(), hash);
        assert_ne!(second.full(&small).unwrap(), small_hash);
        // Another write time: read.
        let later = |p: &Path| at(p).map(|s| FileStamp { written: 2, ..s });
        let third = ScanHasher { cancel: &cancel, stamp: &later, known: RefCell::new(known), now: 3 };
        assert_ne!(third.full(&big).unwrap(), hash);
    }

    #[test]
    fn file_changed_while_read_is_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("log");
        fs::write(&p, vec![1; MIN_REMEMBERED as usize]).unwrap();
        let cancel = AtomicBool::new(false);
        let calls = Cell::new(0);
        let at = |_: &Path| {
            calls.set(calls.get() + 1);
            Some(stamp(MIN_REMEMBERED, calls.get()))
        };
        let h = ScanHasher { cancel: &cancel, stamp: &at, known: RefCell::default(), now: 1 };
        h.full(&p).unwrap();
        assert!(h.known.borrow().is_empty());
        // Cancelled: no hash, and nothing remembered.
        cancel.store(true, Ordering::Relaxed);
        assert!(h.full(&p).is_err() && h.partial(&p).is_err());
        assert!(h.known.borrow().is_empty());
    }
}
