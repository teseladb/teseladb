//! The commands of the catalog of embedding models (026 FR-014, FR-015, `contracts/model-catalog.md`, «Carga»), run on
//! `admin` with the cluster actions `manageEmbeddingModels` and `listEmbeddingModels`:
//!
//! - `{loadEmbeddingModel: <name>, offset, totalBytes, sha256, memoryBytes, data}` takes a portion of a model file of
//!   at most 4 MiB. The portions go to the system collection [`WEIGHTS_COLL`], one document each, which replicates as
//!   any other; the load in progress is a document of [`LOADS_COLL`]. The answer's `nextOffset` says which portion
//!   goes next: a portion that is not that one changes nothing, so an interrupted load starts again at offset 0 and
//!   goes on where the answer says. The first portion checks the name, the size and the memory the model declares
//!   against what every node announces, after waiting for the live nodes that have not announced yet up to its
//!   `maxTimeMS` or [`ANNOUNCE_WAIT_MS`] (then it counts those that did); the last one has the node check the whole file (its copy) and registers the
//!   model `REGISTERING` in Group 0. A refused file leaves neither its load nor its portions.
//! - `{listEmbeddingModels: 1}` gives the models with `missingOn` and `memoryBytes`, those of the tenant's providers,
//!   the loads in progress with `receivedBytes` and `totalBytes`, and what each node has left of its memory of models.
//! - `{dropEmbeddingModel: <name>}` retires a loaded model that no index pins, also one in `REGISTERING`, with its
//!   portions; a load in progress of that name goes too.
//!
//! [`sweep`] deletes the loads that got no portion for an hour, with their portions.

use std::collections::BTreeMap;

use teseladb_auth::audit::AuditType;
use teseladb_bson::{Document, Value};
use teseladb_meta::catalog::{CatalogCommand, CollectionEntry, Namespace};
use teseladb_meta::command::Group0Command;
use teseladb_meta::embedding_models::{
    EmbeddingModels, IndexId, ModelEntry, ModelError, ModelLevel, ModelSource, ModelState,
    StateChange,
};
use teseladb_meta::tenants::{DEFAULT_TENANT, split_db};
use teseladb_names::{MODEL_DEFAULT, MODEL_LICENSES, MODEL_PREFIX};
use teseladb_types::NodeId;

use super::crud::{Modify, Writer, modify};
use super::mutation::Image;
use super::{Backend, Ctx, Shared, new_uuid};
use crate::error::{
    BAD_VALUE, CommandError, EMBEDDING_MODEL_IN_USE, EMBEDDING_MODEL_NOT_FOUND,
    EMBEDDING_MODEL_REJECTED, ILLEGAL_OPERATION, INTERNAL_ERROR,
};

/// `loadEmbeddingModel`.
pub const LOAD_EMBEDDING_MODEL: &str = "loadEmbeddingModel";
/// `listEmbeddingModels`.
pub const LIST_EMBEDDING_MODELS: &str = "listEmbeddingModels";
/// `dropEmbeddingModel`.
pub const DROP_EMBEDDING_MODEL: &str = "dropEmbeddingModel";
/// The commands of this module.
pub const NAMES: [&str; 3] = [LOAD_EMBEDDING_MODEL, LIST_EMBEDDING_MODELS, DROP_EMBEDDING_MODEL];
/// The database of the commands and of their system collections.
pub const MODELS_DB: &str = "admin";
/// The weights of the loaded models, a document per portion: `{_id: {sha256, offset}, data}`.
pub const WEIGHTS_COLL: &str = "system.embeddingModelWeights";
/// The loads in progress: `{_id: sha256, name, totalBytes, nextOffset, memoryBytes, lastPortionAt}`.
pub const LOADS_COLL: &str = "system.embeddingModelLoads";
/// Largest portion (`contracts/model-catalog.md`, «Límites»).
pub const MAX_PORTION: usize = 4 << 20;
/// Largest model file.
pub const MAX_FILE: u64 = 4 << 30;
/// How long a load waits for its next portion before [`sweep`] deletes it.
pub const ABANDON_MS: u64 = 3_600_000;
/// Most loaded and custom models of a cluster.
pub use teseladb_meta::embedding_models::MAX_LOADED_MODELS;

/// What the commands read of Group 0: the catalog with what each node announced, the nodes that are not removed and
/// the namespace and name of each search index a model's pin names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbedModelsView {
    /// The catalog.
    pub models: EmbeddingModels,
    /// The nodes that are not removed.
    pub live: Vec<NodeId>,
    /// `(db.collection, index name)` of each search index that pins a model.
    pub pinned_names: BTreeMap<IndexId, (String, String)>,
    /// The embedding providers of every tenant, their keys sealed (FR-062).
    pub providers: teseladb_meta::embedding_providers::EmbeddingProviders,
}

/// A load in progress, as [`LOADS_COLL`] keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Load {
    /// The model's name.
    pub name: String,
    /// SHA-256 of the whole file.
    pub sha256: [u8; 32],
    /// Its length.
    pub total: u64,
    /// The offset of the next portion.
    pub next: u64,
    /// The memory the model declares.
    pub memory: u64,
    /// When its last portion arrived, in milliseconds of the node's clock.
    pub last_ms: i64,
}

impl Load {
    fn to_document(&self) -> Document {
        Document::new()
            .with("_id", sha_value(&self.sha256))
            .with("name", self.name.as_str())
            .with("totalBytes", int64(self.total))
            .with("nextOffset", int64(self.next))
            .with("memoryBytes", int64(self.memory))
            .with("lastPortionAt", Value::DateTime(self.last_ms))
    }

    fn from_document(d: &Document) -> Option<Load> {
        let Some(Value::Binary { bytes, .. }) = d.get("_id") else { return None };
        let Some(Value::String(name)) = d.get("name") else { return None };
        let Some(Value::DateTime(last_ms)) = d.get("lastPortionAt") else { return None };
        Some(Load {
            name: name.clone(),
            sha256: bytes.as_slice().try_into().ok()?,
            total: uint(d.get("totalBytes"))?,
            next: uint(d.get("nextOffset"))?,
            memory: uint(d.get("memoryBytes"))?,
            last_ms: *last_ms,
        })
    }
}

fn int64(n: u64) -> Value {
    Value::Int64(i64::try_from(n).unwrap_or(i64::MAX))
}

fn uint(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Int64(n) => u64::try_from(*n).ok(),
        Value::Int32(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}

fn sha_value(sha: &[u8; 32]) -> Value {
    Value::Binary { subtype: 0, bytes: sha.to_vec() }
}

/// The SHA-256 in lowercase hexadecimal.
#[must_use]
pub fn hex(sha: &[u8]) -> String {
    sha.iter().map(|b| format!("{b:02x}")).collect()
}

fn rejected(msg: impl Into<String>) -> CommandError {
    CommandError::new(EMBEDDING_MODEL_REJECTED, msg)
}

fn bad(msg: impl Into<String>) -> CommandError {
    CommandError::new(BAD_VALUE, msg)
}

/// Runs the command of `ctx`; `None` if it is not one of this module's.
pub fn run<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Option<Result<Document, CommandError>> {
    Some(match ctx.name() {
        LOAD_EMBEDDING_MODEL => load(ctx),
        LIST_EMBEDDING_MODELS => list(ctx),
        DROP_EMBEDDING_MODEL => drop_model(ctx),
        _ => return None,
    })
}

/// A non-negative whole number field of `cmd`.
fn field_u64(cmd: &Document, field: &str) -> Result<Option<u64>, CommandError> {
    match super::args::int(cmd, LOAD_EMBEDDING_MODEL, field)? {
        None => Ok(None),
        Some(n) => u64::try_from(n)
            .map(Some)
            .map_err(|_| bad(format!("{LOAD_EMBEDDING_MODEL}.{field} must not be negative"))),
    }
}

fn binary<'a>(cmd: &'a Document, field: &str) -> Result<&'a [u8], CommandError> {
    match cmd.get(field) {
        Some(Value::Binary { bytes, .. }) => Ok(bytes),
        _ => Err(bad(format!("{LOAD_EMBEDDING_MODEL}.{field} must be binary data"))),
    }
}

/// A portion as the command gives it.
struct Portion<'a> {
    name: String,
    offset: u64,
    total: u64,
    sha256: [u8; 32],
    memory: Option<u64>,
    data: &'a [u8],
}

fn portion_of(cmd: &Document) -> Result<Portion<'_>, CommandError> {
    let Some(Value::String(name)) = cmd.get(LOAD_EMBEDDING_MODEL) else {
        return Err(bad(format!("{LOAD_EMBEDDING_MODEL} takes the model's name")));
    };
    let need = |f: &str| {
        field_u64(cmd, f)?.ok_or_else(|| bad(format!("{LOAD_EMBEDDING_MODEL} needs {f}")))
    };
    let (offset, total) = (need("offset")?, need("totalBytes")?);
    let sha256: [u8; 32] = binary(cmd, "sha256")?
        .try_into()
        .map_err(|_| bad(format!("{LOAD_EMBEDDING_MODEL}.sha256 takes 32 bytes")))?;
    let data = binary(cmd, "data")?;
    if data.len() > MAX_PORTION {
        return Err(bad(format!("a portion of {} bytes, over 4 MiB", data.len())));
    }
    if data.is_empty() || offset.saturating_add(data.len() as u64) > total {
        return Err(bad(format!("a portion has to lie inside the file of {total} bytes")));
    }
    Ok(Portion {
        name: name.clone(),
        offset,
        total,
        sha256,
        memory: field_u64(cmd, "memoryBytes")?,
        data,
    })
}

/// The answer to a portion: the file's length and where the next portion starts.
fn answer(p: &Portion<'_>, next: u64) -> Document {
    Document::new()
        .with("name", p.name.as_str())
        .with("nextOffset", int64(next))
        .with("totalBytes", int64(p.total))
}

/// `loadEmbeddingModel`.
fn load<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let cmd = ctx.cmd;
    let p = portion_of(cmd)?;
    let view = ctx.backend.embed_models()?;
    if let Some(e) = view.models.models.values().find(|e| e.sha256 == p.sha256) {
        // The file is in the catalog already: a portion after the end changes nothing.
        if e.name == p.name {
            return Ok(answer(&p, p.total).with("state", e.state.name()).with("ok", 1.0));
        }
    }
    let now = i64::try_from(ctx.backend.wall_ms()).unwrap_or(i64::MAX);
    let shared = ctx.shared;
    let found = read_load(&mut *ctx.backend, shared, &p.sha256)?;
    let mut rec = match found {
        Some(rec) if rec.name != p.name || rec.total != p.total => {
            return Err(bad(format!(
                "this file is being loaded as {} with {} bytes",
                rec.name, rec.total
            )));
        }
        Some(rec) if rec.next != p.offset => {
            return Ok(answer(&p, rec.next).with("ok", 1.0));
        }
        Some(rec) => rec,
        None if p.offset != 0 => {
            return Err(bad(format!(
                "no load of this file is in progress for {}: it starts again at offset 0",
                p.name
            )));
        }
        None => {
            let wait = match super::args::int(cmd, LOAD_EMBEDDING_MODEL, "maxTimeMS")? {
                Some(ms) if ms > 0 => ms.unsigned_abs(),
                _ => ANNOUNCE_WAIT_MS,
            };
            start(&announced(&mut *ctx.backend, wait)?, &p, now)?
        }
    };
    put(&mut *ctx.backend, shared, WEIGHTS_COLL, portion_id(&p.sha256, p.offset), |id| {
        Document::new()
            .with("_id", id)
            .with("data", Value::Binary { subtype: 0, bytes: p.data.to_vec() })
    })?;
    rec.next = p.offset + p.data.len() as u64;
    rec.last_ms = now;
    let doc = rec.to_document();
    put(&mut *ctx.backend, shared, LOADS_COLL, sha_value(&rec.sha256), |_| doc)?;
    if rec.next < rec.total {
        return Ok(answer(&p, rec.next).with("ok", 1.0));
    }
    match finish(&mut *ctx.backend, shared, &rec) {
        Ok(entry) => {
            remove(&mut *ctx.backend, shared, LOADS_COLL, sha_value(&rec.sha256), false)?;
            let param = teseladb_auth::audit_param::embedding_model(
                &entry.name,
                i64::from(entry.version),
                &entry.sha256,
                &entry.origin,
            );
            ctx.backend.audit_event(AuditType::LoadEmbeddingModel, param);
            Ok(answer(&p, rec.total)
                .with("version", i64::from(entry.version))
                .with("state", ModelState::Registering.name())
                .with("ok", 1.0))
        }
        Err(e) => {
            forget(&mut *ctx.backend, shared, &rec.sha256)?;
            Err(e)
        }
    }
}

/// How long a first portion without `maxTimeMS` waits for the live nodes that have not announced their inference.
pub const ANNOUNCE_WAIT_MS: u64 = 30_000;

/// The view a first portion checks (`contracts/model-catalog.md`, «Carga»): a node that has just joined is live before
/// what it announces of its inference reaches Group 0, so the portion waits for every live node's announcement up to
/// `wait_ms`, then counts the nodes that announced. With none announced it counts them all, and nothing fits.
fn announced<B: Backend + ?Sized>(
    backend: &mut B,
    wait_ms: u64,
) -> Result<EmbedModelsView, CommandError> {
    let until = backend.wall_ms().saturating_add(wait_ms);
    loop {
        let view = backend.embed_models()?;
        let silent = view.live.iter().any(|n| !view.models.nodes.contains_key(n));
        if !silent || backend.wall_ms() >= until || !backend.pause() {
            let reported: Vec<NodeId> =
                view.live.iter().copied().filter(|n| view.models.nodes.contains_key(n)).collect();
            return Ok(if reported.is_empty() {
                view
            } else {
                EmbedModelsView { live: reported, ..view }
            });
        }
    }
}

/// The checks of a first portion and its load.
fn start(view: &EmbedModelsView, p: &Portion<'_>, now: i64) -> Result<Load, CommandError> {
    if p.total > MAX_FILE {
        return Err(rejected(format!("a file of {} bytes is over the limit of 4 GiB", p.total)));
    }
    let memory = p.memory.ok_or_else(|| {
        bad(format!("the first portion of {LOAD_EMBEDDING_MODEL} needs memoryBytes"))
    })?;
    check_name(view, &p.name, &p.sha256)?;
    let loaded = view.models.models.values().filter(|e| e.source != ModelSource::Builtin);
    if loaded.count() >= MAX_LOADED_MODELS {
        return Err(rejected(format!(
            "the cluster has its limit of {MAX_LOADED_MODELS} loaded models"
        )));
    }
    for n in &view.live {
        let free = view.models.nodes.get(n).map_or(0, |i| i.model_memory_free);
        if free < memory {
            return Err(rejected(format!(
                "the model needs {memory} bytes and the memory of models of node {} has {free} left \
                 (--embed-model-memory-bytes)",
                n.0
            )));
        }
    }
    Ok(Load {
        name: p.name.clone(),
        sha256: p.sha256,
        total: p.total,
        next: 0,
        memory,
        last_ms: now,
    })
}

/// How a model named `name` comes: of the closed list (`teseladb/`), which every node carries as loadable with this
/// SHA-256, or of the user's own, `<organization>/<name>`; a name another model or a provider has is taken.
fn check_name(
    view: &EmbedModelsView,
    name: &str,
    sha: &[u8; 32],
) -> Result<ModelSource, CommandError> {
    if name == MODEL_DEFAULT {
        return Err(rejected(format!("the name {name} is the default model's alias")));
    }
    let taken = view.models.models.values().any(|e| e.name == name && e.sha256 != *sha)
        || view.models.provider_models.values().any(|s| s.contains(name));
    if taken {
        return Err(rejected(format!("the name {name} is taken by another model")));
    }
    if !name.starts_with(MODEL_PREFIX) {
        let mut parts = name.split('/');
        return match (parts.next(), parts.next(), parts.next()) {
            (Some(o), Some(n), None) if !o.is_empty() && !n.is_empty() => Ok(ModelSource::Custom),
            _ => Err(rejected(format!(
                "a model of your own is named <organization>/<name>, not {name}"
            ))),
        };
    }
    for n in &view.live {
        let row = view.models.nodes.get(n).and_then(|i| i.listed.iter().find(|l| l.name == name));
        match row {
            Some(l) if l.builtin => {
                return Err(rejected(format!("{name} is a built-in model: it is not loaded")));
            }
            Some(l) if l.sha256 != *sha => {
                return Err(rejected(format!(
                    "the SHA-256 of the file is not the one the closed list gives {name}: {}",
                    hex(&l.sha256)
                )));
            }
            Some(_) => {}
            None => {
                return Err(rejected(format!(
                    "{name} is not a model of the closed list node {} carries",
                    n.0
                )));
            }
        }
    }
    Ok(ModelSource::Loaded)
}

/// The last portion arrived: the node checks the whole file, then Group 0 registers the model.
fn finish<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    rec: &Load,
) -> Result<ModelEntry, CommandError> {
    let mut at = 0u64;
    while at < rec.total {
        let bytes = read_portion(backend, shared, &rec.sha256, at)?
            .ok_or_else(|| CommandError::new(INTERNAL_ERROR, format!("no portion at {at}")))?;
        backend.embed_copy_put(&rec.sha256, at, &bytes)?;
        at += bytes.len() as u64;
    }
    let entry = backend
        .embed_copy_check(&rec.sha256, rec.total)?
        .map_err(|reason| rejected(format!("the model file is refused: {reason}")))?;
    if entry.sha256 != rec.sha256 {
        return Err(rejected("the SHA-256 of the file is not the one its first portion declared"));
    }
    if entry.name != rec.name {
        return Err(rejected(format!("the file is of model {}, not {}", entry.name, rec.name)));
    }
    if entry.memory_bytes != rec.memory {
        return Err(rejected(format!(
            "the model declares {} bytes of memory and its first portion {}",
            entry.memory_bytes, rec.memory
        )));
    }
    let view = announced(backend, 0)?;
    let source = check_name(&view, &rec.name, &rec.sha256)?;
    // A model of the list carries one of the licences of its weights (constitution, principle V); one of the user's
    // own, the licence whoever loads it declares (FR-091), which TeselaDB does not distribute.
    match source {
        ModelSource::Custom if entry.license.is_empty() => {
            return Err(rejected("a model of your own needs the licence you declare for it"));
        }
        ModelSource::Loaded | ModelSource::Builtin
            if !MODEL_LICENSES.contains(&entry.license.as_str()) =>
        {
            return Err(rejected(format!(
                "the licence {} is not one the closed list takes ({})",
                entry.license,
                MODEL_LICENSES.join(", ")
            )));
        }
        ModelSource::Custom | ModelSource::Loaded | ModelSource::Builtin => {}
    }
    let entry = ModelEntry { source, state: ModelState::Registering, ..entry };
    match backend
        .embed_model_change(Group0Command::RegisterEmbeddingModel(Box::new(entry.clone())))?
    {
        Ok(()) => Ok(entry),
        Err(e) => Err(rejected(refusal(e, &entry.name, &entry.executor))),
    }
}

/// Why Group 0 refused a model, in words.
fn refusal(e: ModelError, name: &str, executor: &str) -> String {
    match e {
        ModelError::NameTaken => format!("the name {name} is taken by another model"),
        ModelError::ReservedName => format!("the name {name} is reserved to the closed list"),
        ModelError::InvalidName => {
            format!("a model of your own is named <organization>/<name>, not {name}")
        }
        ModelError::ShaMismatch => {
            format!("the SHA-256 of the file is not the one the closed list gives {name}")
        }
        ModelError::ExecutorMissing => {
            format!(
                "some node does not run the executor {executor} of {name}, or not its operator set"
            )
        }
        ModelError::NoMemory => format!("{name} does not fit in the memory of models of some node"),
        ModelError::TooManyModels => {
            format!("the cluster has its limit of {MAX_LOADED_MODELS} loaded models")
        }
        other => format!("Group 0 refused {name}: {other:?}"),
    }
}

/// `listEmbeddingModels`.
fn list<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let view = ctx.backend.embed_models()?;
    let tenant = ctx.backend.tenant();
    let mut models: Vec<Value> =
        view.models.models.values().map(|e| Value::Document(model_doc(&view, e, tenant))).collect();
    for name in view.models.provider_models.get(&tenant).into_iter().flatten() {
        models.push(Value::Document(
            Document::new()
                .with("name", name.as_str())
                .with("level", 3_i32)
                .with("source", "provider")
                .with("state", ModelState::Ready.name())
                .with("memoryBytes", Value::Int64(0))
                .with("missingOn", Value::Array(Vec::new()))
                .with("pinnedBy", Value::Array(Vec::new())),
        ));
    }
    let shared = ctx.shared;
    let loads: Vec<Value> = read_loads(&mut *ctx.backend, shared)?
        .iter()
        .map(|l| {
            Value::Document(
                Document::new()
                    .with("name", l.name.as_str())
                    .with("receivedBytes", int64(l.next))
                    .with("totalBytes", int64(l.total)),
            )
        })
        .collect();
    let nodes: Vec<Value> = view
        .live
        .iter()
        .filter_map(|n| {
            let i = view.models.nodes.get(n)?;
            Some(Value::Document(
                Document::new()
                    .with("nodeId", int64(n.0))
                    .with("freeModelMemoryBytes", int64(i.model_memory_free)),
            ))
        })
        .collect();
    Ok(Document::new()
        .with("models", Value::Array(models))
        .with("loads", Value::Array(loads))
        .with("nodes", Value::Array(nodes))
        .with("ok", 1.0))
}

fn level(l: ModelLevel) -> i32 {
    match l {
        ModelLevel::Static => 1,
        ModelLevel::Encoder => 2,
        ModelLevel::Provider => 3,
    }
}

fn source(s: ModelSource) -> &'static str {
    match s {
        ModelSource::Builtin => "builtin",
        ModelSource::Loaded => "loaded",
        ModelSource::Custom => "custom",
    }
}

/// The pin of index `id` as tenant `tenant` sees it: the default tenant sees every index of the cluster; any other,
/// only its own, by the names it gives its namespace.
fn pin_doc(view: &EmbedModelsView, id: &IndexId, tenant: u32) -> Option<Value> {
    let (ns, index) =
        view.pinned_names.get(id).cloned().unwrap_or_else(|| (String::new(), hex(id)));
    let ns = if tenant == DEFAULT_TENANT {
        ns
    } else {
        let (owner, own) = split_db(&ns);
        if owner != tenant {
            return None;
        }
        own.to_owned()
    };
    Some(Value::Document(Document::new().with("ns", ns).with("index", index)))
}

/// A model of the catalog as tenant `tenant`'s list gives it.
fn model_doc(view: &EmbedModelsView, e: &ModelEntry, tenant: u32) -> Document {
    let missing = view.models.missing_on(&e.key(), &view.live);
    let pinned: Vec<Value> =
        e.pinned_by.keys().filter_map(|id| pin_doc(view, id, tenant)).collect();
    let memory = if e.source == ModelSource::Builtin { 0 } else { e.memory_bytes };
    Document::new()
        .with("name", e.name.as_str())
        .with("version", i64::from(e.version))
        .with("level", level(e.level))
        .with("kind", e.kind.name())
        .with("executor", e.executor.as_str())
        .with("source", source(e.source))
        .with("state", e.state.name())
        .with("sha256", hex(&e.sha256))
        .with("dimensions", i64::from(e.dimensions))
        .with("license", e.license.as_str())
        .with("origin", e.origin.as_str())
        .with("memoryBytes", int64(memory))
        .with("missingOn", Value::Array(missing.iter().map(|n| int64(n.0)).collect()))
        .with("pinnedBy", Value::Array(pinned))
}

/// `dropEmbeddingModel`.
fn drop_model<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let Value::String(name) = ctx.first() else {
        return Err(bad(format!("{DROP_EMBEDDING_MODEL} takes the model's name")));
    };
    let name = name.clone();
    let shared = ctx.shared;
    let view = ctx.backend.embed_models()?;
    let entries: Vec<ModelEntry> =
        view.models.models.values().filter(|e| e.name == name).cloned().collect();
    let pending: Vec<Load> =
        read_loads(&mut *ctx.backend, shared)?.into_iter().filter(|l| l.name == name).collect();
    if entries.is_empty() && pending.is_empty() {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_FOUND,
            format!("no embedding model {name} in the catalog"),
        ));
    }
    if entries.iter().any(|e| e.source == ModelSource::Builtin) {
        return Err(CommandError::new(
            ILLEGAL_OPERATION,
            format!("{name} is a built-in model: it does not retire"),
        ));
    }
    for e in &entries {
        let pinned = !e.pinned_by.is_empty();
        if pinned || e.state == ModelState::Retiring {
            if pinned {
                return Err(in_use(&view, e));
            }
            continue;
        }
        let cmd =
            Group0Command::SetEmbeddingModelState { model: e.key(), change: StateChange::Retiring };
        match ctx.backend.embed_model_change(cmd)? {
            Ok(()) | Err(ModelError::BadTransition) => {}
            Err(ModelError::InUse) => return Err(in_use(&view, e)),
            Err(ModelError::NotFound) => {}
            Err(other) => {
                return Err(CommandError::new(
                    INTERNAL_ERROR,
                    format!("Group 0 refused the drop of {name}: {other:?}"),
                ));
            }
        }
        forget(&mut *ctx.backend, shared, &e.sha256)?;
        let param = teseladb_auth::audit_param::embedding_model(
            &e.name,
            i64::from(e.version),
            &e.sha256,
            &e.origin,
        );
        ctx.backend.audit_event(AuditType::DropEmbeddingModel, param);
    }
    for l in &pending {
        forget(&mut *ctx.backend, shared, &l.sha256)?;
    }
    Ok(Document::new().with("ok", 1.0))
}

fn in_use(view: &EmbedModelsView, e: &ModelEntry) -> CommandError {
    let names: Vec<String> = e
        .pinned_by
        .keys()
        .map(|id| match view.pinned_names.get(id) {
            Some((ns, index)) => format!("{ns} {index}"),
            None => hex(id),
        })
        .collect();
    CommandError::new(
        EMBEDDING_MODEL_IN_USE,
        format!("{} is pinned by the search indexes {}", e.name, names.join(", ")),
    )
}

// ----- the system collections -----

fn portion_id(sha: &[u8; 32], offset: u64) -> Value {
    Value::Document(Document::new().with("sha256", sha_value(sha)).with("offset", int64(offset)))
}

/// The system collection `coll`, created on first use.
fn collection<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &str,
) -> Result<(Namespace, CollectionEntry), CommandError> {
    let ns = Namespace { db: MODELS_DB.to_owned(), coll: coll.to_owned() };
    if let Some(c) = backend.collection(&ns)? {
        return Ok((ns, c));
    }
    let uuid = new_uuid(backend);
    let options = Document::new().to_bytes()?;
    let cmd = CatalogCommand::Create { ns: ns.clone(), uuid, options, if_absent: true };
    let c = backend
        .catalog_write(cmd)?
        .ok_or_else(|| CommandError::new(INTERNAL_ERROR, format!("{coll} was not created")))?;
    Ok((ns, c))
}

fn statement(filter: Document, update: Option<Value>, multi: bool) -> Modify {
    Modify {
        filter,
        update,
        array_filters: None,
        multi,
        upsert: !multi,
        collation: None,
        sort: None,
        image: Image::None,
        vars: None,
        hint: None,
        supplied: None,
    }
}

/// Writes the document `doc(id)` under `_id` `id` of `coll`, in place of the one there.
fn put<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    coll: &str,
    id: Value,
    doc: impl FnOnce(Value) -> Document,
) -> Result<(), CommandError> {
    let (ns, _) = collection(backend, coll)?;
    let cmd = Document::new().with("update", coll);
    let mut ctx = Ctx { backend, shared, db: MODELS_DB, cmd: &cmd };
    let mut w = Writer::new(&ctx, "update")?;
    let m =
        statement(Document::new().with("_id", id.clone()), Some(Value::Document(doc(id))), false);
    modify(&mut ctx, &mut w, &ns, &m, true, 0)?;
    Ok(())
}

/// Removes the documents of `coll` under `_id` `id`, or (`by_sha`) every portion of the file whose SHA-256 is `id`.
fn remove<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    coll: &str,
    id: Value,
    by_sha: bool,
) -> Result<(), CommandError> {
    let ns = Namespace { db: MODELS_DB.to_owned(), coll: coll.to_owned() };
    if backend.collection(&ns)?.is_none() {
        return Ok(());
    }
    let cmd = Document::new().with("delete", coll);
    let mut ctx = Ctx { backend, shared, db: MODELS_DB, cmd: &cmd };
    let mut w = Writer::new(&ctx, "delete")?;
    let filter = if by_sha {
        Document::new().with("_id.sha256", id)
    } else {
        Document::new().with("_id", id)
    };
    modify(&mut ctx, &mut w, &ns, &statement(filter, None, true), true, 0)?;
    Ok(())
}

/// Deletes the load of the file `sha` and its portions.
fn forget<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    sha: &[u8; 32],
) -> Result<(), CommandError> {
    remove(backend, shared, LOADS_COLL, sha_value(sha), false)?;
    remove(backend, shared, WEIGHTS_COLL, sha_value(sha), true)
}

/// The documents of `coll` that match `filter`, at most `limit`.
fn find<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    coll: &str,
    filter: Document,
    limit: i64,
) -> Result<Vec<Document>, CommandError> {
    let ns = Namespace { db: MODELS_DB.to_owned(), coll: coll.to_owned() };
    if backend.collection(&ns)?.is_none() {
        return Ok(Vec::new());
    }
    let cmd = Document::new()
        .with("find", coll)
        .with("filter", filter)
        .with("limit", limit)
        .with("batchSize", limit)
        .with("singleBatch", true);
    let mut ctx = Ctx { backend, shared, db: MODELS_DB, cmd: &cmd };
    let r = super::query::find(&mut ctx)?;
    let Some(Value::Document(cursor)) = r.get("cursor") else { return Ok(Vec::new()) };
    let Some(Value::Array(batch)) = cursor.get("firstBatch") else { return Ok(Vec::new()) };
    Ok(batch
        .iter()
        .filter_map(|v| match v {
            Value::Document(d) => Some(d.clone()),
            _ => None,
        })
        .collect())
}

fn read_load<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    sha: &[u8; 32],
) -> Result<Option<Load>, CommandError> {
    let docs = find(backend, shared, LOADS_COLL, Document::new().with("_id", sha_value(sha)), 1)?;
    Ok(docs.first().and_then(Load::from_document))
}

/// Most loads in progress the list reads: one per loaded model of a full cluster and more.
const MAX_LOADS: i64 = 1_024;

/// The loads in progress.
///
/// # Errors
///
/// When the system collection cannot be read.
pub fn read_loads<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
) -> Result<Vec<Load>, CommandError> {
    let docs = find(backend, shared, LOADS_COLL, Document::new(), MAX_LOADS)?;
    Ok(docs.iter().filter_map(Load::from_document).collect())
}

/// The bytes of the portion of file `sha` that starts at `offset`, if the system collection has it.
///
/// # Errors
///
/// When the system collection cannot be read.
pub fn read_portion<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    sha: &[u8; 32],
    offset: u64,
) -> Result<Option<Vec<u8>>, CommandError> {
    let docs = find(
        backend,
        shared,
        WEIGHTS_COLL,
        Document::new().with("_id", portion_id(sha, offset)),
        1,
    )?;
    Ok(docs.first().and_then(|d| match d.get("data") {
        Some(Value::Binary { bytes, .. }) => Some(bytes.clone()),
        _ => None,
    }))
}

/// Deletes the loads whose last portion is older than `abandon_ms` at `now_ms`, with their portions; how many went.
///
/// # Errors
///
/// When the system collections cannot be read or written.
pub fn sweep<B: Backend + ?Sized>(
    backend: &mut B,
    shared: &Shared,
    now_ms: i64,
    abandon_ms: u64,
) -> Result<usize, CommandError> {
    let limit = now_ms.saturating_sub(i64::try_from(abandon_ms).unwrap_or(i64::MAX));
    let old: Vec<Load> =
        read_loads(backend, shared)?.into_iter().filter(|l| l.last_ms < limit).collect();
    for l in &old {
        forget(backend, shared, &l.sha256)?;
    }
    Ok(old.len())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_load_goes_to_its_document_and_back() {
        let l = Load {
            name: "acme/m".into(),
            sha256: [3; 32],
            total: 10,
            next: 4,
            memory: 10,
            last_ms: 77,
        };
        assert_eq!(Load::from_document(&l.to_document()), Some(l));
        assert_eq!(Load::from_document(&Document::new()), None);
        assert_eq!(hex(&[0xab, 0x01]), "ab01");
    }
}
