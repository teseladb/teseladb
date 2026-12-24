//! What changed in the ranges in memory since a mark, as those of a node give it (032 `Kv::changes`).

use std::collections::BTreeMap;

use teseladb_keys::Hlc;
use teseladb_rel_store::kv::memory::MemoryKv;
use teseladb_rel_store::kv::{Kept, Kv, KvChange, ReadAt, ScanOpts, See, Span, WriteBatch};
use teseladb_types::Rng;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

fn span() -> Span {
    Span::prefix(b"k".to_vec())
}

fn at(kv: &MemoryKv, txn: u64) -> ReadAt {
    ReadAt { txn, mark: kv.now(), order: 9, see: See::Snapshot }
}

fn scan(kv: &mut MemoryKv, at: ReadAt) -> Rows {
    let mut cursor = kv.scan(span(), at, ScanOpts::default()).unwrap();
    std::iter::from_fn(|| cursor.next().unwrap()).map(|(k, v)| (k, v.bytes.to_vec())).collect()
}

fn changes(kv: &mut MemoryKv, since: Kept, at: ReadAt) -> Option<(Vec<KvChange>, Kept)> {
    let mut changes = kv.changes(span(), since, at).unwrap()?;
    let all = std::iter::from_fn(|| changes.next().unwrap()).collect();
    Some((all, changes.upto().unwrap()))
}

fn kept(mark: Hlc) -> Kept {
    Kept { from: mark, seen: mark }
}

fn apply(rows: &mut Rows, changes: &[KvChange], own: bool) {
    for change in changes.iter().filter(|c| c.own == own) {
        match &change.value {
            Some(value) => rows.insert(change.key.clone(), value.bytes.to_vec()),
            None => rows.remove(&change.key),
        };
    }
}

fn write(kv: &mut MemoryKv, txn: u64, order: u32, key: usize, value: Option<u64>) {
    let mut batch = WriteBatch { at: ReadAt { order, ..at(kv, txn) }, ..WriteBatch::default() };
    let key = format!("k{key}").into_bytes();
    match value {
        Some(value) => batch.put(key, value.to_string().into_bytes()),
        None => batch.delete(key),
    }
    kv.write(batch).unwrap();
}

#[test]
fn what_was_kept_and_what_changed_are_what_there_is() {
    for seed in 0..50 {
        let (mut kv, mut rng) = (MemoryKv::new(), Rng::new(seed));
        let (mut kept, mut since) = (Rows::new(), Kept::default());
        for step in 0..60 {
            let txn = kv.begin();
            for order in 0..rng.below(4) as u32 {
                let value = (rng.below(4) > 0).then_some(step);
                write(&mut kv, txn, order, rng.below(12), value);
            }
            let now = at(&kv, txn);
            let (all, upto) = changes(&mut kv, since, now).unwrap();
            apply(&mut kept, &all, false);
            since = upto;
            let mut seen = kept.clone();
            apply(&mut seen, &all, true);
            assert_eq!(seen, scan(&mut kv, now), "seed {seed}, step {step}");
            match rng.below(3) {
                0 => kv.rollback(txn, 0),
                _ => kv.commit(txn),
            }
        }
    }
}

#[test]
fn a_history_that_was_collected_is_told() {
    let mut kv = MemoryKv::new();
    let mut commit = |value| {
        let txn = kv.begin();
        write(&mut kv, txn, 0, 1, value);
        kv.commit(txn);
        kv.now()
    };
    let (first, second) = (commit(Some(1)), commit(None));
    let now = at(&kv, 0);
    kv.collect(first);
    assert_eq!(changes(&mut kv, kept(first), now).unwrap().0.len(), 1);
    kv.collect(second);
    assert_eq!(changes(&mut kv, kept(first), now), None);
    assert_eq!(changes(&mut kv, Kept::default(), now), Some((Vec::new(), kept(second))));
    // What was kept is of after the snapshot.
    assert_eq!(changes(&mut kv, kept(second), ReadAt { mark: first, ..now }), None);
}
