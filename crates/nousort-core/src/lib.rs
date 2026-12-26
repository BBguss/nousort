//! Platform-independent logic for nousort: configuration, rules, classification
//! and duplicate decisions. Everything here is pure and unit-tested on any OS.

pub mod batch;
pub mod biggest;
pub mod calendar;
pub mod classify;
pub mod cleanup;
pub mod config;
pub mod confirm;
pub mod copied;
pub mod dupes;
pub mod editor;
pub mod empty;
pub mod exif;
pub mod facts;
pub mod filter;
pub mod hashes;
pub mod history;
pub mod hours;
pub mod i18n;
pub mod jobs;
pub mod journal;
pub mod kept;
pub mod lanes;
pub mod naming;
pub mod paths;
pub mod pattern;
pub mod plan;
pub mod presets;
pub mod rename;
pub mod request;
pub mod review;
pub mod rules;
pub mod save_timer;
pub mod schedule;
pub mod source;
pub mod stability;
pub mod statefile;
pub mod stats;
pub mod suggest;
pub mod thumbs;
pub mod tokens;
pub mod waiting;

pub use calendar::DateTime;
pub use cleanup::CleanUp;
pub use classify::Category;
pub use confirm::{ConfirmError, PendingConfirms, CONFIRM_TTL_SECS};
pub use config::{
    Appearance, Config, ConfigError, DupAction, LoadSource, Mode, Notify, Opened, RemoveMode, ScanSchedule, Settings, WatchedFolder,
};
pub use copied::CopiedSet;
pub use dupes::{find_groups, is_duplicate_in_dir, pick_keeper, Blake3Hasher, Candidate, Copies, Hasher, KeepPolicy};
pub use facts::{NoProbe, Probe, Subject};
pub use filter::{behind_link, is_excluded_dir, is_project_dir, should_skip, watch_problem, EntryFacts, Places, Skip, WatchProblem};
pub use hashes::{FileStamp, KnownHashes, ScanHasher};
pub use history::{EntryRef, HistoryPage, HistoryQuery, HistoryRow, SessionSummary};
pub use hours::Schedule;
pub use i18n::{Lang, Language};
pub use jobs::{JobKind, JobState, Jobs};
pub use journal::{undo_can_retry, Action, Entry, Journal, Outcome, SessionClock, Settled, UndoStep};
pub use kept::{KeptEntry, KeptSet, Seen};
pub use naming::unique_name;
pub use paths::{KnownFolder, PathSpec, PathSpecError};
pub use review::{recheck, Recheck, ReviewAction, ReviewChanges, ReviewItem, ReviewQueue};
pub use rules::{
    check_rules, decide, decision, evaluate, evaluate_with, first_match, is_key_file, unknown_token, year_month_utc, AgeCond, Conflict, Decision, FileFacts,
    Rule, RuleAction, RuleProblem, SizeCond, KNOWN_TOKENS,
};
pub use save_timer::SaveTimer;
pub use schedule::{scan_due, ScanTries};
pub use source::Source;
pub use stability::{is_stable, route, Observation, Route};
pub use stats::Stats;
pub use waiting::{WaitReason, WaitingRules};

#[cfg(test)]
mod tests {
    #[test]
    fn lib_builds() {
        assert_eq!(env!("CARGO_PKG_NAME"), "nousort-core");
    }
}
