//! Background work for the settings window. Each lane is one thread doing one
//! job after the other, so nothing slow runs on the window's own thread. Where
//! only the newest answer counts, a new job stops the ones before it.

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};

type Job<T> = Box<dyn FnOnce(&AtomicBool) -> T + Send>;

struct Task<T> {
    tag: u64,
    stop: Arc<AtomicBool>,
    job: Job<T>,
}

struct Lane<T> {
    tasks: Sender<Task<T>>,
    /// Stop flags of the jobs that are not done yet.
    stops: Vec<Weak<AtomicBool>>,
}

impl<T> Lane<T> {
    fn stop(&mut self) {
        for s in self.stops.drain(..).filter_map(|s| s.upgrade()) {
            s.store(true, Ordering::Relaxed);
        }
    }
}

/// A job that ended, with the tag it was given.
#[derive(Debug, PartialEq, Eq)]
pub struct Done<T> {
    pub tag: u64,
    /// `None`: it was stopped (or broke down).
    pub answer: Option<T>,
}

pub struct Lanes<T> {
    lanes: HashMap<&'static str, Lane<T>>,
    tx: Sender<Done<T>>,
    rx: Receiver<Done<T>>,
}

impl<T: Send + 'static> Default for Lanes<T> {
    fn default() -> Self {
        Lanes::new()
    }
}

impl<T: Send + 'static> Lanes<T> {
    pub fn new() -> Lanes<T> {
        let (tx, rx) = mpsc::channel();
        Lanes { lanes: HashMap::new(), tx, rx }
    }

    /// Do `job` after the others in `lane`. It gets a flag that is set when
    /// its answer is no longer wanted.
    pub fn queue(&mut self, lane: &'static str, tag: u64, job: impl FnOnce(&AtomicBool) -> T + Send + 'static) {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::downgrade(&stop);
        let task = Task { tag, stop, job: Box::new(job) };
        let l = self.lanes.entry(lane).or_insert_with(|| start(lane, self.tx.clone()));
        l.stops.retain(|s| s.strong_count() > 0);
        l.stops.push(flag);
        if l.tasks.send(task).is_err() {
            // No thread could be started: say so rather than never answer.
            let _ = self.tx.send(Done { tag, answer: None });
            self.lanes.remove(lane);
        }
    }

    /// Do `job` instead of everything `lane` still has to do.
    pub fn replace(&mut self, lane: &'static str, tag: u64, job: impl FnOnce(&AtomicBool) -> T + Send + 'static) {
        self.stop(lane);
        self.queue(lane, tag, job);
    }

    pub fn stop(&mut self, lane: &str) {
        if let Some(l) = self.lanes.get_mut(lane) {
            l.stop();
        }
    }

    /// The jobs that ended since the last call.
    pub fn done(&self) -> Vec<Done<T>> {
        self.rx.try_iter().collect()
    }
}

impl<T> Drop for Lanes<T> {
    /// The threads are not waited for: they end after the job they are in.
    fn drop(&mut self) {
        self.lanes.values_mut().for_each(Lane::stop);
    }
}

fn start<T: Send + 'static>(name: &str, done: Sender<Done<T>>) -> Lane<T> {
    let (tasks, rx) = mpsc::channel::<Task<T>>();
    let _ = std::thread::Builder::new().name(format!("nousort-{name}")).spawn(move || {
        for Task { tag, stop, job } in rx {
            let stopped = || stop.load(Ordering::Relaxed);
            let answer = if stopped() { None } else { catch_unwind(AssertUnwindSafe(|| job(&stop))).ok() };
            if done.send(Done { tag, answer: answer.filter(|_| !stopped()) }).is_err() {
                return;
            }
        }
    });
    Lane { tasks, stops: Vec::new() }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn wait<T: Send + 'static>(l: &Lanes<T>, n: usize) -> Vec<Done<T>> {
        let end = Instant::now() + Duration::from_secs(20);
        let mut out = Vec::new();
        while out.len() < n && Instant::now() < end {
            out.extend(l.done());
            std::thread::sleep(Duration::from_millis(2));
        }
        out
    }

    /// Runs until it is told to stop.
    fn endless(stop: &AtomicBool) -> u32 {
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        0
    }

    #[test]
    fn queued_jobs_all_answer_in_order() {
        let mut l = Lanes::new();
        for i in 0..5u32 {
            l.queue("a", u64::from(i), move |_| i * 10);
        }
        let want: Vec<_> = (0..5u32).map(|i| Done { tag: u64::from(i), answer: Some(i * 10) }).collect();
        assert_eq!(wait(&l, 5), want);
    }

    #[test]
    fn a_new_job_stops_the_ones_before_it() {
        let mut l = Lanes::new();
        l.queue("a", 1, endless);
        l.queue("a", 2, |_| 2);
        l.replace("a", 3, |_| 3);
        let want = [Done { tag: 1, answer: None }, Done { tag: 2, answer: None }, Done { tag: 3, answer: Some(3) }];
        assert_eq!(wait(&l, 3), want);
    }

    #[test]
    fn lanes_do_not_wait_for_each_other() {
        let mut l = Lanes::new();
        l.queue("slow", 1, endless);
        l.queue("quick", 2, |_| 2);
        assert_eq!(wait(&l, 1), [Done { tag: 2, answer: Some(2) }]);
        l.stop("slow");
        l.stop("nothing here");
        assert_eq!(wait(&l, 1), [Done { tag: 1, answer: None }]);
    }

    #[test]
    fn a_job_that_breaks_down_does_not_end_the_lane() {
        let mut l = Lanes::new();
        l.queue("a", 1, |_| -> u32 { panic!("expected in this test") });
        l.queue("a", 2, |_| 2);
        assert_eq!(wait(&l, 2), [Done { tag: 1, answer: None }, Done { tag: 2, answer: Some(2) }]);
    }
}
