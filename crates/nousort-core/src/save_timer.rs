//! When a state file is written: not at every change, less often the longer the
//! list in it is, and again when a write failed.

use std::time::{Duration, Instant};

/// The gap between two writes of a short list.
const MIN_GAP: Duration = Duration::from_secs(1);
/// The gap grows by [`MIN_GAP`] for each of these many entries…
const ENTRIES: usize = 5_000;
/// …up to this: what is lost when nousort is killed.
const MAX_GAP: Duration = Duration::from_secs(30);
/// The longest wait after failed writes.
const MAX_RETRY: Duration = Duration::from_secs(60);

/// One for each file.
#[derive(Debug, Clone, Default)]
pub struct SaveTimer {
    dirty: bool,
    last: Option<Instant>,
    /// Failed writes in a row.
    failed: u32,
}

impl SaveTimer {
    /// `dirty`: something is to be written already.
    pub fn new(dirty: bool) -> SaveTimer {
        SaveTimer { dirty, ..SaveTimer::default() }
    }

    /// The list was changed.
    pub fn touch(&mut self) {
        self.dirty = true;
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Is it time to write the list, which has so many `entries` now?
    pub fn due(&self, now: Instant, entries: usize) -> bool {
        let steps = u32::try_from(entries / ENTRIES).unwrap_or(u32::MAX).saturating_add(1);
        let gap = MIN_GAP.saturating_mul(steps).min(MAX_GAP);
        let retry = MIN_GAP.saturating_mul(1u32 << self.failed.min(16)).min(MAX_RETRY);
        let wait = if self.failed > 0 { gap.max(retry) } else { gap };
        self.dirty && self.last.is_none_or(|l| now.duration_since(l) >= wait)
    }

    /// It was written, or not: then it is still to be written.
    pub fn done(&mut self, now: Instant, ok: bool) {
        self.dirty = !ok;
        self.last = Some(now);
        self.failed = if ok { 0 } else { self.failed.saturating_add(1) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    #[test]
    fn a_failed_write_is_tried_again() {
        let start = Instant::now();
        let mut t = SaveTimer::default();
        assert!(!t.due(start, 0));
        t.touch();
        assert!(t.due(start, 0));
        t.done(start, false);
        assert!(t.is_dirty(), "nothing was saved");
        assert!(!t.due(after(start, 1), 0));
        assert!(t.due(after(start, 2), 0));
        // Longer and longer waits, but never given up.
        let mut now = start;
        for _ in 0..40 {
            t.done(now, false);
            now = after(now, 60);
            assert!(t.due(now, 0));
        }
        assert!(!t.due(now - Duration::from_secs(30), 0));
        t.done(now, true);
        assert!(!t.is_dirty() && !t.due(after(now, 99), 0));
        t.touch();
        assert!(t.due(after(now, 1), 0), "back to the usual gap");
    }

    #[test]
    fn long_lists_are_written_less_often() {
        let start = Instant::now();
        let mut t = SaveTimer::new(true);
        t.done(start, true);
        t.touch();
        for (entries, gap) in [(0, 1), (4_999, 1), (5_000, 2), (40_000, 9), (100_000, 21), (1_000_000, 30)] {
            assert!(!t.due(after(start, gap) - Duration::from_millis(1), entries), "{entries}");
            assert!(t.due(after(start, gap), entries), "{entries}");
        }
    }
}
