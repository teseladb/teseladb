//! The cluster's archive keys (025 FR-066; decision of 30-11-2026 on lane R5's finding): the
//! objects of the cold tier are sealed with a key of the cluster, not with the writing node's
//! own master key, so that every node opens them whatever its master key (KMIP, a key file of its
//! own, or the one derived from the cluster's PKI).
//!
//! Group 0 keeps each key only wrapped: with the master key of each node that took it
//! ([`ArchiveKey::nodes`]), and with a key every node of the cluster derives from the cluster's PKI
//! master key ([`ArchiveKey::shared`], empty in a cluster without a PKI). A node that joins, or
//! that was rebuilt with a new master key, opens the shared form, wraps the key with its own
//! master key and records that wrapping; from then on it opens its own. A rotation adds a key with
//! the next id, which new objects use; the old keys stay, so the old objects still open. The key
//! itself never travels between nodes nor is written anywhere in clear.

use std::collections::BTreeMap;

use teseladb_types::{DecodeError, Decoder, Encoder, NodeId};

/// The bytes of a wrapped key (`teseladb_crypto::at_rest::WRAPPED_KEY_LEN`).
pub const WRAPPED_LEN: usize = 64;

/// One archive key of the cluster, wrapped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveKey {
    /// The key wrapped with the key the nodes derive from the cluster's PKI master key; empty
    /// without a PKI.
    pub shared: Vec<u8>,
    /// The key wrapped with the master key of each node that took it.
    pub nodes: BTreeMap<NodeId, Vec<u8>>,
}

/// The cluster's archive keys, by id (from 1); objects sealed with a node's own ring name id 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveKeys {
    /// The id new objects are sealed with; 0 while the cluster has none.
    pub current: u16,
    /// The keys, by id.
    pub keys: BTreeMap<u16, ArchiveKey>,
}

/// Why Group 0 refused an `ArchiveKey` entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveKeyRefusal {
    /// A new key whose id is not the next one (another node made it first), or a wrapping of a
    /// key the cluster does not have.
    Raced,
    /// A wrapped key of the wrong length.
    Malformed,
}

impl ArchiveKeys {
    /// Applies an `ArchiveKey` entry of node `node`. With `shared` (`Some`, empty without a PKI),
    /// a new key, made by the node, whose id must be the next one (a rotation when one exists);
    /// without it, the node's wrapping of key `key_id`, which the cluster must have. A node that
    /// made a key at the same time as another is refused and takes the other's.
    ///
    /// # Errors
    ///
    /// [`ArchiveKeyRefusal`].
    pub fn apply(
        &mut self,
        key_id: u16,
        node: NodeId,
        wrapped: &[u8],
        shared: Option<&[u8]>,
    ) -> Result<(), ArchiveKeyRefusal> {
        let shared_ok = shared.is_none_or(|s| s.is_empty() || s.len() == WRAPPED_LEN);
        if wrapped.len() != WRAPPED_LEN || !shared_ok {
            return Err(ArchiveKeyRefusal::Malformed);
        }
        let Some(shared) = shared else {
            let key = self.keys.get_mut(&key_id).ok_or(ArchiveKeyRefusal::Raced)?;
            key.nodes.insert(node, wrapped.to_vec());
            return Ok(());
        };
        if Some(key_id) != self.current.checked_add(1) {
            return Err(ArchiveKeyRefusal::Raced);
        }
        let key = ArchiveKey {
            shared: shared.to_vec(),
            nodes: BTreeMap::from([(node, wrapped.to_vec())]),
        };
        if cfg!(teseladb_bug = "archive_rotation_drops_old_keys") {
            // Faulty variant (025 FR-066, lane R5): a rotation replaces the keys instead of adding one, so the
            // objects sealed before it no longer open; the simulator's `sql-archive` workload catches the read.
            self.keys.clear();
        }
        self.keys.insert(key_id, key);
        self.current = key_id;
        Ok(())
    }

    /// The keys as a backup carries them (decision of 30-11-2026): only their shared form, which a
    /// cluster with the same PKI opens; the nodes' own wrappings, which only those nodes' master
    /// keys open, are left out, and so is a key without a shared form.
    #[must_use]
    pub fn shared_only(&self) -> ArchiveKeys {
        let keys = self
            .keys
            .iter()
            .filter(|(_, k)| !k.shared.is_empty())
            .map(|(id, k)| (*id, ArchiveKey { shared: k.shared.clone(), nodes: BTreeMap::new() }))
            .collect();
        ArchiveKeys { current: self.current, keys }
    }

    /// Whether the cluster has no archive key.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Writes them (Group 0's snapshot from its format 26).
    pub fn encode(&self, e: &mut Encoder) {
        e.u16(self.current).var(self.keys.len() as u64);
        for (id, key) in &self.keys {
            e.u16(*id).bytes(&key.shared).var(key.nodes.len() as u64);
            for (node, wrapped) in &key.nodes {
                e.u64(node.0).bytes(wrapped);
            }
        }
    }

    /// Reads what [`ArchiveKeys::encode`] wrote.
    ///
    /// # Errors
    ///
    /// A damaged encoding.
    pub fn decode(d: &mut Decoder<'_>) -> Result<ArchiveKeys, DecodeError> {
        let mut keys = ArchiveKeys { current: d.u16()?, keys: BTreeMap::new() };
        for _ in 0..d.var()? {
            let id = d.u16()?;
            let mut key = ArchiveKey { shared: d.bytes()?.to_vec(), nodes: BTreeMap::new() };
            for _ in 0..d.var()? {
                let node = NodeId(d.u64()?);
                key.nodes.insert(node, d.bytes()?.to_vec());
            }
            keys.keys.insert(id, key);
        }
        Ok(keys)
    }

    /// The bytes of [`ArchiveKeys::encode`] alone.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        self.encode(&mut e);
        e.finish()
    }

    /// Reads [`ArchiveKeys::to_bytes`].
    ///
    /// # Errors
    ///
    /// A damaged encoding.
    pub fn from_bytes(b: &[u8]) -> Result<ArchiveKeys, DecodeError> {
        let mut d = Decoder::new(b);
        let keys = ArchiveKeys::decode(&mut d)?;
        d.finish()?;
        Ok(keys)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    const W: [u8; WRAPPED_LEN] = [1; WRAPPED_LEN];

    #[test]
    fn a_new_key_takes_the_next_id_and_a_node_adds_its_wrapping_of_it() {
        let mut keys = ArchiveKeys::default();
        assert_eq!(keys.apply(2, NodeId(1), &W, Some(&W)), Err(ArchiveKeyRefusal::Raced));
        assert_eq!(keys.apply(1, NodeId(1), &W, None), Err(ArchiveKeyRefusal::Raced));
        keys.apply(1, NodeId(1), &W, Some(&W)).unwrap();
        assert_eq!(keys.current, 1);
        // Another node that made a key 1 of its own at the same time is refused: it takes the
        // first one's from its shared form.
        let other = [2; WRAPPED_LEN];
        assert_eq!(keys.apply(1, NodeId(2), &other, Some(&other)), Err(ArchiveKeyRefusal::Raced));
        keys.apply(1, NodeId(2), &other, None).unwrap();
        assert_eq!(keys.keys[&1].shared, W.to_vec());
        assert_eq!(keys.keys[&1].nodes.len(), 2);
        // A rotation: key 2 is current, key 1 stays to open the old objects.
        keys.apply(2, NodeId(3), &W, Some(&[])).unwrap();
        assert_eq!((keys.current, keys.keys.len()), (2, 2));
        assert_eq!(keys.apply(2, NodeId(3), &[1; 3], None), Err(ArchiveKeyRefusal::Malformed));
        assert_eq!(ArchiveKeys::from_bytes(&keys.to_bytes()).unwrap(), keys);
    }
}
