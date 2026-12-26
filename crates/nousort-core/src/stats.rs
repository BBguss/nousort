//! What nousort did, by day and file type (`stats.json`, about a year).
//!
//! The undo journal is the source: days it still holds are counted again from
//! it, so an undone action is taken off again. Before the journal drops old
//! entries, the days it is about to lose are fixed here ([`Stats::freeze`]).

use std::collections::BTreeMap;
use std::io;
use std::ops::AddAssign;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::calendar::{date_of, DateTime};
use crate::classify::{self, Category};
use crate::journal::{Action, Journal};
use crate::statefile;

/// How many days are kept.
pub const KEEP_DAYS: i64 = 400;
/// The type of files no category covers.
pub const OTHER: &str = "other";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counts {
    pub moved: u32,
    pub copied: u32,
    /// Duplicates and old files removed.
    pub removed: u32,
    /// Bytes of what was removed.
    pub freed: u64,
}

impl Counts {
    pub fn is_empty(&self) -> bool {
        *self == Counts::default()
    }

    /// Files sorted: moved and copied.
    pub fn sorted(&self) -> u32 {
        self.moved + self.copied
    }
}

impl AddAssign for Counts {
    fn add_assign(&mut self, o: Counts) {
        self.moved += o.moved;
        self.copied += o.copied;
        self.removed += o.removed;
        self.freed += o.freed;
    }
}

/// Counts by [`Category::id`] (or [`OTHER`]).
pub type ByCategory = BTreeMap<String, Counts>;

/// Totals of a span of days.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Span {
    /// First day, `yyyy-MM-dd`.
    pub from: String,
    pub total: Counts,
    pub by_category: ByCategory,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    /// Days up to this one are final (`yyyy-MM-dd`).
    frozen_through: Option<String>,
    days: BTreeMap<String, ByCategory>,
}

fn day_text(day: i64) -> String {
    let (y, m, d) = date_of(day);
    format!("{y:04}-{m:02}-{d:02}")
}

fn category_of(p: &Path) -> &'static str {
    let t = p.to_string_lossy();
    let name = t.rsplit(['\\', '/']).next().unwrap_or_default();
    classify::extension(name).and_then(Category::of_ext).map_or(OTHER, Category::id)
}

impl Stats {
    /// Count the days the journal holds again. `local` gives local dates.
    pub fn absorb(&mut self, j: &Journal, local: &dyn Fn(i64) -> DateTime) {
        let mut seen: BTreeMap<i64, ByCategory> = BTreeMap::new();
        for e in j.entries() {
            let day = seen.entry(local(e.time).day_number()).or_default();
            if j.is_restored(e) || j.is_unsure(e) || e.action == Action::FolderRemoved {
                continue;
            }
            let c = day.entry(category_of(&e.from).to_string()).or_default();
            match e.action {
                Action::Moved => c.moved += 1,
                Action::Copied => c.copied += 1,
                _ => {
                    c.removed += 1;
                    c.freed += e.size;
                }
            }
        }
        for (day, counts) in seen {
            let day = day_text(day);
            if self.frozen_through.as_ref().is_some_and(|f| day <= *f) {
                continue;
            }
            if counts.is_empty() {
                self.days.remove(&day);
            } else {
                self.days.insert(day, counts);
            }
        }
    }

    /// The journal is about to drop everything before `cutoff` (unix seconds):
    /// call after [`Stats::absorb`]. The days touched are final from now on,
    /// and days older than [`KEEP_DAYS`] go.
    pub fn freeze(&mut self, cutoff: i64, now: i64, local: &dyn Fn(i64) -> DateTime) {
        self.frozen_through = self.frozen_through.take().max(Some(day_text(local(cutoff).day_number())));
        let oldest = day_text(local(now).day_number() - KEEP_DAYS);
        self.days.retain(|d, _| *d >= oldest);
    }

    /// Totals of `days` days from day number `first` on.
    pub fn span(&self, first: i64, days: i64) -> Span {
        let (from, until) = (day_text(first), day_text(first + days));
        let mut out = Span { from: from.clone(), ..Span::default() };
        for (category, c) in self.days.range(from..until).flat_map(|(_, day)| day) {
            out.total += *c;
            *out.by_category.entry(category.clone()).or_default() += *c;
        }
        out
    }

    /// The last `n` weeks (Monday to Sunday), oldest first, the one of
    /// `today` last; weeks without anything are there too.
    pub fn weeks(&self, today: &DateTime, n: u32) -> Vec<Span> {
        let monday = today.day_number() - i64::from(today.weekday());
        (0..i64::from(n)).rev().map(|back| self.span(monday - back * 7, 7)).collect()
    }

    /// Everything kept, up to and including `today`.
    pub fn all(&self, today: &DateTime) -> Span {
        self.span(today.day_number() - KEEP_DAYS, KEEP_DAYS + 1)
    }

    /// Read `stats.json`; a missing file is empty, a damaged one is set aside
    /// and its new path returned.
    pub fn load(path: &Path) -> io::Result<(Stats, Option<PathBuf>)> {
        let (s, bad) = statefile::load_json(path)?;
        Ok((s.unwrap_or_default(), bad))
    }

    /// The counts as they are on the disk now; empty if they cannot be read.
    pub fn read_only(path: &Path) -> Stats {
        statefile::peek_json(path).unwrap_or_default()
    }

    /// Write `stats.json` atomically.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        statefile::write_atomic(path, &serde_json::to_vec_pretty(self).map_err(io::Error::other)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Entry;

    const DAY: i64 = 86_400;
    /// 2026-12-25, a Friday, noon UTC.
    const FRI: i64 = 1_798_200_000;

    fn journal(items: &[(i64, Action, &str, u64)]) -> Journal {
        let mut j = Journal::detached(Path::new("j"));
        for &(time, action, name, size) in items {
            let to = matches!(action, Action::Moved | Action::Copied).then(|| PathBuf::from("to"));
            j.append(&Entry { session: time as u64, time, action, from: name.into(), to, size }).unwrap();
        }
        j
    }

    fn counts(moved: u32, copied: u32, removed: u32, freed: u64) -> Counts {
        Counts { moved, copied, removed, freed }
    }

    #[test]
    fn by_day_and_type() {
        assert_eq!(DateTime::utc(FRI), DateTime::new(2026, 12, 25, 12, 0, 0).unwrap());
        let j = journal(&[
            (FRI, Action::Moved, r"C:\dl\a.jpg", 5),
            (FRI, Action::Copied, r"C:\dl\b.JPG", 5),
            (FRI, Action::Recycled, r"C:\dl\c.zip", 70),
            (FRI, Action::CleanedUp, r"C:\dl\d.exe", 30),
            (FRI, Action::Moved, r"C:\dl.zip\noext", 5),
            (FRI, Action::FolderRemoved, r"C:\dl\empty", 0),
            (FRI - 7 * DAY, Action::Moved, "old.pdf", 5),
        ]);
        let mut s = Stats::default();
        s.absorb(&j, &DateTime::utc);
        s.absorb(&j, &DateTime::utc);
        let w = s.weeks(&DateTime::utc(FRI), 3);
        assert_eq!(w.iter().map(|w| w.from.as_str()).collect::<Vec<_>>(), ["2026-12-07", "2026-12-14", "2026-12-21"]);
        assert!(w[0].total.is_empty());
        assert_eq!(w[1].total, counts(1, 0, 0, 0));
        assert_eq!(w[2].total, counts(2, 1, 2, 100));
        assert_eq!(w[2].total.sorted(), 3);
        assert_eq!(w[2].by_category["images"], counts(1, 1, 0, 0));
        assert_eq!(w[2].by_category["archives"], counts(0, 0, 1, 70));
        assert_eq!(w[2].by_category[OTHER], counts(1, 0, 0, 0));
        assert_eq!(s.all(&DateTime::utc(FRI)).total.moved, 3);
    }

    #[test]
    fn undone_actions_are_taken_off() {
        let mut j = journal(&[(FRI, Action::Moved, "a.jpg", 5), (FRI + 1, Action::Moved, "b.jpg", 5)]);
        let mut s = Stats::default();
        s.absorb(&j, &DateTime::utc);
        j.mark_undone(FRI as u64).unwrap();
        s.absorb(&j, &DateTime::utc);
        assert_eq!(s.all(&DateTime::utc(FRI)).total.moved, 1);
        j.mark_undone(FRI as u64 + 1).unwrap();
        s.absorb(&j, &DateTime::utc);
        assert_eq!(s, Stats::default());
    }

    #[test]
    fn a_removal_that_was_interrupted_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut j = Journal::load(&dir.path().join("j.jsonl")).unwrap();
        j.begin(&Entry { session: 1, time: FRI, action: Action::Recycled, from: "a.jpg".into(), to: None, size: 5 }, 0).unwrap();
        j.settle(&|_| crate::Seen::Gone).unwrap();
        assert_eq!(j.entries().len(), 1);
        let mut s = Stats::default();
        s.absorb(&j, &DateTime::utc);
        assert_eq!(s, Stats::default());
    }

    #[test]
    fn old_days_outlive_the_journal() {
        let old = FRI - 30 * DAY;
        let mut s = Stats::default();
        s.absorb(&journal(&[(old, Action::Moved, "a.jpg", 5), (old + 60, Action::Moved, "b.jpg", 5)]), &DateTime::utc);
        s.freeze(old + 30, FRI, &DateTime::utc);
        // The journal lost the first one; the day keeps both.
        s.absorb(&journal(&[(old + 60, Action::Moved, "b.jpg", 5), (FRI, Action::Moved, "c.jpg", 5)]), &DateTime::utc);
        assert_eq!(s.all(&DateTime::utc(FRI)).total.moved, 3);
        s.absorb(&journal(&[]), &DateTime::utc);
        assert_eq!(s.all(&DateTime::utc(FRI)).total.moved, 3, "an empty journal takes nothing away");
        s.freeze(FRI, old + (KEEP_DAYS + 1) * DAY, &DateTime::utc);
        assert_eq!(s.days.len(), 1, "days over a year old go");
        s.freeze(0, FRI, &DateTime::utc);
        assert_eq!(s.frozen_through.as_deref(), Some("2026-12-25"), "never goes back");
    }

    #[test]
    fn saved_and_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stats.json");
        let mut s = Stats::default();
        s.absorb(&journal(&[(FRI, Action::Moved, "a.jpg", 5)]), &DateTime::utc);
        s.freeze(FRI - DAY, FRI, &DateTime::utc);
        s.save(&path).unwrap();
        assert_eq!(Stats::load(&path).unwrap(), (s, None));
    }
}
