//! Per-user locations: `%APPDATA%\nousort` for config, review queue and journal,
//! `%LOCALAPPDATA%\nousort` for the log and the WebView2 cache.
//!
//! Sandbox: when `NOUSORT_CONFIG_DIR` is set (non-empty), every file nousort
//! writes goes under that folder instead (log in `<dir>\log\nousort.log`), so
//! tests and live trials never touch the real profile. In the sandbox the app
//! also never writes the autostart Run key, its first run watches no folders,
//! and its single-instance names carry [`instance_suffix`] so it never talks
//! to the real app.

use std::path::PathBuf;

/// Environment variable that redirects all app data (see module docs).
pub const SANDBOX_VAR: &str = "NOUSORT_CONFIG_DIR";

fn env_dir(var: &str) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

fn sandbox_dir() -> Option<PathBuf> {
    std::env::var_os(SANDBOX_VAR).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Running against a sandbox config folder (`NOUSORT_CONFIG_DIR`).
pub fn is_sandbox() -> bool {
    sandbox_dir().is_some()
}

pub fn config_dir() -> PathBuf {
    sandbox_dir().unwrap_or_else(|| env_dir("APPDATA").join("nousort"))
}

pub fn local_dir() -> PathBuf {
    sandbox_dir().unwrap_or_else(|| env_dir("LOCALAPPDATA").join("nousort"))
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn review_file() -> PathBuf {
    config_dir().join("review.json")
}

pub fn journal_file() -> PathBuf {
    config_dir().join("journal.jsonl")
}

/// Files the user wants left where they are (see [`crate::core::KeptSet`]).
pub fn kept_file() -> PathBuf {
    config_dir().join("kept.json")
}

/// What copy rules already copied (see [`crate::core::CopiedSet`]).
pub fn copied_file() -> PathBuf {
    config_dir().join("copied.json")
}

/// Counts of what was sorted, by day (see [`crate::core::Stats`]).
pub fn stats_file() -> PathBuf {
    config_dir().join("stats.json")
}

/// Suffix for the single-instance mutex and controller window class: empty
/// for the real app, `-sb<hash of the sandbox folder>` in a sandbox, so a
/// sandboxed instance never meets the real one (or another sandbox).
pub fn instance_suffix() -> String {
    sandbox_dir().map(|d| sandbox_suffix(&d)).unwrap_or_default()
}

/// `-sb` + 8 hex digits of the FNV-1a hash of the folder path (case-folded,
/// trailing separators ignored).
pub fn sandbox_suffix(dir: &std::path::Path) -> String {
    let text = dir.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("-sb{:08x}", (h ^ (h >> 32)) as u32)
}

/// Last duplicate-scan result.
pub fn scan_file() -> PathBuf {
    config_dir().join("scan.json")
}

/// Hashes of large files from earlier duplicate scans (see [`crate::core::KnownHashes`]).
pub fn hashes_file() -> PathBuf {
    config_dir().join("hashes.json")
}

/// When a scheduled scan was last tried (see [`crate::core::ScanTries`]).
pub fn schedule_file() -> PathBuf {
    config_dir().join("schedule.json")
}

/// The engine's reply to `nousortctl status` (see [`crate::instance`]).
pub fn status_file() -> PathBuf {
    config_dir().join("status.txt")
}

pub fn log_dir() -> PathBuf {
    match sandbox_dir() {
        Some(d) => d.join("log"),
        None => local_dir(),
    }
}

pub fn log_file() -> PathBuf {
    log_dir().join("nousort.log")
}

pub fn webview_dir() -> PathBuf {
    local_dir().join("webview2")
}

/// Folder holding the running executable.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(PathBuf::from)
}
