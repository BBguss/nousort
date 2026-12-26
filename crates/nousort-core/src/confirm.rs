//! One-time confirmation tokens for destructive actions.
//!
//! The backend never acts on a "yes" from the settings page alone: when an
//! action needs the user's confirmation it is parked here with a random nonce,
//! the page shows its dialog, and only an echo of that nonce (once, within
//! [`CONFIRM_TTL_SECS`]) releases the action. The randomness and the clock are
//! injected so this is pure and testable.

/// How long a pending confirmation stays valid, in seconds.
pub const CONFIRM_TTL_SECS: i64 = 120;
/// At most this many confirmations wait at once; the oldest goes first.
pub const MAX_PENDING: usize = 8;

/// Why a nonce did not release its action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmError {
    /// Never issued, already used, cancelled or pushed out.
    Unknown,
    /// Issued, but older than [`CONFIRM_TTL_SECS`] (now removed).
    Expired,
}

struct Pending<A> {
    nonce: String,
    expires: i64,
    action: A,
}

/// Actions waiting for confirmation, each behind its own nonce.
pub struct PendingConfirms<A> {
    items: Vec<Pending<A>>,
}

impl<A> Default for PendingConfirms<A> {
    fn default() -> Self {
        Self { items: Vec::new() }
    }
}

/// Lowercase hex of `bytes`.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Equal strings, compared without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl<A> PendingConfirms<A> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Park `action` and return its nonce (hex of `random`, which must come
    /// from a cryptographic source). `now` is in seconds on any clock that
    /// only moves forward.
    pub fn issue(&mut self, random: [u8; 16], action: A, now: i64) -> String {
        self.prune(now);
        while self.items.len() >= MAX_PENDING {
            self.items.remove(0);
        }
        let nonce = hex(&random);
        // A repeated nonce (only with a broken random source) replaces nothing:
        // the older entry is dropped so a nonce always names one action.
        self.items.retain(|p| p.nonce != nonce);
        self.items.push(Pending { nonce: nonce.clone(), expires: now + CONFIRM_TTL_SECS, action });
        nonce
    }

    /// Release the action behind `nonce`. It is removed whatever the outcome,
    /// so a nonce works at most once.
    pub fn consume(&mut self, nonce: &str, now: i64) -> Result<A, ConfirmError> {
        let i = self.items.iter().position(|p| same(&p.nonce, nonce)).ok_or(ConfirmError::Unknown)?;
        let p = self.items.remove(i);
        if now > p.expires {
            return Err(ConfirmError::Expired);
        }
        Ok(p.action)
    }

    /// Drop the action behind `nonce` (the user said no). Whether it was there.
    pub fn cancel(&mut self, nonce: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|p| !same(&p.nonce, nonce));
        before != self.items.len()
    }

    /// Drop everything that has expired.
    pub fn prune(&mut self, now: i64) {
        self.items.retain(|p| now <= p.expires);
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rnd(n: u8) -> [u8; 16] {
        [n; 16]
    }

    #[test]
    fn issue_then_consume_once() {
        let mut p = PendingConfirms::new();
        let n = p.issue(rnd(7), "delete", 1000);
        assert_eq!(n.len(), 32);
        assert!(n.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(p.consume(&n, 1001), Ok("delete"));
        // Single use.
        assert_eq!(p.consume(&n, 1001), Err(ConfirmError::Unknown));
        assert!(p.is_empty());
    }

    #[test]
    fn wrong_nonce_is_refused_and_keeps_the_action() {
        let mut p = PendingConfirms::new();
        let n = p.issue(rnd(0xab), 42, 0);
        assert_eq!(p.consume("", 0), Err(ConfirmError::Unknown));
        assert_eq!(p.consume(&hex(&rnd(2)), 0), Err(ConfirmError::Unknown));
        assert_eq!(p.consume(&n[..31], 0), Err(ConfirmError::Unknown));
        assert_eq!(p.consume(&n.to_uppercase(), 0), Err(ConfirmError::Unknown));
        assert_eq!(p.consume(&n, 0), Ok(42));
    }

    #[test]
    fn expires_after_the_ttl() {
        let mut p = PendingConfirms::new();
        let a = p.issue(rnd(1), 'a', 100);
        let b = p.issue(rnd(2), 'b', 100);
        assert_eq!(p.consume(&a, 100 + CONFIRM_TTL_SECS), Ok('a'), "still valid at the limit");
        assert_eq!(p.consume(&b, 101 + CONFIRM_TTL_SECS), Err(ConfirmError::Expired));
        // An expired nonce is gone after the first try.
        assert_eq!(p.consume(&b, 101 + CONFIRM_TTL_SECS), Err(ConfirmError::Unknown));
    }

    #[test]
    fn prune_drops_expired() {
        let mut p = PendingConfirms::new();
        p.issue(rnd(1), 1, 0);
        let keep = p.issue(rnd(2), 2, 100);
        p.prune(CONFIRM_TTL_SECS + 1);
        assert_eq!(p.len(), 1);
        assert_eq!(p.consume(&keep, CONFIRM_TTL_SECS + 1), Ok(2));
    }

    #[test]
    fn cancel_removes() {
        let mut p = PendingConfirms::new();
        let n = p.issue(rnd(3), (), 0);
        assert!(p.cancel(&n));
        assert!(!p.cancel(&n));
        assert_eq!(p.consume(&n, 0), Err(ConfirmError::Unknown));
    }

    #[test]
    fn several_pending_are_independent() {
        let mut p = PendingConfirms::new();
        let a = p.issue(rnd(1), "a", 0);
        let b = p.issue(rnd(2), "b", 0);
        assert_ne!(a, b);
        assert_eq!(p.consume(&b, 1), Ok("b"));
        assert_eq!(p.consume(&a, 1), Ok("a"));
    }

    #[test]
    fn oldest_pushed_out_beyond_the_limit() {
        let mut p = PendingConfirms::new();
        let first = p.issue(rnd(0), 0, 0);
        for i in 1..=MAX_PENDING as u8 {
            p.issue(rnd(i), i, 0);
        }
        assert_eq!(p.len(), MAX_PENDING);
        assert_eq!(p.consume(&first, 0), Err(ConfirmError::Unknown));
    }

    #[test]
    fn repeated_random_replaces_the_older_entry() {
        let mut p = PendingConfirms::new();
        let a = p.issue(rnd(9), "old", 0);
        let b = p.issue(rnd(9), "new", 0);
        assert_eq!(a, b);
        assert_eq!(p.len(), 1);
        assert_eq!(p.consume(&b, 0), Ok("new"));
    }
}
