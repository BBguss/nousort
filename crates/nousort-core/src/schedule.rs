//! When the scheduled duplicate scan runs.

use serde::{Deserialize, Serialize};

const DAY: i64 = 86_400;

/// `schedule.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanTries {
    /// When a scheduled scan last started, finished or not (unix seconds).
    pub last_try: Option<i64>,
}

/// Is a scheduled scan due? `last` is the last finished scan (or, before the
/// first one, when nousort started watching), `days` the schedule (0 = off).
/// A scan that was cancelled or cut off is tried again after a day, not at
/// once. A time in the future (the clock was wrong) does not count.
pub fn scan_due(last: i64, last_try: Option<i64>, days: i64, now: i64) -> bool {
    let past = |t: i64, days: i64| t > now || now - t >= days * DAY;
    days > 0 && past(last, days) && last_try.is_none_or(|t| past(t, days.min(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_due() {
        assert!(!scan_due(0, None, 0, 100 * DAY)); // off
        assert!(!scan_due(0, None, 7, 6 * DAY));
        assert!(scan_due(0, None, 7, 7 * DAY));
        assert!(scan_due(0, None, 30, 31 * DAY));
    }

    #[test]
    fn cancelled_scan_waits_a_day() {
        let tried = 8 * DAY;
        assert!(!scan_due(0, Some(tried), 7, tried + 600), "not ten minutes later");
        assert!(!scan_due(0, Some(tried), 7, tried + DAY - 1));
        assert!(scan_due(0, Some(tried), 7, tried + DAY));
        // Finished since: the normal schedule.
        assert!(!scan_due(tried + 60, Some(tried), 7, tried + 2 * DAY));
    }

    #[test]
    fn wrong_clock_does_not_stop_the_schedule() {
        assert!(scan_due(500 * DAY, Some(500 * DAY), 7, 100 * DAY));
    }
}
