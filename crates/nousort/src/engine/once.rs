//! "Sort with nousort": chosen files and folders, sorted once and not watched.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::core::plan::Stay;
use crate::core::{should_skip, tr, Settings, Skip};
use crate::{folders, fsops};

use super::{file_name, now_unix, ActivityResult, Engine, Pending, TidyRun, TICK};

/// Requests this close together belong together: Explorer starts one process
/// for each selected file.
const TOGETHER: Duration = Duration::from_secs(3);

/// A file, and why nousort leaves it alone even when asked (`Err`).
type Chosen = (PathBuf, Result<(), String>);

/// The files behind a chosen `path`: itself, or those directly in the folder.
/// `Err`: why nousort leaves all of them alone.
pub(crate) fn files_behind(path: &Path, settings: &Settings) -> Result<Vec<Chosen>, String> {
    let gone = |_| tr!("File is gone", "File sudah tidak ada");
    let kind = fs::symlink_metadata(fsops::verbatim(path)).map_err(gone)?.file_type();
    if kind.is_symlink() {
        return Err(tr!("Links are left alone", "Tautan dibiarkan"));
    }
    let folder = if kind.is_dir() { path } else { path.parent().unwrap_or(path) };
    if let Some(why) = folders::off_limits(folder, settings) {
        return Err(why);
    }
    if !kind.is_dir() {
        return Ok(vec![(path.to_path_buf(), sortable(path, settings))]);
    }
    let entries = fs::read_dir(fsops::verbatim(path)).map_err(|e| e.to_string())?;
    let files = entries.filter_map(|e| e.ok()).filter(|e| e.file_type().is_ok_and(|k| k.is_file()));
    Ok(files
        .map(|e| {
            let file = fsops::canonical(&path.join(e.file_name()));
            let fits = sortable(&file, settings);
            (file, fits)
        })
        .collect())
}

/// Is this a file nousort ever moves?
fn sortable(path: &Path, settings: &Settings) -> Result<(), String> {
    let alone = || tr!("nousort leaves this kind of file alone", "nousort membiarkan jenis file ini");
    if fsops::is_partial(&file_name(path)) || path.file_name().is_some_and(fsops::is_undo_leftover) {
        return Err(alone());
    }
    let facts = fsops::attrs(path).map_err(|e| e.to_string())?;
    match should_skip(&facts.facts(), settings, &|_: &Path| false, &[], path.parent().unwrap_or(path)) {
        None => Ok(()),
        Some(Skip::HiddenOrSystem) => Err(tr!("A hidden or system file", "File tersembunyi atau file sistem")),
        Some(Skip::CloudPlaceholder) => Err(tr!("Only in the cloud, not on this PC", "Hanya ada di cloud, belum di PC ini")),
        Some(_) => Err(alone()),
    }
}

impl Engine {
    /// Is this a session of chosen files that still runs?
    pub(super) fn asked_once(&self, session: Option<u64>) -> bool {
        self.tidy.iter().any(|t| t.once && Some(t.session) == session)
    }

    /// Tell why a file the user asked for stays.
    pub(super) fn stays(&mut self, path: &Path, why: Stay) {
        self.activity(path, None, ActivityResult::Skipped(why.message()));
    }

    pub(super) fn sort_once(&mut self, paths: Vec<PathBuf>) {
        let session = self
            .once
            .filter(|(id, at)| at.elapsed() < TOGETHER && !self.journal.is_undone(*id))
            .map(|(id, _)| id)
            .unwrap_or_else(|| self.clock.new_explicit(now_unix()));
        self.end_auto_session();
        self.once = Some((session, Instant::now()));
        if !self.asked_once(Some(session)) {
            self.tidy.push(TidyRun { session, once: true, moved: 0, review_before: self.review.len() });
        }
        log::info!("sort once (session {session}): {} item(s)", paths.len());
        self.waiting.hurry(Instant::now());
        self.retry_waiting_rules();
        for chosen in paths.iter().map(|p| fsops::canonical(p)) {
            let files = files_behind(&chosen, &self.config.settings).unwrap_or_else(|why| vec![(chosen.clone(), Err(why))]);
            for (path, fits) in files {
                let Err(why) = fits.and_then(|()| self.take_once(&path, session)) else { continue };
                log::info!("sort once: {} stays: {why}", path.display());
                if path == chosen {
                    self.activity(&path, None, ActivityResult::Skipped(why));
                }
            }
        }
    }

    fn take_once(&mut self, path: &Path, session: u64) -> Result<(), String> {
        if self.review.contains(path) {
            return Err(Stay::InReview.message());
        }
        let first = fsops::observe(path).map_err(|e| e.to_string())?;
        // Asked for by name: earlier "leave it" decisions and failures no longer count.
        self.failures.remove(path);
        self.settled.remove(path);
        self.leaving.remove(path);
        if self.kept.remove(path) {
            self.kept_save.touch();
        }
        let folder = self.folder_for(path);
        let due = Instant::now() + TICK;
        self.pending.insert(path.to_path_buf(), Pending { folder, first, due, busy: 0, session: Some(session), forced: true });
        Ok(())
    }
}
