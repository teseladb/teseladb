//! The table of failed password attempts (013, 025 FR-071, FR-076, `throttle`) under random sequences of
//! attempts (025 FR-092): failures, successes and questions from a few addresses and users at times that move
//! forward, jump past the window, stand still or go back, checked against a model of the windows; floods of new
//! addresses and users that pass the most the table follows; and the peers' texts the address is read from. The
//! table never panics, never follows more than [`MAX_KEYS`], refuses exactly what the model refuses while it
//! follows everyone, and reads an address out of any peer's text.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::collections::BTreeMap;
use std::time::Instant;

use teseladb_auth::throttle::{
    FailedLogins, MAX_FAILURES_PER_ADDRESS, MAX_FAILURES_PER_USER, MAX_KEYS, WINDOW_MS, address_of,
    user_key,
};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = if cfg!(miri) { 20 } else { 5_000 };
/// Floods are slow (each passes the most the table follows): fewer of them.
const FLOOD_CASES: u64 = if cfg!(miri) { 1 } else { 20 };
const STEPS: u32 = 400;

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// The windows of one address or user as the contract says them: a window starts with the first failure after
/// the last one ended, and counts the failures until it ends.
#[derive(Default)]
struct Model {
    windows: BTreeMap<String, (u64, u32)>,
}

impl Model {
    fn over(&self, slot: &str, max: u32, now: u64) -> bool {
        self.windows.get(slot).is_some_and(|&(start, failures)| {
            now.saturating_sub(start) < WINDOW_MS && failures >= max
        })
    }

    fn refuses(&self, address: Option<&str>, user: Option<&str>, now: u64) -> bool {
        address.is_some_and(|a| self.over(&format!("a:{a}"), MAX_FAILURES_PER_ADDRESS, now))
            || user.is_some_and(|u| self.over(&format!("u:{u}"), MAX_FAILURES_PER_USER, now))
    }

    fn bump(&mut self, slot: String, now: u64) {
        let window = self.windows.entry(slot).or_insert((now, 0));
        if now.saturating_sub(window.0) >= WINDOW_MS {
            *window = (now, 0);
        }
        window.1 = window.1.saturating_add(1);
    }

    fn failed(&mut self, address: Option<&str>, user: Option<&str>, now: u64) {
        if let Some(a) = address {
            self.bump(format!("a:{a}"), now);
        }
        if let Some(u) = user {
            self.bump(format!("u:{u}"), now);
        }
    }
}

/// The next time: on, past the window, the same, or back (a clock that moved back).
fn next_time(rng: &mut StdRng, now: u64) -> u64 {
    match rng.random_range(0..10u8) {
        0..=5 => now.saturating_add(rng.random_range(0..2_000u64)),
        6 => now.saturating_add(WINDOW_MS + rng.random_range(0..WINDOW_MS)),
        7 => now.saturating_sub(rng.random_range(0..5_000u64)),
        8 => *fuzz::pick(rng, &[0, u64::MAX, now]),
        _ => now,
    }
}

#[test]
fn the_table_refuses_what_the_windows_of_the_contract_refuse() {
    let addresses = ["10.0.0.1", "10.0.0.2", "::1"];
    let users: Vec<String> =
        ["ana", "eva"].iter().flat_map(|u| ["admin", "app"].map(|db| user_key(u, db))).collect();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5448_524f,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let (mut table, mut model) = (FailedLogins::new(), Model::default());
            let mut now: u64 = rng.random_range(0..1_000_000);
            for _ in 0..STEPS {
                now = next_time(rng, now);
                let address = rng.random_bool(0.8).then(|| *fuzz::pick(rng, &addresses));
                let user = rng.random_bool(0.8).then(|| fuzz::pick(rng, &users).as_str());
                match rng.random_range(0..10u8) {
                    0..=5 => {
                        table.failed(address, user, now);
                        model.failed(address, user, now);
                    }
                    6 => {
                        if let Some(u) = user {
                            table.succeeded(u);
                            model.windows.remove(&format!("u:{u}"));
                        }
                    }
                    _ => {}
                }
                assert_eq!(
                    table.refuses(address, user, now),
                    model.refuses(address, user, now),
                    "{address:?} {user:?} at {now}"
                );
                assert_eq!(table.followed(), model.windows.len());
            }
        },
    );
}

#[test]
fn a_flood_of_new_addresses_and_users_never_passes_the_most_the_table_follows() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5448_5250,
        FLOOD_CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let mut table = FailedLogins::new();
            let mut now: u64 = rng.random_range(0..1_000_000);
            let mut latest = now;
            let total = MAX_KEYS + rng.random_range(1..2_000usize);
            for n in 0..total {
                // Each failure names a new address and, half the time, a new user.
                let address = format!("a{n}");
                let user = rng.random_bool(0.5).then(|| format!("u{n}@admin"));
                table.failed(Some(&address), user.as_deref(), now);
                assert!(table.followed() <= MAX_KEYS, "{} followed", table.followed());
                if rng.random_bool(0.001) {
                    now = next_time(rng, now);
                    latest = latest.max(now);
                }
            }
            // Once every window has ended, a new failure is followed again.
            if let Some(later) = latest.checked_add(WINDOW_MS) {
                for _ in 0..=MAX_FAILURES_PER_ADDRESS {
                    table.failed(Some("late"), None, later);
                }
                assert!(table.refuses(Some("late"), None, later), "the late address is followed");
            }
            assert!(table.followed() <= MAX_KEYS);
        },
    );
}

#[test]
fn an_address_is_read_out_of_any_peers_text() {
    const PIECES: [&str; 12] =
        ["10.0.0.1", ":", "[", "]", "::1", "5432", "", "a", "]:", "0", "fe80::1%eth0", "ñ"];
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5448_5251,
        CASES * 20,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let peer: String =
                (0..rng.random_range(0..6u8)).map(|_| *fuzz::pick(rng, &PIECES)).collect();
            let address = address_of(&peer);
            assert!(peer.contains(address.as_str()), "{peer:?} gave {address:?}");
            assert_eq!(address.is_empty(), peer.is_empty(), "{peer:?} gave {address:?}");
            // An address with its port drops the port and nothing else.
            if let Some((host, port)) = peer.rsplit_once(':')
                && !host.is_empty()
                && !host.contains(':')
                && !host.starts_with('[')
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
            {
                assert_eq!(address, host, "{peer:?}");
            }
        },
    );
}
