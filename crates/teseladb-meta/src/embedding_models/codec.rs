//! The bytes of the model catalog in Group 0's snapshot (from its format 29) and of the entries of kinds 57 and 58.
//! Every count is checked against the bytes left before anything is allocated for it.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_types::{DecodeError, Decoder, Encoder, NodeId};

use super::{
    ArchValue, EmbeddingModels, IndexId, IndexPin, ListedModel, ModelCopy, ModelEntry, ModelKey,
    ModelKind, ModelLevel, ModelSource, ModelState, NodeInference, StateChange,
};

const TAG_UINT: u8 = 0;
const TAG_TEXT: u8 = 1;
const TAG_FLOAT: u8 = 2;

const LEVELS: [ModelLevel; 3] = [ModelLevel::Static, ModelLevel::Encoder, ModelLevel::Provider];
const KINDS: [ModelKind; 3] = [ModelKind::Embedding, ModelKind::CrossEncoder, ModelKind::Sparse];
const SOURCES: [ModelSource; 3] = [ModelSource::Builtin, ModelSource::Loaded, ModelSource::Custom];
const STATES: [ModelState; 3] = [ModelState::Registering, ModelState::Ready, ModelState::Retiring];
const CHANGES: [StateChange; 3] = [StateChange::Ready, StateChange::Retiring, StateChange::Gone];

/// Level 1, 2 or 3, as `data-model.md` §1 numbers them.
fn level_code(l: ModelLevel) -> u8 {
    match l {
        ModelLevel::Static => 1,
        ModelLevel::Encoder => 2,
        ModelLevel::Provider => 3,
    }
}

fn kind_code(k: ModelKind) -> u8 {
    match k {
        ModelKind::Embedding => 0,
        ModelKind::CrossEncoder => 1,
        ModelKind::Sparse => 2,
    }
}

fn source_code(s: ModelSource) -> u8 {
    match s {
        ModelSource::Builtin => 0,
        ModelSource::Loaded => 1,
        ModelSource::Custom => 2,
    }
}

fn state_code(s: ModelState) -> u8 {
    match s {
        ModelState::Registering => 0,
        ModelState::Ready => 1,
        ModelState::Retiring => 2,
    }
}

fn change_code(c: StateChange) -> u8 {
    match c {
        StateChange::Ready => 1,
        StateChange::Retiring => 2,
        StateChange::Gone => 3,
    }
}

/// The value of `values` whose code is the next byte.
fn coded<T: Copy>(d: &mut Decoder<'_>, values: &[T], code: fn(T) -> u8) -> Result<T, DecodeError> {
    let at = d.position();
    let c = d.u8()?;
    values.iter().copied().find(|v| code(*v) == c).ok_or(DecodeError::InvalidValue { offset: at })
}

/// A count of items of at least `min` bytes each, refused if the bytes left cannot hold them.
fn count(d: &mut Decoder<'_>, min: usize) -> Result<usize, DecodeError> {
    let at = d.position();
    usize::try_from(d.var()?)
        .ok()
        .filter(|&n| n <= d.remaining() / min.max(1))
        .ok_or(DecodeError::InvalidValue { offset: at })
}

fn sha(d: &mut Decoder<'_>) -> Result<[u8; 32], DecodeError> {
    let mut s = [0u8; 32];
    s.copy_from_slice(d.raw(32)?);
    Ok(s)
}

fn index_id(d: &mut Decoder<'_>) -> Result<IndexId, DecodeError> {
    let mut s = [0u8; 12];
    s.copy_from_slice(d.raw(12)?);
    Ok(s)
}

fn string(d: &mut Decoder<'_>) -> Result<String, DecodeError> {
    Ok(d.str()?.to_owned())
}

/// Writes `entry` (kind 57 and the snapshot).
pub(crate) fn put_entry(e: &mut Encoder, m: &ModelEntry) {
    e.str(&m.name).u32(m.version).u8(level_code(m.level)).u8(kind_code(m.kind)).str(&m.executor);
    e.var(m.architecture.len() as u64);
    for (key, value) in &m.architecture {
        e.str(key);
        match value {
            ArchValue::UInt(v) => e.u8(TAG_UINT).u64(*v),
            ArchValue::Text(v) => e.u8(TAG_TEXT).str(v),
            ArchValue::Float(v) => e.u8(TAG_FLOAT).u32(*v),
        };
    }
    e.raw(&m.sha256).u32(m.dimensions).var(m.matryoshka_dimensions.len() as u64);
    for d in &m.matryoshka_dimensions {
        e.u32(*d);
    }
    e.u8(m.tokenizer).u32(m.tokenizer_version).u32(m.max_tokens).u8(m.pooling).bool(m.normalize);
    e.str(&m.query_prefix).str(&m.document_prefix).str(&m.license).str(&m.origin);
    e.u8(source_code(m.source)).u8(state_code(m.state)).var(m.pinned_by.len() as u64);
    for (index, pin) in &m.pinned_by {
        e.raw(index).u32(pin.chunker_version);
    }
    e.u64(m.memory_bytes).u32(m.operator_set);
}

/// Reads what [`put_entry`] wrote.
pub(crate) fn get_entry(d: &mut Decoder<'_>) -> Result<ModelEntry, DecodeError> {
    let (name, version) = (string(d)?, d.u32()?);
    let level = coded(d, &LEVELS, level_code)?;
    let kind = coded(d, &KINDS, kind_code)?;
    let executor = string(d)?;
    let mut architecture = Vec::new();
    for _ in 0..count(d, 2)? {
        let key = string(d)?;
        let at = d.position();
        let value = match d.u8()? {
            TAG_UINT => ArchValue::UInt(d.u64()?),
            TAG_TEXT => ArchValue::Text(string(d)?),
            TAG_FLOAT => ArchValue::Float(d.u32()?),
            _ => return Err(DecodeError::InvalidValue { offset: at }),
        };
        architecture.push((key, value));
    }
    let (sha256, dimensions) = (sha(d)?, d.u32()?);
    let mut matryoshka_dimensions = Vec::new();
    for _ in 0..count(d, 4)? {
        matryoshka_dimensions.push(d.u32()?);
    }
    let (tokenizer, tokenizer_version, max_tokens) = (d.u8()?, d.u32()?, d.u32()?);
    let (pooling, normalize) = (d.u8()?, d.bool()?);
    let (query_prefix, document_prefix) = (string(d)?, string(d)?);
    let (license, origin) = (string(d)?, string(d)?);
    let source = coded(d, &SOURCES, source_code)?;
    let state = coded(d, &STATES, state_code)?;
    let mut pinned_by = BTreeMap::new();
    for _ in 0..count(d, 16)? {
        pinned_by.insert(index_id(d)?, IndexPin { chunker_version: d.u32()? });
    }
    Ok(ModelEntry {
        name,
        version,
        level,
        kind,
        executor,
        architecture,
        sha256,
        dimensions,
        matryoshka_dimensions,
        tokenizer,
        tokenizer_version,
        max_tokens,
        pooling,
        normalize,
        query_prefix,
        document_prefix,
        license,
        origin,
        source,
        state,
        pinned_by,
        memory_bytes: d.u64()?,
        operator_set: d.u32()?,
    })
}

/// Writes the model and the change of kind 58.
pub(crate) fn put_change(e: &mut Encoder, key: &ModelKey, change: StateChange) {
    e.str(&key.name).u32(key.version).u8(change_code(change));
}

/// Reads what [`put_change`] wrote.
pub(crate) fn get_change(d: &mut Decoder<'_>) -> Result<(ModelKey, StateChange), DecodeError> {
    let key = ModelKey { name: string(d)?, version: d.u32()? };
    Ok((key, coded(d, &CHANGES, change_code)?))
}

/// Writes what a node announces of its inference: in the snapshot and in kind 60.
pub(crate) fn put_inference(e: &mut Encoder, n: &NodeInference) {
    e.var(n.listed.len() as u64);
    for l in &n.listed {
        e.str(&l.name).u32(l.version).raw(&l.sha256).bool(l.builtin);
    }
    e.var(n.executors.len() as u64);
    for (name, set) in &n.executors {
        e.str(name).u32(*set);
    }
    e.var(n.tokenizers.len() as u64);
    for (t, v) in &n.tokenizers {
        e.u8(*t).u32(*v);
    }
    e.var(n.chunkers.len() as u64);
    for c in &n.chunkers {
        e.u32(*c);
    }
    e.var(n.copies.len() as u64);
    for c in &n.copies {
        e.str(&c.name).u32(c.version).raw(&c.sha256);
    }
    e.u64(n.model_memory_free);
    e.var(n.cpu.instructions.len() as u64);
    for i in &n.cpu.instructions {
        e.str(i);
    }
    e.str(&n.cpu.float_kernel).str(&n.cpu.quant_kernel).u32(n.inference_threads);
}

/// Reads what [`put_inference`] wrote.
pub(crate) fn get_inference(d: &mut Decoder<'_>) -> Result<NodeInference, DecodeError> {
    let mut n = NodeInference::default();
    for _ in 0..count(d, 38)? {
        let (name, version, sha256) = (string(d)?, d.u32()?, sha(d)?);
        n.listed.push(ListedModel { name, version, sha256, builtin: d.bool()? });
    }
    for _ in 0..count(d, 5)? {
        let name = string(d)?;
        n.executors.insert(name, d.u32()?);
    }
    for _ in 0..count(d, 5)? {
        n.tokenizers.insert((d.u8()?, d.u32()?));
    }
    for _ in 0..count(d, 4)? {
        n.chunkers.insert(d.u32()?);
    }
    for _ in 0..count(d, 37)? {
        n.copies.insert(ModelCopy { name: string(d)?, version: d.u32()?, sha256: sha(d)? });
    }
    n.model_memory_free = d.u64()?;
    for _ in 0..count(d, 1)? {
        n.cpu.instructions.insert(string(d)?);
    }
    n.cpu.float_kernel = string(d)?;
    n.cpu.quant_kernel = string(d)?;
    n.inference_threads = d.u32()?;
    Ok(n)
}

impl NodeInference {
    /// Its bytes, as a joining node sends them with its request (026 FR-017).
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut e = Encoder::new();
        put_inference(&mut e, self);
        e.finish()
    }

    /// Reads what [`NodeInference::to_bytes`] wrote, every byte of it; `None` for anything else.
    #[must_use]
    pub fn from_bytes(b: &[u8]) -> Option<NodeInference> {
        let mut d = Decoder::new(b);
        let n = get_inference(&mut d).ok()?;
        d.finish().ok()?;
        Some(n)
    }
}

impl EmbeddingModels {
    /// Writes the catalog into Group 0's snapshot.
    pub fn encode(&self, e: &mut Encoder) {
        e.var(self.models.len() as u64);
        for m in self.models.values() {
            put_entry(e, m);
        }
        e.var(self.provider_models.len() as u64);
        for (tenant, names) in &self.provider_models {
            e.u32(*tenant).var(names.len() as u64);
            for n in names {
                e.str(n);
            }
        }
        e.var(self.nodes.len() as u64);
        for (node, inference) in &self.nodes {
            e.u64(node.0);
            put_inference(e, inference);
        }
    }

    /// Reads what [`EmbeddingModels::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<EmbeddingModels, DecodeError> {
        let mut m = EmbeddingModels::default();
        for _ in 0..count(d, 64)? {
            let entry = get_entry(d)?;
            m.models.insert(entry.key(), entry);
        }
        for _ in 0..count(d, 5)? {
            let tenant = d.u32()?;
            let mut names = BTreeSet::new();
            for _ in 0..count(d, 1)? {
                names.insert(string(d)?);
            }
            m.provider_models.insert(tenant, names);
        }
        for _ in 0..count(d, 8)? {
            let node = NodeId(d.u64()?);
            m.nodes.insert(node, get_inference(d)?);
        }
        Ok(m)
    }
}
