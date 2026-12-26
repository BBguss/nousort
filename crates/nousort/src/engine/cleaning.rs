//! Clean-up. Old installers and archives become items in Review, unticked, and
//! the files and empty folders the user picked go to the Recycle Bin. Nothing
//! here removes a file the user did not pick and confirm, a folder with
//! something in it, or anything permanently.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::core::empty::Protect;
use crate::core::{cleanup, empty, should_skip, tr, Action, Observation, ReviewAction, ReviewItem};
use crate::probe::Look;
use crate::{folders, fsops};

use super::features::Want;
use super::{exists, file_name, fold, is_in, local_today, now_unix, removal, static_part, ActivityResult, Engine, NotRemoved, PickedFile};

/// No more suggestions than this at a time, so Review stays readable.
const MAX_SUGGESTIONS: usize = 200;

fn ask_first() -> String {
    tr!("Removing needs your confirmation", "Penghapusan perlu konfirmasi Anda")
}

impl Engine {
    /// Once a day, and after a change of the settings for it: look through the
    /// watched folders and the places the rules put such files.
    pub(super) fn suggest_clean_up(&mut self, now: i64) {
        let today = local_today(now).0;
        if !self.config.settings.cleanup.enabled || self.cleaned_on == Some(today) || self.paused() || self.hold.is_some() {
            return;
        }
        self.cleaned_on = Some(today);
        self.clean_up_later.clear();
        let mut places: Vec<(PathBuf, usize)> = self.folders.iter().map(|f| (f.root.clone(), 0)).collect();
        for spec in self.config.settings.cleanup.places(&self.config.rules) {
            let dest = fsops::canonical(&spec.resolve(&self.opts.known));
            // "Archives\{yyyy}": the folders below Archives count too.
            let top = static_part(&dest);
            let below = dest.components().count().saturating_sub(top.components().count());
            places.push((top, below));
        }
        let mut seen = HashSet::new();
        let mut room = self.room_for_suggestions();
        let before = room;
        for (dir, below) in places {
            if !fsops::drive_missing(&dir) {
                self.suggest_in(&dir, below, now, &mut seen, &mut room);
            }
        }
        if room != before {
            log::info!("clean-up: {} old file(s) suggested in Review", before - room);
        }
    }

    fn room_for_suggestions(&self) -> usize {
        MAX_SUGGESTIONS.saturating_sub(self.review.iter().filter(|i| i.action == ReviewAction::CleanUp).count())
    }

    /// The rules have looked at an old file now ([`Engine::clean_up_later`]).
    pub(super) fn suggest_late(&mut self, path: &Path) {
        let dir = path.parent().unwrap_or(path);
        if self.room_for_suggestions() > 0 && self.suggest_file(dir, path, now_unix()) {
            log::info!("clean-up: {} suggested in Review", path.display());
        }
    }

    fn suggest_in(&mut self, dir: &Path, below: usize, now: i64, seen: &mut HashSet<String>, room: &mut usize) {
        if !seen.insert(fold(dir)) || (self.config.settings.skip_projects && self.is_project_root(dir)) {
            return;
        }
        let Ok(rd) = fs::read_dir(fsops::verbatim(dir)) else { return };
        for e in rd.filter_map(|e| e.ok()) {
            if *room == 0 {
                return;
            }
            let path = fsops::canonical(&dir.join(e.file_name()));
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() && below > 0 && !file_name(&path).starts_with('.') {
                self.suggest_in(&path, below - 1, now, seen, room);
            } else if kind.is_file() && self.suggest_file(dir, &path, now) {
                *room -= 1;
            }
        }
    }

    fn suggest_file(&mut self, dir: &Path, path: &Path, now: i64) -> bool {
        // The name alone rules out most files.
        if self.config.settings.cleanup.age(&file_name(path), 0, now - 3650 * 86_400, now).is_none() || self.review.contains(path) {
            return false;
        }
        // Every file of a watched folder is, right after the start and after a
        // change of the settings.
        if self.pending.contains_key(path) {
            self.clean_up_later.insert(path.to_path_buf());
            return false;
        }
        let Ok(facts) = fsops::attrs(path) else { return false };
        // The watched folder's own filter: hidden, system and cloud-only files…
        if should_skip(&facts.facts(), &self.config.settings, &|_: &Path| false, &[], dir).is_some() {
            return false;
        }
        let Ok(obs) = fsops::observe(path) else { return false };
        let folder = self.folder_for(path);
        let look = self.look(path, &obs, folder);
        let Some(days) = self.config.settings.cleanup.age(&file_name(path), look.created(), obs.modified, now) else {
            return false;
        };
        let mut changed = false;
        let kept = self.leaving.contains(path) || self.kept.check(path, obs.size, obs.modified, &mut changed);
        if changed {
            self.kept_save.touch();
        }
        // Left there by the user, or on its way to somewhere else.
        if kept || (folder.is_some() && self.want(&look).is_some_and(|w| !is_in(path, &w.dest))) {
            return false;
        }
        let reason = cleanup::reason(&file_name(path), days);
        let added = self.review.add(ReviewItem {
            path: path.to_path_buf(),
            source_folder: dir.to_path_buf(),
            size: obs.size,
            action: ReviewAction::CleanUp,
            reason: Some(reason.clone()),
            dest_by_user: Some(false),
            ..ReviewItem::default()
        });
        if added {
            self.review_changed();
            self.review_added += 1;
            self.review_last_add = std::time::Instant::now();
            self.activity(path, None, ActivityResult::Review(reason));
        }
        added
    }

    /// The user was not asked about these.
    pub(super) fn refuse_clean_up<'a>(&mut self, paths: impl Iterator<Item = &'a Path>) {
        for path in paths {
            log::warn!("clean-up of {} refused: not confirmed", path.display());
            self.activity(path, None, ActivityResult::Skipped(ask_first()));
        }
    }

    pub(super) fn clean_up_file(&mut self, f: &PickedFile, protect: &Protect, session: u64) {
        if let Err(why) = self.remove_file(f, protect, session) {
            log::info!("clean-up: {} stays: {why:?}", f.path.display());
            self.activity(&f.path, None, why);
        }
    }

    pub(super) fn clean_up_folder(&mut self, dir: &Path, protect: &Protect, session: u64) {
        if let Err(why) = self.remove_folder(dir, protect, session) {
            log::info!("clean-up: folder {} stays: {why:?}", dir.display());
            self.activity(dir, None, why);
        }
    }

    fn remove_file(&mut self, f: &PickedFile, protect: &Protect, session: u64) -> Result<(), ActivityResult> {
        let path = f.path.as_path();
        let dir = path.parent().unwrap_or(path);
        let stays = folders::not_an_ordinary_file(path, protect).or_else(|| folders::off_limits(dir, &self.config.settings));
        if let Some(why) = stays {
            return Err(ActivityResult::Skipped(why));
        }
        let obs = fsops::observe(path).map_err(|e| ActivityResult::Skipped(e.to_string()))?;
        if (obs.size, obs.modified) != (f.size, f.modified) {
            return Err(ActivityResult::Skipped(tr!("Changed since it was listed", "Berubah sejak didaftar")));
        }
        self.recycle(path, Action::CleanedUp, &obs, session)
    }

    fn remove_folder(&mut self, dir: &Path, protect: &Protect, session: u64) -> Result<(), ActivityResult> {
        if !exists(dir) {
            return Err(ActivityResult::Skipped(tr!("The folder is gone", "Foldernya sudah tidak ada")));
        }
        if !empty::may_remove(&folders::Disk, dir, protect) {
            let why = tr!("Not empty any more, or a folder that must stay", "Tidak kosong lagi, atau folder yang harus tetap ada");
            return Err(ActivityResult::Skipped(why));
        }
        let nothing = Observation { size: 0, modified: 0, seen_at: 0 };
        self.recycle(dir, Action::FolderRemoved, &nothing, session)
    }

    /// Into the Recycle Bin, whatever the settings say about removing
    /// duplicates, and into the journal; not at all when that cannot be
    /// written. `Err`: it is still there, and why.
    fn recycle(&mut self, path: &Path, action: Action, obs: &Observation, session: u64) -> Result<(), ActivityResult> {
        let (is_file, size) = (action == Action::CleanedUp, obs.size);
        if is_file && !fsops::can_open_exclusive(path) {
            return Err(ActivityResult::Skipped(tr!("File is in use", "File sedang dipakai")));
        }
        if !fsops::fits_in_bin(path, size) {
            let why = tr!("The Recycle Bin of this drive has no room for it", "Recycle Bin di drive ini tidak cukup");
            return Err(ActivityResult::Skipped(why));
        }
        if let Err(why) = self.remove(removal(action, path, size), obs.modified, Some(session), true) {
            let message = why.message();
            return Err(match why {
                NotRemoved::NoJournal => ActivityResult::Skipped(message),
                NotRemoved::StillThere | NotRemoved::Error(_) => ActivityResult::Failed(message),
            });
        }
        log::info!("clean-up: {} -> Recycle Bin", path.display());
        if self.review.contains(path) {
            self.remove_from_review(path);
        }
        self.pending.remove(path);
        self.today.freed += size;
        self.activity(path, None, if is_file { ActivityResult::CleanedUp } else { ActivityResult::FolderRemoved });
        Ok(())
    }

    /// A suggestion in Review: still old, still wanted, still not the business of a rule?
    pub(super) fn recheck_clean_up(
        &mut self,
        item: ReviewItem,
        obs: &Observation,
        folder: Option<usize>,
        look: &Look,
        want: Option<Want>,
    ) {
        let name = file_name(&item.path);
        if let Some(i) = folder.filter(|_| want.is_some_and(|w| !is_in(&item.path, &w.dest))) {
            log::info!("review: a rule takes {} now", item.path.display());
            self.remove_from_review(&item.path);
            self.detect(i, item.path, None, false);
            return;
        }
        match self.config.settings.cleanup.age(&name, look.created(), obs.modified, now_unix()) {
            None => {
                log::info!("review: {} is no suggestion any more", item.path.display());
                self.remove_from_review(&item.path);
            }
            Some(days) => {
                let reason = Some(cleanup::reason(&name, days));
                if item.size != obs.size || item.reason != reason {
                    self.review.update(ReviewItem { size: obs.size, reason, ..item });
                    self.review_changed();
                }
            }
        }
    }

    /// The user let an old file go.
    pub(super) fn clean_up(&mut self, path: &Path, obs: &Observation, session: u64, confirmed: bool) {
        if !confirmed {
            log::info!("review: {} kept, clean-up not confirmed", path.display());
            self.set_review_reason(path, ask_first());
            return;
        }
        let look = self.look(path, obs, self.folder_for(path));
        if self.config.settings.cleanup.age(&file_name(path), look.created(), obs.modified, now_unix()).is_none() {
            self.remove_from_review(path);
            let why = tr!("Changed since it was suggested; it stays", "Berubah sejak disarankan; dibiarkan");
            self.activity(path, None, ActivityResult::Skipped(why));
            return;
        }
        if let Err(ActivityResult::Skipped(why) | ActivityResult::Failed(why)) =
            self.recycle(path, Action::CleanedUp, obs, session)
        {
            log::info!("review: {} stays: {why}", path.display());
            self.set_review_reason(path, why);
        }
    }
}
