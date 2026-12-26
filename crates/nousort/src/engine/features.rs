//! What the engine does for the rule features (names, copies, download source,
//! age…) and for History, on top of the pipeline in the parent module.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::core::hours::Env;
use crate::core::plan::{verdict, Situation, Verdict, Why};
use crate::core::{
    decide, is_duplicate_in_dir, is_key_file, route, tr, undo_can_retry, Blake3Hasher, Conflict, CopiedSet,
    Journal, Mode, Observation, ReviewAction, Route, RuleAction, Stats,
};
use crate::probe::Look;
use crate::{fsops, localtime, power};

use super::{copies, exists, look_at, now_unix, Engine, HoldState, UndoFail};

/// What the first matching rule wants for one file.
#[derive(Debug, Clone)]
pub(super) struct Want {
    pub rule_id: u32,
    pub conflict: Conflict,
    pub action: RuleAction,
    /// Canonical destination folder.
    pub dest: PathBuf,
    /// The new name, if the rule changes it.
    pub name: Option<String>,
}

impl Want {
    pub fn copy(&self) -> bool {
        self.action == RuleAction::Copy
    }

    pub fn review_action(&self) -> ReviewAction {
        if self.copy() {
            ReviewAction::Copy
        } else {
            ReviewAction::Move
        }
    }
}

/// Read `copied.json`, without the files that are gone; a problem goes to
/// `notes`. The flag says whether it has to be saved again.
pub(super) fn load_copied(path: &Path, notes: &mut Vec<String>) -> (CopiedSet, bool) {
    let problem = match CopiedSet::load(path) {
        Ok((mut set, bad)) => {
            let dirty = set.prune(&look_at);
            match bad {
                None => return (set, dirty),
                Some(bad) => format!("{} ({})", path.display(), bad.display()),
            }
        }
        Err(e) => format!("{}: {e}", path.display()),
    };
    log::warn!("cannot read the list of copied files: {problem}");
    notes.push(tr!(
        "The list of files that rules already copied could not be read, so they may be copied again: {problem}",
        "Daftar file yang sudah disalin oleh aturan tidak dapat dibaca, jadi file itu bisa disalin lagi: {problem}"
    ));
    (CopiedSet::new(), false)
}

/// Count what the journal holds before it drops its oldest days.
pub(super) fn roll_stats(file: &Path, journal: &Journal, now: i64, journal_days: u32) {
    let result = Stats::load(file).and_then(|(mut stats, bad)| {
        if let Some(bad) = bad {
            log::warn!("statistics were unreadable and start again; kept as {}", bad.display());
        }
        let before = stats.clone();
        stats.absorb(journal, &localtime::local);
        stats.freeze(now - i64::from(journal_days) * 86_400, now, &localtime::local);
        if stats == before {
            Ok(())
        } else {
            stats.save(file)
        }
    });
    if let Err(e) = result {
        log::warn!("cannot update the statistics: {e}");
    }
}

impl Engine {
    /// The file at `path` as the rules see it; `folder` is the watched folder it is in.
    pub(super) fn look(&self, path: &Path, obs: &Observation, folder: Option<usize>) -> Look {
        let folder = folder.map(|i| self.folders[i].cfg.path.clone());
        Look::new(path, obs.size, obs.modified, folder, now_unix())
    }

    /// What the rules want for it; `None` = leave it where it is.
    pub(super) fn want(&self, look: &Look) -> Option<Want> {
        let d = decide(&self.config.rules, &look.subject())?;
        Some(Want {
            rule_id: d.rule.id,
            conflict: d.rule.conflict,
            action: d.rule.action,
            dest: fsops::canonical(&d.dest.resolve(&self.opts.known)),
            name: d.name,
        })
    }

    /// Where the file goes from here, and whether it was in the folder before
    /// the folder was watched.
    fn route(&self, folder: Option<usize>, look: &Look) -> (Route, bool) {
        let key = is_key_file(&look.facts());
        match folder.map(|i| &self.folders[i].cfg) {
            Some(f) => (route(f, look.created(), key), look.created() < f.added_at),
            None if key => (Route::Review, false),
            None => (Route::Act(Mode::Automatic), false),
        }
    }

    pub(super) fn verdict(&self, folder: Option<usize>, look: &Look, want: &Want, duplicate: bool) -> Verdict {
        let (route, backlog) = self.route(folder, look);
        let situation = Situation {
            route,
            backlog,
            action: want.action,
            duplicate,
            journal_ok: self.journal_ok(),
            can_recycle: &|| fsops::can_recycle(look.path(), look.facts().size),
        };
        verdict(&situation, &self.config.settings)
    }

    /// Why the file needs the user even in Automatic mode, if it does.
    pub(super) fn why_review(&self, folder: Option<usize>, look: &Look) -> Option<String> {
        match self.route(folder, look) {
            (Route::Review, true) => Why::Backlog.message(),
            (Route::Review, false) => Why::KeyFile.message(),
            _ => None,
        }
    }

    /// The copy a rule wants of this file is there.
    pub(super) fn note_copied(&mut self, path: &Path, obs: &Observation, dest: &Path) {
        self.copied.insert(path, obs.size, obs.modified, dest);
        self.copied_save.touch();
        self.settle(path);
    }

    /// The file went to `new`. If that is in a watched folder it stays there:
    /// a rule for that folder may otherwise send it on, or back, for ever.
    pub(super) fn after_placing(&mut self, path: &Path, obs: &Observation, dest: &Path, new: &Path, copy: bool) {
        if copy {
            self.note_copied(path, obs, dest);
        }
        if self.folder_for(new).is_none() {
            return;
        }
        if copy {
            self.keep(new); // for good: a copy of the copy would multiply
        } else {
            self.settle(new);
        }
    }

    // ------------------------------------------------------------ schedule

    /// Does the schedule let sorting go on by itself now?
    pub(super) fn refresh_hold(&mut self, now: i64) {
        let s = &self.config.settings.schedule;
        let hold = if s.is_default() {
            None
        } else {
            let env = Env {
                on_battery: s.hold_on_battery && power::on_battery(),
                fullscreen: s.hold_in_fullscreen && power::fullscreen(),
            };
            s.hold(&localtime::local(now), &env)
        };
        let hold = hold.map(|h| HoldState {
            kind: h.kind,
            message: h.message(),
            until: h.minutes.map(|m| now - now.rem_euclid(60) + i64::from(m) * 60),
        });
        if hold != self.hold {
            match &hold {
                Some(h) if self.hold.as_ref().is_none_or(|old| old.kind != h.kind) => log::info!("sorting waits: {:?}", h.kind),
                None => log::info!("sorting goes on"),
                _ => {}
            }
            self.hold = hold;
            self.state_dirty = true;
        }
    }

    // ------------------------------------------------------------ undo

    /// Undo a copy: to the Recycle Bin with it, but only while the original is
    /// there and still the same. The last one of a file is never removed.
    pub(super) fn undo_copy(&mut self, copy: &Path, original: &Path, size: u64) -> Result<PathBuf, UndoFail> {
        let fail = |why: String| Err(UndoFail { path: copy.to_path_buf(), why, retry: false });
        for p in [copy, original] {
            if fsops::drive_missing(p) {
                return Err(UndoFail::no_drive(copy, p));
            }
        }
        let gone = || tr!("The copy is no longer where nousort put it", "Salinan tidak lagi di tempat nousort menaruhnya");
        for (p, why) in [
            (copy, gone()),
            (original, tr!("The original is gone; the copy stays", "File asli sudah tidak ada; salinannya dibiarkan")),
        ] {
            match fsops::observe(p) {
                Ok(_) => {}
                Err(e) if undo_can_retry(&e) => return Err(UndoFail::from_err(copy, &e)),
                Err(_) => return fail(why),
            }
        }
        if let Some(why) = copies(copy, original).problem() {
            return fail(why);
        }
        let now = fsops::observe(copy).map_err(|e| UndoFail::from_err(copy, &e))?;
        let same = now.size == size
            && match is_duplicate_in_dir(copy, now.size, &[original.to_path_buf()], &Blake3Hasher) {
                Ok(hit) => hit.is_some(),
                Err(e) => return Err(UndoFail::from_err(copy, &e)),
            };
        if !same {
            return fail(tr!("The copy or the original was changed; both stay", "Salinan atau file asli sudah berubah; keduanya dibiarkan"));
        }
        if !fsops::can_recycle(copy, size) {
            return fail(tr!("This drive has no usable Recycle Bin", "Drive ini tidak punya Recycle Bin yang bisa dipakai"));
        }
        fsops::recycle(&[copy.to_path_buf()]).map_err(|e| UndoFail::from_err(copy, &e))?;
        if exists(copy) {
            return Err(UndoFail { path: copy.to_path_buf(), why: tr!("Could not recycle", "Tidak dapat dibuang"), retry: true });
        }
        log::info!("undo: copy {} removed, {} stays", copy.display(), original.display());
        Ok(original.to_path_buf())
    }

    /// Bring an empty folder back: from the Recycle Bin, or by making it again.
    pub(super) fn undo_folder(&mut self, path: &Path, deleted_at: i64) -> Result<PathBuf, UndoFail> {
        if fsops::drive_missing(path) {
            return Err(UndoFail::no_drive(path, path));
        }
        if exists(path) {
            return Ok(path.to_path_buf()); // it is back already
        }
        match fsops::restore_from_recycle(path, deleted_at) {
            Ok(true) => return Ok(path.to_path_buf()),
            Ok(false) => {}
            Err(e) => log::warn!("undo: {} not restored from the Recycle Bin: {e}", path.display()),
        }
        match fs::create_dir_all(fsops::verbatim(path)) {
            Ok(()) => Ok(path.to_path_buf()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(path.to_path_buf()),
            Err(e) => Err(UndoFail::from_err(path, &e)),
        }
    }
}
