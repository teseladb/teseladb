//! The catalog of embedding models in Group 0 (026 FR-011, `data-model.md` §1, `contracts/model-catalog.md`).
//!
//! Each entry is a model of the cluster at one version, with the fields of the model file's descriptor, how it came
//! (`builtin`, `loaded` or `custom`), its state and the search indexes that pin it. What every node announces of its
//! inference (`data-model.md` §12, kind 60) is kept here as well, because the entries change state by it: a built-in
//! model enters when every node that is not removed announces it with the same version and SHA-256 (FR-012), a loaded
//! one goes from `REGISTERING` to `READY` when every node announces its executor and its whole copy (FR-014), and a
//! `RETIRING` one leaves when no node announces it any more. A name with the prefix `teseladb/` is one of the closed
//! list, which each node announces with the SHA-256 of every row: Group 0 checks a name and its SHA-256 against what
//! every node carries, the same on every replica whatever the binary of the node that applies it (FR-008). A model an
//! index pins does not retire, and a built-in one never does (FR-015, FR-017). The models of the providers of each
//! tenant (level 3) only share the names here: no name is both a cluster model and a provider's.
//!
//! Group 0 never reads the executor's parameters, the tokenizer's algorithm or the pooling: it keeps them as the
//! descriptor gives them, as codes, for the nodes that run the model.

mod codec;

pub(crate) use codec::{
    get_change, get_entry, get_inference, put_change, put_entry, put_inference,
};

use std::collections::{BTreeMap, BTreeSet};

use teseladb_names::{MODEL_DEFAULT, MODEL_PREFIX};
use teseladb_types::NodeId;

/// Most loaded and custom models in a cluster (`contracts/model-catalog.md`, «Límites»).
pub const MAX_LOADED_MODELS: usize = 64;

/// The identifier of a search index, which a pin names (011, kind 41).
pub type IndexId = [u8; 12];

/// The level, kind and state of a model, one definition with the check of index definitions (`teseladb-search`).
pub use teseladb_types::{ModelKind, ModelLevel, ModelState};

/// How a model came to the catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSource {
    /// In the binary of every node.
    Builtin,
    /// A model of the closed list, loaded from its file.
    Loaded,
    /// A model of the user's own, `<organization>/<name>`.
    Custom,
}

/// A change of state (kind 58), the departure from the catalog included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateChange {
    /// `REGISTERING` → `READY`.
    Ready,
    /// `REGISTERING` or `READY` → `RETIRING` (`dropEmbeddingModel`).
    Retiring,
    /// `RETIRING` → out of the catalog.
    Gone,
}

/// The value of a parameter of `architecture`, as the model file's descriptor writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchValue {
    /// Unsigned integer.
    UInt(u64),
    /// Text.
    Text(String),
    /// float32, as the bits of its value.
    Float(u32),
}

/// What an index keeps of the model it pins, besides the model's name, version and SHA-256 (FR-017).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexPin {
    /// Version of the chunker the index uses.
    pub chunker_version: u32,
}

/// A model of the catalog at one version (`data-model.md` §1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelEntry {
    /// Its name: `teseladb/…` in the closed list, `<organization>/<name>` in a custom model.
    pub name: String,
    /// Goes up when the weights or the tokenizer change; an index pins one.
    pub version: u32,
    /// Level.
    pub level: ModelLevel,
    /// What it produces.
    pub kind: ModelKind,
    /// The code that runs its file (`static`, `graph`).
    pub executor: String,
    /// Parameters the executor reads, in the order of the file.
    pub architecture: Vec<(String, ArchValue)>,
    /// SHA-256 of the model file.
    pub sha256: [u8; 32],
    /// Dimensions of the output.
    pub dimensions: u32,
    /// Matryoshka dimensions, increasing; empty if it has none.
    pub matryoshka_dimensions: Vec<u32>,
    /// Algorithm of the tokenizer, as the descriptor's code.
    pub tokenizer: u8,
    /// Version of the tokenizer's implementation.
    pub tokenizer_version: u32,
    /// Maximum length in tokens.
    pub max_tokens: u32,
    /// Pooling, as the descriptor's code.
    pub pooling: u8,
    /// Whether the output is normalized.
    pub normalize: bool,
    /// Prefix of a query; empty if the model is symmetric.
    pub query_prefix: String,
    /// Prefix of a document; empty if the model is symmetric.
    pub document_prefix: String,
    /// License.
    pub license: String,
    /// Origin with its revision.
    pub origin: String,
    /// How it came.
    pub source: ModelSource,
    /// State.
    pub state: ModelState,
    /// The search indexes that pin it.
    pub pinned_by: BTreeMap<IndexId, IndexPin>,
    /// The memory it declares (the file's length with `static`, `memoryBytes` with `graph`, 0 in a built-in one).
    pub memory_bytes: u64,
    /// The lowest version of the operator set that runs its graph whole (`operatorSet`); 0 without a graph.
    pub operator_set: u32,
}

impl ModelEntry {
    /// Its key in the catalog.
    #[must_use]
    pub fn key(&self) -> ModelKey {
        ModelKey { name: self.name.clone(), version: self.version }
    }

    /// The same model: every field but the state and the pins.
    fn same_model(&self, other: &ModelEntry) -> bool {
        let bare = |e: &ModelEntry| ModelEntry {
            state: ModelState::Registering,
            pinned_by: BTreeMap::new(),
            ..e.clone()
        };
        bare(self) == bare(other)
    }

    /// Whether its weights live in the catalog's system collection and in each node's memory of models.
    fn loaded(&self) -> bool {
        self.source != ModelSource::Builtin
    }
}

/// The tag of a node that embeds for the leaders of other nodes (FR-083).
pub const INFERENCE_TAG: (&str, &str) = ("workload", "inference");

/// Whether `tags` (a node's, sorted by name) carry [`INFERENCE_TAG`].
#[must_use]
pub fn tagged_for_inference(tags: &[(String, String)]) -> bool {
    tags.iter().any(|(k, v)| k == INFERENCE_TAG.0 && v == INFERENCE_TAG.1)
}

/// The name and version of a model.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelKey {
    /// Name.
    pub name: String,
    /// Version.
    pub version: u32,
}

/// A row of the closed list a node's binary carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedModel {
    /// Name, with the prefix `teseladb/`.
    pub name: String,
    /// Version.
    pub version: u32,
    /// SHA-256 of its model file.
    pub sha256: [u8; 32],
    /// Whether the binary carries its weights (a built-in model) or it is loaded.
    pub builtin: bool,
}

/// A loaded model of which a node has the whole copy, prepared.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ModelCopy {
    /// Name.
    pub name: String,
    /// Version.
    pub version: u32,
    /// SHA-256 of the copy.
    pub sha256: [u8; 32],
}

/// What a node announces of its inference (`data-model.md` §12) that the catalog reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeInference {
    /// The closed list its binary carries.
    pub listed: Vec<ListedModel>,
    /// Its executors, with the version of the operator set of each (0 when it runs no graph).
    pub executors: BTreeMap<String, u32>,
    /// The tokenizers it runs: algorithm code and version.
    pub tokenizers: BTreeSet<(u8, u32)>,
    /// The chunker versions it runs.
    pub chunkers: BTreeSet<u32>,
    /// The loaded models of which it has the whole copy, prepared.
    pub copies: BTreeSet<ModelCopy>,
    /// The memory of models it has left (`--embed-model-memory-bytes` less its copies).
    pub model_memory_free: u64,
    /// The instructions of its CPU and the math kernels it picked with them (FR-009).
    pub cpu: CpuKernels,
    /// Its inference threads (`--inference-threads`, FR-082): with none on every node the cluster runs no model of
    /// level 2.
    pub inference_threads: u32,
}

/// What a node announces of its CPU (FR-009): the instructions the math kernels use that it has, and the kernels of
/// the floating-point and of the 8-bit products it picked with them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpuKernels {
    /// The instructions, by the names the node gives them (`neon`, `dotprod`, `avx2`…).
    pub instructions: BTreeSet<String>,
    /// The kernel of the floating-point products.
    pub float_kernel: String,
    /// The kernel of the 8-bit products.
    pub quant_kernel: String,
}

impl NodeInference {
    fn listed(&self, name: &str) -> Option<&ListedModel> {
        self.listed.iter().find(|l| l.name == name)
    }

    fn runs(&self, executor: &str, operator_set: u32) -> bool {
        self.executors.get(executor).is_some_and(|&have| have >= operator_set)
    }

    fn has_copy(&self, e: &ModelEntry) -> bool {
        // Faulty variant (026 T114): a copy of the model's name counts whatever its version, and
        // the simulator's `embed` workload finds a replica with the vectors of another version.
        #[cfg(teseladb_bug = "embed_other_model_version")]
        return self.copies.iter().any(|c| c.name == e.name);
        #[cfg(not(teseladb_bug = "embed_other_model_version"))]
        {
            let copy = ModelCopy { name: e.name.clone(), version: e.version, sha256: e.sha256 };
            self.copies.contains(&copy)
        }
    }

    /// Whether it has the model: in its binary with the same version and SHA-256, or as a whole copy.
    fn has(&self, e: &ModelEntry) -> bool {
        match e.source {
            ModelSource::Builtin => self
                .listed(&e.name)
                .is_some_and(|l| l.builtin && l.version == e.version && l.sha256 == e.sha256),
            ModelSource::Loaded | ModelSource::Custom => self.has_copy(e),
        }
    }
}

/// Why the catalog did not change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelError {
    /// The name is another model's, of the cluster or of a tenant's provider.
    NameTaken,
    /// A name with the prefix `teseladb/` that is not in the closed list every node carries, the default model's
    /// alias, or a name of the list given to a custom model.
    ReservedName,
    /// A custom model whose name is not `<organization>/<name>`, or a model of the list with another name.
    InvalidName,
    /// A model of the list whose version or SHA-256 is not the one some node carries.
    ShaMismatch,
    /// A built-in model some node does not announce.
    NotAnnounced,
    /// An executor, or an operator set, some node does not announce.
    ExecutorMissing,
    /// Some node has no whole copy of the model.
    CopyMissing,
    /// The memory the model declares does not fit in some node's memory of models.
    NoMemory,
    /// The cluster has its most loaded models.
    TooManyModels,
    /// An entry the command cannot take: a level-3 model, which comes with its provider, or a custom model without a
    /// licence.
    InvalidEntry,
    /// No such model.
    NotFound,
    /// A change the state does not allow.
    BadTransition,
    /// An index pins it (`EmbeddingModelInUse`).
    InUse,
    /// A built-in model does not retire.
    BuiltinStays,
    /// Some node still has it projected.
    StillProjected,
    /// An index pins only a `READY` model.
    NotReady,
    /// The tokenizer version an index fixes is not the one of the model of the catalog
    /// (`EmbeddingTokenizerMismatch`).
    TokenizerMismatch,
}

impl ModelError {
    /// Every error, in the order of its code in the results Group 0 keeps.
    pub const ALL: [ModelError; 17] = [
        ModelError::NameTaken,
        ModelError::ReservedName,
        ModelError::InvalidName,
        ModelError::ShaMismatch,
        ModelError::NotAnnounced,
        ModelError::ExecutorMissing,
        ModelError::CopyMissing,
        ModelError::NoMemory,
        ModelError::TooManyModels,
        ModelError::InvalidEntry,
        ModelError::NotFound,
        ModelError::BadTransition,
        ModelError::InUse,
        ModelError::BuiltinStays,
        ModelError::StillProjected,
        ModelError::NotReady,
        ModelError::TokenizerMismatch,
    ];

    /// Its code: its position in [`ModelError::ALL`].
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            ModelError::NameTaken => 0,
            ModelError::ReservedName => 1,
            ModelError::InvalidName => 2,
            ModelError::ShaMismatch => 3,
            ModelError::NotAnnounced => 4,
            ModelError::ExecutorMissing => 5,
            ModelError::CopyMissing => 6,
            ModelError::NoMemory => 7,
            ModelError::TooManyModels => 8,
            ModelError::InvalidEntry => 9,
            ModelError::NotFound => 10,
            ModelError::BadTransition => 11,
            ModelError::InUse => 12,
            ModelError::BuiltinStays => 13,
            ModelError::StillProjected => 14,
            ModelError::NotReady => 15,
            ModelError::TokenizerMismatch => 16,
        }
    }
}

/// What a node that joins lacks of what the catalog and its indexes use (FR-017).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinGap {
    /// A built-in model of the catalog, at its version and SHA-256.
    Model(ModelKey),
    /// An executor of a model of the catalog, with the operator set it needs.
    Executor {
        /// Name of the executor.
        name: String,
        /// Lowest operator set the model needs.
        operator_set: u32,
    },
    /// The tokenizer of a model an index pins.
    Tokenizer {
        /// Algorithm code.
        tokenizer: u8,
        /// Version.
        version: u32,
    },
    /// The chunker version an index pins.
    Chunker(u32),
    /// Memory of models for the loaded models it has no copy of.
    Memory {
        /// What they declare.
        needed: u64,
        /// What it has left.
        free: u64,
    },
}

/// The catalog of models.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbeddingModels {
    /// The models of the cluster, by name and version.
    pub models: BTreeMap<ModelKey, ModelEntry>,
    /// The names of the models of each tenant's providers (level 3).
    pub provider_models: BTreeMap<u32, BTreeSet<String>>,
    /// What each node announced of its inference.
    pub nodes: BTreeMap<NodeId, NodeInference>,
}

impl EmbeddingModels {
    /// The entry of `key`.
    #[must_use]
    pub fn get(&self, key: &ModelKey) -> Option<&ModelEntry> {
        self.models.get(key)
    }

    /// Keeps what `node` announces in place of what it announced before.
    pub fn announce(&mut self, node: NodeId, inference: NodeInference) {
        self.nodes.insert(node, inference);
    }

    /// Forgets what a removed node announced.
    pub fn forget(&mut self, node: NodeId) {
        self.nodes.remove(&node);
    }

    /// What each of `live` announced; a node that announced nothing has nothing.
    fn announced<'a>(
        &'a self,
        live: &'a [NodeId],
    ) -> impl Iterator<Item = (NodeId, &'a NodeInference)> + 'a {
        static NOTHING: NodeInference = NodeInference {
            listed: Vec::new(),
            executors: BTreeMap::new(),
            tokenizers: BTreeSet::new(),
            chunkers: BTreeSet::new(),
            copies: BTreeSet::new(),
            model_memory_free: 0,
            cpu: CpuKernels {
                instructions: BTreeSet::new(),
                float_kernel: String::new(),
                quant_kernel: String::new(),
            },
            inference_threads: 0,
        };
        live.iter().map(|n| (*n, self.nodes.get(n).unwrap_or(&NOTHING)))
    }

    /// Whether `node` announced the whole copy of every loaded model that is `READY` (FR-014): until it has them, a node
    /// that joined or lost a copy takes no replica and leads no range ([`crate::balancer`]).
    #[must_use]
    pub fn holds_ready_copies(&self, node: NodeId) -> bool {
        let mut ready = self.models.values().filter(|e| e.loaded() && e.state == ModelState::Ready);
        match self.nodes.get(&node) {
            Some(i) => ready.all(|e| i.has_copy(e)),
            None => ready.next().is_none(),
        }
    }

    /// Whether `node` embeds with the model of file `sha256` for the leaders of other nodes (FR-083): it runs
    /// inference threads and has the model, in its binary or as a whole copy, and the model is `READY` in the catalog.
    /// The tag [`INFERENCE_TAG`] and the protocol of the node are the caller's to check.
    #[must_use]
    pub fn serves(&self, node: NodeId, sha256: &[u8; 32]) -> bool {
        let Some(i) = self.nodes.get(&node).filter(|i| i.inference_threads > 0) else {
            return false;
        };
        self.models
            .values()
            .any(|e| &e.sha256 == sha256 && e.state == ModelState::Ready && i.has(e))
    }

    /// The nodes of `live` that lack the model `key` (`missingOn` of `listEmbeddingModels`).
    #[must_use]
    pub fn missing_on(&self, key: &ModelKey, live: &[NodeId]) -> Vec<NodeId> {
        let Some(e) = self.models.get(key) else { return Vec::new() };
        self.announced(live).filter(|(_, i)| !i.has(e)).map(|(n, _)| n).collect()
    }

    /// The nodes of `live` that announced their inference; all of `live` if none did, so that nothing fits.
    fn reporting(&self, live: &[NodeId]) -> Vec<NodeId> {
        let reported: Vec<NodeId> =
            live.iter().copied().filter(|n| self.nodes.contains_key(n)).collect();
        if reported.is_empty() { live.to_vec() } else { reported }
    }

    /// `RegisterEmbeddingModel` (kind 57) of `entry` with the nodes `live` that are not removed: a built-in model
    /// enters `READY`, a loaded or custom one `REGISTERING`. The same entry again changes nothing. A loaded or custom
    /// model counts the nodes that announced their inference (`contracts/model-catalog.md`, «Carga»): a node that has
    /// just joined is live before its announcement arrives, and it holds the model back from `READY` until it has its
    /// copy. A built-in model needs every node's announcement.
    pub fn register(&mut self, entry: &ModelEntry, live: &[NodeId]) -> Result<(), ModelError> {
        let counted = if entry.loaded() { self.reporting(live) } else { live.to_vec() };
        let live = counted.as_slice();
        // A model of the user's own carries the licence whoever loads it declares (FR-091): any one, but one.
        if entry.level == ModelLevel::Provider
            || (entry.source == ModelSource::Custom && entry.license.is_empty())
        {
            return Err(ModelError::InvalidEntry);
        }
        self.check_name(entry, live)?;
        let key = entry.key();
        if let Some(have) = self.models.get(&key) {
            return if have.same_model(entry) { Ok(()) } else { Err(ModelError::NameTaken) };
        }
        let other_source =
            self.models.values().any(|m| m.name == entry.name && m.source != entry.source);
        let provider = self.provider_models.values().any(|s| s.contains(&entry.name));
        if other_source || provider {
            return Err(ModelError::NameTaken);
        }
        if !self.announced(live).all(|(_, i)| i.runs(&entry.executor, entry.operator_set)) {
            return Err(ModelError::ExecutorMissing);
        }
        if entry.loaded() {
            if !self.announced(live).all(|(_, i)| i.model_memory_free >= entry.memory_bytes) {
                return Err(ModelError::NoMemory);
            }
            if self.models.values().filter(|m| m.loaded()).count() >= MAX_LOADED_MODELS {
                return Err(ModelError::TooManyModels);
            }
        }
        let state = match entry.source {
            ModelSource::Builtin => ModelState::Ready,
            ModelSource::Loaded | ModelSource::Custom => ModelState::Registering,
        };
        let new = ModelEntry { state, pinned_by: BTreeMap::new(), ..entry.clone() };
        self.models.insert(key, new);
        Ok(())
    }

    /// The rules of names (FR-008): the prefix only for the rows of the closed list every node carries, with their
    /// version and SHA-256, a built-in model announced as such by every node, and `<organization>/<name>` otherwise.
    fn check_name(&self, entry: &ModelEntry, live: &[NodeId]) -> Result<(), ModelError> {
        if entry.name == MODEL_DEFAULT {
            return Err(ModelError::ReservedName);
        }
        if !entry.name.starts_with(MODEL_PREFIX) {
            return match entry.source {
                ModelSource::Custom if custom_name(&entry.name) => Ok(()),
                ModelSource::Custom | ModelSource::Loaded => Err(ModelError::InvalidName),
                ModelSource::Builtin => Err(ModelError::NotAnnounced),
            };
        }
        let rows: Vec<Option<&ListedModel>> =
            self.announced(live).map(|(_, i)| i.listed(&entry.name)).collect();
        match entry.source {
            ModelSource::Custom => Err(ModelError::ReservedName),
            ModelSource::Builtin if rows.iter().any(|r| !r.is_some_and(|l| l.builtin)) => {
                Err(ModelError::NotAnnounced)
            }
            ModelSource::Loaded if rows.iter().any(|r| r.is_none_or(|l| l.builtin)) => {
                Err(ModelError::ReservedName)
            }
            ModelSource::Builtin | ModelSource::Loaded => {
                let same = |r: &Option<&ListedModel>| {
                    r.is_some_and(|l| l.version == entry.version && l.sha256 == entry.sha256)
                };
                if rows.iter().all(same) { Ok(()) } else { Err(ModelError::ShaMismatch) }
            }
        }
    }

    /// `SetEmbeddingModelState` (kind 58) of the model `key`, with the nodes `live` that are not removed.
    pub fn set_state(
        &mut self,
        key: &ModelKey,
        change: StateChange,
        live: &[NodeId],
    ) -> Result<(), ModelError> {
        let e = self.models.get(key).ok_or(ModelError::NotFound)?;
        if e.source == ModelSource::Builtin && change != StateChange::Ready {
            return Err(ModelError::BuiltinStays);
        }
        let next = match (e.state, change) {
            (ModelState::Registering, StateChange::Ready) => {
                if !self.announced(live).all(|(_, i)| i.runs(&e.executor, e.operator_set)) {
                    return Err(ModelError::ExecutorMissing);
                }
                if !self.announced(live).all(|(_, i)| i.has_copy(e)) {
                    return Err(ModelError::CopyMissing);
                }
                Some(ModelState::Ready)
            }
            (ModelState::Registering | ModelState::Ready, StateChange::Retiring) => {
                if !e.pinned_by.is_empty() {
                    return Err(ModelError::InUse);
                }
                Some(ModelState::Retiring)
            }
            (ModelState::Retiring, StateChange::Gone) => {
                // A node announces a copy while it has it projected.
                if self.announced(live).any(|(_, i)| i.has_copy(e)) {
                    return Err(ModelError::StillProjected);
                }
                None
            }
            _ => return Err(ModelError::BadTransition),
        };
        match next {
            // `get` found the model above.
            Some(state) => {
                self.models.entry(key.clone()).and_modify(|e| e.state = state);
            }
            None => {
                self.models.remove(key);
            }
        }
        Ok(())
    }

    /// Search index `index` pins the model `key`, which has to be `READY` (FR-017).
    pub fn pin(&mut self, key: &ModelKey, index: IndexId, pin: IndexPin) -> Result<(), ModelError> {
        let e = self.models.get_mut(key).ok_or(ModelError::NotFound)?;
        if e.state != ModelState::Ready {
            return Err(ModelError::NotReady);
        }
        e.pinned_by.insert(index, pin);
        Ok(())
    }

    /// The models after a restore of the models `backup` and the search indexes `indexes` of a backup (FR-018),
    /// leaving this catalog as it is: a loaded or custom model of the backup the cluster does not have enters in
    /// `REGISTERING`, and goes to `READY` when every node announces the copy it rebuilds from the restored weights;
    /// one the cluster has, and a built-in one, keep the cluster's entry; a model that was retiring stays out. Each
    /// restored index pins its model. A model the cluster has with another SHA-256 or tokenizer version, or a pin of
    /// a model neither has, refuses the restore.
    pub fn restored(
        &self,
        backup: &[ModelEntry],
        indexes: &crate::indexes::Indexes,
    ) -> Result<BTreeMap<ModelKey, ModelEntry>, ModelError> {
        let mut models = self.models.clone();
        for m in backup {
            match models.get(&m.key()) {
                Some(own)
                    if own.sha256 != m.sha256 || own.tokenizer_version != m.tokenizer_version =>
                {
                    return Err(ModelError::ShaMismatch);
                }
                Some(_) => {}
                None if m.source == ModelSource::Builtin || m.state == ModelState::Retiring => {}
                None => {
                    let entry = ModelEntry {
                        state: ModelState::Registering,
                        pinned_by: BTreeMap::new(),
                        ..m.clone()
                    };
                    models.insert(m.key(), entry);
                }
            }
        }
        // A provider's model is no entry of the catalog: the restore checks it against the
        // backup's providers.
        let pins = indexes.search.values().flat_map(|s| s.models.iter().map(move |p| (s, p)));
        for (s, p) in pins.filter(|(_, p)| !p.is_provider()) {
            let key = ModelKey { name: p.name.clone(), version: p.version };
            let e = models.get_mut(&key).ok_or(ModelError::NotFound)?;
            if e.sha256 != p.sha256 || e.tokenizer_version != p.tokenizer_version {
                return Err(ModelError::ShaMismatch);
            }
            e.pinned_by.insert(s.id, IndexPin { chunker_version: p.chunker_version });
        }
        Ok(models)
    }

    /// Search index `index` no longer pins any model.
    pub fn unpin(&mut self, index: IndexId) {
        for e in self.models.values_mut() {
            e.pinned_by.remove(&index);
        }
    }

    /// Search index `index` pins only the models of `keep`: the pins of a definition it replaced go (026 FR-033).
    pub fn retain_pins(&mut self, index: IndexId, keep: &[ModelKey]) {
        for (key, e) in &mut self.models {
            if !keep.contains(key) {
                e.pinned_by.remove(&index);
            }
        }
    }

    /// The models of the providers of `tenant` become `names` (none: the tenant has none): a name of the prefix
    /// `teseladb/` or of a cluster model is refused. Another tenant's providers may have the same names: a name is
    /// unique among the cluster's models and the providers of one tenant (`data-model.md` §1), each tenant's
    /// providers serving only its own indexes and queries (FR-062).
    pub fn set_provider_models(
        &mut self,
        tenant: u32,
        names: BTreeSet<String>,
    ) -> Result<(), ModelError> {
        if names.iter().any(|n| n.starts_with(MODEL_PREFIX) || n == MODEL_DEFAULT) {
            return Err(ModelError::ReservedName);
        }
        if names.iter().any(|n| self.models.keys().any(|k| &k.name == n)) {
            return Err(ModelError::NameTaken);
        }
        if names.is_empty() {
            self.provider_models.remove(&tenant);
        } else {
            self.provider_models.insert(tenant, names);
        }
        Ok(())
    }

    /// What a node that announces `node` would lack to join (FR-017), in the order of the catalog: the built-in
    /// models, the executors and operator sets of the models that are not retiring, the tokenizers and chunker
    /// versions the indexes pin and the memory of the loaded models it has no copy of.
    #[must_use]
    pub fn join_gaps(&self, node: &NodeInference) -> Vec<JoinGap> {
        let live = || self.models.values().filter(|e| e.state != ModelState::Retiring);
        let mut gaps: Vec<JoinGap> = live()
            .filter(|e| e.source == ModelSource::Builtin && !node.has(e))
            .map(|e| JoinGap::Model(e.key()))
            .collect();
        let mut executors: BTreeMap<&str, u32> = BTreeMap::new();
        for e in live() {
            let need = executors.entry(&e.executor).or_default();
            *need = (*need).max(e.operator_set);
        }
        gaps.extend(
            executors
                .into_iter()
                .filter(|(name, set)| !node.runs(name, *set))
                .map(|(name, set)| JoinGap::Executor { name: name.to_owned(), operator_set: set }),
        );
        let pinned = || self.models.values().filter(|e| !e.pinned_by.is_empty());
        let tokenizers: BTreeSet<(u8, u32)> =
            pinned().map(|e| (e.tokenizer, e.tokenizer_version)).collect();
        gaps.extend(
            tokenizers
                .into_iter()
                .filter(|t| !node.tokenizers.contains(t))
                .map(|(tokenizer, version)| JoinGap::Tokenizer { tokenizer, version }),
        );
        let chunkers: BTreeSet<u32> =
            pinned().flat_map(|e| e.pinned_by.values().map(|p| p.chunker_version)).collect();
        gaps.extend(
            chunkers.into_iter().filter(|c| !node.chunkers.contains(c)).map(JoinGap::Chunker),
        );
        let needed: u64 = live()
            .filter(|e| e.loaded() && !node.has_copy(e))
            .map(|e| e.memory_bytes)
            .fold(0, u64::saturating_add);
        if needed > node.model_memory_free {
            gaps.push(JoinGap::Memory { needed, free: node.model_memory_free });
        }
        gaps
    }
}

/// `<organization>/<name>`: two parts, neither empty.
fn custom_name(name: &str) -> bool {
    let mut parts = name.split('/');
    matches!((parts.next(), parts.next(), parts.next()), (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
