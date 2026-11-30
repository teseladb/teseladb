//! A backup's catalog as the restore reads it (007 FR-037, 025 FR-019, FR-066, FR-068, FR-092): the bytes of
//! `encode_restore` that a backup's manifest carries and `RestoreCatalog` sends to Group 0 — the catalog with its
//! archive rules and manifests, the SQL schemas, the archive keys in their shared form, the dictionaries of field
//! names and the cluster parameters, each section present or not — damaged. A damaged catalog reads or not, never
//! panics, and what reads writes back and reads the same; a `RestoreCatalog` entry built from it, or damaged
//! itself, applies to an empty cluster that has the archive's URL or is refused.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

mod archive_seed;

use std::time::Instant;

use archive_seed::{NEXT_INDEX, addrs, security, seed};
use teseladb_bson::Document;
use teseladb_meta::command::{Group0Command, RestoredSecurity, decode_restore, encode_restore};
use teseladb_meta::group0::{Group0Result, Group0Sm, SNAPSHOT_VERSION};
use teseladb_meta::node_versions::{ARCHIVE, FORMAT, key as node_key};
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;
use teseladb_types::{Decoder, Encoder};

const CASES: u64 = if cfg!(miri) { 50 } else { 10_000 };

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

type Restored =
    (teseladb_meta::catalog::Catalog, teseladb_meta::indexes::Indexes, Option<RestoredSecurity>);

/// The bytes of a backup's catalog, as the manifest and `RestoreCatalog` carry them.
fn encoded(restored: &Restored) -> Vec<u8> {
    let mut e = Encoder::new();
    encode_restore(&mut e, &restored.0, &restored.1, restored.2.as_ref());
    e.finish()
}

/// What the restore reads of `bytes`: the whole of them, as the node's restore asks.
fn decoded(bytes: &[u8]) -> Option<Restored> {
    let mut d = Decoder::new(bytes);
    let read = decode_restore(&mut d).ok()?;
    d.finish().ok()?;
    Some(read)
}

/// The catalogs of backups of the seed: with every section, without the security of a backup made before it,
/// and without the parameters and the keys, which leave the sections before them as they were.
fn backups(sm: &Group0Sm) -> Vec<Vec<u8>> {
    let catalog = (*sm.catalog).clone();
    let indexes = sm.indexes.clone();
    let full = security(sm);
    let bare = RestoredSecurity {
        tenants: full.tenants.clone(),
        security: full.security.clone(),
        ..RestoredSecurity::default()
    };
    [Some(full), None, Some(bare)]
        .into_iter()
        .map(|security| encoded(&(catalog.clone(), indexes.clone(), security)))
        .collect()
}

/// An empty cluster of one node that reads the newest format and has the archive's URL: what a restore goes to.
fn empty_cluster() -> Group0Sm {
    let mut sm = Group0Sm::default();
    let boot = Group0Command::Bootstrap {
        cluster_id: [8; 16],
        first_node: addrs("r1"),
        cert_fingerprint: [9; 32],
    };
    sm.apply_command(1, &boot);
    let value = Document::new()
        .with(FORMAT, i64::from(SNAPSHOT_VERSION))
        .with(ARCHIVE, true)
        .to_bytes()
        .expect("bytes");
    let node = *sm.nodes.keys().next().expect("a node");
    let cmd = Group0Command::SetSetting { key: node_key(node), value };
    assert_eq!(sm.apply_command(2, &cmd), Group0Result::Ok);
    sm
}

fn restore_entry(restored: Restored) -> Group0Command {
    let (catalog, indexes, security) = restored;
    Group0Command::RestoreCatalog {
        catalog: Box::new(catalog),
        indexes: Box::new(indexes),
        security: security.map(Box::new),
    }
}

#[test]
fn a_damaged_backup_catalog_reads_as_one_that_writes_back_the_same_and_restores_or_is_refused() {
    let source = seed();
    let samples = backups(&source);
    let target = empty_cluster();
    for bytes in &samples {
        let read = decoded(bytes).expect("a catalog the backup wrote reads");
        assert_eq!(&encoded(&read), bytes, "a catalog the backup wrote writes back the same");
        let mut cluster = target.clone();
        assert_eq!(cluster.apply_command(NEXT_INDEX, &restore_entry(read)), Group0Result::Ok);
    }
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5245_5354,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let bytes = fuzz::pick(rng, &samples);
            let other = fuzz::pick(rng, &samples);
            let damaged = fuzz::damage(rng, bytes, 3, other);
            let Some(read) = decoded(&damaged) else { return };
            let again = encoded(&read);
            assert_eq!(decoded(&again), Some(read.clone()), "{damaged:?}");
            let mut cluster = target.clone();
            cluster.apply_command(NEXT_INDEX, &restore_entry(read));
        },
    );
}

#[test]
fn a_damaged_restore_entry_applies_to_an_empty_cluster_or_is_refused() {
    let source = seed();
    let entries: Vec<Vec<u8>> = backups(&source)
        .iter()
        .map(|bytes| restore_entry(decoded(bytes).expect("reads")).encode())
        .collect();
    let target = empty_cluster();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5245_5355,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let bytes = fuzz::pick(rng, &entries);
            let other = fuzz::pick(rng, &entries);
            let damaged = fuzz::damage(rng, bytes, 3, other);
            let Ok(cmd) = Group0Command::decode(&damaged) else { return };
            assert_eq!(Group0Command::decode(&cmd.encode()), Ok(cmd.clone()), "{damaged:?}");
            let mut cluster = target.clone();
            cluster.apply_command(NEXT_INDEX, &cmd);
        },
    );
}
