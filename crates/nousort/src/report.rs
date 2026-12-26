//! What History and the statistics show. nousort's own files are only looked
//! at here, never changed: the engine is the one that writes them.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use serde_json::{json, Value};

use crate::core::history::{self, HistoryQuery, PathNow};
use crate::core::stats::Span;
use crate::core::{Journal, Stats};
use crate::{fsops, localtime, paths};

/// The undo journal as it is now, for [`crate::core::history`].
pub fn journal() -> io::Result<Journal> {
    Journal::read_only(&paths::journal_file())
}

/// The sessions of `j` that `q` asks for with at most `rows` actions each, and
/// for every one of those whether it can be put back as the disk is now (`now`).
pub fn history(j: &Journal, q: &HistoryQuery, rows: usize, stop: &AtomicBool) -> Value {
    let book = history::book(j, q, rows);
    let mut out = json!(book);
    let mut drives: HashMap<PathBuf, bool> = HashMap::new();
    let mut missing = |p: &Path| match fsops::volume_root(p) {
        Some(root) => *drives.entry(root).or_insert_with(|| fsops::drive_missing(p)),
        None => fsops::drive_missing(p),
    };
    for (s, session) in book.sessions.iter().enumerate() {
        for (r, row) in session.rows.iter().enumerate() {
            if stop.load(Ordering::Relaxed) {
                return Value::Null;
            }
            let now = row.now(&mut |p| {
                if missing(p) {
                    return PathNow::NoDrive;
                }
                match fsops::observe(p) {
                    Ok(o) => PathNow::File(o.size),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => PathNow::Gone,
                    Err(_) => PathNow::Unknown,
                }
            });
            out["sessions"][s]["rows"][r]["now"] = json!(now);
        }
    }
    out
}

#[derive(Debug, Clone, Serialize)]
pub struct StatsReport {
    pub today: Span,
    /// Monday to Sunday, oldest first, this week last.
    pub weeks: Vec<Span>,
    /// Everything that is kept, about a year.
    pub all: Span,
}

/// What was sorted and removed, today and in the last `weeks` weeks.
pub fn stats(weeks: u32) -> io::Result<StatsReport> {
    let mut stats = Stats::read_only(&paths::stats_file());
    stats.absorb(&journal()?, &localtime::local);
    let today = localtime::local(localtime::now());
    Ok(StatsReport {
        today: stats.span(today.day_number(), 1),
        weeks: stats.weeks(&today, weeks.clamp(1, 60)),
        all: stats.all(&today),
    })
}
