//! The archive's records in Group 0 (025 FR-061, FR-066, FR-068) against damaged bytes (025 FR-092): the
//! `ArchiveKey` entries and the catalog's archive entries (rules, manifest entries, removals), the key ring's own
//! encoding, and Group 0's snapshot with the archive maps, the keys and each tombstone's `droppedAt` in every
//! format that has them. A damaged entry reads or not, never panics, writes back as it read, and applies to the
//! seed's Group 0 or is refused; a damaged key ring or snapshot reads or not, and what reads writes back the same.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod archive_seed;

use std::time::Instant;

use archive_seed::{NEXT_INDEX, archive_key, catalog_entries, mark, seed};
use teseladb_meta::archive_keys::ArchiveKeys;
use teseladb_meta::command::Group0Command;
use teseladb_meta::group0::{
    Group0Sm, SNAPSHOT_VERSION, SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS,
    SNAPSHOT_VERSION_WITHOUT_DROPPED_AT, SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS,
};
use teseladb_multiraft::StateMachine;
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = if cfg!(miri) { 50 } else { 20_000 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// The entries of the archive, as Group 0 receives them.
fn entries(sm: &Group0Sm) -> Vec<Vec<u8>> {
    let id = |coll: &str| sm.catalog.get(&archive_seed::ns("app", coll)).map_or(9, |c| c.id);
    let dropped = sm.catalog.archive_dropped.keys().next().copied().unwrap_or(9);
    let mut out: Vec<Vec<u8>> = catalog_entries([id("events"), id("logs"), dropped])
        .into_iter()
        .map(|c| Group0Command::Catalog(c).encode())
        .collect();
    for cmd in [
        archive_key(3, 1, 7, Some(8)),
        archive_key(3, 2, 7, Some(0)),
        archive_key(2, 2, 6, None),
        archive_key(1, 3, 6, None),
    ] {
        out.push(cmd.encode());
    }
    // A new key without a shared form (a cluster without a PKI).
    out.push(
        Group0Command::ArchiveKey {
            key_id: 3,
            node: teseladb_types::NodeId(1),
            wrapped: vec![1; 64],
            shared: Some(Vec::new()),
        }
        .encode(),
    );
    out
}

/// Checks that the state restores from its snapshot and snapshots again the same, with its archive whole when
/// the snapshot is of the newest format (an older one, which its nodes' formats may ask for, leaves out what it
/// did not have).
fn snapshot_round_trip(sm: &Group0Sm) {
    let first = sm.snapshot();
    let mut copy = Group0Sm::default();
    copy.restore(&first).expect("a snapshot Group 0 wrote restores");
    if first.first() == Some(&SNAPSHOT_VERSION) {
        assert_eq!(copy.archive_keys, sm.archive_keys);
        assert_eq!(copy.catalog.archive, sm.catalog.archive);
        assert_eq!(copy.catalog.archive_dropped, sm.catalog.archive_dropped);
    }
    assert_eq!(copy.snapshot(), first, "a restored Group 0 writes the snapshot it read");
}

#[test]
fn damaged_archive_entries_read_write_back_and_apply_or_are_refused() {
    let base = seed();
    snapshot_round_trip(&base);
    let samples = entries(&base);
    for bytes in &samples {
        let cmd = Group0Command::decode(bytes).expect("an entry Group 0 wrote reads");
        assert_eq!(&cmd.encode(), bytes);
    }
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4152_4348,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let bytes = fuzz::pick(rng, &samples);
            let other = fuzz::pick(rng, &samples);
            let damaged = fuzz::damage(rng, bytes, 3, other);
            let Ok(cmd) = Group0Command::decode(&damaged) else { return };
            assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd.clone()), "{damaged:?}");
            let mut sm = base.clone();
            for i in 0..rng.random_range(1..=3u64) {
                let index = NEXT_INDEX + i;
                sm.apply_command_at(index, Some(mark(index * 10)), &cmd);
            }
            if rng.random_bool(0.1) {
                snapshot_round_trip(&sm);
            }
        },
    );
}

#[test]
fn a_damaged_key_ring_reads_as_one_that_writes_back_the_same_or_not_at_all() {
    let base = seed();
    let rings = [base.archive_keys.to_bytes(), base.archive_keys.shared_only().to_bytes()];
    for ring in &rings {
        let read = ArchiveKeys::from_bytes(ring).expect("a ring Group 0 wrote reads");
        assert_eq!(&read.to_bytes(), ring);
    }
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4152_4349,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let ring = fuzz::pick(rng, &rings);
            let other = fuzz::pick(rng, &rings);
            let damaged = fuzz::damage(rng, ring, 4, other);
            if let Ok(read) = ArchiveKeys::from_bytes(&damaged) {
                assert_eq!(ArchiveKeys::from_bytes(&read.to_bytes()), Ok(read.clone()));
                let shared = read.shared_only();
                assert!(shared.keys.values().all(|k| k.nodes.is_empty() && !k.shared.is_empty()));
            }
        },
    );
}

#[test]
fn a_damaged_snapshot_with_the_archive_restores_as_one_that_writes_back_the_same_or_not_at_all() {
    let base = seed();
    let snapshots: Vec<Vec<u8>> = [
        SNAPSHOT_VERSION,
        SNAPSHOT_VERSION_WITHOUT_DROPPED_AT,
        SNAPSHOT_VERSION_WITHOUT_ARCHIVE_KEYS,
        SNAPSHOT_VERSION_WITHOUT_SQL_SCHEMAS,
    ]
    .iter()
    .map(|&version| base.encode_snapshot_as(version))
    .collect();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x4152_434a,
        CASES / 4,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let snapshot = fuzz::pick(rng, &snapshots);
            let other = fuzz::pick(rng, &snapshots);
            let damaged = fuzz::damage(rng, snapshot, 3, other);
            let mut sm = Group0Sm::default();
            if sm.restore(&damaged).is_ok() {
                snapshot_round_trip(&sm);
            }
        },
    );
}
