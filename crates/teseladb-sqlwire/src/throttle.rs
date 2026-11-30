//! Failed password attempts of the ports of the SQL (025 FR-071, FR-076): each source address and each user (or
//! credential) may fail so many times in a window, after which its attempts are refused until the window ends,
//! right password or not. A guesser gets a few tries a minute instead of as many as the node can verify.
//!
//! The drivers' port has no such limit; these are the node's conservative defaults. A refused attempt of the BI
//! port gets the same `28P01` as a wrong password, so the answer says nothing of whether the user exists or of
//! the limit. The windows live in the node's memory, a bounded number of them; without a clock in this crate the
//! server gives the time.

use std::collections::BTreeMap;

/// Failures of one user (or credential) in a window before its attempts are refused.
pub const MAX_FAILURES_PER_USER: u32 = 10;
/// Failures from one address in a window before its attempts are refused: more than a user's, since many clients
/// may share an address.
pub const MAX_FAILURES_PER_ADDRESS: u32 = 30;
/// The window, in milliseconds.
pub const WINDOW_MS: u64 = 60_000;
/// The most addresses and users followed at once: past it a new one is not followed until old windows end.
pub const MAX_KEYS: usize = 100_000;

#[derive(Clone, Copy, Debug)]
struct Window {
    start_ms: u64,
    failures: u32,
}

/// The failed attempts of the node, by address and by user.
#[derive(Debug, Default)]
pub struct FailedLogins {
    windows: BTreeMap<String, Window>,
}

fn address_key(address: &str) -> String {
    format!("a:{address}")
}

fn user_key(user: &str) -> String {
    format!("u:{user}")
}

impl FailedLogins {
    /// No failure followed yet.
    #[must_use]
    pub const fn new() -> FailedLogins {
        FailedLogins { windows: BTreeMap::new() }
    }

    fn over(&self, key: &str, max: u32, now_ms: u64) -> bool {
        self.windows
            .get(key)
            .is_some_and(|w| now_ms.saturating_sub(w.start_ms) < WINDOW_MS && w.failures >= max)
    }

    /// Whether an attempt from `address` as `user` (`None` when the attempt names no user before it is verified)
    /// is refused at `now_ms` without being verified.
    #[must_use]
    pub fn refuses(&self, address: &str, user: Option<&str>, now_ms: u64) -> bool {
        self.over(&address_key(address), MAX_FAILURES_PER_ADDRESS, now_ms)
            || user.is_some_and(|u| self.over(&user_key(u), MAX_FAILURES_PER_USER, now_ms))
    }

    /// An attempt from `address` as `user` failed at `now_ms`.
    pub fn failed(&mut self, address: &str, user: Option<&str>, now_ms: u64) {
        self.bump(address_key(address), now_ms);
        if let Some(u) = user {
            self.bump(user_key(u), now_ms);
        }
    }

    /// `user` signed in: its failures are forgotten. Its address keeps its own, which other users share.
    pub fn succeeded(&mut self, user: &str) {
        self.windows.remove(&user_key(user));
    }

    /// The addresses and users followed now.
    #[must_use]
    pub fn followed(&self) -> usize {
        self.windows.len()
    }

    fn bump(&mut self, key: String, now_ms: u64) {
        if !self.windows.contains_key(&key) && self.windows.len() >= MAX_KEYS {
            self.windows.retain(|_, w| now_ms.saturating_sub(w.start_ms) < WINDOW_MS);
            if self.windows.len() >= MAX_KEYS {
                return;
            }
        }
        let w = self.windows.entry(key).or_insert(Window { start_ms: now_ms, failures: 0 });
        if now_ms.saturating_sub(w.start_ms) >= WINDOW_MS {
            *w = Window { start_ms: now_ms, failures: 0 };
        }
        w.failures = w.failures.saturating_add(1);
    }
}
