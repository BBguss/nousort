//! Undo and "Put back": one after the other, before anything else, and in small
//! steps like the jobs ([`super::job`]), so that everything else keeps
//! answering and "Stop" works. What is left stays undoable.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::io;

use crate::core::{history, Entry, EntryRef, JobKind, JobState};

use super::{now_unix, Engine, EngineEvent, ToastKind, UndoTally};

/// What the user wants back.
pub(super) enum Wanted {
    /// The session with the latest action.
    Newest,
    /// The session a toast is about.
    FromToast(u64),
    /// Any session (History).
    Session(u64),
    Files(Vec<EntryRef>),
}

/// An undo on its way.
pub(super) struct Undoing {
    left: VecDeque<Entry>,
    total: usize,
    tally: UndoTally,
    /// All of these actions were recorded as undone.
    saved: io::Result<()>,
    sessions: BTreeSet<u64>,
    /// A whole session, not only some files of it.
    whole: Option<u64>,
    /// The sessions "Undo" went past to come to this one; `None`: it stays with
    /// this one, whatever comes of it.
    passed: Option<HashSet<u64>>,
}

impl Undoing {
    pub fn state(&self) -> JobState {
        JobState { kind: JobKind::Undo, done: self.total - self.left.len(), total: self.total }
    }
}

impl Engine {
    pub(super) fn want_back(&mut self, what: Wanted) {
        self.undo_next.push_back(what);
    }

    /// Is "Undo" at work, or about to be? Pressing it once more then does not mean
    /// the session before as well.
    pub(super) fn is_undoing_newest(&self) -> bool {
        self.undoing.as_ref().is_some_and(|u| u.passed.is_some()) || self.undo_next.iter().any(|w| matches!(w, Wanted::Newest))
    }

    /// Go on with what the user wants back; `false` if there is nothing.
    pub(super) fn undo_step(&mut self) -> bool {
        if let Some(mut u) = self.undoing.take() {
            let Some(e) = u.left.pop_front() else {
                self.end_undo(u, false);
                return true;
            };
            if self.undo_entry(&e, &mut u.tally) {
                // Right away, so that the rest can still be undone if nousort
                // is stopped in between.
                u.saved = u.saved.and(self.journal.mark_restored(&e));
            }
            self.undoing = Some(u);
            return true;
        }
        match self.undo_next.pop_front() {
            None => return false,
            Some(Wanted::Newest) => self.undo_newest(HashSet::new()),
            Some(Wanted::FromToast(id)) if self.is_spent(id) => {
                log::info!("undo of session {id} refused: nothing left in it");
                self.emit(EngineEvent::Toast(ToastKind::UndoStale));
            }
            Some(Wanted::Session(id)) if self.is_spent(id) => {
                log::info!("put back: nothing left in session {id}");
                self.nothing_to_undo();
            }
            Some(Wanted::FromToast(id) | Wanted::Session(id)) => self.undo_session(id, None),
            Some(Wanted::Files(refs)) => {
                let plan = history::to_put_back(&self.journal, &refs);
                log::info!("put back: {} of {} asked for", plan.len(), refs.len());
                let sessions: BTreeSet<u64> = plan.iter().map(|e| e.session).collect();
                self.begin_undo(plan, sessions, None, None);
            }
        }
        true
    }

    fn is_spent(&self, session: u64) -> bool {
        self.journal.is_undone(session) || self.journal.left_to_undo(session).is_empty()
    }

    /// Leave out the rest. What is back stays back, and is told.
    pub(super) fn stop_undo(&mut self) {
        self.undo_next.clear();
        if let Some(u) = self.undoing.take() {
            log::info!("undo stopped; {} step(s) left out", u.left.len());
            self.end_undo(u, true);
        }
    }

    pub(super) fn nothing_to_undo(&self) {
        self.emit(EngineEvent::Toast(UndoTally::default().toast()));
    }

    /// Undo the most recent session. One that put nothing back twice in a row
    /// (its drive is away, say) is passed over, but tried first every time.
    fn undo_newest(&mut self, passed: HashSet<u64>) {
        match self.journal.last_session_where(&|s| !passed.contains(&s)) {
            Some(session) => self.undo_session(session, Some(passed)),
            None if passed.is_empty() => {
                log::info!("undo: nothing to undo");
                self.nothing_to_undo();
            }
            None => {}
        }
    }

    /// Undo `session`. What cannot be undone now but may be later (drive
    /// missing, file busy, no access, disk full) keeps the session undoable,
    /// and the next undo tries only what is left. When nothing of what is left
    /// can be put back as things are, "Undo" goes on with the session before;
    /// this one is still not marked as undone.
    fn undo_session(&mut self, session: u64, passed: Option<HashSet<u64>>) {
        let plan: Vec<Entry> = self.journal.left_to_undo(session).into_iter().cloned().collect();
        log::info!("undo session {session}: {} steps", plan.len());
        self.begin_undo(plan, BTreeSet::from([session]), Some(session), passed);
    }

    /// `plan`: newest first.
    fn begin_undo(&mut self, plan: Vec<Entry>, sessions: BTreeSet<u64>, whole: Option<u64>, passed: Option<HashSet<u64>>) {
        for &session in &sessions {
            self.end_session(session);
        }
        let (total, left) = (plan.len(), plan.into());
        self.undoing = Some(Undoing { left, total, tally: UndoTally::default(), saved: Ok(()), sessions, whole, passed });
    }

    /// Nothing is added to `session` any more: it is about to be undone.
    fn end_session(&mut self, session: u64) {
        self.end_auto_session();
        // Moves after an undo start a new session, never join the undone one.
        self.clock.close();
        self.jobs.stop_session(session);
        self.tidy.retain(|t| t.session != session);
        if self.once.is_some_and(|(id, _)| id == session) {
            self.once = None;
        }
        // Files the user chose and that are not in a watched folder stay; the
        // others wait their turn like any other file.
        self.pending.retain(|_, p| p.session != Some(session) || p.folder.is_some());
        for p in self.pending.values_mut().filter(|p| p.session == Some(session)) {
            p.session = None;
            p.forced = false;
        }
    }

    /// `stopped`: the user did not want to wait for all of it.
    fn end_undo(&mut self, u: Undoing, stopped: bool) {
        let mut saved = u.saved;
        for &session in &u.sessions {
            saved = saved.and(self.journal.finish_undo(session));
        }
        self.journal.came_back(&u.tally.back);
        self.recount_today(now_unix());
        self.state_dirty = true;
        let tally = u.tally;
        let stuck = tally.back.is_empty() && tally.waiting > 0;
        let mut go_on = None;
        if let Some(session) = u.whole.filter(|_| !stopped) {
            let known_stuck = if stuck { !self.undo_stuck.insert(session) } else { self.undo_stuck.remove(&session) };
            if tally.waiting > 0 {
                log::info!("undo session {session} incomplete; it can be retried");
            } else if tally.failed > 0 {
                log::info!("undo session {session}: {} file(s) cannot be put back", tally.failed);
                saved = saved.and(self.journal.pass_over(session));
            }
            go_on = u.passed.filter(|_| stuck && known_stuck).map(|mut passed| {
                log::info!("undo session {session} is still stuck; going on with the one before");
                passed.insert(session);
                passed
            });
        }
        if let Err(e) = saved {
            log::warn!("cannot record undo in journal: {e}");
        }
        if !(stopped && tally.back.is_empty() && tally.failed == 0) {
            self.emit(EngineEvent::Toast(tally.toast()));
        }
        if let Some(passed) = go_on {
            self.undo_newest(passed);
        }
    }
}
