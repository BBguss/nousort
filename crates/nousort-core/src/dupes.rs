//! Duplicate detection: size grouping → partial hash → full hash (hash injected),
//! keeper choice, and the per-move "is this already in the destination?" check.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::tr;

/// Bytes hashed by [`Hasher::partial`].
pub const PARTIAL_LEN: u64 = 64 * 1024;

/// A file taking part in a duplicate scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: usize,
    pub path: PathBuf,
    pub size: u64,
    /// Last-write time, unix seconds.
    pub modified: i64,
    /// (volume serial, file index): equal keys are the same file (hard links).
    pub file_key: Option<(u64, u64)>,
}

/// Content hashing, injected so the pipeline is testable without files.
pub trait Hasher {
    /// Hash of the first [`PARTIAL_LEN`] bytes.
    fn partial(&self, p: &Path) -> io::Result<[u8; 32]>;
    /// Hash of the whole file.
    fn full(&self, p: &Path) -> io::Result<[u8; 32]>;
}

/// BLAKE3 over real files.
#[derive(Debug, Clone, Copy, Default)]
pub struct Blake3Hasher;

impl Hasher for Blake3Hasher {
    fn partial(&self, p: &Path) -> io::Result<[u8; 32]> {
        hash_file(p, PARTIAL_LEN, None)
    }

    fn full(&self, p: &Path) -> io::Result<[u8; 32]> {
        hash_file(p, u64::MAX, None)
    }
}

/// Bytes read at a time.
const READ_LEN: usize = 256 * 1024;

/// BLAKE3 of the first `limit` bytes. Once `cancel` is set it stops with an
/// error before the next read.
pub(crate) fn hash_file(p: &Path, limit: u64, cancel: Option<&AtomicBool>) -> io::Result<[u8; 32]> {
    let mut file = File::open(p)?.take(limit);
    let mut buf = vec![0; limit.min(READ_LEN as u64) as usize];
    let mut h = blake3::Hasher::new();
    loop {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(io::Error::other("cancelled"));
        }
        match file.read(&mut buf) {
            Ok(0) => return Ok(*h.finalize().as_bytes()),
            Ok(n) => h.update(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
    }
}

/// Split `items` by hash, keeping only buckets of two or more. Files whose hash
/// fails (gone, locked) drop out. `None` if cancelled.
fn split_by(
    items: Vec<Candidate>,
    hash: &dyn Fn(&Path) -> io::Result<[u8; 32]>,
    cancel: &AtomicBool,
) -> Option<Vec<Vec<Candidate>>> {
    let mut buckets: Vec<([u8; 32], Vec<Candidate>)> = Vec::new();
    for c in items {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(key) = hash(&c.path) else { continue };
        match buckets.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => v.push(c),
            None => buckets.push((key, vec![c])),
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return None; // the last file was not read to its end
    }
    Some(buckets.into_iter().map(|(_, v)| v).filter(|v| v.len() > 1).collect())
}

/// Keep only the first candidate of each `file_key` (hard links are one file).
fn collapse_links(items: Vec<Candidate>) -> Vec<Candidate> {
    let mut seen = std::collections::HashSet::new();
    items.into_iter().filter(|c| c.file_key.is_none_or(|k| seen.insert(k))).collect()
}

fn wasted(group: &[Candidate]) -> u64 {
    group.first().map_or(0, |c| c.size * (group.len() as u64 - 1))
}

/// Groups of byte-identical files, largest wasted space first. Empty files are
/// ignored. Returns no groups if `cancel` becomes set. `progress(done, total)`
/// counts candidates that shared a size with another file.
pub fn find_groups(
    cands: Vec<Candidate>,
    h: &dyn Hasher,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, usize),
) -> Vec<Vec<Candidate>> {
    let mut by_size: BTreeMap<u64, Vec<Candidate>> = BTreeMap::new();
    for c in cands.into_iter().filter(|c| c.size > 0) {
        by_size.entry(c.size).or_default().push(c);
    }
    let buckets: Vec<Vec<Candidate>> =
        by_size.into_values().map(collapse_links).filter(|b| b.len() > 1).collect();
    let total: usize = buckets.iter().map(Vec::len).sum();
    let mut done = 0;
    progress(done, total);

    let partial = |p: &Path| h.partial(p);
    let full = |p: &Path| h.full(p);
    let mut groups = Vec::new();
    for bucket in buckets {
        let n = bucket.len();
        let Some(same_start) = split_by(bucket, &partial, cancel) else { return Vec::new() };
        for g in same_start {
            // Always confirm with a full hash of the file as it is now, even for
            // small files: one may have changed since the walk took its size.
            let Some(same) = split_by(g, &full, cancel) else { return Vec::new() };
            groups.extend(same);
        }
        done += n;
        progress(done, total);
    }
    groups.sort_by(|a, b| wasted(b).cmp(&wasted(a)).then_with(|| a[0].path.cmp(&b[0].path)));
    groups
}

/// Which copy of a duplicate group to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeepPolicy {
    /// The copy inside a rule destination (newest of those), else the newest.
    #[default]
    SortedCopy,
    Newest,
    Oldest,
}

fn newest_of<'a>(it: impl Iterator<Item = (usize, &'a Candidate)>) -> Option<usize> {
    // First of the newest on ties.
    it.fold(None, |best: Option<(usize, i64)>, (i, c)| match best {
        Some((_, m)) if m >= c.modified => best,
        _ => Some((i, c.modified)),
    })
    .map(|(i, _)| i)
}

/// Index in `group` of the copy to keep.
pub fn pick_keeper(group: &[Candidate], policy: KeepPolicy, in_destination: &dyn Fn(&Path) -> bool) -> usize {
    let all = || group.iter().enumerate();
    let pick = match policy {
        KeepPolicy::SortedCopy => newest_of(all().filter(|(_, c)| in_destination(&c.path))).or_else(|| newest_of(all())),
        KeepPolicy::Newest => newest_of(all()),
        KeepPolicy::Oldest => all()
            .fold(None, |best: Option<(usize, i64)>, (i, c)| match best {
                Some((_, m)) if m <= c.modified => best,
                _ => Some((i, c.modified)),
            })
            .map(|(i, _)| i),
    };
    pick.unwrap_or(0)
}

/// Is there one file or are there two behind two paths? Equal content does not
/// tell: a link leads to the very same file, which is then "identical" to itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copies {
    Separate,
    SameFile,
    /// One of them could not be looked at.
    Unknown,
}

impl Copies {
    /// From the [`Candidate::file_key`] of both.
    pub fn of(a: Option<(u64, u64)>, b: Option<(u64, u64)>) -> Copies {
        match (a, b) {
            (Some(a), Some(b)) if a == b => Copies::SameFile,
            (Some(_), Some(_)) => Copies::Separate,
            _ => Copies::Unknown,
        }
    }

    /// Why neither may be removed as a copy of the other, if so.
    pub fn problem(self) -> Option<String> {
        match self {
            Copies::Separate => None,
            Copies::SameFile => Some(tr!("Same file as the kept copy", "File yang sama dengan salinan yang disimpan")),
            Copies::Unknown => {
                Some(tr!("Could not check that this is a separate copy", "Tidak dapat memastikan ini salinan terpisah"))
            }
        }
    }
}

/// The first file of `same_size_in_dest` with exactly the content of `incoming`.
/// Destination files that cannot be read are passed over; an unreadable
/// `incoming` is an error.
pub fn is_duplicate_in_dir(
    incoming: &Path,
    size: u64,
    same_size_in_dest: &[PathBuf],
    h: &dyn Hasher,
) -> io::Result<Option<PathBuf>> {
    let mut in_partial = None;
    let mut in_full = None;
    for d in same_size_in_dest.iter().filter(|d| d.as_path() != incoming) {
        if size > PARTIAL_LEN {
            let Ok(p) = h.partial(d) else { continue };
            let ip = match in_partial {
                Some(x) => x,
                None => *in_partial.insert(h.partial(incoming)?),
            };
            if p != ip {
                continue;
            }
        }
        let Ok(f) = h.full(d) else { continue };
        let inf = match in_full {
            Some(x) => x,
            None => *in_full.insert(h.full(incoming)?),
        };
        if f == inf {
            return Ok(Some(d.clone()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    /// Hashes looked up by path: (partial, full) seeds.
    #[derive(Default)]
    struct Fake {
        map: HashMap<PathBuf, (u8, u8)>,
        calls: Cell<usize>,
        on_call: RefCell<Option<Box<dyn Fn()>>>,
    }

    impl Fake {
        fn with(items: &[(&str, u8, u8)]) -> Fake {
            Fake { map: items.iter().map(|(p, a, b)| (PathBuf::from(p), (*a, *b))).collect(), ..Fake::default() }
        }
        fn get(&self, p: &Path, full: bool) -> io::Result<[u8; 32]> {
            self.calls.set(self.calls.get() + 1);
            if let Some(f) = self.on_call.borrow().as_ref() {
                f();
            }
            let (a, b) = self.map.get(p).copied().ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            Ok([if full { b } else { a }; 32])
        }
    }

    impl Hasher for Fake {
        fn partial(&self, p: &Path) -> io::Result<[u8; 32]> {
            self.get(p, false)
        }
        fn full(&self, p: &Path) -> io::Result<[u8; 32]> {
            self.get(p, true)
        }
    }

    fn cand(id: usize, path: &str, size: u64, modified: i64) -> Candidate {
        Candidate { id, path: PathBuf::from(path), size, modified, file_key: None }
    }

    fn ids(groups: &[Vec<Candidate>]) -> Vec<Vec<usize>> {
        groups.iter().map(|g| g.iter().map(|c| c.id).collect()).collect()
    }

    fn run(cands: Vec<Candidate>, h: &dyn Hasher) -> Vec<Vec<Candidate>> {
        find_groups(cands, h, &AtomicBool::new(false), &|_, _| {})
    }

    #[test]
    fn groups_found_and_sorted() {
        let h = Fake::with(&[("a", 1, 1), ("b", 1, 1), ("c", 1, 1), ("d", 2, 2), ("e", 2, 2), ("f", 3, 3), ("g", 4, 4)]);
        let cands = vec![
            cand(0, "d", 100, 0),
            cand(1, "a", 100, 0),
            cand(2, "f", 100, 0),
            cand(3, "e", 100, 0),
            cand(4, "b", 100, 0),
            cand(5, "c", 100, 0),
            cand(6, "g", 999, 0), // unique size: never hashed
        ];
        let seen = RefCell::new(Vec::new());
        let groups = find_groups(cands, &h, &AtomicBool::new(false), &|d, t| seen.borrow_mut().push((d, t)));
        assert_eq!(ids(&groups), vec![vec![1, 4, 5], vec![0, 3]]);
        // 6 partial hashes (unique size never hashed) + 5 full hashes (the unique `f` drops out).
        assert_eq!(h.calls.get(), 11);
        assert_eq!(seen.borrow().last(), Some(&(6, 6)));
    }

    #[test]
    fn sorted_by_wasted_bytes() {
        let h = Fake::with(&[("s1", 1, 1), ("s2", 1, 1), ("s3", 1, 1), ("b1", 2, 2), ("b2", 2, 2)]);
        let cands = vec![cand(0, "s1", 10, 0), cand(1, "s2", 10, 0), cand(2, "s3", 10, 0), cand(3, "b1", 50, 0), cand(4, "b2", 50, 0)];
        // 50 wasted beats 2 × 10 = 20 wasted.
        assert_eq!(ids(&run(cands, &h)), vec![vec![3, 4], vec![0, 1, 2]]);
    }

    #[test]
    fn hardlinks_not_duplicates() {
        let h = Fake::with(&[("a", 1, 1), ("a-link", 1, 1), ("b", 1, 1)]);
        let mut a = cand(0, "a", 100, 0);
        let mut link = cand(1, "a-link", 100, 0);
        a.file_key = Some((7, 42));
        link.file_key = Some((7, 42));
        assert!(run(vec![a.clone(), link.clone()], &h).is_empty());
        assert_eq!(ids(&run(vec![a, link, cand(2, "b", 100, 0)], &h)), vec![vec![0, 2]]);
    }

    #[test]
    fn partial_collision_resolved_by_full() {
        let big = PARTIAL_LEN * 4;
        let h = Fake::with(&[("a", 1, 1), ("b", 1, 2), ("c", 1, 1)]);
        let groups = run(vec![cand(0, "a", big, 0), cand(1, "b", big, 0), cand(2, "c", big, 0)], &h);
        assert_eq!(ids(&groups), vec![vec![0, 2]]);
    }

    #[test]
    fn small_files_also_confirmed_by_full_hash() {
        // Same first 64 KiB but a file grew after the walk: full hash differs.
        let h = Fake::with(&[("a", 1, 1), ("b", 1, 2)]);
        assert!(run(vec![cand(0, "a", 100, 0), cand(1, "b", 100, 0)], &h).is_empty());
    }

    #[test]
    fn unreadable_file_drops_out() {
        let h = Fake::with(&[("a", 1, 1), ("b", 1, 1)]);
        let groups = run(vec![cand(0, "a", 100, 0), cand(1, "gone", 100, 0), cand(2, "b", 100, 0)], &h);
        assert_eq!(ids(&groups), vec![vec![0, 2]]);
    }

    #[test]
    fn cancel_stops_early() {
        let cancel = std::rc::Rc::new(AtomicBool::new(false));
        let h = Fake::with(&[("a", 1, 1), ("b", 1, 1), ("c", 2, 2), ("d", 2, 2)]);
        let flag = cancel.clone();
        *h.on_call.borrow_mut() = Some(Box::new(move || flag.store(true, Ordering::Relaxed)));
        let cands = vec![cand(0, "a", 10, 0), cand(1, "b", 10, 0), cand(2, "c", 20, 0), cand(3, "d", 20, 0)];
        let groups = find_groups(cands, &h, &cancel, &|_, _| {});
        assert!(groups.is_empty());
        assert_eq!(h.calls.get(), 1);
    }

    #[test]
    fn keeper_prefers_sorted_copy() {
        let group = vec![
            cand(0, r"C:\dl\a.jpg", 10, 300),
            cand(1, r"C:\Pictures\a.jpg", 10, 100),
            cand(2, r"C:\Pictures\b.jpg", 10, 200),
            cand(3, r"C:\dl\c.jpg", 10, 50),
        ];
        let in_dest = |p: &Path| p.to_string_lossy().starts_with(r"C:\Pictures");
        assert_eq!(pick_keeper(&group, KeepPolicy::SortedCopy, &in_dest), 2);
        assert_eq!(pick_keeper(&group, KeepPolicy::SortedCopy, &|_| false), 0);
        assert_eq!(pick_keeper(&group, KeepPolicy::Newest, &in_dest), 0);
        assert_eq!(pick_keeper(&group, KeepPolicy::Oldest, &in_dest), 3);
    }

    #[test]
    fn only_two_files_known_to_be_two_are_copies() {
        let (a, b) = (Some((7, 42)), Some((7, 43)));
        assert_eq!(Copies::of(a, b), Copies::Separate);
        assert_eq!(Copies::of(a, Some((8, 42))), Copies::Separate, "another drive");
        assert_eq!(Copies::of(a, a), Copies::SameFile);
        for (x, y) in [(a, None), (None, b), (None, None)] {
            assert_eq!(Copies::of(x, y), Copies::Unknown);
        }
        assert!(Copies::Separate.problem().is_none());
        assert!(Copies::SameFile.problem().is_some() && Copies::Unknown.problem().is_some());
    }

    #[test]
    fn duplicate_in_dir_with_fake() {
        let h = Fake::with(&[("in", 1, 1), ("x", 1, 2), ("y", 1, 1)]);
        let dest = vec![PathBuf::from("gone"), PathBuf::from("x"), PathBuf::from("y")];
        assert_eq!(is_duplicate_in_dir(Path::new("in"), 10, &dest, &h).unwrap(), Some(PathBuf::from("y")));
        assert_eq!(is_duplicate_in_dir(Path::new("in"), 10, &dest[..2], &h).unwrap(), None);
        assert!(is_duplicate_in_dir(Path::new("missing"), 10, &dest[1..], &h).is_err());
    }

    #[test]
    fn blake3_real_files() {
        let dir = tempfile::tempdir().unwrap();
        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut other = body.clone();
        *other.last_mut().unwrap() ^= 1; // same first 64 KiB, different tail
        let (a, b, c) = (dir.path().join("a.bin"), dir.path().join("b.bin"), dir.path().join("c.bin"));
        std::fs::write(&a, &body).unwrap();
        std::fs::write(&b, &body).unwrap();
        std::fs::write(&c, &other).unwrap();

        let h = Blake3Hasher;
        assert_eq!(h.full(&a).unwrap(), h.full(&b).unwrap());
        assert_eq!(h.full(&a).unwrap(), *blake3::hash(&body).as_bytes());
        assert_eq!(h.partial(&a).unwrap(), *blake3::hash(&body[..PARTIAL_LEN as usize]).as_bytes());
        assert_eq!(h.partial(&a).unwrap(), h.partial(&c).unwrap());
        assert_ne!(h.full(&a).unwrap(), h.full(&c).unwrap());

        let size = body.len() as u64;
        assert_eq!(is_duplicate_in_dir(&a, size, &[c.clone(), b.clone()], &h).unwrap(), Some(b.clone()));
        assert_eq!(is_duplicate_in_dir(&a, size, &[a.clone(), c.clone()], &h).unwrap(), None);

        let mk = |id, p: &Path| Candidate { id, path: p.to_path_buf(), size, modified: 0, file_key: None };
        let groups = run(vec![mk(0, &a), mk(1, &b), mk(2, &c)], &h);
        assert_eq!(ids(&groups), vec![vec![0, 1]]);
    }
}
