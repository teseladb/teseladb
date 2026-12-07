//! The embedding providers of each tenant in Group 0 (026 FR-062, FR-063, `data-model.md` §10, `contracts/provider.md`).
//!
//! Each tenant, the default one included, has at most [`MAX_PROVIDERS`] providers, each with its name, the form of its
//! API, its `https` endpoint, its two keys, its models (at most [`MAX_MODELS`] with the rerank ones), its times and
//! limits and a version that goes up with every change. `SetEmbeddingProvider` (kind 59) puts a provider in place of
//! the one of the same name, or takes it out; its models enter the catalog of embedding models as models of level 3 of
//! that tenant and leave it with the provider ([`crate::embedding_models::EmbeddingModels::set_provider_models`]).
//!
//! The keys are never kept in clear: each is sealed with the cluster's archive key it names ([`SealedSecret`]), which
//! Group 0 keeps wrapped with the master key of each node and with the key every node derives from the PKI's master key
//! (013 FR-039, FR-040, [`crate::archive_keys`]), so nodes whose master keys differ all open it. [`seal_secret`] and
//! [`open_secret`] are the sealing, bound to the tenant, the provider and the key's use ([`secret_aad`]): a sealed key
//! moved to another provider does not open.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_crypto::at_rest::{AtRestError, KeyRing, TRAILER_LEN, WRAPPED_KEY_LEN};
use teseladb_names::{PROVIDER_API_PLAIN, PROVIDER_API_WITH_RERANK};
use teseladb_types::{DecodeError, Decoder, Encoder};

use crate::embedding_models::ModelError;
use crate::group0::{Group0Error, Group0Result, Group0Sm};

/// Most providers of a tenant (`contracts/provider.md`).
pub const MAX_PROVIDERS: usize = 8;
/// Most models of a provider, the embedding and the rerank ones together.
pub const MAX_MODELS: usize = 64;
/// Longest name of a provider or of one of its models, in bytes.
pub const MAX_NAME: usize = 128;
/// Longest endpoint, in bytes.
pub const MAX_ENDPOINT: usize = 2_048;
/// `timeoutMillis` by default.
pub const DEFAULT_TIMEOUT_MS: u32 = 30_000;
/// `maxBatchTexts` by default.
pub const DEFAULT_MAX_BATCH_TEXTS: u32 = 128;
/// `maxBatchTokens` by default.
pub const DEFAULT_MAX_BATCH_TOKENS: u32 = 100_000;
/// `maxConnections` by default, per core.
pub const DEFAULT_MAX_CONNECTIONS: u32 = 4;
/// The scheme every endpoint has.
pub const HTTPS: &str = "https://";

/// The form of a provider's API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderApi {
    /// Embeds with a mode (`query` or `document`) and reranks ([`PROVIDER_API_WITH_RERANK`]).
    WithRerank,
    /// Only embeds ([`PROVIDER_API_PLAIN`]).
    Plain,
}

impl ProviderApi {
    /// Every form.
    pub const ALL: [ProviderApi; 2] = [ProviderApi::WithRerank, ProviderApi::Plain];

    /// The value of `api`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ProviderApi::WithRerank => PROVIDER_API_WITH_RERANK,
            ProviderApi::Plain => PROVIDER_API_PLAIN,
        }
    }

    /// The form a value of `api` names; `None` for an unknown one.
    #[must_use]
    pub fn parse(name: &str) -> Option<ProviderApi> {
        ProviderApi::ALL.into_iter().find(|a| a.name() == name)
    }

    fn code(self) -> u8 {
        match self {
            ProviderApi::WithRerank => 1,
            ProviderApi::Plain => 2,
        }
    }

    fn from_code(c: u8) -> Option<ProviderApi> {
        ProviderApi::ALL.into_iter().find(|a| a.code() == c)
    }
}

/// An embedding model of a provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderModel {
    /// The name the provider gives it.
    pub name: String,
    /// Dimensions of its vectors.
    pub dimensions: u32,
    /// Its Matryoshka dimensions, increasing and below `dimensions`; empty if it has none.
    pub matryoshka_dimensions: Vec<u32>,
}

/// Which of a provider's two keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyUse {
    /// `indexingKey`: the requests of the indexing.
    Indexing,
    /// `queryKey`: the requests of a query, of `embed()`, of `POST /v1/embeddings` and of a rerank.
    Query,
}

impl KeyUse {
    fn label(self) -> &'static [u8] {
        match self {
            KeyUse::Indexing => b"indexing",
            KeyUse::Query => b"query",
        }
    }
}

/// A key of a provider sealed with the cluster's archive key `key_id` ([`seal_secret`]).
#[derive(Clone, PartialEq, Eq)]
pub struct SealedSecret {
    /// The archive key it is sealed with.
    pub key_id: u16,
    /// The sealed bytes.
    pub sealed: Vec<u8>,
}

impl std::fmt::Debug for SealedSecret {
    /// The archive key and the length only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedSecret")
            .field("key_id", &self.key_id)
            .field("len", &self.sealed.len())
            .finish()
    }
}

/// The shortest sealed key: the wrapped data key and the trailer of its one block.
pub const MIN_SEALED: usize = WRAPPED_KEY_LEN + TRAILER_LEN;

/// What a sealed key is bound to: the tenant, the provider and the key's use.
#[must_use]
pub fn secret_aad(tenant: u32, provider: &str, key: KeyUse) -> Vec<u8> {
    let mut aad = b"teseladb embedding provider key\0".to_vec();
    aad.extend_from_slice(&tenant.to_le_bytes());
    aad.extend_from_slice(provider.as_bytes());
    aad.push(0);
    aad.extend_from_slice(key.label());
    aad
}

/// `plain` sealed with `ring`, the ring of a cluster archive key, bound to `aad`: a data key of the ring, wrapped, the
/// trailer and the ciphertext.
///
/// # Errors
///
/// The ring's randomness needs a new seed.
pub fn seal_secret(ring: &KeyRing, aad: &[u8], plain: &[u8]) -> Result<Vec<u8>, AtRestError> {
    let (key, wrapped) = ring.new_file_key()?;
    let (ct, trailer) = key.seal(aad, plain)?;
    let mut out = Vec::with_capacity(MIN_SEALED + ct.len());
    out.extend_from_slice(&wrapped);
    out.extend_from_slice(&trailer);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// The key [`seal_secret`] sealed in `sealed` with `ring` and `aad`.
///
/// # Errors
///
/// [`AtRestError::WrongKey`] with another ring, [`AtRestError::Corrupt`] with another `aad` or changed bytes.
pub fn open_secret(ring: &KeyRing, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, AtRestError> {
    if sealed.len() < MIN_SEALED {
        return Err(AtRestError::Corrupt);
    }
    let key = ring.open_file_key(&sealed[..WRAPPED_KEY_LEN])?;
    let trailer: &[u8; TRAILER_LEN] =
        sealed[WRAPPED_KEY_LEN..MIN_SEALED].try_into().map_err(|_| AtRestError::Corrupt)?;
    key.open(aad, &sealed[MIN_SEALED..], trailer)
}

/// The configuration of a provider (`contracts/provider.md`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderConfig {
    /// Its name, unique in its tenant.
    pub name: String,
    /// The form of its API.
    pub api: ProviderApi,
    /// `https://host[:port][/path]`, without credentials.
    pub endpoint: String,
    /// `indexingKey`, sealed; `None` when not given.
    pub indexing_key: Option<SealedSecret>,
    /// `queryKey`, sealed; `None` when not given.
    pub query_key: Option<SealedSecret>,
    /// Its embedding models.
    pub models: Vec<ProviderModel>,
    /// Its rerank models.
    pub rerank_models: Vec<String>,
    /// `timeoutMillis`.
    pub timeout_ms: u32,
    /// `maxBatchTexts`.
    pub max_batch_texts: u32,
    /// `maxBatchTokens`.
    pub max_batch_tokens: u32,
    /// `maxConnections`, per core.
    pub max_connections: u32,
    /// Goes up with every change; Group 0 sets it.
    pub version: u64,
}

impl ProviderConfig {
    /// A provider `name` of `api` at `endpoint`, without keys or models, with the default times and limits.
    #[must_use]
    pub fn new(name: &str, api: ProviderApi, endpoint: &str) -> ProviderConfig {
        ProviderConfig {
            name: name.to_owned(),
            api,
            endpoint: endpoint.to_owned(),
            indexing_key: None,
            query_key: None,
            models: Vec::new(),
            rerank_models: Vec::new(),
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_batch_texts: DEFAULT_MAX_BATCH_TEXTS,
            max_batch_tokens: DEFAULT_MAX_BATCH_TOKENS,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            version: 0,
        }
    }

    /// The names of its models, the rerank ones included, as the catalog of models takes them.
    #[must_use]
    pub fn model_names(&self) -> BTreeSet<String> {
        self.models
            .iter()
            .map(|m| m.name.clone())
            .chain(self.rerank_models.iter().cloned())
            .collect()
    }

    /// The names of the fields of `self` that differ from `before` (`contracts/options-metrics.md`, «Auditoría»): a
    /// key counts as changed whenever it is given, since its sealing never repeats.
    #[must_use]
    pub fn changed_fields(&self, before: Option<&ProviderConfig>) -> Vec<&'static str> {
        let Some(b) = before else {
            return vec!["api", "endpoint", "models", "rerankModels", "indexingKey", "queryKey"];
        };
        let checks = [
            ("api", self.api != b.api),
            ("endpoint", self.endpoint != b.endpoint),
            ("models", self.models != b.models),
            ("rerankModels", self.rerank_models != b.rerank_models),
            ("indexingKey", self.indexing_key.is_some() || b.indexing_key.is_some()),
            ("queryKey", self.query_key.is_some() || b.query_key.is_some()),
            ("timeoutMillis", self.timeout_ms != b.timeout_ms),
            ("maxBatchTexts", self.max_batch_texts != b.max_batch_texts),
            ("maxBatchTokens", self.max_batch_tokens != b.max_batch_tokens),
            ("maxConnections", self.max_connections != b.max_connections),
        ];
        checks.into_iter().filter(|(_, changed)| *changed).map(|(name, _)| name).collect()
    }

    fn encode(&self, e: &mut Encoder) {
        e.str(&self.name).u8(self.api.code()).str(&self.endpoint);
        for key in [&self.indexing_key, &self.query_key] {
            e.bool(key.is_some());
            if let Some(k) = key {
                e.u16(k.key_id).bytes(&k.sealed);
            }
        }
        e.var(self.models.len() as u64);
        for m in &self.models {
            e.str(&m.name).u32(m.dimensions).var(m.matryoshka_dimensions.len() as u64);
            for d in &m.matryoshka_dimensions {
                e.u32(*d);
            }
        }
        e.var(self.rerank_models.len() as u64);
        for r in &self.rerank_models {
            e.str(r);
        }
        e.u32(self.timeout_ms)
            .u32(self.max_batch_texts)
            .u32(self.max_batch_tokens)
            .u32(self.max_connections)
            .u64(self.version);
    }

    fn decode(d: &mut Decoder<'_>) -> Result<ProviderConfig, DecodeError> {
        let name = d.str()?.to_owned();
        let at = d.position();
        let api =
            ProviderApi::from_code(d.u8()?).ok_or(DecodeError::InvalidValue { offset: at })?;
        let endpoint = d.str()?.to_owned();
        let mut keys = [None, None];
        for k in &mut keys {
            if d.bool()? {
                *k = Some(SealedSecret { key_id: d.u16()?, sealed: d.bytes()?.to_vec() });
            }
        }
        let [indexing_key, query_key] = keys;
        // Grown one by one: a count read from the entry reserves nothing.
        let mut models = Vec::new();
        for _ in 0..d.var()? {
            let name = d.str()?.to_owned();
            let dimensions = d.u32()?;
            let mut matryoshka_dimensions = Vec::new();
            for _ in 0..d.var()? {
                matryoshka_dimensions.push(d.u32()?);
            }
            models.push(ProviderModel { name, dimensions, matryoshka_dimensions });
        }
        let mut rerank_models = Vec::new();
        for _ in 0..d.var()? {
            rerank_models.push(d.str()?.to_owned());
        }
        Ok(ProviderConfig {
            name,
            api,
            endpoint,
            indexing_key,
            query_key,
            models,
            rerank_models,
            timeout_ms: d.u32()?,
            max_batch_texts: d.u32()?,
            max_batch_tokens: d.u32()?,
            max_connections: d.u32()?,
            version: d.u64()?,
        })
    }
}

/// What `SetEmbeddingProvider` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderChange {
    /// Puts the provider in place of the one of its name, or adds it.
    Set(Box<ProviderConfig>),
    /// Takes out the provider of this name.
    Clear(String),
}

impl ProviderChange {
    /// Writes it after the tenant in kind 59.
    pub(crate) fn encode(&self, e: &mut Encoder) {
        match self {
            ProviderChange::Set(c) => {
                e.u8(1);
                c.encode(e);
            }
            ProviderChange::Clear(name) => {
                e.u8(2).str(name);
            }
        }
    }

    /// Reads what [`ProviderChange::encode`] wrote.
    pub(crate) fn decode(d: &mut Decoder<'_>) -> Result<ProviderChange, DecodeError> {
        let at = d.position();
        match d.u8()? {
            1 => Ok(ProviderChange::Set(Box::new(ProviderConfig::decode(d)?))),
            2 => Ok(ProviderChange::Clear(d.str()?.to_owned())),
            _ => Err(DecodeError::InvalidValue { offset: at }),
        }
    }
}

/// Why Group 0 refused a change of a provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// A ninth provider of the tenant.
    TooManyProviders,
    /// More than [`MAX_MODELS`] models.
    TooManyModels,
    /// A model named twice in the provider, or named as another provider's of the tenant.
    RepeatedModel,
    /// An empty or too long name of the provider or of a model.
    InvalidName,
    /// An endpoint that is not `https`, carries credentials, has no host, or is too long.
    InvalidEndpoint,
    /// A model without dimensions, or Matryoshka dimensions that do not increase below its dimensions.
    InvalidModel,
    /// A time or limit of 0.
    InvalidLimits,
    /// A key sealed with an archive key the cluster does not have, or one without its shared form, which the other
    /// nodes could not open; or sealed bytes too short to be sealed.
    UnsealedKey,
    /// The tenant has no provider of that name.
    NotFound,
    /// A search index uses one of its models (`EmbeddingModelInUse`).
    InUse,
    /// The catalog of models refused its models' names.
    Model(ModelError),
}

impl ProviderError {
    /// Every error but [`ProviderError::Model`], in the order of its code in the results Group 0 keeps; the codes of
    /// [`ProviderError::Model`] follow, one per [`ModelError`].
    pub const OWN: [ProviderError; 10] = [
        ProviderError::TooManyProviders,
        ProviderError::TooManyModels,
        ProviderError::RepeatedModel,
        ProviderError::InvalidName,
        ProviderError::InvalidEndpoint,
        ProviderError::InvalidModel,
        ProviderError::InvalidLimits,
        ProviderError::UnsealedKey,
        ProviderError::NotFound,
        ProviderError::InUse,
    ];

    /// Its code.
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            ProviderError::TooManyProviders => 0,
            ProviderError::TooManyModels => 1,
            ProviderError::RepeatedModel => 2,
            ProviderError::InvalidName => 3,
            ProviderError::InvalidEndpoint => 4,
            ProviderError::InvalidModel => 5,
            ProviderError::InvalidLimits => 6,
            ProviderError::UnsealedKey => 7,
            ProviderError::NotFound => 8,
            ProviderError::InUse => 9,
            ProviderError::Model(m) => ProviderError::OWN.len() as u8 + m.code(),
        }
    }

    /// The error of code `c`.
    #[must_use]
    pub fn from_code(c: u8) -> Option<ProviderError> {
        match c.checked_sub(ProviderError::OWN.len() as u8) {
            None => ProviderError::OWN.get(usize::from(c)).copied(),
            Some(m) => ModelError::ALL.get(usize::from(m)).map(|m| ProviderError::Model(*m)),
        }
    }
}

/// The providers of every tenant.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbeddingProviders {
    /// The providers, by tenant and name.
    tenants: BTreeMap<u32, BTreeMap<String, ProviderConfig>>,
    /// The last version given to a provider: each change takes the next one, so a provider taken out and set again
    /// never has a version it had before.
    last_version: u64,
}

impl EmbeddingProviders {
    /// The provider `name` of `tenant`.
    #[must_use]
    pub fn get(&self, tenant: u32, name: &str) -> Option<&ProviderConfig> {
        self.tenants.get(&tenant).and_then(|p| p.get(name))
    }

    /// The providers of `tenant`, by name.
    pub fn of(&self, tenant: u32) -> impl Iterator<Item = &ProviderConfig> {
        self.tenants.get(&tenant).into_iter().flat_map(BTreeMap::values)
    }

    /// The provider of `tenant` that has the model `model`.
    #[must_use]
    pub fn with_model(&self, tenant: u32, model: &str) -> Option<&ProviderConfig> {
        self.of(tenant).find(|p| p.model_names().contains(model))
    }

    /// Whether no tenant has a provider: then no node opens a connection for the embeddings (FR-079).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tenants.is_empty()
    }

    /// The names of the models of the providers of each tenant that has some, as the catalog of models takes them.
    #[must_use]
    pub fn model_names(&self) -> BTreeMap<u32, BTreeSet<String>> {
        let names = |p: &BTreeMap<String, ProviderConfig>| {
            p.values().flat_map(ProviderConfig::model_names).collect::<BTreeSet<_>>()
        };
        self.tenants.iter().map(|(t, p)| (*t, names(p))).collect()
    }

    /// The providers of a restored backup in place of these (026 FR-018), each with a version past every version both
    /// gave, so that no query cache holds a vector under a version a restored provider takes.
    pub(crate) fn restore_from(&mut self, backup: &EmbeddingProviders) {
        let mut last = self.last_version.max(backup.last_version);
        let mut tenants = backup.tenants.clone();
        for p in tenants.values_mut().flat_map(BTreeMap::values_mut) {
            last += 1;
            p.version = last;
        }
        self.tenants = tenants;
        self.last_version = last;
    }

    /// Takes out the providers of a tenant that goes.
    pub(crate) fn forget_tenant(&mut self, tenant: u32) {
        self.tenants.remove(&tenant);
    }

    /// Writes them (the tail of Group 0's snapshot of format 29).
    pub fn encode(&self, e: &mut Encoder) {
        e.u64(self.last_version).var(self.tenants.len() as u64);
        for (tenant, providers) in &self.tenants {
            e.u32(*tenant).var(providers.len() as u64);
            for p in providers.values() {
                p.encode(e);
            }
        }
    }

    /// Reads what [`EmbeddingProviders::encode`] wrote.
    ///
    /// # Errors
    ///
    /// A damaged encoding.
    pub fn decode(d: &mut Decoder<'_>) -> Result<EmbeddingProviders, DecodeError> {
        let mut p = EmbeddingProviders { last_version: d.u64()?, ..EmbeddingProviders::default() };
        for _ in 0..d.var()? {
            let tenant = d.u32()?;
            let mut providers = BTreeMap::new();
            for _ in 0..d.var()? {
                let c = ProviderConfig::decode(d)?;
                providers.insert(c.name.clone(), c);
            }
            p.tenants.insert(tenant, providers);
        }
        Ok(p)
    }
}

/// Whether `endpoint` is `https://host[:port][/path]`: no credentials, a host, no space or control character, and not
/// too long.
#[must_use]
pub fn valid_endpoint(endpoint: &str) -> bool {
    let Some(rest) = endpoint.strip_prefix(HTTPS) else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once(':').map_or(authority, |(h, port)| {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) { "" } else { h }
    });
    endpoint.len() <= MAX_ENDPOINT
        && !host.is_empty()
        && !authority.contains('@')
        && endpoint.bytes().all(|b| b.is_ascii_graphic())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.contains('\0')
}

/// The checks of a configuration on its own: names, endpoint, models and limits. Group 0 runs them on every
/// `SetEmbeddingProvider`; a command runs them first, before it seals any key.
///
/// # Errors
///
/// The first check that fails.
pub fn check_config(c: &ProviderConfig) -> Result<(), ProviderError> {
    let model_names = c.models.iter().map(|m| m.name.as_str());
    let names: Vec<&str> = model_names.chain(c.rerank_models.iter().map(String::as_str)).collect();
    if !valid_name(&c.name) || !names.iter().all(|n| valid_name(n)) {
        return Err(ProviderError::InvalidName);
    }
    if !valid_endpoint(&c.endpoint) {
        return Err(ProviderError::InvalidEndpoint);
    }
    if names.len() > MAX_MODELS {
        return Err(ProviderError::TooManyModels);
    }
    if names.iter().collect::<BTreeSet<_>>().len() != names.len() {
        return Err(ProviderError::RepeatedModel);
    }
    let model_ok = |m: &ProviderModel| {
        let dims = &m.matryoshka_dimensions;
        m.dimensions > 0
            && dims.windows(2).all(|w| w[0] < w[1])
            && dims.iter().all(|d| *d > 0 && *d <= m.dimensions)
    };
    if !c.models.iter().all(model_ok) {
        return Err(ProviderError::InvalidModel);
    }
    let limits = [c.timeout_ms, c.max_batch_texts, c.max_batch_tokens, c.max_connections];
    if limits.contains(&0) {
        return Err(ProviderError::InvalidLimits);
    }
    Ok(())
}

impl Group0Sm {
    /// `SetEmbeddingProvider` (kind 59) on the providers of `tenant`.
    pub(crate) fn set_embedding_provider(
        &mut self,
        tenant: u32,
        change: &ProviderChange,
    ) -> Result<Group0Result, Group0Error> {
        if tenant != crate::tenants::DEFAULT_TENANT && self.tenants.name_of(tenant).is_none() {
            return Err(Group0Error::TenantNotFound);
        }
        match change {
            ProviderChange::Set(c) => self.set_provider(tenant, c),
            ProviderChange::Clear(name) => self.clear_provider(tenant, name),
        }
        .map(|()| Group0Result::Ok)
        .map_err(Group0Error::EmbeddingProvider)
    }

    fn set_provider(&mut self, tenant: u32, c: &ProviderConfig) -> Result<(), ProviderError> {
        check_config(c)?;
        for key in [&c.indexing_key, &c.query_key].into_iter().flatten() {
            let shared =
                self.archive_keys.keys.get(&key.key_id).is_some_and(|k| !k.shared.is_empty());
            if !shared || key.sealed.len() <= MIN_SEALED {
                return Err(ProviderError::UnsealedKey);
            }
        }
        let providers = &self.embedding_providers;
        let before = providers.get(tenant, &c.name);
        if before.is_none() && providers.of(tenant).count() >= MAX_PROVIDERS {
            return Err(ProviderError::TooManyProviders);
        }
        let new = c.model_names();
        let mut all = self.provider_names_but(tenant, &c.name);
        if all.iter().any(|n| new.contains(n)) {
            return Err(ProviderError::RepeatedModel);
        }
        if let Some(b) = before {
            let gone: BTreeSet<String> = b.model_names().difference(&new).cloned().collect();
            if self.provider_models_in_use(tenant, &gone) {
                return Err(ProviderError::InUse);
            }
        }
        all.extend(new);
        self.embedding_models.set_provider_models(tenant, all).map_err(ProviderError::Model)?;
        let p = &mut *self.embedding_providers;
        p.last_version += 1;
        let stored = ProviderConfig { version: p.last_version, ..c.clone() };
        p.tenants.entry(tenant).or_default().insert(c.name.clone(), stored);
        Ok(())
    }

    fn clear_provider(&mut self, tenant: u32, name: &str) -> Result<(), ProviderError> {
        let p = self.embedding_providers.get(tenant, name).ok_or(ProviderError::NotFound)?;
        if self.provider_models_in_use(tenant, &p.model_names()) {
            return Err(ProviderError::InUse);
        }
        let rest = self.provider_names_but(tenant, name);
        self.embedding_models.set_provider_models(tenant, rest).map_err(ProviderError::Model)?;
        // `get` found the provider, so its tenant has its map.
        let providers = &mut self.embedding_providers.tenants;
        let of_tenant = providers.entry(tenant).or_default();
        of_tenant.remove(name);
        if of_tenant.is_empty() {
            providers.remove(&tenant);
        }
        self.embedding_providers.last_version += 1;
        Ok(())
    }

    /// The names of the models of the providers of `tenant` but `name`.
    fn provider_names_but(&self, tenant: u32, name: &str) -> BTreeSet<String> {
        let others = self.embedding_providers.of(tenant).filter(|p| p.name != name);
        others.flat_map(ProviderConfig::model_names).collect()
    }

    /// Whether a search index of a collection of `tenant` pins one of the models `names`.
    fn provider_models_in_use(&self, tenant: u32, names: &BTreeSet<String>) -> bool {
        let of_tenant = |collection: u32| {
            self.catalog
                .by_number(collection)
                .is_some_and(|(ns, _)| crate::tenants::split_db(&ns.db).0 == tenant)
        };
        self.indexes.search.values().any(|s| {
            s.models.iter().any(|pin| names.contains(&pin.name)) && of_tenant(s.collection)
        })
    }

    /// A tenant that goes takes its providers and their models (007 FR-025).
    pub(crate) fn forget_tenant_providers(&mut self, tenant: u32) {
        self.embedding_providers.forget_tenant(tenant);
        // An empty set of names is always taken.
        let _ = self.embedding_models.set_provider_models(tenant, BTreeSet::new());
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
