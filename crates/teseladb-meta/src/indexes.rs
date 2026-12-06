//! Index definitions in the catalog of Group 0 (007 FR-001, contract `catalog.md`): secondary
//! indexes with an identifier that is never reused (0 is the documents of a collection, so they
//! start at 1), their key specification and options as the BSON document the client gave, their
//! hash buckets (D-008) and their state; and search indexes by collection and name with their
//! type, definition and status. Both hang from the collection identifier, so a rename keeps them,
//! and they go when the dropped collection's documents are purged. Group 0 kind 41; how indexes
//! are built and used is 009's and 011's.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_types::{DecodeError, Decoder, Encoder};

use crate::catalog::CatalogError;
use crate::embedding_models::{
    EmbeddingModels, IndexPin, ModelError, ModelKey, ModelLevel, ModelState,
};

/// State of a secondary index (data model §1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexState {
    /// Just created (009 FR-006): writes delete the entries of the versions they replace and add
    /// none, queries do not use it.
    DeleteOnly,
    /// Being built: writes maintain it, queries do not use it.
    Building,
    /// Usable.
    Ready,
    /// Being dropped.
    Dropping,
}

/// Type of a search index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchIndexKind {
    /// `search`.
    Search,
    /// `vectorSearch`.
    VectorSearch,
}

/// Status of a search index, as `$listSearchIndexes` names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchIndexStatus {
    /// `PENDING`.
    Pending,
    /// `BUILDING`.
    Building,
    /// `READY`.
    Ready,
    /// `FAILED`.
    Failed,
    /// `STALE`.
    Stale,
    /// `DELETING`.
    Deleting,
}

macro_rules! coded {
    ($t:ty, $($v:path = $c:expr),+ $(,)?) => {
        impl $t {
            fn code(self) -> u8 {
                match self { $($v => $c),+ }
            }

            fn from_code(c: u8) -> Option<Self> {
                match c { $($c => Some($v),)+ _ => None }
            }
        }
    };
}

coded!(
    IndexState,
    IndexState::Building = 0,
    IndexState::Ready = 1,
    IndexState::Dropping = 2,
    IndexState::DeleteOnly = 3,
);
coded!(SearchIndexKind, SearchIndexKind::Search = 0, SearchIndexKind::VectorSearch = 1);
coded!(
    SearchIndexStatus,
    SearchIndexStatus::Pending = 0,
    SearchIndexStatus::Building = 1,
    SearchIndexStatus::Ready = 2,
    SearchIndexStatus::Failed = 3,
    SearchIndexStatus::Stale = 4,
    SearchIndexStatus::Deleting = 5,
);

fn get_coded<T>(d: &mut Decoder<'_>, from: fn(u8) -> Option<T>) -> Result<T, DecodeError> {
    let at = d.position();
    from(d.u8()?).ok_or(DecodeError::InvalidValue { offset: at })
}

/// The smallest a pin takes in an entry: an empty name, version, SHA-256 and the two versions.
const MIN_PIN_BYTES: usize = 1 + 4 + 32 + 4 + 4;

/// Writes a list of pins: how many, then each.
fn encode_pins(pins: &[SearchModelPin], e: &mut Encoder) {
    e.var(pins.len() as u64);
    for p in pins {
        p.encode(e);
    }
}

/// Reads what [`encode_pins`] wrote; a count the bytes left cannot hold is refused.
fn decode_pins(d: &mut Decoder<'_>) -> Result<Vec<SearchModelPin>, DecodeError> {
    let at = d.position();
    let n = usize::try_from(d.var()?)
        .ok()
        .filter(|&n| n <= d.remaining() / MIN_PIN_BYTES)
        .ok_or(DecodeError::InvalidValue { offset: at })?;
    (0..n).map(|_| SearchModelPin::decode(d)).collect()
}

/// The pins after a search command's definition, if its code says it has them.
fn pinned(d: &mut Decoder<'_>, has: bool) -> Result<Vec<SearchModelPin>, DecodeError> {
    if has { decode_pins(d) } else { Ok(Vec::new()) }
}

/// Reads a list of node identifiers: how many, then each; a count the bytes left cannot hold is refused.
fn node_list(d: &mut Decoder<'_>) -> Result<Vec<u64>, DecodeError> {
    let at = d.position();
    let n = usize::try_from(d.var()?)
        .ok()
        .filter(|&n| n <= d.remaining() / 8)
        .ok_or(DecodeError::InvalidValue { offset: at })?;
    (0..n).map(|_| d.u64()).collect()
}

/// Reads the 12 bytes of a search index identifier.
fn object_id(d: &mut Decoder<'_>) -> Result<[u8; 12], DecodeError> {
    let at = d.position();
    d.raw(12)?.try_into().map_err(|_| DecodeError::InvalidValue { offset: at })
}

/// A secondary index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// Identifier, never reused (from 1).
    pub id: u32,
    /// Its collection.
    pub collection: u32,
    /// Name.
    pub name: String,
    /// Key specification and options, as a BSON document.
    pub spec: Vec<u8>,
    /// Hash buckets (D-008; 0 = none).
    pub buckets: u8,
    /// State.
    pub state: IndexState,
}

/// A model a search index pins, as its stored definition fixes it (026 FR-017, `data-model.md` §6): the model of the
/// catalog of embedding models by name and version with its SHA-256, and the versions of the tokenizer and of the
/// chunker the index uses. An index keeps one per distinct model its `autoEmbed` fields use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchModelPin {
    /// Name of the model.
    pub name: String,
    /// Its version.
    pub version: u32,
    /// SHA-256 of its model file.
    pub sha256: [u8; 32],
    /// Version of its tokenizer.
    pub tokenizer_version: u32,
    /// Version of the chunker the index uses.
    pub chunker_version: u32,
}

impl SearchModelPin {
    /// What an index of `model` pins: its name, version, SHA-256 and tokenizer version as the catalog keeps them,
    /// with `chunker_version`, the version of the chunker the index uses.
    #[must_use]
    pub fn of(model: &crate::embedding_models::ModelEntry, chunker_version: u32) -> SearchModelPin {
        SearchModelPin {
            name: model.name.clone(),
            version: model.version,
            sha256: model.sha256,
            tokenizer_version: model.tokenizer_version,
            chunker_version,
        }
    }

    /// What an index of `model`, a model of a provider of the index's tenant, pins (026 FR-017): the model's name with
    /// version 0, which no model of the cluster has, and no SHA-256 or tokenizer. A name is unique among the cluster's
    /// models and the providers of one tenant, and a provider whose model an index pins cannot drop it, so the name
    /// fixes the provider; the dimensions are the definition's.
    #[must_use]
    pub fn provider(model: &str, chunker_version: u32) -> SearchModelPin {
        SearchModelPin {
            name: model.to_owned(),
            version: 0,
            sha256: [0; 32],
            tokenizer_version: 0,
            chunker_version,
        }
    }

    /// Whether it pins a model of a provider ([`SearchModelPin::provider`]).
    #[must_use]
    pub fn is_provider(&self) -> bool {
        self.version == 0
    }

    fn encode(&self, e: &mut Encoder) {
        e.str(&self.name).u32(self.version).raw(&self.sha256);
        e.u32(self.tokenizer_version).u32(self.chunker_version);
    }

    fn decode(d: &mut Decoder<'_>) -> Result<SearchModelPin, DecodeError> {
        let name = d.str()?.to_owned();
        let version = d.u32()?;
        let at = d.position();
        let sha256 = d.raw(32)?.try_into().map_err(|_| DecodeError::InvalidValue { offset: at })?;
        Ok(SearchModelPin {
            name,
            version,
            sha256,
            tokenizer_version: d.u32()?,
            chunker_version: d.u32()?,
        })
    }

    /// The model of `models` the index pins, with what the catalog keeps of the pin (026 FR-017): the model has to be
    /// `READY`, with the SHA-256 ([`ModelError::ShaMismatch`] otherwise) and the tokenizer version
    /// ([`ModelError::TokenizerMismatch`] otherwise) the definition fixes.
    pub fn check(&self, models: &EmbeddingModels) -> Result<(ModelKey, IndexPin), ModelError> {
        let key = ModelKey { name: self.name.clone(), version: self.version };
        let e = models.get(&key).ok_or(ModelError::NotFound)?;
        if e.sha256 != self.sha256 {
            return Err(ModelError::ShaMismatch);
        }
        if e.tokenizer_version != self.tokenizer_version {
            return Err(ModelError::TokenizerMismatch);
        }
        if e.state != ModelState::Ready {
            return Err(ModelError::NotReady);
        }
        Ok((key, IndexPin { chunker_version: self.chunker_version }))
    }
}

/// A search index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchIndexEntry {
    /// Identifier, the 12 bytes of the `ObjectId` the commands show as `id`.
    pub id: [u8; 12],
    /// Its collection.
    pub collection: u32,
    /// Name.
    pub name: String,
    /// Type.
    pub kind: SearchIndexKind,
    /// Definition, as a BSON document.
    pub definition: Vec<u8>,
    /// Status.
    pub status: SearchIndexStatus,
    /// Version of the definition: 0 when created, one more on each update
    /// (`latestDefinitionVersion.version`).
    pub version: u32,
    /// When the current definition was given, in milliseconds since the epoch
    /// (`latestDefinitionVersion.createdAt`).
    pub defined_ms: i64,
    /// The models of the catalog of embedding models its definition pins, one per distinct model its `autoEmbed`
    /// fields use (026 FR-017); empty without one.
    pub models: Vec<SearchModelPin>,
}

/// What the node serving an `autoEmbed` index reports of its embedding (026 FR-037, `contracts/embed-index.md`,
/// «Estados»). Until a task feeds a field it stays 0 or `None`: the lag comes from the indexer's embedding mark
/// (026 T093 and T094, the same values as `teseladb_embed_lag_seconds` and `teseladb_embed_lag_documents`), and the
/// documents without a vector and the last error from the provider's and the encoder's refusals (026 T174, T187 and
/// T317); a level 1 model never refuses a text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbeddingProgress {
    /// How far behind the last committed version the embedding mark is, in milliseconds (`lagMillis`).
    pub lag_millis: u64,
    /// Committed versions not embedded yet (`lagDocuments`).
    pub lag_documents: u64,
    /// Versions of documents left without a vector because their text was refused (`failedDocuments`).
    pub failed_documents: u64,
    /// The last error of the index, with the provider's status code and at most 256 bytes of its message
    /// (`lastError`).
    pub last_error: Option<String>,
}

/// One model an `autoEmbed` index pins, as `$listSearchIndexes` names it (026 FR-037).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedModel {
    /// Name of the pinned model.
    pub model: String,
    /// Its version.
    pub version: u32,
    /// Its level.
    pub level: ModelLevel,
}

/// The embedding of an `autoEmbed` index as `$listSearchIndexes` shows it (026 FR-037, `contracts/embed-index.md`,
/// «Estados»).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingStatus {
    /// Each model the index pins, one per distinct model its fields use, in the order its definition names them;
    /// never empty.
    pub models: Vec<EmbeddedModel>,
    /// Whether the index sends the text of its documents out of the cluster: one of its models is of level 3, a
    /// tenant's provider.
    pub sends_text_outside: bool,
    /// What the node serving it reports.
    pub progress: EmbeddingProgress,
}

impl SearchIndexEntry {
    /// The identifier of the index in the keys and orders of its derived writes (026 `contracts/derived-writes.md`,
    /// u64): the last 8 bytes of its `ObjectId`, its random part and its counter.
    #[must_use]
    pub fn derived_index(&self) -> u64 {
        let mut tail = [0; 8];
        tail.copy_from_slice(&self.id[4..]);
        u64::from_be_bytes(tail)
    }

    /// Whether its vectors come from derived writes (026 FR-065): a `vectorSearch` index whose every pinned model
    /// is one of its tenant's provider.
    #[must_use]
    pub fn derives(&self) -> bool {
        self.kind == SearchIndexKind::VectorSearch
            && !self.models.is_empty()
            && self.models.iter().all(SearchModelPin::is_provider)
    }

    /// Whether its vectors come from derived writes with the catalog `models` (026 FR-065, FR-084): a `vectorSearch`
    /// index whose every pinned model is one of its tenant's provider or a model of level 2 of the catalog, or a
    /// `search` index that pins a sparse model of level 2, whose terms the leader expands (FR-095); its other models
    /// embed where it indexes. A pin the catalog lost counts as not derived.
    #[must_use]
    pub fn derives_in(&self, models: &EmbeddingModels) -> bool {
        match self.kind {
            SearchIndexKind::VectorSearch => {
                !self.models.is_empty()
                    && self.models.iter().all(|pin| {
                        pin.is_provider()
                            || Self::pinned_level(models, pin) == Some(ModelLevel::Encoder)
                    })
            }
            SearchIndexKind::Search => self.models.iter().any(|pin| Self::is_sparse(models, pin)),
        }
    }

    /// Whether `pin` names a sparse model of level 2 of the catalog `models`.
    #[must_use]
    pub fn is_sparse(models: &EmbeddingModels, pin: &SearchModelPin) -> bool {
        let key = ModelKey { name: pin.name.clone(), version: pin.version };
        !pin.is_provider()
            && models.get(&key).is_some_and(|e| {
                e.level == ModelLevel::Encoder
                    && e.kind == crate::embedding_models::ModelKind::Sparse
            })
    }

    /// The embedding `$listSearchIndexes` shows of the index (026 FR-037): each pinned model with the version and the
    /// level the catalog gives, with `progress`. `None` for an index that pins no model, or one with a model neither
    /// the cluster's catalog nor a tenant's provider names.
    #[must_use]
    pub fn embedding_status(
        &self,
        models: &EmbeddingModels,
        progress: EmbeddingProgress,
    ) -> Option<EmbeddingStatus> {
        if self.models.is_empty() {
            return None;
        }
        let shown = self
            .models
            .iter()
            .map(|pin| {
                Some(EmbeddedModel {
                    model: pin.name.clone(),
                    version: pin.version,
                    level: Self::pinned_level(models, pin)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let sends_text_outside = shown.iter().any(|m| m.level == ModelLevel::Provider);
        Some(EmbeddingStatus { models: shown, sends_text_outside, progress })
    }

    /// The level of the model `pin` names: the catalog's, or the provider level when a tenant's provider declares
    /// it; `None` when neither names it.
    fn pinned_level(models: &EmbeddingModels, pin: &SearchModelPin) -> Option<ModelLevel> {
        let key = ModelKey { name: pin.name.clone(), version: pin.version };
        match models.get(&key) {
            Some(e) => Some(e.level),
            None if models.provider_models.values().any(|names| names.contains(&pin.name)) => {
                Some(ModelLevel::Provider)
            }
            None => None,
        }
    }
}

/// A command on the indexes of the catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexCommand {
    /// Creates a secondary index in state `DeleteOnly`.
    Create {
        /// Collection.
        collection: u32,
        /// Name.
        name: String,
        /// Key specification and options.
        spec: Vec<u8>,
        /// Hash buckets.
        buckets: u8,
    },
    /// Changes the state of index `id`.
    SetState {
        /// Index.
        id: u32,
        /// New state.
        state: IndexState,
    },
    /// Replaces the specification of index `id` (`collMod` of an index): its options change,
    /// its identifier, name and state stay.
    SetSpec {
        /// Index.
        id: u32,
        /// The new specification.
        spec: Vec<u8>,
    },
    /// Index `new`, built under another name, takes the place of index `old` of the same
    /// collection (`collMod` to `unique: true`): it gets `old`'s name and becomes ready, and `old`
    /// goes to `Dropping` under `new`'s former name.
    Swap {
        /// The index replaced.
        old: u32,
        /// The index that replaces it.
        new: u32,
    },
    /// Drops index `id`.
    Drop {
        /// Index.
        id: u32,
    },
    /// Creates a search index in status `Pending`.
    CreateSearch {
        /// Identifier.
        id: [u8; 12],
        /// When it was asked for, in milliseconds since the epoch.
        at_ms: i64,
        /// Collection.
        collection: u32,
        /// Name.
        name: String,
        /// Type.
        kind: SearchIndexKind,
        /// Definition.
        definition: Vec<u8>,
        /// The models it pins, one per distinct model, in the same entry (026 FR-017).
        models: Vec<SearchModelPin>,
    },
    /// Replaces a search index's definition, one version later; it goes back to `Pending`. The pins of `models` come
    /// in the same entry (026 FR-017); those of the models before stay until the new definition is `Ready` (FR-033).
    UpdateSearch {
        /// When it was asked for, in milliseconds since the epoch.
        at_ms: i64,
        /// Collection.
        collection: u32,
        /// Name.
        name: String,
        /// Definition.
        definition: Vec<u8>,
        /// The models the new definition pins.
        models: Vec<SearchModelPin>,
    },
    /// Changes a search index's status.
    SetSearchStatus {
        /// Collection.
        collection: u32,
        /// Name.
        name: String,
        /// Status.
        status: SearchIndexStatus,
    },
    /// Drops a search index.
    DropSearch {
        /// Collection.
        collection: u32,
        /// Name.
        name: String,
    },
    /// Node `node` built version `version` of a search index's definition, which replaces an older one (026 FR-033,
    /// `contracts/model-catalog.md`, «Modelo que fija un índice»). `serving` are the nodes that serve the index as the
    /// node's routes know them: those with a replica of a range of its collection. Once each of them that is still
    /// in the cluster reported the version, the index is `Ready` and the models only the definition before pinned
    /// are let go.
    SearchBuilt {
        /// Collection.
        collection: u32,
        /// Name.
        name: String,
        /// The version of the definition built.
        version: u32,
        /// The node that built it.
        node: u64,
        /// The nodes that serve the index.
        serving: Vec<u64>,
    },
}

/// What the nodes reported of the build of a search index's latest definition ([`IndexCommand::SearchBuilt`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchBuilds {
    /// The version of the definition the reports are of.
    pub version: u32,
    /// The nodes that built it.
    pub built: BTreeSet<u64>,
    /// The nodes that serve the index, as the reports named them.
    pub serving: BTreeSet<u64>,
}

impl SearchBuilds {
    /// The nodes that serve the index and have not built the definition yet, of those `live` keeps.
    pub fn missing(&self, live: impl Fn(u64) -> bool) -> Vec<u64> {
        self.serving.iter().copied().filter(|n| live(*n) && !self.built.contains(n)).collect()
    }
}

const CREATE: u8 = 0;
const SET_STATE: u8 = 1;
const DROP: u8 = 2;
const CREATE_SEARCH: u8 = 3;
const UPDATE_SEARCH: u8 = 4;
const SET_SEARCH_STATUS: u8 = 5;
const DROP_SEARCH: u8 = 6;
const SET_SPEC: u8 = 7;
const SWAP: u8 = 8;
/// [`CREATE_SEARCH`] with the models it pins after the definition (026 FR-017, Group 0 format 29).
const CREATE_SEARCH_PINNED: u8 = 9;
/// [`UPDATE_SEARCH`] with the models it pins after the definition.
const UPDATE_SEARCH_PINNED: u8 = 10;
/// [`IndexCommand::SearchBuilt`] (026 FR-033).
const SEARCH_BUILT: u8 = 11;

impl IndexCommand {
    /// The models of the catalog of embedding models the command pins (026 FR-017): they came with Group 0's format
    /// 29.
    #[must_use]
    pub fn pinned_models(&self) -> &[SearchModelPin] {
        match self {
            IndexCommand::CreateSearch { models, .. }
            | IndexCommand::UpdateSearch { models, .. } => models,
            _ => &[],
        }
    }

    /// Writes the command after its Group 0 kind.
    pub fn encode(&self, e: &mut Encoder) {
        match self {
            IndexCommand::Create { collection, name, spec, buckets } => {
                e.u8(CREATE).u32(*collection).str(name).bytes(spec).u8(*buckets);
            }
            IndexCommand::SetState { id, state } => {
                e.u8(SET_STATE).u32(*id).u8(state.code());
            }
            IndexCommand::SetSpec { id, spec } => {
                e.u8(SET_SPEC).u32(*id).bytes(spec);
            }
            IndexCommand::Swap { old, new } => {
                e.u8(SWAP).u32(*old).u32(*new);
            }
            IndexCommand::Drop { id } => {
                e.u8(DROP).u32(*id);
            }
            IndexCommand::CreateSearch {
                id,
                at_ms,
                collection,
                name,
                kind,
                definition,
                models,
            } => {
                let code = if models.is_empty() { CREATE_SEARCH } else { CREATE_SEARCH_PINNED };
                e.u8(code).raw(id).i64(*at_ms).u32(*collection).str(name);
                e.u8(kind.code()).bytes(definition);
                if !models.is_empty() {
                    encode_pins(models, e);
                }
            }
            IndexCommand::UpdateSearch { at_ms, collection, name, definition, models } => {
                let code = if models.is_empty() { UPDATE_SEARCH } else { UPDATE_SEARCH_PINNED };
                e.u8(code).i64(*at_ms).u32(*collection).str(name).bytes(definition);
                if !models.is_empty() {
                    encode_pins(models, e);
                }
            }
            IndexCommand::SetSearchStatus { collection, name, status } => {
                e.u8(SET_SEARCH_STATUS).u32(*collection).str(name).u8(status.code());
            }
            IndexCommand::DropSearch { collection, name } => {
                e.u8(DROP_SEARCH).u32(*collection).str(name);
            }
            IndexCommand::SearchBuilt { collection, name, version, node, serving } => {
                e.u8(SEARCH_BUILT).u32(*collection).str(name).u32(*version).u64(*node);
                e.var(serving.len() as u64);
                for n in serving {
                    e.u64(*n);
                }
            }
        }
    }

    /// Reads what [`IndexCommand::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<IndexCommand, DecodeError> {
        let at = d.position();
        Ok(match d.u8()? {
            CREATE => IndexCommand::Create {
                collection: d.u32()?,
                name: d.str()?.to_owned(),
                spec: d.bytes()?.to_vec(),
                buckets: d.u8()?,
            },
            SET_STATE => {
                IndexCommand::SetState { id: d.u32()?, state: get_coded(d, IndexState::from_code)? }
            }
            SET_SPEC => IndexCommand::SetSpec { id: d.u32()?, spec: d.bytes()?.to_vec() },
            SWAP => IndexCommand::Swap { old: d.u32()?, new: d.u32()? },
            DROP => IndexCommand::Drop { id: d.u32()? },
            code @ (CREATE_SEARCH | CREATE_SEARCH_PINNED) => IndexCommand::CreateSearch {
                id: object_id(d)?,
                at_ms: d.i64()?,
                collection: d.u32()?,
                name: d.str()?.to_owned(),
                kind: get_coded(d, SearchIndexKind::from_code)?,
                definition: d.bytes()?.to_vec(),
                models: pinned(d, code == CREATE_SEARCH_PINNED)?,
            },
            code @ (UPDATE_SEARCH | UPDATE_SEARCH_PINNED) => IndexCommand::UpdateSearch {
                at_ms: d.i64()?,
                collection: d.u32()?,
                name: d.str()?.to_owned(),
                definition: d.bytes()?.to_vec(),
                models: pinned(d, code == UPDATE_SEARCH_PINNED)?,
            },
            SET_SEARCH_STATUS => IndexCommand::SetSearchStatus {
                collection: d.u32()?,
                name: d.str()?.to_owned(),
                status: get_coded(d, SearchIndexStatus::from_code)?,
            },
            DROP_SEARCH => {
                IndexCommand::DropSearch { collection: d.u32()?, name: d.str()?.to_owned() }
            }
            SEARCH_BUILT => IndexCommand::SearchBuilt {
                collection: d.u32()?,
                name: d.str()?.to_owned(),
                version: d.u32()?,
                node: d.u64()?,
                serving: node_list(d)?,
            },
            _ => return Err(DecodeError::InvalidValue { offset: at }),
        })
    }
}

/// The indexes of the catalog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Indexes {
    /// Secondary indexes by identifier.
    pub indexes: BTreeMap<u32, IndexEntry>,
    /// Last index identifier given.
    pub last_index: u32,
    /// Search indexes by collection and name.
    pub search: BTreeMap<(u32, String), SearchIndexEntry>,
    /// The place in the list of an index that took another's place (`collMod` to `unique`,
    /// 009 FR-007): the identifier of the first index of that place. The others are listed at
    /// their own identifier.
    pub places: BTreeMap<u32, u32>,
    /// What the nodes reported of the build of each search index's latest definition, by collection and name, while
    /// it replaces an older one and is not `Ready` yet (026 FR-033).
    pub builds: BTreeMap<(u32, String), SearchBuilds>,
}

impl Indexes {
    /// The collection whose secondary indexes `cmd` changes, the one whose writers its barrier waits for (009
    /// FR-006); `None` for a change of the search indexes, which no write keeps, or an index it does not know.
    #[must_use]
    pub fn collection_of(&self, cmd: &IndexCommand) -> Option<u32> {
        let of = |id: &u32| self.indexes.get(id).map(|e| e.collection);
        match cmd {
            IndexCommand::Create { collection, .. } => Some(*collection),
            IndexCommand::SetState { id, .. }
            | IndexCommand::SetSpec { id, .. }
            | IndexCommand::Drop { id } => of(id),
            IndexCommand::Swap { old, .. } => of(old),
            IndexCommand::CreateSearch { .. }
            | IndexCommand::UpdateSearch { .. }
            | IndexCommand::SetSearchStatus { .. }
            | IndexCommand::DropSearch { .. }
            | IndexCommand::SearchBuilt { .. } => None,
        }
    }

    /// The secondary indexes of collection `collection`, in the order they are listed: by place,
    /// then by identifier.
    pub fn of(&self, collection: u32) -> impl Iterator<Item = &IndexEntry> {
        let mut all: Vec<&IndexEntry> =
            self.indexes.values().filter(|i| i.collection == collection).collect();
        all.sort_by_key(|i| (self.place(i.id), i.id));
        all.into_iter()
    }

    /// The place in the list of index `id`.
    fn place(&self, id: u32) -> u32 {
        self.places.get(&id).copied().unwrap_or(id)
    }

    /// The search indexes of collection `collection`, by name.
    pub fn search_of(&self, collection: u32) -> impl Iterator<Item = &SearchIndexEntry> {
        self.search.values().filter(move |i| i.collection == collection)
    }

    fn search_mut(&mut self, c: u32, name: &str) -> Result<&mut SearchIndexEntry, CatalogError> {
        self.search.get_mut(&(c, name.to_owned())).ok_or(CatalogError::IndexNotFound)
    }

    /// Applies `cmd`; `live` says whether a collection identifier exists. The index created, if
    /// any.
    pub fn apply(
        &mut self,
        cmd: &IndexCommand,
        live: impl Fn(u32) -> bool,
    ) -> Result<Option<IndexEntry>, CatalogError> {
        match cmd {
            IndexCommand::Create { collection, name, spec, buckets } => {
                if !live(*collection) {
                    return Err(CatalogError::NamespaceNotFound);
                }
                if self.of(*collection).any(|i| &i.name == name) {
                    return Err(CatalogError::IndexExists);
                }
                self.last_index += 1;
                let entry = IndexEntry {
                    id: self.last_index,
                    collection: *collection,
                    name: name.clone(),
                    spec: spec.clone(),
                    buckets: *buckets,
                    state: IndexState::DeleteOnly,
                };
                self.indexes.insert(entry.id, entry.clone());
                Ok(Some(entry))
            }
            IndexCommand::SetState { id, state } => {
                let i = self.indexes.get_mut(id).ok_or(CatalogError::IndexNotFound)?;
                i.state = *state;
                Ok(None)
            }
            IndexCommand::SetSpec { id, spec } => {
                let i = self.indexes.get_mut(id).ok_or(CatalogError::IndexNotFound)?;
                i.spec = spec.clone();
                Ok(None)
            }
            IndexCommand::Swap { old, new } => {
                let same = match (self.indexes.get(old), self.indexes.get(new)) {
                    (Some(o), Some(n)) => o.collection == n.collection,
                    _ => false,
                };
                if !same || old == new {
                    return Err(CatalogError::IndexNotFound);
                }
                let old_name = self.indexes[old].name.clone();
                let new_name = std::mem::replace(
                    &mut self.indexes.get_mut(new).ok_or(CatalogError::IndexNotFound)?.name,
                    old_name,
                );
                let o = self.indexes.get_mut(old).ok_or(CatalogError::IndexNotFound)?;
                o.name = new_name;
                o.state = IndexState::Dropping;
                let n = self.indexes.get_mut(new).ok_or(CatalogError::IndexNotFound)?;
                n.state = IndexState::Ready;
                self.places.insert(*new, self.place(*old));
                Ok(None)
            }
            IndexCommand::Drop { id } => {
                self.places.remove(id);
                self.indexes.remove(id).map(|_| None).ok_or(CatalogError::IndexNotFound)
            }
            IndexCommand::CreateSearch {
                id,
                at_ms,
                collection,
                name,
                kind,
                definition,
                models,
            } => {
                if !live(*collection) {
                    return Err(CatalogError::NamespaceNotFound);
                }
                let key = (*collection, name.clone());
                if self.search.contains_key(&key) {
                    return Err(CatalogError::IndexExists);
                }
                let entry = SearchIndexEntry {
                    id: *id,
                    collection: *collection,
                    name: name.clone(),
                    kind: *kind,
                    definition: definition.clone(),
                    status: SearchIndexStatus::Pending,
                    version: 0,
                    defined_ms: *at_ms,
                    models: models.clone(),
                };
                self.search.insert(key, entry);
                Ok(None)
            }
            IndexCommand::UpdateSearch { at_ms, collection, name, definition, models } => {
                let s = self.search_mut(*collection, name)?;
                s.definition = definition.clone();
                s.models = models.clone();
                s.status = SearchIndexStatus::Pending;
                s.version += 1;
                s.defined_ms = *at_ms;
                self.builds.remove(&(*collection, name.clone()));
                Ok(None)
            }
            IndexCommand::SetSearchStatus { collection, name, status } => {
                self.search_mut(*collection, name)?.status = *status;
                Ok(None)
            }
            IndexCommand::DropSearch { collection, name } => {
                let key = (*collection, name.clone());
                self.builds.remove(&key);
                self.search.remove(&key).map(|_| None).ok_or(CatalogError::IndexNotFound)
            }
            IndexCommand::SearchBuilt { collection, name, version, node, serving } => {
                let s = self.search_mut(*collection, name)?;
                // A report of an older definition, or of one already `Ready`, changes nothing.
                if s.version != *version || s.status == SearchIndexStatus::Ready {
                    return Ok(None);
                }
                let b = self.builds.entry((*collection, name.clone())).or_default();
                if b.version != *version {
                    *b = SearchBuilds { version: *version, ..SearchBuilds::default() };
                }
                b.built.insert(*node);
                b.serving.extend(serving.iter().copied());
                Ok(None)
            }
        }
    }

    /// What the nodes reported of the build of search index `name` of collection `collection`'s latest definition.
    #[must_use]
    pub fn builds_of(&self, collection: u32, name: &str) -> Option<&SearchBuilds> {
        self.builds.get(&(collection, name.to_owned()))
    }

    /// The documents of collection `id` were purged: its indexes go with them.
    pub fn forget_collection(&mut self, id: u32) {
        self.indexes.retain(|_, i| i.collection != id);
        let indexes = &self.indexes;
        self.places.retain(|i, _| indexes.contains_key(i));
        self.search.retain(|(c, _), _| *c != id);
        self.builds.retain(|(c, _), _| *c != id);
    }

    /// Writes the places of the indexes into Group 0's snapshot (from its format 19).
    pub fn encode_places(&self, e: &mut Encoder) {
        e.var(self.places.len() as u64);
        for (id, place) in &self.places {
            e.u32(*id).u32(*place);
        }
    }

    /// Reads what [`Indexes::encode_places`] wrote.
    pub fn decode_places(&mut self, d: &mut Decoder<'_>) -> Result<(), DecodeError> {
        for _ in 0..d.var()? {
            let id = d.u32()?;
            self.places.insert(id, d.u32()?);
        }
        Ok(())
    }

    /// Writes the indexes into Group 0's snapshot.
    pub fn encode(&self, e: &mut Encoder) {
        e.u32(self.last_index).var(self.indexes.len() as u64);
        for i in self.indexes.values() {
            e.u32(i.id).u32(i.collection).str(&i.name).bytes(&i.spec);
            e.u8(i.buckets).u8(i.state.code());
        }
        e.var(self.search.len() as u64);
        for s in self.search.values() {
            e.raw(&s.id).u32(s.collection).str(&s.name).u8(s.kind.code()).bytes(&s.definition);
            e.u8(s.status.code()).u32(s.version).i64(s.defined_ms);
        }
    }

    /// Reads what [`Indexes::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<Indexes, DecodeError> {
        let mut x = Indexes { last_index: d.u32()?, ..Indexes::default() };
        for _ in 0..d.var()? {
            let i = IndexEntry {
                id: d.u32()?,
                collection: d.u32()?,
                name: d.str()?.to_owned(),
                spec: d.bytes()?.to_vec(),
                buckets: d.u8()?,
                state: get_coded(d, IndexState::from_code)?,
            };
            x.indexes.insert(i.id, i);
        }
        for _ in 0..d.var()? {
            let s = SearchIndexEntry {
                id: object_id(d)?,
                collection: d.u32()?,
                name: d.str()?.to_owned(),
                kind: get_coded(d, SearchIndexKind::from_code)?,
                definition: d.bytes()?.to_vec(),
                status: get_coded(d, SearchIndexStatus::from_code)?,
                version: d.u32()?,
                defined_ms: d.i64()?,
                models: Vec::new(),
            };
            x.search.insert((s.collection, s.name.clone()), s);
        }
        Ok(x)
    }

    /// Writes the models the search indexes pin into Group 0's snapshot (from its format 29, 026 FR-017).
    pub fn encode_models(&self, e: &mut Encoder) {
        let pinned: Vec<(&(u32, String), &[SearchModelPin])> = self
            .search
            .iter()
            .filter(|(_, s)| !s.models.is_empty())
            .map(|(k, s)| (k, s.models.as_slice()))
            .collect();
        e.var(pinned.len() as u64);
        for ((collection, name), models) in pinned {
            e.u32(*collection).str(name);
            encode_pins(models, e);
        }
    }

    /// Reads what [`Indexes::encode_models`] wrote, onto the search indexes [`Indexes::decode`] read.
    pub fn decode_models(&mut self, d: &mut Decoder<'_>) -> Result<(), DecodeError> {
        for _ in 0..d.var()? {
            let at = d.position();
            let key = (d.u32()?, d.str()?.to_owned());
            let models = decode_pins(d)?;
            let s = self.search.get_mut(&key).ok_or(DecodeError::InvalidValue { offset: at })?;
            s.models = models;
        }
        Ok(())
    }

    /// Writes what the nodes reported of the builds into Group 0's snapshot (026 FR-033): last of its format 29, a
    /// snapshot written before it ends without them.
    pub fn encode_builds(&self, e: &mut Encoder) {
        e.var(self.builds.len() as u64);
        for ((collection, name), b) in &self.builds {
            e.u32(*collection).str(name).u32(b.version);
            for nodes in [&b.built, &b.serving] {
                e.var(nodes.len() as u64);
                for n in nodes {
                    e.u64(*n);
                }
            }
        }
    }

    /// Reads what [`Indexes::encode_builds`] wrote.
    pub fn decode_builds(&mut self, d: &mut Decoder<'_>) -> Result<(), DecodeError> {
        for _ in 0..d.var()? {
            let key = (d.u32()?, d.str()?.to_owned());
            let version = d.u32()?;
            let built = node_list(d)?.into_iter().collect();
            let serving = node_list(d)?.into_iter().collect();
            self.builds.insert(key, SearchBuilds { version, built, serving });
        }
        Ok(())
    }

    /// The identifier of the search index `cmd` redefines or drops, whose pin goes with Group 0's entry (026 FR-017).
    #[must_use]
    pub fn unpinned_by(&self, cmd: &IndexCommand) -> Option<[u8; 12]> {
        match cmd {
            IndexCommand::UpdateSearch { collection, name, .. }
            | IndexCommand::DropSearch { collection, name } => {
                self.search.get(&(*collection, name.clone())).map(|s| s.id)
            }
            _ => None,
        }
    }

    /// The identifiers of the search indexes of collection `id`.
    #[must_use]
    pub fn search_ids_of(&self, id: u32) -> Vec<[u8; 12]> {
        self.search_of(id).map(|s| s.id).collect()
    }
}
