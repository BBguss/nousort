//! Rules that wait for their destination: its drive is missing or full. A
//! waiting rule moves nothing; it is looked at again after a wait that grows
//! while nothing changes, and at once when a drive comes or goes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// First and longest wait before a waiting rule is looked at again.
pub const WAIT_MIN: Duration = Duration::from_secs(2);
pub const WAIT_MAX: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitReason {
    DriveMissing,
    /// The file that did not fit had this many bytes.
    Full(u64),
}

#[derive(Debug, Clone)]
struct Wait {
    dest: PathBuf,
    reason: WaitReason,
    /// `false`: let go, but not proven to work yet (keeps the wait growing).
    held: bool,
    next: Instant,
    wait: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct WaitingRules(BTreeMap<u32, Wait>);

impl WaitingRules {
    /// Rule `id` has to wait for `dest`. `true` if it did not already.
    pub fn hold(&mut self, id: u32, dest: &Path, reason: WaitReason, now: Instant) -> bool {
        // Let go and stuck again: carry on with the longer wait.
        let wait = match self.0.get(&id) {
            Some(w) if w.held => return false,
            Some(w) => (w.wait * 2).min(WAIT_MAX),
            None => WAIT_MIN,
        };
        self.0.insert(id, Wait { dest: dest.to_path_buf(), reason, held: true, next: now + wait, wait });
        true
    }

    pub fn is_held(&self, id: u32) -> bool {
        self.0.get(&id).is_some_and(|w| w.held)
    }

    /// Look at every waiting rule whose time has come. `ready` says whether
    /// its destination can take files again; those rules are let go and
    /// returned (the caller then rescans), the others wait longer.
    pub fn retry(&mut self, now: Instant, ready: &dyn Fn(&Path, WaitReason) -> bool) -> Vec<u32> {
        let mut freed = Vec::new();
        for (&id, w) in self.0.iter_mut().filter(|(_, w)| w.held && w.next <= now) {
            if ready(&w.dest, w.reason) {
                w.held = false;
                freed.push(id);
            } else {
                w.wait = (w.wait * 2).min(WAIT_MAX);
                w.next = now + w.wait;
            }
        }
        freed
    }

    /// Something changed (a drive came or went, the user asked): look at every
    /// waiting rule on the next [`WaitingRules::retry`], with short waits again.
    pub fn hurry(&mut self, now: Instant) {
        for w in self.0.values_mut().filter(|w| w.held) {
            w.next = now;
            w.wait = WAIT_MIN;
        }
    }

    /// Rule `id` moved a file: forget its earlier waits.
    pub fn worked(&mut self, id: u32) {
        self.0.remove(&id);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// The waiting rules by id: (rule, destination, why).
    pub fn iter(&self) -> impl Iterator<Item = (u32, &Path, WaitReason)> {
        self.0.iter().filter(|(_, w)| w.held).map(|(&id, w)| (id, w.dest.as_path(), w.reason))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "X:/Text";

    fn held(w: &WaitingRules) -> Vec<u32> {
        w.iter().map(|(id, _, _)| id).collect()
    }

    #[test]
    fn comes_back_when_the_drive_does() {
        let t = Instant::now();
        let mut w = WaitingRules::default();
        assert!(w.hold(4, Path::new(D), WaitReason::DriveMissing, t));
        assert!(!w.hold(4, Path::new(D), WaitReason::DriveMissing, t), "already waiting: no second warning");
        assert!(w.is_held(4) && !w.is_held(5));
        assert_eq!(w.iter().collect::<Vec<_>>(), [(4, Path::new(D), WaitReason::DriveMissing)]);
        // Not looked at before its time, then again and again until it is there.
        assert!(w.retry(t, &|_, _| panic!("too early")).is_empty());
        assert!(w.retry(t + WAIT_MIN, &|_, _| false).is_empty());
        assert!(w.is_held(4));
        assert_eq!(w.retry(t + WAIT_MIN * 3, &|d, _| d == Path::new(D)), [4]);
        assert!(!w.is_held(4) && held(&w).is_empty());
    }

    #[test]
    fn waits_grow_up_to_the_longest() {
        let mut t = Instant::now();
        let mut w = WaitingRules::default();
        w.hold(1, Path::new(D), WaitReason::Full(9), t);
        let mut waits = Vec::new();
        for _ in 0..7 {
            let start = t;
            loop {
                t += Duration::from_secs(1);
                let looked = std::cell::Cell::new(false);
                w.retry(t, &|_, why| {
                    assert_eq!(why, WaitReason::Full(9));
                    looked.set(true);
                    false
                });
                if looked.get() {
                    break;
                }
            }
            waits.push((t - start).as_secs());
        }
        assert_eq!(waits, [2, 4, 8, 16, 32, 60, 60]);
        // A drive event: now, and short waits again.
        w.hurry(t);
        assert_eq!(w.retry(t, &|_, _| true), [1]);
    }

    #[test]
    fn stuck_again_waits_longer_until_it_works() {
        let t = Instant::now();
        let mut w = WaitingRules::default();
        w.hold(1, Path::new(D), WaitReason::Full(9), t);
        assert_eq!(w.retry(t + WAIT_MIN, &|_, _| true), [1]);
        // It said "enough room", but the move failed again: no 2-second loop.
        assert!(w.hold(1, Path::new(D), WaitReason::Full(9), t + WAIT_MIN));
        assert!(w.retry(t + WAIT_MIN * 2, &|_, _| true).is_empty());
        assert_eq!(w.retry(t + WAIT_MIN * 3, &|_, _| true), [1]);
        w.worked(1);
        assert!(w.hold(1, Path::new(D), WaitReason::Full(9), t));
        assert_eq!(w.retry(t + WAIT_MIN, &|_, _| true), [1]);
    }
}
