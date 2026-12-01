//! Failed password attempts of the node (013, 025 FR-071, FR-076): each source address and each user may fail so
//! many times in a window, after which its attempts are refused until the window ends, right password or not. A
//! guesser gets a few tries a minute instead of as many as the node can verify.
//!
//! One table per node, shared by the drivers' port (SCRAM-SHA-1, SCRAM-SHA-256 and PLAIN), the BI port and
//! Flight SQL. A refused attempt gets the same answer a wrong password gets on its port, so the answer says nothing
//! of whether the user exists or of the limit. The windows live in the node's memory, a bounded number of them;
//! the caller gives the time.
//!
//! Addresses and users are followed apart, each up to its own bound: a flood of new addresses (an IPv6 client has
//! as many as it wants) cannot push the users out, so a user's failures are counted whatever else fails meanwhile.
//! The callers count only users that exist, which a client cannot make up. An IPv6 address counts for its `/64`,
//! the block one client is given, so that the addresses of one network count together.

use std::collections::BTreeMap;

/// Failures of one user (`user@authSource`) in a window before its attempts are refused.
pub const MAX_FAILURES_PER_USER: u32 = 10;
/// Failures from one address in a window before its attempts are refused: more than a user's, since many clients
/// may share an address.
pub const MAX_FAILURES_PER_ADDRESS: u32 = 30;
/// The window, in milliseconds.
pub const WINDOW_MS: u64 = 60_000;
/// The most addresses and users followed at once.
pub const MAX_KEYS: usize = 100_000;
/// The most addresses followed at once: past it a new address is not followed until old windows end.
pub const MAX_ADDRESSES: usize = MAX_KEYS / 2;
/// The most users followed at once, apart from the addresses: no flood of addresses takes their room.
pub const MAX_USERS: usize = MAX_KEYS - MAX_ADDRESSES;
/// The groups of 16 bits of an IPv6 address that name the block a client is given (`/64`).
const IPV6_BLOCK_GROUPS: usize = 4;

#[derive(Clone, Copy, Debug)]
struct Window {
    start_ms: u64,
    failures: u32,
}

/// Windows of one kind (addresses or users), up to `max` of them.
#[derive(Debug, Default)]
struct Windows {
    by_key: BTreeMap<String, Window>,
}

impl Windows {
    const fn new() -> Windows {
        Windows { by_key: BTreeMap::new() }
    }

    fn over(&self, key: &str, max_failures: u32, now_ms: u64) -> bool {
        self.by_key.get(key).is_some_and(|w| {
            now_ms.saturating_sub(w.start_ms) < WINDOW_MS && w.failures >= max_failures
        })
    }

    fn bump(&mut self, key: String, max_keys: usize, now_ms: u64) {
        if !self.by_key.contains_key(&key) && self.by_key.len() >= max_keys {
            self.by_key.retain(|_, w| now_ms.saturating_sub(w.start_ms) < WINDOW_MS);
            if self.by_key.len() >= max_keys {
                return;
            }
        }
        let w = self.by_key.entry(key).or_insert(Window { start_ms: now_ms, failures: 0 });
        if now_ms.saturating_sub(w.start_ms) >= WINDOW_MS {
            *w = Window { start_ms: now_ms, failures: 0 };
        }
        w.failures = w.failures.saturating_add(1);
    }
}

/// The failed attempts of the node, by address and by user.
#[derive(Debug, Default)]
pub struct FailedLogins {
    addresses: Windows,
    users: Windows,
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

/// The `/64` block of the IPv6 address `text` (its zone aside), as `a:b:c:d::/64`; an IPv4 address written as IPv6
/// (`::ffff:10.0.0.1`) is that IPv4 address. `None` for text that is not an IPv6 address.
fn ipv6_block(text: &str) -> Option<String> {
    let text = text.split_once('%').map_or(text, |(address, _)| address);
    if !text.contains(':') {
        return None;
    }
    if let Some(v4) = text.strip_prefix("::ffff:").or_else(|| text.strip_prefix("::FFFF:"))
        && v4.contains('.')
    {
        return Some(v4.to_owned());
    }
    // Groups of one to four hex digits between single colons: an empty group (`1:::2`, a second `::`, a colon at
    // either end) or a sign is not an address.
    let groups = |part: &str| -> Option<Vec<u16>> {
        if part.is_empty() {
            return Some(Vec::new());
        }
        part.split(':')
            .map(|g| {
                let digits =
                    !g.is_empty() && g.len() <= 4 && g.bytes().all(|b| b.is_ascii_hexdigit());
                if digits { u16::from_str_radix(g, 16).ok() } else { None }
            })
            .collect()
    };
    let full: Vec<u16> = match text.split_once("::") {
        Some((head, tail)) => {
            let (head, tail) = (groups(head)?, groups(tail)?);
            // `::` stands for one group of zeros at least.
            let missing = 8_usize.checked_sub(head.len() + tail.len()).filter(|&m| m > 0)?;
            head.into_iter().chain(std::iter::repeat_n(0, missing)).chain(tail).collect()
        }
        None => groups(text)?,
    };
    if full.len() != 8 {
        return None;
    }
    let block: Vec<String> = full[..IPV6_BLOCK_GROUPS].iter().map(|g| format!("{g:x}")).collect();
    Some(format!("{}::/64", block.join(":")))
}

/// The key an address is followed by: an IPv6 address by its `/64`, any other as it is.
fn address_key(address: &str) -> String {
    ipv6_block(address).unwrap_or_else(|| address.to_owned())
}

impl FailedLogins {
    /// No failure followed yet.
    #[must_use]
    pub const fn new() -> FailedLogins {
        FailedLogins { addresses: Windows::new(), users: Windows::new() }
    }

    /// Whether an attempt from `address` as `user` (either `None` when unknown before the attempt is verified) is
    /// refused at `now_ms` without being verified.
    #[must_use]
    pub fn refuses(&self, address: Option<&str>, user: Option<&str>, now_ms: u64) -> bool {
        address
            .is_some_and(|a| self.addresses.over(&address_key(a), MAX_FAILURES_PER_ADDRESS, now_ms))
            || user.is_some_and(|u| self.users.over(u, MAX_FAILURES_PER_USER, now_ms))
    }

    /// An attempt from `address` as `user` failed at `now_ms`. Callers name the user only when it exists: a name a
    /// client makes up would take the room of the users followed.
    pub fn failed(&mut self, address: Option<&str>, user: Option<&str>, now_ms: u64) {
        if let Some(a) = address {
            self.addresses.bump(address_key(a), MAX_ADDRESSES, now_ms);
        }
        if let Some(u) = user {
            self.users.bump(u.to_owned(), MAX_USERS, now_ms);
        }
    }

    /// `user` signed in: its failures are forgotten. Its address keeps its own, which other users share.
    pub fn succeeded(&mut self, user: &str) {
        self.users.by_key.remove(user);
    }

    /// The addresses and users followed now.
    #[must_use]
    pub fn followed(&self) -> usize {
        self.addresses.by_key.len() + self.users.by_key.len()
    }
}
