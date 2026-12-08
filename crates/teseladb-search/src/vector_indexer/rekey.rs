//! Documents keyed again (018 FR-001 with 026 FR-035): `shardCollection` deletes each document's old key and puts the
//! same document at its new one in one write, so the index sees both in one batch. Such a pair is the same document
//! under another key: in its segment it keeps its node, its passages and its graphs, and into another segment it
//! goes with the passages it had. Nothing is embedded or linked again in its segment.

use std::collections::HashMap;

use teseladb_bson::Document;

use super::VectorIndexer;
use super::segment::stored_size;

/// The changes of a batch: a key with its new version, or `None` for a deletion.
type Changes = Vec<(Vec<u8>, Option<Document>)>;

impl VectorIndexer {
    /// Moves to their new keys the documents of `changes` that only changed their key (a deleted key whose document
    /// is, byte for byte, the one put at a key the index does not hold), and gives back the other changes.
    pub(super) fn follow_moves(&mut self, changes: Changes) -> Changes {
        if !changes.iter().any(|(_, d)| d.is_none()) || !changes.iter().any(|(_, d)| d.is_some()) {
            return changes;
        }
        // The documents of the deleted keys, by their bytes.
        let mut left: HashMap<Vec<u8>, Vec<usize>> = HashMap::new();
        for (i, (key, _)) in changes.iter().enumerate().filter(|(_, (_, d))| d.is_none()) {
            if let Some(stored) = self.stored(key) {
                left.entry(stored.bytes.clone()).or_default().push(i);
            }
        }
        if left.is_empty() {
            return changes;
        }
        let mut moves = Vec::new();
        for (j, (key, doc)) in changes.iter().enumerate() {
            let Some(doc) = doc else { continue };
            if self.stored(key).is_some() {
                continue;
            }
            let Ok(bytes) = doc.to_bytes() else { continue };
            if let Some(i) = left.get_mut(&bytes).and_then(Vec::pop) {
                moves.push((i, j));
            }
        }
        let mut taken = vec![false; changes.len()];
        for &(i, j) in &moves {
            self.move_key(&changes[i].0, &changes[j].0);
            taken[i] = true;
            taken[j] = true;
        }
        changes.into_iter().zip(taken).filter(|(_, t)| !t).map(|(c, _)| c).collect()
    }

    fn stored(&self, key: &[u8]) -> Option<&super::segment::Stored> {
        let s = self.segments.iter().find(|s| super::in_range(key, &s.start, &s.end))?;
        s.docs.get(key)
    }

    /// Moves the document of `from` to key `to`: in the same segment under the new key with its node and passages,
    /// into another one linked with the passages it had.
    fn move_key(&mut self, from: &[u8], to: &[u8]) {
        let of =
            |key: &[u8]| self.segments.iter().position(|s| super::in_range(key, &s.start, &s.end));
        let (Some(i), Some(j)) = (of(from), of(to)) else { return };
        let fields = &self.fields;
        if i == j {
            let s = &mut self.segments[i];
            let Some(stored) = s.docs.remove(from) else { return };
            if !s.stale {
                s.stored_bytes = s.stored_bytes.saturating_sub(stored_size(from, &stored));
                s.stored_bytes += stored_size(to, &stored);
                // A segment that took documents numbers its nodes again when it is built.
                if let Some(node) = s.nodes.get_mut(stored.node as usize) {
                    *node = Some(to.to_vec());
                }
            }
            if let Some(slots) = s.carried.remove(from) {
                s.carried.insert(to.to_vec(), slots);
            }
            s.docs.insert(to.to_vec(), stored);
            return;
        }
        let mut slots = self.segments[i].embedded_of(fields, from);
        let Some(old) = self.segments[i].bury(from) else { return };
        self.segments[j].link(fields, (to.to_vec(), old.doc), &mut slots, old.held);
    }
}
