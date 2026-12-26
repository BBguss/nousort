//! What the user started and takes long: processing Review, cleaning up,
//! removing duplicates, undoing. It is done step by step, so that everything else goes on
//! in between and the user can stop it.

use std::collections::VecDeque;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Review,
    CleanUp,
    Duplicates,
    /// Taking a session, or files of it, back.
    Undo,
}

/// How far the running job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct JobState {
    pub kind: JobKind,
    pub done: usize,
    pub total: usize,
}

#[derive(Debug)]
struct Job<S> {
    kind: JobKind,
    session: u64,
    total: usize,
    left: VecDeque<S>,
}

/// The jobs in the order they were started; one runs at a time.
#[derive(Debug)]
pub struct Jobs<S>(VecDeque<Job<S>>);

impl<S> Default for Jobs<S> {
    fn default() -> Self {
        Jobs(VecDeque::new())
    }
}

impl<S> Jobs<S> {
    /// Add a job; its actions belong to `session`.
    pub fn start(&mut self, kind: JobKind, session: u64, steps: Vec<S>) {
        if !steps.is_empty() {
            self.0.push_back(Job { kind, session, total: steps.len(), left: steps.into() });
        }
    }

    /// The next step to do, and its session. A job counts as running until the
    /// call after its last step.
    pub fn take(&mut self) -> Option<(u64, S)> {
        while let Some(job) = self.0.front_mut() {
            if let Some(step) = job.left.pop_front() {
                return Some((job.session, step));
            }
            self.0.pop_front();
        }
        None
    }

    pub fn is_idle(&self) -> bool {
        self.0.is_empty()
    }

    /// The session of the running job.
    pub fn session(&self) -> Option<u64> {
        self.0.front().map(|j| j.session)
    }

    pub fn state(&self) -> Option<JobState> {
        self.0.front().map(|j| JobState { kind: j.kind, done: j.total - j.left.len(), total: j.total })
    }

    /// Leave out everything that is still to do. Returns how much that was.
    pub fn stop(&mut self) -> usize {
        self.0.drain(..).map(|j| j.left.len()).sum()
    }

    /// Leave out the steps for which `out` holds, as if they had not been asked for.
    pub fn leave_out(&mut self, out: impl Fn(&S) -> bool) {
        for job in &mut self.0 {
            let before = job.left.len();
            job.left.retain(|s| !out(s));
            job.total -= before - job.left.len();
        }
    }

    /// The same for one session.
    pub fn stop_session(&mut self, session: u64) {
        self.0.retain(|j| j.session != session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two() -> Jobs<&'static str> {
        let mut jobs = Jobs::default();
        jobs.start(JobKind::Review, 5, vec!["a", "b"]);
        jobs.start(JobKind::CleanUp, 6, vec!["c"]);
        jobs
    }

    #[test]
    fn one_job_after_the_other() {
        let mut jobs = two();
        let state = |kind, done, total| Some(JobState { kind, done, total });
        assert_eq!((jobs.state(), jobs.session()), (state(JobKind::Review, 0, 2), Some(5)));
        assert_eq!(jobs.take(), Some((5, "a")));
        assert_eq!(jobs.state(), state(JobKind::Review, 1, 2));
        assert_eq!(jobs.take(), Some((5, "b")));
        assert_eq!((jobs.state(), jobs.session()), (state(JobKind::Review, 2, 2), Some(5)), "the last step is being done");
        assert_eq!(jobs.take(), Some((6, "c")));
        assert_eq!(jobs.state(), state(JobKind::CleanUp, 1, 1));
        assert_eq!(jobs.take(), None);
        assert!(jobs.is_idle() && jobs.state().is_none() && jobs.session().is_none());
    }

    #[test]
    fn nothing_to_do_is_no_job() {
        let mut jobs: Jobs<&str> = Jobs::default();
        jobs.start(JobKind::Duplicates, 7, vec![]);
        assert!(jobs.is_idle());
    }

    #[test]
    fn single_steps_can_be_left_out() {
        let mut jobs = two();
        jobs.take();
        jobs.leave_out(|s| *s != "x" && *s != "a");
        assert_eq!(jobs.state(), Some(JobState { kind: JobKind::Review, done: 1, total: 1 }));
        assert_eq!(jobs.take(), None);
        let mut jobs = two();
        jobs.leave_out(|s| *s == "a");
        assert_eq!((jobs.take(), jobs.take(), jobs.take()), (Some((5, "b")), Some((6, "c")), None));
    }

    #[test]
    fn stopping_leaves_out_the_rest() {
        let mut jobs = two();
        jobs.take();
        assert_eq!(jobs.stop(), 2);
        assert!(jobs.is_idle());

        let mut jobs = two();
        jobs.stop_session(5);
        assert_eq!(jobs.take(), Some((6, "c")));
        jobs.stop_session(5);
        assert_eq!(jobs.session(), Some(6));
    }
}
