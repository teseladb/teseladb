//! The cluster's archive keys on a node (025 FR-066; decision of 30-11-2026): the rings the node
//! seals and opens the cold tier's objects with, taken from Group 0's wrapped keys
//! ([`teseladb_meta::archive_keys`]).
//!
//! A node opens each key with its own master key when Group 0 has its wrapping, or else with the
//! key it derives from the cluster's PKI master key (the shared form), and then records its own
//! wrapping, so that it never depends on the PKI's key again for that key. A node with encryption
//! at rest that finds no key makes the first one. New objects are sealed with the current key and
//! name its id; an object names id 0 when the writing node sealed it with its own ring (before the
//! cluster had keys), which only that node's ring opens.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use teseladb_crypto::at_rest::Encryption;
use teseladb_crypto::{Sha256, hkdf};
use teseladb_meta::archive_keys::ArchiveKeys;
use teseladb_meta::command::Group0Command;
use teseladb_types::NodeId;

/// Why a node that encrypts at rest in a cluster without a PKI refuses an archive rule, and its
/// job seals nothing (decision of 30-11-2026).
pub const UNSHARED: &str = "the archive's objects would be encrypted at rest, and without a PKI \
                            (--insecure) the cluster has no way to share their key with its other \
                            nodes";

/// What the shared form of the keys is wrapped with, derived from the cluster's PKI master key.
const SHARED_INFO: &[u8] = b"teseladb archive keys v1";

/// The ring every node of a cluster with a PKI derives from its master key `cluster`, which wraps
/// the shared form of the archive keys.
#[must_use]
pub fn shared_ring(cluster: &[u8; 32], mode: teseladb_crypto::at_rest::CipherMode) -> Encryption {
    let prk = hkdf::extract::<Sha256>(b"", cluster);
    let mut key = [0u8; 32];
    // 32 bytes of SHA-256 output are always available.
    let _ = hkdf::expand::<Sha256>(prk.as_ref(), SHARED_INFO, &mut key);
    let ring = crate::at_rest::ring(&key, mode);
    key.fill(0);
    ring
}

/// The rings of the archive keys a node opened.
#[derive(Default)]
pub struct Rings {
    /// The current key's id and ring, which new objects are sealed with.
    pub current: Option<(u16, Encryption)>,
    /// Every key the node opened, by id.
    pub by_id: BTreeMap<u16, Encryption>,
}

impl std::fmt::Debug for Rings {
    /// The ids only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rings")
            .field("current", &self.current.as_ref().map(|(id, _)| id))
            .field("ids", &self.by_id.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// What a node needs to take the keys: its id, its own ring (encryption at rest) and the ring
/// of the shared form (a cluster with a PKI).
#[derive(Clone)]
pub struct Holder<'a> {
    /// The node.
    pub node: NodeId,
    /// Its own ring; none on a node without encryption at rest, which takes the keys through
    /// the shared form only and records no wrapping.
    pub own: Option<&'a Encryption>,
    /// The ring of the shared form.
    pub shared: Option<&'a Encryption>,
}

/// The rings of `keys` node `h.node` opens, and the entries it should record: its wrapping of
/// each key it opened only through the shared form. A key the node can open neither way (a
/// cluster without a PKI, joined after the key was made) is left out: its objects do not open
/// on this node.
#[must_use]
pub fn take(keys: &ArchiveKeys, h: &Holder<'_>) -> (Rings, Vec<Group0Command>) {
    let mut rings = Rings::default();
    let mut record = Vec::new();
    let mode = h.own.or(h.shared).map_or(teseladb_crypto::at_rest::CipherMode::Gcm, |r| r.0.mode());
    for (id, key) in &keys.keys {
        let own_wrap = h.own.zip(key.nodes.get(&h.node)).map(|(own, w)| own.0.unwrap_key(w));
        let mut plain = match own_wrap {
            Some(Ok(k)) => k,
            // No wrapping of its own, or one its master key no longer opens (a node rebuilt with
            // another key), or no master key at all: the shared form, then its own wrapping.
            Some(Err(_)) | None => {
                let Some(k) = h
                    .shared
                    .filter(|_| !key.shared.is_empty())
                    .and_then(|s| s.0.unwrap_key(&key.shared).ok())
                else {
                    continue;
                };
                if let Some(Ok(wrapped)) = h.own.map(|own| own.0.wrap_key(&k)) {
                    record.push(Group0Command::ArchiveKey {
                        key_id: *id,
                        node: h.node,
                        wrapped: wrapped.to_vec(),
                        shared: None,
                    });
                }
                k
            }
        };
        rings.by_id.insert(*id, crate::at_rest::ring(&plain, mode));
        plain.fill(0);
    }
    rings.current = rings.by_id.get(&keys.current).map(|r| (keys.current, r.clone()));
    (rings, record)
}

/// The entry of a new key `key` (the cluster's next id after `keys.current`: the first, or a
/// rotation) made by node `h.node`.
///
/// # Errors
///
/// The ring cannot wrap it, or the cluster has used every id.
pub fn new_key(
    keys: &ArchiveKeys,
    h: &Holder<'_>,
    key: &[u8; 32],
) -> Result<Group0Command, String> {
    let key_id = keys.current.checked_add(1).ok_or("the cluster used every archive key id")?;
    let own = h.own.ok_or("a node without encryption at rest makes no archive key")?;
    let wrapped = own.0.wrap_key(key).map_err(|e| format!("{e:?}"))?;
    let shared = match h.shared {
        Some(s) => s.0.wrap_key(key).map_err(|e| format!("{e:?}"))?.to_vec(),
        None => Vec::new(),
    };
    Ok(Group0Command::ArchiveKey {
        key_id,
        node: h.node,
        wrapped: wrapped.to_vec(),
        shared: Some(shared),
    })
}

/// How a node writes its next archive object (decision of 30-11-2026: once the cluster has keys,
/// every object is sealed, by every node, with or without encryption at rest of its own).
#[derive(Clone, Debug)]
pub enum Sealing {
    /// Sealed with this key.
    Seal(u16, Encryption),
    /// In clear: the cluster has no key and no node encrypts at rest.
    Clear,
    /// This node makes the cluster's first key (it encrypts at rest), then seals with it.
    Make,
    /// The cluster has keys this node has not taken yet, or a node that encrypts has not made the
    /// first one yet: the window waits for a later pass, never written in clear.
    Wait,
}

/// [`Sealing`] for a node that took `current` (the cluster's current key, if it opened it),
/// in a cluster with keys (`keys_exist`) or without, the node encrypting at rest (`own`) or not,
/// some node of the cluster encrypting (`any_encrypts`, from the nodes' versions records).
#[must_use]
pub fn sealing(
    current: Option<(u16, Encryption)>,
    keys_exist: bool,
    own: bool,
    any_encrypts: bool,
) -> Sealing {
    match (current, keys_exist, own, any_encrypts) {
        (Some((id, ring)), ..) => Sealing::Seal(id, ring),
        (None, true, ..) => Sealing::Wait,
        (None, false, true, _) => Sealing::Make,
        (None, false, false, true) => Sealing::Wait,
        (None, false, false, false) => Sealing::Clear,
    }
}

/// A node's own ring and the ring of the shared form.
pub type NodeRings<'a> = (Option<&'a Encryption>, Option<&'a Encryption>);

fn failed(what: impl std::fmt::Display) -> teseladb_wire::error::CommandError {
    teseladb_wire::error::CommandError::new(teseladb_wire::error::INTERNAL_ERROR, what.to_string())
}

/// The times this process asked Group 0 for the archive keys ([`refresh`]).
static REFRESHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times this process asked Group 0 for the archive keys: none while no collection has
/// an archive (025 FR-083, FR-084).
#[must_use]
pub fn refreshes() -> u64 {
    REFRESHES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Takes the cluster's archive keys for this node ([`take`]) into `cell`, and records in Group 0
/// its wrapping of each key it opened only through the shared form.
///
/// # Errors
///
/// Group 0 does not answer.
pub fn refresh(
    backend: &mut crate::backend::ServerBackend,
    (own, shared): NodeRings<'_>,
    cell: &KeyCell,
) -> Result<(), teseladb_wire::error::CommandError> {
    if own.is_none() && shared.is_none() {
        return Ok(());
    }
    REFRESHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let h = Holder { node: backend.node_id(), own, shared };
    let keys = backend.archive_keys()?;
    let (rings, record) = take(&keys, &h);
    cell.set(rings);
    for cmd in record {
        // A refusal (a node removed meanwhile) leaves the shared form to the next pass.
        let _ = backend.archive_key_change(cmd)?;
    }
    Ok(())
}

/// Makes the cluster's next archive key after `keys` (the first, or a rotation: new objects use
/// it, the old keys stay to open the old ones). Another node's key made at the same time wins.
///
/// # Errors
///
/// Group 0 does not answer or refuses it; the node has no master key.
pub fn add_key(
    backend: &mut crate::backend::ServerBackend,
    (own, shared): NodeRings<'_>,
    keys: &ArchiveKeys,
) -> Result<(), teseladb_wire::error::CommandError> {
    let h = Holder { node: backend.node_id(), own, shared };
    let mut key = [0u8; 32];
    teseladb_sys::fill_random(&mut key).map_err(failed)?;
    let cmd = new_key(keys, &h, &key).map_err(failed);
    key.fill(0);
    match backend.archive_key_change(cmd?)? {
        Ok(()) | Err(teseladb_meta::group0::Group0Error::SettingConflict) => Ok(()),
        Err(e) => Err(failed(format!("Group 0 refused the archive key: {e:?}"))),
    }
}

/// Rotates the cluster's archive key (`archiveRotateKey`): a new key with the next id, which the
/// objects sealed from now on use; the old ones keep opening with theirs. Gives the new id.
///
/// # Errors
///
/// [`UNSHARED`] and the node without encryption at rest (it makes no key) as `IllegalOperation`;
/// Group 0's errors.
pub fn rotate(
    backend: &mut crate::backend::ServerBackend,
    rings: NodeRings<'_>,
    cell: &KeyCell,
) -> Result<u16, teseladb_wire::error::CommandError> {
    use teseladb_wire::error::{CommandError, ILLEGAL_OPERATION};
    if rings.0.is_none() {
        return Err(CommandError::new(
            ILLEGAL_OPERATION,
            "archiveRotateKey runs on a node with encryption at rest, which makes the keys",
        ));
    }
    if rings.1.is_none() {
        return Err(CommandError::new(ILLEGAL_OPERATION, UNSHARED));
    }
    let keys = backend.archive_keys()?;
    add_key(backend, rings, &keys)?;
    refresh(backend, rings, cell)?;
    cell.current().map(|(id, _)| id).ok_or_else(|| failed("this node has not taken the new key"))
}

/// The rings a node's job and reads share, refreshed by the job.
#[derive(Clone, Default)]
pub struct KeyCell(Arc<Mutex<Rings>>);

impl KeyCell {
    /// Replaces the rings.
    pub fn set(&self, rings: Rings) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = rings;
    }

    /// The current key's id and ring.
    #[must_use]
    pub fn current(&self) -> Option<(u16, Encryption)> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).current.clone()
    }

    /// The ring of key `id`.
    #[must_use]
    pub fn ring(&self, id: u16) -> Option<Encryption> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).by_id.get(&id).cloned()
    }
}

impl PartialEq for KeyCell {
    /// The same cell.
    fn eq(&self, other: &KeyCell) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for KeyCell {}

impl std::fmt::Debug for KeyCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rings = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        rings.fmt(f)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_crypto::at_rest::CipherMode;

    use super::*;

    /// Applies `cmd` as Group 0 would.
    fn apply(keys: &mut ArchiveKeys, cmd: &Group0Command) {
        let Group0Command::ArchiveKey { key_id, node, wrapped, shared } = cmd else {
            panic!("{cmd:?}")
        };
        keys.apply(*key_id, *node, wrapped, shared.as_deref()).unwrap();
    }

    /// The decision's test: three nodes whose master keys differ (a key file each, or KMIP) and
    /// a shared PKI. Node 1 makes the key and seals an object; nodes 2 and 3 open the key through
    /// the shared form, record their own wrapping, and open the object; a node rebuilt with a new
    /// master key does the same after joining; after a rotation, new objects use the new key and
    /// the old ones still open.
    #[test]
    fn nodes_with_different_master_keys_open_each_others_objects_and_old_ones_after_a_rotation() {
        let mode = CipherMode::Gcm;
        let own: Vec<Encryption> = (1..=3).map(|i| crate::at_rest::ring(&[i; 32], mode)).collect();
        let pki = shared_ring(&[9; 32], mode);
        let holder = |i: usize| Holder {
            node: NodeId(i as u64 + 1),
            own: Some(&own[i]),
            shared: Some(&pki),
        };
        let mut keys = ArchiveKeys::default();
        let first = new_key(&keys, &holder(0), &[42; 32]).unwrap();
        apply(&mut keys, &first);

        let (rings1, record) = take(&keys, &holder(0));
        assert!(record.is_empty(), "node 1 has its own wrapping");
        let (id, ring) = rings1.current.clone().unwrap();
        let object = seal(&ring, id, "c/1/a.parquet", b"rows");

        for i in [1, 2] {
            let (rings, record) = take(&keys, &holder(i));
            assert_eq!(record.len(), 1, "node {} records its wrapping", i + 1);
            apply(&mut keys, &record[0]);
            assert_eq!(open(&rings, "c/1/a.parquet", &object), b"rows");
            // Next time it opens its own wrapping, without the shared form.
            let alone = Holder { shared: None, ..holder(i) };
            let (rings, record) = take(&keys, &alone);
            assert!(record.is_empty());
            assert_eq!(open(&rings, "c/1/a.parquet", &object), b"rows");
        }

        // Node 3 rebuilt with another master key: its old wrapping no longer opens.
        let rebuilt = crate::at_rest::ring(&[7; 32], mode);
        let h = Holder { node: NodeId(3), own: Some(&rebuilt), shared: Some(&pki) };
        let (rings, record) = take(&keys, &h);
        assert_eq!(record.len(), 1);
        assert_eq!(open(&rings, "c/1/a.parquet", &object), b"rows");

        // A rotation: key 2 seals new objects; key 1's object still opens on every node.
        let second = new_key(&keys, &holder(1), &[43; 32]).unwrap();
        apply(&mut keys, &second);
        let (rings, _) = take(&keys, &holder(0));
        let (id, ring) = rings.current.clone().unwrap();
        assert_eq!(id, 2);
        let newer = seal(&ring, id, "c/1/b.parquet", b"more");
        assert_eq!(open(&rings, "c/1/a.parquet", &object), b"rows");
        assert_eq!(open(&rings, "c/1/b.parquet", &newer), b"more");

        // Without a PKI and without a wrapping of its own, a node cannot open the key.
        let stranger = crate::at_rest::ring(&[5; 32], mode);
        let h = Holder { node: NodeId(4), own: Some(&stranger), shared: None };
        let (rings, record) = take(&keys, &h);
        assert!(rings.by_id.is_empty() && record.is_empty());

        // Decision (5): a node without encryption at rest takes every key through the shared
        // form, records nothing, and reads the objects of both keys; it makes no key.
        let plain_node = Holder { node: NodeId(5), own: None, shared: Some(&pki) };
        let (rings, record) = take(&keys, &plain_node);
        assert!(record.is_empty());
        assert_eq!(open(&rings, "c/1/a.parquet", &object), b"rows");
        assert_eq!(open(&rings, "c/1/b.parquet", &newer), b"more");
        assert!(new_key(&keys, &plain_node, &[44; 32]).is_err());

        // Decision (3): a restored cluster with the same PKI gets only the shared forms from the
        // backup; its nodes, whatever their master keys, open the original's objects.
        let restored = keys.shared_only();
        let other = crate::at_rest::ring(&[6; 32], mode);
        let h = Holder { node: NodeId(1), own: Some(&other), shared: Some(&pki) };
        let (rings, record) = take(&restored, &h);
        assert_eq!(record.len(), 2, "its wrapping of both keys");
        assert_eq!(open(&rings, "c/1/a.parquet", &object), b"rows");
        assert_eq!(open(&rings, "c/1/b.parquet", &newer), b"more");
        // With another PKI, nothing opens.
        let elsewhere = shared_ring(&[1; 32], mode);
        let h = Holder { node: NodeId(1), own: Some(&other), shared: Some(&elsewhere) };
        assert!(take(&restored, &h).0.by_id.is_empty());
    }

    /// Decision (a) of 30-11-2026: once the cluster has keys, every node seals, the ones without
    /// encryption at rest too; in clear only while the cluster has no key and no node encrypts;
    /// never in clear while a node that encrypts has not made the first key yet.
    #[test]
    fn every_node_seals_once_the_cluster_has_keys_and_none_writes_in_clear_meanwhile() {
        let ring = crate::at_rest::ring(&[4; 32], CipherMode::Gcm);
        let taken = || Some((3, ring.clone()));
        for own in [false, true] {
            for any in [false, true] {
                assert!(matches!(sealing(taken(), true, own, any), Sealing::Seal(3, _)));
                assert!(matches!(sealing(None, true, own, any), Sealing::Wait));
            }
        }
        assert!(matches!(sealing(None, false, true, true), Sealing::Make));
        assert!(matches!(sealing(None, false, false, true), Sealing::Wait));
        assert!(matches!(sealing(None, false, false, false), Sealing::Clear));
    }

    #[test]
    fn a_cluster_that_used_every_key_id_makes_no_new_key() {
        let own = crate::at_rest::ring(&[1; 32], CipherMode::Gcm);
        let h = Holder { node: NodeId(1), own: Some(&own), shared: None };
        let full = ArchiveKeys { current: u16::MAX, ..ArchiveKeys::default() };
        let refused = new_key(&full, &h, &[2; 32]).expect_err("no id left");
        assert!(refused.contains("every archive key id"), "{refused}");
    }

    #[test]
    fn a_key_made_without_a_pki_has_an_empty_shared_form_that_no_other_node_opens() {
        let mode = CipherMode::Gcm;
        let own = crate::at_rest::ring(&[1; 32], mode);
        let h = Holder { node: NodeId(1), own: Some(&own), shared: None };
        let mut keys = ArchiveKeys::default();
        let cmd = new_key(&keys, &h, &[3; 32]).expect("a key");
        let Group0Command::ArchiveKey { key_id, shared, .. } = &cmd else { panic!("{cmd:?}") };
        assert_eq!((*key_id, shared.as_deref()), (1, Some(&[][..])));
        apply(&mut keys, &cmd);
        // Its maker opens it with its own wrapping.
        assert_eq!(take(&keys, &h).0.current.map(|(id, _)| id), Some(1));
        // Another node, even with a PKI, finds no shared form to open.
        let pki = shared_ring(&[9; 32], mode);
        let other_own = crate::at_rest::ring(&[2; 32], mode);
        let other = Holder { node: NodeId(2), own: Some(&other_own), shared: Some(&pki) };
        let (rings, record) = take(&keys, &other);
        assert!(rings.by_id.is_empty() && rings.current.is_none() && record.is_empty());
    }

    #[test]
    fn a_node_with_no_ring_takes_no_key() {
        let mode = CipherMode::Gcm;
        let own = crate::at_rest::ring(&[1; 32], mode);
        let pki = shared_ring(&[9; 32], mode);
        let maker = Holder { node: NodeId(1), own: Some(&own), shared: Some(&pki) };
        let mut keys = ArchiveKeys::default();
        let key = new_key(&keys, &maker, &[3; 32]).expect("a key");
        apply(&mut keys, &key);
        let bare = Holder { node: NodeId(1), own: None, shared: None };
        let (rings, record) = take(&keys, &bare);
        assert!(rings.by_id.is_empty() && record.is_empty());
    }

    #[test]
    fn the_shared_ring_depends_only_on_the_cluster_s_master_key() {
        let mode = CipherMode::Gcm;
        let a = shared_ring(&[9; 32], mode);
        let again = shared_ring(&[9; 32], mode);
        let other = shared_ring(&[8; 32], mode);
        let key = [5_u8; 32];
        let wrapped = a.0.wrap_key(&key).expect("wrapped");
        assert_eq!(again.0.unwrap_key(&wrapped).expect("the same ring"), key);
        assert!(other.0.unwrap_key(&wrapped).is_err(), "another cluster's ring");
    }

    #[test]
    fn a_key_cell_is_equal_only_to_itself_and_shows_ids_only() {
        let cell = KeyCell::default();
        assert_eq!(cell, cell.clone(), "a clone shares the rings");
        assert_ne!(cell, KeyCell::default());
        assert!(cell.current().is_none());
        assert!(cell.ring(1).is_none());
        let ring = crate::at_rest::ring(&[4; 32], CipherMode::Gcm);
        let mut by_id = BTreeMap::new();
        by_id.insert(1, ring.clone());
        by_id.insert(2, ring.clone());
        cell.set(Rings { current: Some((2, ring)), by_id });
        assert_eq!(cell.current().map(|(id, _)| id), Some(2));
        assert!(cell.ring(1).is_some() && cell.ring(3).is_none());
        assert_eq!(format!("{cell:?}"), "Rings { current: Some(2), ids: [1, 2] }");
    }

    fn seal(ring: &Encryption, id: u16, name: &str, plain: &[u8]) -> Vec<u8> {
        crate::at_rest::seal_object_keyed(ring, id, name, plain).unwrap()
    }

    fn open(rings: &Rings, name: &str, sealed: &[u8]) -> Vec<u8> {
        let cell = KeyCell::default();
        cell.set(Rings { current: rings.current.clone(), by_id: rings.by_id.clone() });
        crate::at_rest::open_archived(&cell, None, name, sealed).unwrap()
    }
}
