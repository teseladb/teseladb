//! What a table of keys that are one number costs, a row in nanoseconds (025 campaign, 0.3.0).
//!
//! The aggregations and the joins of the operator queries whose key is one 64-bit number write each key in the
//! format of rows, hash its bytes and keep it in a slot of 32 bytes with its hash: 32 to 35 ns a row to group ten
//! million rows by a million users in the node (profiled pass `p2-all`), and 27 a probe row to join them. This
//! measures what the same work costs with the number itself as the key, without a node and without an operator:
//!
//! - the table of the engine with the number and its group as the value, which keeps the hash (24 bytes a slot);
//! - a table of slots of 16 bytes, the number and its group, searched from the place its hash says;
//! - that table with the places of a batch asked for before any is searched.
//!
//! Each as a grouping (every row searches, a new key is added) and as a join (the keys of one side are added,
//! every row of the other searches).
//!
//! ```text
//! cargo run --release -p teseladb-sqlexec --example key_floor
//! ```

use std::time::Instant;

use teseladb_columns::hash_table::HashTable;
use teseladb_hash::Keyed;

const ROWS: usize = 10_000_000;
const BATCH_ROWS: usize = 8192;
/// The slot of a table of numbers that holds no key.
const EMPTY: u32 = u32::MAX;

/// 64 well mixed bits from a number.
fn mix(x: u64) -> u64 {
    let x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// The keys of the rows: one of `distinct`, drawn by the number of the row.
fn keys(distinct: u64) -> Vec<i64> {
    (0..ROWS as u64).map(|row| 1 + (mix(row) % distinct) as i64).collect()
}

/// A table of numbers: slots of a key and what goes with it, searched from the place the hash of the key says.
struct Numbers {
    slots: Vec<(i64, u32)>,
    mask: usize,
    len: usize,
}

impl Numbers {
    /// A table for `entries` keys that stays under seven eighths full.
    fn with_capacity(entries: usize) -> Self {
        let slots = (entries * 8 / 7 + 1).next_power_of_two().max(16);
        Self { slots: vec![(0, EMPTY); slots], mask: slots - 1, len: 0 }
    }

    #[inline]
    fn home(&self, hash: u64) -> usize {
        (hash >> 7) as usize & self.mask
    }

    /// What goes with `key`, or `make()` kept with it now.
    #[inline]
    fn find_or_insert(&mut self, hash: u64, key: i64, make: impl FnOnce() -> u32) -> u32 {
        let mut at = self.home(hash);
        loop {
            let (kept, value) = self.slots[at];
            if value == EMPTY {
                let value = make();
                self.slots[at] = (key, value);
                self.len += 1;
                return value;
            }
            if kept == key {
                return value;
            }
            at = (at + 1) & self.mask;
        }
    }

    /// What goes with `key`.
    #[inline]
    fn find(&self, hash: u64, key: i64) -> Option<u32> {
        let mut at = self.home(hash);
        loop {
            let (kept, value) = self.slots[at];
            if value == EMPTY {
                return None;
            }
            if kept == key {
                return Some(value);
            }
            at = (at + 1) & self.mask;
        }
    }

    /// Reads the slot a search of `hash` starts at, so that it is in the cache when the search comes.
    #[inline]
    fn touch(&self, hash: u64) -> u32 {
        self.slots[self.home(hash)].1
    }

    /// This table, or a larger one with its keys when `more` new keys would leave it too full: the table is
    /// moved whole when it grows.
    fn with_room_for(self, more: usize, keyed: &Keyed) -> Self {
        if (self.len + more) * 8 <= self.slots.len() * 7 {
            return self;
        }
        let mut larger = Numbers::with_capacity((self.len + more) * 2);
        for &(key, group) in self.slots.iter().filter(|slot| slot.1 != EMPTY) {
            larger.find_or_insert(keyed.word(key as u64), key, || group);
        }
        larger
    }
}

/// The fastest of three runs of `run`, in nanoseconds a row, and what the run gave.
fn fastest(mut run: impl FnMut() -> u64) -> (f64, u64) {
    let mut best = f64::MAX;
    let mut gave = 0;
    for _ in 0..3 {
        let start = Instant::now();
        gave = run();
        best = best.min(start.elapsed().as_nanos() as f64 / ROWS as f64);
    }
    (best, gave)
}

fn say(name: &str, (nanos, gave): (f64, u64)) {
    println!("   {name:<62} {nanos:7.2} ns a row   {:6.0} ms   {gave}", nanos * ROWS as f64 / 1e6);
}

/// Grouping: the group of each row, a new one for a key not seen. Gives the sum of the groups of the rows under
/// the number of groups, which every way must agree on.
fn grouping(distinct: u64) {
    let keyed = Keyed::new(42);
    let keys = keys(distinct);
    println!("grouping {ROWS} rows by one of {distinct} numbers");

    say(
        "the engine's table, the number and its group as the value",
        fastest(|| {
            let mut table: HashTable<(i64, u32)> = HashTable::new();
            let mut sum = 0_u64;
            for batch in keys.chunks(BATCH_ROWS) {
                for &key in batch {
                    let hash = keyed.word(key as u64);
                    let groups = table.len() as u32;
                    let (entry, _) =
                        table.find_or_insert_with(hash, |entry| entry.0 == key, || (key, groups));
                    sum += u64::from(entry.1);
                }
            }
            sum ^ ((table.len() as u64) << 44)
        }),
    );
    say(
        "the engine's table, the places of a row asked for 8 rows before",
        fastest(|| {
            let mut table: HashTable<(i64, u32)> = HashTable::new();
            let mut sum = 0_u64;
            let mut hashes = Vec::with_capacity(BATCH_ROWS);
            for batch in keys.chunks(BATCH_ROWS) {
                hashes.clear();
                hashes.extend(batch.iter().map(|&key| keyed.word(key as u64)));
                for (at, &key) in batch.iter().enumerate() {
                    if let Some(&ahead) = hashes.get(at + 8) {
                        table.prefetch(ahead);
                    }
                    let groups = table.len() as u32;
                    let (entry, _) = table.find_or_insert_with(
                        hashes[at],
                        |entry| entry.0 == key,
                        || (key, groups),
                    );
                    sum += u64::from(entry.1);
                }
            }
            sum ^ ((table.len() as u64) << 44)
        }),
    );
    say(
        "slots of 16 bytes, moved whole when the table grows",
        fastest(|| {
            let mut table = Numbers::with_capacity(1024);
            let mut sum = 0_u64;
            for batch in keys.chunks(BATCH_ROWS) {
                table = table.with_room_for(batch.len(), &keyed);
                for &key in batch {
                    let groups = table.len as u32;
                    sum += u64::from(table.find_or_insert(keyed.word(key as u64), key, || groups));
                }
            }
            sum ^ ((table.len as u64) << 44)
        }),
    );
    say(
        "slots of 16 bytes, the places of a batch read before",
        fastest(|| {
            let mut table = Numbers::with_capacity(1024);
            let mut sum = 0_u64;
            let mut hashes = Vec::with_capacity(BATCH_ROWS);
            for batch in keys.chunks(BATCH_ROWS) {
                table = table.with_room_for(batch.len(), &keyed);
                hashes.clear();
                hashes.extend(batch.iter().map(|&key| keyed.word(key as u64)));
                let touched = hashes.iter().fold(0_u32, |all, &hash| all ^ table.touch(hash));
                std::hint::black_box(touched);
                for (&key, &hash) in batch.iter().zip(&hashes) {
                    let groups = table.len as u32;
                    sum += u64::from(table.find_or_insert(hash, key, || groups));
                }
            }
            sum ^ ((table.len as u64) << 44)
        }),
    );
}

/// A join: a build side of `build` keys, each once, and every row searching its key. Gives the sum of the build
/// rows found.
fn joining(build: u64) {
    let keyed = Keyed::new(42);
    let probe = keys(build);
    println!("joining {ROWS} rows with {build} numbers, each once");

    say(
        "the engine's table, made for its entries",
        fastest(|| {
            let mut table: HashTable<(i64, u32)> = HashTable::with_capacity(build as usize);
            for row in 0..build {
                let key = 1 + row as i64;
                table.insert(keyed.word(key as u64), (key, row as u32));
            }
            let mut sum = 0_u64;
            for batch in probe.chunks(BATCH_ROWS) {
                for &key in batch {
                    if let Some(entry) = table.find(keyed.word(key as u64), |entry| entry.0 == key)
                    {
                        sum += u64::from(entry.1);
                    }
                }
            }
            sum
        }),
    );
    say(
        "the engine's table, the places of a row asked for 8 rows before",
        fastest(|| {
            let mut table: HashTable<(i64, u32)> = HashTable::with_capacity(build as usize);
            for row in 0..build {
                let key = 1 + row as i64;
                table.prefetch(keyed.word(key as u64 + 8));
                table.insert(keyed.word(key as u64), (key, row as u32));
            }
            let mut sum = 0_u64;
            let mut hashes = Vec::with_capacity(BATCH_ROWS);
            for batch in probe.chunks(BATCH_ROWS) {
                hashes.clear();
                hashes.extend(batch.iter().map(|&key| keyed.word(key as u64)));
                for (at, &key) in batch.iter().enumerate() {
                    if let Some(&ahead) = hashes.get(at + 8) {
                        table.prefetch(ahead);
                    }
                    if let Some(entry) = table.find(hashes[at], |entry| entry.0 == key) {
                        sum += u64::from(entry.1);
                    }
                }
            }
            sum
        }),
    );
    say(
        "slots of 16 bytes",
        fastest(|| {
            let mut table = Numbers::with_capacity(build as usize);
            for row in 0..build {
                let key = 1 + row as i64;
                table.find_or_insert(keyed.word(key as u64), key, || row as u32);
            }
            let mut sum = 0_u64;
            for batch in probe.chunks(BATCH_ROWS) {
                for &key in batch {
                    if let Some(row) = table.find(keyed.word(key as u64), key) {
                        sum += u64::from(row);
                    }
                }
            }
            sum
        }),
    );
    say(
        "slots of 16 bytes, the places of a batch read before",
        fastest(|| {
            let mut table = Numbers::with_capacity(build as usize);
            for row in 0..build {
                let key = 1 + row as i64;
                table.find_or_insert(keyed.word(key as u64), key, || row as u32);
            }
            let mut sum = 0_u64;
            let mut hashes = Vec::with_capacity(BATCH_ROWS);
            for batch in probe.chunks(BATCH_ROWS) {
                hashes.clear();
                hashes.extend(batch.iter().map(|&key| keyed.word(key as u64)));
                let touched = hashes.iter().fold(0_u32, |all, &hash| all ^ table.touch(hash));
                std::hint::black_box(touched);
                for (&key, &hash) in batch.iter().zip(&hashes) {
                    if let Some(row) = table.find(hash, key) {
                        sum += u64::from(row);
                    }
                }
            }
            sum
        }),
    );
}

fn main() {
    println!("{ROWS} rows in batches of {BATCH_ROWS}, the fastest of three runs");
    grouping(1_000_000);
    grouping(5_000_000);
    joining(1_000_000);
    joining(5_000_000);
}
