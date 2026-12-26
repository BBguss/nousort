//! What copy rules already copied (`copied.json`), so a file that stays in a
//! watched folder is not copied again after a restart or a settings change.
//! A file that changes, or a rule with another destination, copies again.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::kept::Seen;
use crate::statefile;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopiedEntry {
    /// The original.
    pub path: PathBuf,
    pub size: u64,
    /// Last-write time of the original, unix seconds.
    pub modified: i64,
    /// The folder the copy went to.
    pub dest: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CopiedFile {
    items: Vec<CopiedEntry>,
}

/// Keyed by original and destination, ignoring case.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopiedSet {
    items: BTreeMap<(String, String), CopiedEntry>,
}

fn key(path: &Path, dest: &Path) -> (String, String) {
    let fold = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    (fold(path), fold(dest))
}

impl CopiedSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn insert(&mut self, path: &Path, size: u64, modified: i64, dest: &Path) {
        let e = CopiedEntry { path: path.to_path_buf(), size, modified, dest: dest.to_path_buf() };
        self.items.insert(key(path, dest), e);
    }

    /// Was this version of the file already copied to `dest`?
    pub fn has(&self, path: &Path, size: u64, modified: i64, dest: &Path) -> bool {
        self.items.get(&key(path, dest)).is_some_and(|e| e.size == size && e.modified == modified)
    }

    /// Forget files that are gone or were changed (`look` says what is there
    /// now); one that cannot be looked at stays. Returns whether any went.
    pub fn prune(&mut self, look: &dyn Fn(&Path) -> Seen) -> bool {
        let before = self.items.len();
        self.items.retain(|_, e| match look(&e.path) {
            Seen::File { size, modified } => size == e.size && modified == e.modified,
            Seen::Gone => false,
            Seen::Unknown => true,
        });
        self.items.len() != before
    }

    /// Read `copied.json`; a missing file is an empty set, a damaged one is
    /// set aside and its new path returned.
    pub fn load(path: &Path) -> io::Result<(CopiedSet, Option<PathBuf>)> {
        let (file, bad) = statefile::load_json::<CopiedFile>(path)?;
        Ok((CopiedSet::from(file.unwrap_or_default()), bad))
    }

    /// The list as it is on the disk now; empty if it cannot be read.
    pub fn read_only(path: &Path) -> CopiedSet {
        CopiedSet::from(statefile::peek_json::<CopiedFile>(path).unwrap_or_default())
    }

    fn from(file: CopiedFile) -> CopiedSet {
        CopiedSet { items: file.items.into_iter().map(|e| (key(&e.path, &e.dest), e)).collect() }
    }

    /// Write `copied.json` atomically.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let file = CopiedFile { items: self.items.values().cloned().collect() };
        statefile::write_atomic(path, &serde_json::to_vec_pretty(&file).map_err(io::Error::other)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn once_per_version_and_destination() {
        let mut c = CopiedSet::new();
        let (a, d) = (Path::new(r"C:\dl\A.pdf"), Path::new(r"D:\Backup"));
        assert!(!c.has(a, 5, 100, d));
        c.insert(a, 5, 100, d);
        assert!(c.has(Path::new(r"c:\DL\a.PDF"), 5, 100, Path::new(r"d:\backup\")));
        assert!(!c.has(a, 6, 100, d) && !c.has(a, 5, 101, d), "a changed file is copied again");
        assert!(!c.has(a, 5, 100, Path::new(r"D:\Other")), "another destination too");
    }

    #[test]
    fn saved_pruned_and_never_lost() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copied.json");
        assert_eq!(CopiedSet::load(&path).unwrap(), (CopiedSet::new(), None));
        let mut c = CopiedSet::new();
        for (name, size) in [("same", 1), ("changed", 2), ("gone", 3), ("away", 4)] {
            c.insert(Path::new(name), size, 9, Path::new("d"));
        }
        c.save(&path).unwrap();
        let (mut c2, _) = CopiedSet::load(&path).unwrap();
        assert_eq!(c2, c);
        let look = |p: &Path| match p.to_str().unwrap() {
            "same" => Seen::File { size: 1, modified: 9 },
            "changed" => Seen::File { size: 7, modified: 9 },
            "gone" => Seen::Gone,
            _ => Seen::Unknown,
        };
        assert!(c2.prune(&look));
        assert_eq!(c2.len(), 2);
        assert!(!c2.prune(&look));
        std::fs::write(&path, "{").unwrap();
        let (empty, bad) = CopiedSet::load(&path).unwrap();
        assert!(empty.is_empty() && bad.unwrap().exists());
    }
}
