//! Pipeline step 3 ("Stabilise") and the Act/Review routing decision.

use crate::config::{Mode, WatchedFolder};

/// One look at a file's size and last-write time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation {
    pub size: u64,
    /// Last-write time, unix seconds.
    pub modified: i64,
    /// When this observation was taken, unix seconds.
    pub seen_at: i64,
}

/// The file has kept the same size and write time for at least `stable_secs`.
pub fn is_stable(first: &Observation, latest: &Observation, stable_secs: u32) -> bool {
    first.size == latest.size
        && first.modified == latest.modified
        && latest.seen_at - first.seen_at >= i64::from(stable_secs)
}

/// Where a stable, rule-matched file goes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Follow the folder's mode (`Manual` → the caller queues it to Review).
    Act(Mode),
    /// Always needs the user: backlog or a key file in an Automatic folder.
    Review,
}

/// `is_key` comes from [`crate::rules::is_key_file`].
pub fn route(folder: &WatchedFolder, file_created: i64, is_key: bool) -> Route {
    if file_created < folder.added_at || (is_key && folder.mode == Mode::Automatic) {
        Route::Review
    } else {
        Route::Act(folder.mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::{KnownFolder, PathSpec};

    fn obs(size: u64, modified: i64, seen_at: i64) -> Observation {
        Observation { size, modified, seen_at }
    }

    fn folder(mode: Mode) -> WatchedFolder {
        WatchedFolder { path: PathSpec::known(KnownFolder::Downloads, ""), mode, subfolders: false, added_at: 1_000 }
    }

    #[test]
    fn stable_after_window() {
        let first = obs(100, 50, 0);
        assert!(!is_stable(&first, &obs(100, 50, 9), 10));
        assert!(is_stable(&first, &obs(100, 50, 10), 10));
        assert!(!is_stable(&first, &obs(101, 50, 10), 10));
        assert!(!is_stable(&first, &obs(100, 51, 10), 10));
    }

    #[test]
    fn backlog_goes_to_review() {
        assert_eq!(route(&folder(Mode::Automatic), 999, false), Route::Review);
        assert_eq!(route(&folder(Mode::Manual), 999, false), Route::Review);
    }

    #[test]
    fn key_in_auto_goes_to_review() {
        assert_eq!(route(&folder(Mode::Automatic), 2_000, true), Route::Review);
        assert_eq!(route(&folder(Mode::Manual), 2_000, true), Route::Act(Mode::Manual));
    }

    #[test]
    fn new_file_auto_acts() {
        assert_eq!(route(&folder(Mode::Automatic), 1_000, false), Route::Act(Mode::Automatic));
        assert_eq!(route(&folder(Mode::Manual), 2_000, false), Route::Act(Mode::Manual));
    }
}
