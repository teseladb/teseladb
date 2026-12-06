//! This node's side of the embedding providers (026 FR-062, FR-063, `contracts/provider.md`): the keys of a provider
//! sealed with the cluster's archive key, as 013 FR-040 asks.
//!
//! `setEmbeddingProvider` hands each key to [`seal`]: the node takes the cluster's archive keys from Group 0 with its
//! own master key or with the ring every node derives from the PKI's master key (`archive_keys::take`, recording its
//! own wrapping), makes the cluster's first key when there is none and it encrypts at rest, and seals the key with the
//! current one, bound to the tenant, the provider and the key's use. Group 0 keeps only the sealed bytes and refuses a
//! key sealed with an archive key that has no shared form, which the other nodes could not open. [`open`] gives a key
//! back to the node that sends a request to the provider. Without a PKI the cluster has no way to share the key that
//! seals them, and the node refuses the keys rather than keep them in clear.

use std::sync::Arc;

use teseladb_crypto::at_rest::Encryption;
use teseladb_meta::embedding_providers::{
    KeyUse, ProviderConfig, SealedSecret, open_secret, seal_secret, secret_aad,
};
use teseladb_wire::error::{CommandError, INTERNAL_ERROR, INVALID_OPTIONS};

use crate::archive_keys::{KeyCell, NodeRings};

/// Why a node without a PKI refuses a provider's keys.
pub const UNSHARED: &str = "the keys of an embedding provider are kept only sealed with the cluster's key, and \
                            without a PKI (--insecure) the cluster has no way to share that key with its other \
                            nodes";
/// Why a node that cannot make the cluster's first key refuses them.
pub const NO_KEY: &str = "the cluster has no key yet to seal the keys of an embedding provider with, and this node, \
                          without encryption at rest, makes none: send the command to a node with encryption at \
                          rest";

/// The rings a node seals and opens the providers' keys with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderRings {
    /// The node's own ring (encryption at rest); none without it.
    pub own: Option<Encryption>,
    /// The ring of the shared form, derived from the PKI's master key; none without a PKI.
    pub shared: Option<Encryption>,
    /// The cluster's archive keys the node took.
    pub keys: KeyCell,
}

impl ProviderRings {
    /// The node's rings as [`NodeRings`].
    #[must_use]
    pub fn node_rings(&self) -> NodeRings<'_> {
        (self.own.as_ref(), self.shared.as_ref())
    }
}

fn failed(what: impl std::fmt::Display) -> CommandError {
    CommandError::new(INTERNAL_ERROR, what.to_string())
}

/// Key `plain` of provider `provider` of tenant `tenant` for `key`, sealed with the cluster's current archive key.
///
/// # Errors
///
/// [`UNSHARED`] and [`NO_KEY`] as `InvalidOptions`; Group 0 does not answer.
pub fn seal(
    backend: &mut crate::backend::ServerBackend,
    rings: Option<&Arc<ProviderRings>>,
    (tenant, provider, key): (u32, &str, KeyUse),
    plain: &[u8],
) -> Result<SealedSecret, CommandError> {
    let rings = rings.ok_or_else(|| CommandError::new(INVALID_OPTIONS, UNSHARED))?;
    if rings.shared.is_none() {
        return Err(CommandError::new(INVALID_OPTIONS, UNSHARED));
    }
    crate::archive_keys::refresh(backend, rings.node_rings(), &rings.keys)?;
    if rings.keys.current().is_none() {
        if rings.own.is_none() {
            return Err(CommandError::new(INVALID_OPTIONS, NO_KEY));
        }
        let keys = backend.archive_keys()?;
        crate::archive_keys::add_key(backend, rings.node_rings(), &keys)?;
        crate::archive_keys::refresh(backend, rings.node_rings(), &rings.keys)?;
    }
    let (key_id, ring) =
        rings.keys.current().ok_or_else(|| failed("this node has not taken the cluster's key"))?;
    let aad = secret_aad(tenant, provider, key);
    let sealed = seal_secret(ring.ring(), &aad, plain).map_err(failed)?;
    Ok(SealedSecret { key_id, sealed })
}

/// Takes the cluster's archive keys again when this node lacks one that seals a key of `config`: a node that sealed no
/// key itself (another node of the cluster, or one a restore brought the providers to) takes them at its first request
/// to the provider, as [`seal`] does.
///
/// # Errors
///
/// Group 0 does not answer.
pub fn take_for(
    backend: &mut crate::backend::ServerBackend,
    rings: Option<&Arc<ProviderRings>>,
    config: &ProviderConfig,
) -> Result<(), CommandError> {
    let Some(rings) = rings else { return Ok(()) };
    let sealed = [&config.indexing_key, &config.query_key];
    if sealed.into_iter().flatten().all(|s| rings.keys.ring(s.key_id).is_some()) {
        return Ok(());
    }
    crate::archive_keys::refresh(backend, rings.node_rings(), &rings.keys)
}

/// The key `sealed` of provider `provider` of tenant `tenant` for `key`, opened with the archive key it names.
///
/// # Errors
///
/// The node has not taken that archive key, or the key does not open.
pub fn open(
    keys: &KeyCell,
    (tenant, provider, key): (u32, &str, KeyUse),
    sealed: &SealedSecret,
) -> Result<Vec<u8>, String> {
    let ring = keys
        .ring(sealed.key_id)
        .ok_or_else(|| format!("this node has not taken archive key {}", sealed.key_id))?;
    open_secret(ring.ring(), &secret_aad(tenant, provider, key), &sealed.sealed)
        .map_err(|e| e.to_string())
}
