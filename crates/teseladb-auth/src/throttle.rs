//! Failed password attempts of the node (013, 025 FR-071, FR-076): each source address and each user may fail so
//! many times in a window, after which its attempts are refused until the window ends, right password or not. A
//! guesser gets a few tries a minute instead of as many as the node can verify.
//!
//! One table per node, shared by the drivers' port (SCRAM-SHA-1, SCRAM-SHA-256 and PLAIN), the BI port and
//! Flight SQL. A refused attempt gets the same answer a wrong password gets on its port, so the answer says nothing
//! of whether the user exists or of the limit. The windows live in the node's memory, a bounded number of them;
//! the caller gives the time.

use std::collections::BTreeMap;

/// Failures of one user (`user@authSource`) in a window before its attempts are refused.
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

/// The key of a user: its name and its authentication database.
#[must_use]
pub fn user_key(user: &str, db: &str) -> String {
    format!("{user}@{db}")
}

/// The address the limit follows for a client at `peer` (`ip:port`, `[ip]:port` or a bare address): its IP without
/// the port, so that every connection of a client counts together.
#[must_use]
pub fn address_of(peer: &str) -> String {
    // Read as text: a logic crate does not use the network's types (scripts/check-deps.sh).
    let is_port = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    let host = match peer.strip_prefix('[') {
        Some(rest) => rest
            .split_once("]:")
            .filter(|&(ip, port)| !ip.is_empty() && is_port(port))
            .map(|(ip, _)| ip),
        None => peer
            .rsplit_once(':')
            .filter(|&(ip, port)| !ip.is_empty() && !ip.contains(':') && is_port(port))
            .map(|(ip, _)| ip),
    };
    host.unwrap_or(peer).to_owned()
}

fn address_slot(address: &str) -> String {
    format!("a:{address}")
}

fn user_slot(user: &str) -> String {
    format!("u:{user}")
}

impl FailedLogins {
    /// No failure followed yet.
    #[must_use]
    pub const fn new() -> FailedLogins {
        FailedLogins { windows: BTreeMap::new() }
    }

    fn over(&self, slot: &str, max: u32, now_ms: u64) -> bool {
        self.windows
            .get(slot)
            .is_some_and(|w| now_ms.saturating_sub(w.start_ms) < WINDOW_MS && w.failures >= max)
    }

    /// Whether an attempt from `address` as `user` (either `None` when unknown before the attempt is verified) is
    /// refused at `now_ms` without being verified.
    #[must_use]
    pub fn refuses(&self, address: Option<&str>, user: Option<&str>, now_ms: u64) -> bool {
        address.is_some_and(|a| self.over(&address_slot(a), MAX_FAILURES_PER_ADDRESS, now_ms))
            || user.is_some_and(|u| self.over(&user_slot(u), MAX_FAILURES_PER_USER, now_ms))
    }

    /// An attempt from `address` as `user` failed at `now_ms`.
    pub fn failed(&mut self, address: Option<&str>, user: Option<&str>, now_ms: u64) {
        if let Some(a) = address {
            self.bump(address_slot(a), now_ms);
        }
        if let Some(u) = user {
            self.bump(user_slot(u), now_ms);
        }
    }

    /// `user` signed in: its failures are forgotten. Its address keeps its own, which other users share.
    pub fn succeeded(&mut self, user: &str) {
        self.windows.remove(&user_slot(user));
    }

    /// The addresses and users followed now.
    #[must_use]
    pub fn followed(&self) -> usize {
        self.windows.len()
    }

    fn bump(&mut self, slot: String, now_ms: u64) {
        if !self.windows.contains_key(&slot) && self.windows.len() >= MAX_KEYS {
            self.windows.retain(|_, w| now_ms.saturating_sub(w.start_ms) < WINDOW_MS);
            if self.windows.len() >= MAX_KEYS {
                return;
            }
        }
        let w = self.windows.entry(slot).or_insert(Window { start_ms: now_ms, failures: 0 });
        if now_ms.saturating_sub(w.start_ms) >= WINDOW_MS {
            *w = Window { start_ms: now_ms, failures: 0 };
        }
        w.failures = w.failures.saturating_add(1);
    }
}
