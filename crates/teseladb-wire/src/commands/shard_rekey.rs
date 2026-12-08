//! `shardCollection` of a collection with documents (018 FR-001): each document leaves the key it
//! had by its `_id` and its index entries, written without the shard key, and goes in again at
//! the key of its shard key with the entries the collection keeps then, its `_id` in the `_id_`
//! index. The documents move in batches of an insert's size, each batch one write
//! ([`DocMutation::Rekey`]) that deletes the old keys and puts the new ones at one mark: a search
//! index sees each document leave its key and take the new one in the same batch and keeps its
//! vectors (026 FR-035), and a failure never leaves a document at neither key. A batch that fails
//! puts the batches moved so far back where they were.
//!
//! Two writes per document took 95 s for 30,000 documents of 1 KiB that a client inserted in
//! 0.9 s (lane e026-kf); two writes per batch, 1.9 s, but a failure between them lost the batch;
//! one transaction per batch, 3.4 to 5.1 s, since its versions are read one key at a time.

use teseladb_bson::{Document, RawDoc};
use teseladb_meta::catalog::{CollectionEntry, Namespace};

use super::Backend;
use super::crud::Writer;
use super::mutation::{Bound, DocMutation, Rules};
use super::sharding::{document_key, shard_key_of};
use crate::error::{CommandError, DUPLICATE_KEY};

/// Keys again by the shard key of `after` the documents `before` kept by their `_id`.
pub(super) fn rekey<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
    before: &CollectionEntry,
    after: &CollectionEntry,
) -> Result<(), CommandError> {
    use super::crud::{index_rules, rules_of};
    // No change stream or oplog sees the move, the search indexes do: the documents stay what
    // they were at new keys.
    let old =
        Rules { rekeys: true, ..rules_of(ns, before, true, None, index_rules(backend, before)?)? };
    let new =
        Rules { rekeys: true, ..rules_of(ns, after, true, None, index_rules(backend, after)?)? };
    let rows = documents(backend, before)?;
    // Every new key first: a document whose shard key cannot be keyed moves nothing.
    let key = shard_key_of(after)?.map(|k| k.key).unwrap_or_default();
    let mut moves = Vec::with_capacity(rows.len());
    for (from, bytes) in rows {
        let doc = Document::from(RawDoc::from_bytes(&bytes)?);
        let size = bytes.len();
        moves.push(Move { from, to: document_key(after, &key, &doc)?, doc, size });
    }
    let batches = move_batches(moves.iter().map(|m| m.size));
    for (i, batch) in batches.iter().enumerate() {
        let Err(e) = move_batch(backend, (&old, &new), &moves[batch.clone()], false) else {
            continue;
        };
        // The batches moved so far go back, and the one that failed: a write that did not
        // answer may have been applied.
        for batch in batches[..=i].iter().rev() {
            move_batch(backend, (&new, &old), &moves[batch.clone()], true)?;
        }
        return Err(e);
    }
    Ok(())
}

/// Every document of `coll`, with its key.
fn documents<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
    let (start, end) = super::query::documents_of(coll);
    let mut rows = Vec::new();
    let mut next = start;
    loop {
        let local = teseladb_range::read::ReadConcern::Local;
        let chunk = backend.scan(&next, &end, super::query::SCAN_CHUNK, local)?;
        let short = chunk.len() < super::query::SCAN_CHUNK;
        if let Some((k, _)) = chunk.last() {
            next = [k.as_slice(), &[0]].concat();
        }
        rows.extend(chunk);
        if short {
            return Ok(rows);
        }
    }
}

/// A document `shardCollection` keys again: its key `from` without the shard key, its key `to`
/// with it, and the bytes it takes.
struct Move {
    from: Vec<u8>,
    to: Vec<u8>,
    doc: Document,
    size: usize,
}

/// The batches of documents of `sizes` (bytes each) that move together: at most an insert's
/// documents and bytes ([`super::crud::INSERT_CHUNK_DOCS`], [`super::crud::INSERT_CHUNK_BYTES`]),
/// and at most a delete's keys; a document larger than that goes alone.
fn move_batches(sizes: impl IntoIterator<Item = usize>) -> Vec<std::ops::Range<usize>> {
    use super::crud::{INSERT_CHUNK_BYTES, INSERT_CHUNK_DOCS, MODIFY_CHUNK_KEYS};
    let most = INSERT_CHUNK_DOCS.min(MODIFY_CHUNK_KEYS);
    let mut batches = Vec::new();
    let (mut start, mut bytes, mut end) = (0, 0, 0);
    for size in sizes {
        if end > start && (end - start >= most || bytes + size > INSERT_CHUNK_BYTES) {
            batches.push(start..end);
            (start, bytes) = (end, 0);
        }
        bytes += size;
        end += 1;
    }
    if end > start {
        batches.push(start..end);
    }
    batches
}

/// Moves the documents `moves` from their keys `from` (written with rules `old`) to their keys
/// `to` (with rules `new`), or back when `back`, in one write. A document already gone from its
/// key, or already at its new one, is left as it is.
fn move_batch<B: Backend + ?Sized>(
    backend: &mut B,
    (old, new): (&Rules, &Rules),
    moves: &[Move],
    back: bool,
) -> Result<(), CommandError> {
    let (take, leave): (Vec<Vec<u8>>, Vec<Vec<u8>>) = moves
        .iter()
        .map(|m| match back {
            false => (m.to.clone(), m.from.clone()),
            true => (m.from.clone(), m.to.clone()),
        })
        .unzip();
    let keys = take.into_iter().chain(leave).collect();
    let docs = moves.iter().map(|m| m.doc.clone()).collect();
    let mutation = DocMutation::Rekey { docs, old: Box::new(old.clone()), rules: new.clone() };
    let r = Writer::internal().write(backend, &Bound { mutation, keys }, 0)?;
    match r.errors.into_iter().find(|e| e.error.code != DUPLICATE_KEY) {
        Some(e) => Err(e.error),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::move_batches;
    use crate::commands::crud::{INSERT_CHUNK_BYTES, INSERT_CHUNK_DOCS};

    #[test]
    fn documents_move_in_batches_of_an_insert() {
        assert!(move_batches([]).is_empty());
        let all = 2 * INSERT_CHUNK_DOCS + 1;
        let many = move_batches(std::iter::repeat_n(1024, all));
        let want = [
            0..INSERT_CHUNK_DOCS,
            INSERT_CHUNK_DOCS..2 * INSERT_CHUNK_DOCS,
            2 * INSERT_CHUNK_DOCS..all,
        ];
        assert_eq!(many, want);
        // By bytes: three documents of a third of the bytes fill a batch, and a document larger than a batch goes
        // alone.
        let third = INSERT_CHUNK_BYTES / 3;
        let sizes = [third, third, third, 3, INSERT_CHUNK_BYTES + 1, 1];
        assert_eq!(move_batches(sizes), [0..3, 3..4, 4..5, 5..6]);
    }
}
