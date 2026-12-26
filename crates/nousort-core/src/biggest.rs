//! The largest files of a folder tree, without keeping the whole tree in memory.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::PathBuf;

use serde::Serialize;

use crate::classify::{self, Category};

/// Ordered by size, then path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct BigFile {
    pub size: u64,
    pub path: PathBuf,
    /// Last-write time, unix seconds.
    pub modified: i64,
}

impl BigFile {
    pub fn category(&self) -> Option<Category> {
        let t = self.path.to_string_lossy();
        classify::extension(t.rsplit(['\\', '/']).next().unwrap_or_default()).and_then(Category::of_ext)
    }
}

/// Keeps the `limit` largest files it is shown.
#[derive(Debug, Clone)]
pub struct Biggest {
    limit: usize,
    min_size: u64,
    category: Option<Category>,
    kept: BinaryHeap<Reverse<BigFile>>,
    /// Files at or over the smallest size, and their bytes.
    pub count: usize,
    pub bytes: u64,
}

impl Biggest {
    pub fn new(limit: usize, min_size: u64, category: Option<Category>) -> Biggest {
        Biggest { limit, min_size, category, kept: BinaryHeap::new(), count: 0, bytes: 0 }
    }

    pub fn push(&mut self, f: BigFile) {
        if f.size < self.min_size || (self.category.is_some() && f.category() != self.category) {
            return;
        }
        self.count += 1;
        self.bytes += f.size;
        self.kept.push(Reverse(f));
        if self.kept.len() > self.limit {
            self.kept.pop();
        }
    }

    /// Largest first.
    pub fn into_files(self) -> Vec<BigFile> {
        self.kept.into_sorted_vec().into_iter().map(|Reverse(f)| f).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(name: &str, size: u64) -> BigFile {
        BigFile { size, path: name.into(), modified: 0 }
    }

    #[test]
    fn keeps_the_largest() {
        let mut b = Biggest::new(3, 10, None);
        for (i, size) in [50, 9, 10, 70, 20, 60, 5].into_iter().enumerate() {
            b.push(f(&format!("{i}.zip"), size));
        }
        assert_eq!((b.count, b.bytes), (5, 210));
        assert_eq!(b.into_files().iter().map(|f| f.size).collect::<Vec<_>>(), [70, 60, 50]);
        let mut none = Biggest::new(0, 0, None);
        none.push(f("a", 1));
        assert!(none.into_files().is_empty());
    }

    #[test]
    fn one_type_only() {
        let mut b = Biggest::new(9, 0, Some(Category::Videos));
        for name in [r"C:\v.mp4\notes.txt", r"C:\x\film.MKV", "a.mp4", "b.zip"] {
            b.push(f(name, 1));
        }
        assert_eq!(b.count, 2);
    }
}
