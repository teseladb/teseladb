//! The catalog of the embedding models as the administration port changes it (026 FR-014, FR-015,
//! `contracts/model-catalog.md`, «Carga»):
//!
//! - [`load`] takes a portion of a model file of at most 4 MiB, `{name, offset, totalBytes, sha256, memoryBytes, data}`.
//!   The portions go to the store of the node ([`crate::model_store`]), which replicates them. The answer's `nextOffset` says
//!   which portion goes next: a portion that is not that one changes nothing, so an interrupted load starts again at offset 0
//!   and goes on where the answer says. The first portion checks the name, the size and the memory the model declares against
//!   what every node announces, after waiting for the live nodes that have not announced yet up to its `maxTimeMS` or
//!   [`ANNOUNCE_WAIT_MS`] (then it counts those that did); the last one has the node check the whole file (its copy) and
//!   registers the model `REGISTERING` in Group 0. A refused file leaves neither its load nor its portions.
//! - [`list`] gives the models with `missingOn` and `memoryBytes`, those of the providers, the loads in progress with
//!   `receivedBytes` and `totalBytes`, and what each node has left of its memory of models.
//! - [`drop_model`] retires a loaded model that no index pins, also one in `REGISTERING`, with its portions; a load in
//!   progress of that name goes too.
//!
//! [`sweep`] deletes the loads that got no portion for an hour, with their portions.

use crate::embed_models::EmbedModelsView;
use crate::error::{
    CommandError, EMBEDDING_MODEL_IN_USE, EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_REJECTED,
    ILLEGAL_OPERATION, INTERNAL_ERROR,
};
use teseladb_auth::audit::AuditType;
use teseladb_bson::{Document, Value};
use teseladb_meta::command::Group0Command;
use teseladb_meta::embedding_models::{
    MAX_LOADED_MODELS, ModelEntry, ModelError, ModelLevel, ModelSource, ModelState, StateChange,
};
use teseladb_meta::group0::Group0Error;
use teseladb_meta::tenants::DEFAULT_TENANT;
use teseladb_names::{MODEL_DEFAULT, MODEL_LICENSES, MODEL_PREFIX};
use teseladb_types::NodeId;

use crate::admin_fields::{bad, int, missing};
use crate::model_node::ModelNode;
use crate::model_store::Load;
use crate::node_client::refused;

/// How an error names the request that loads a model.
const LOAD: &str = "a model's portion";
/// Largest portion (`contracts/model-catalog.md`, «Límites»).
pub const MAX_PORTION: usize = 4 << 20;
/// Largest model file.
pub const MAX_FILE: u64 = 4 << 30;
/// How long a load waits for its next portion before [`sweep`] deletes it.
pub const ABANDON_MS: u64 = 3_600_000;

/// The SHA-256 in lowercase hexadecimal.
#[must_use]
pub fn hex(sha: &[u8]) -> String {
    sha.iter().map(|b| format!("{b:02x}")).collect()
}

fn int64(n: u64) -> Value {
    Value::Int64(i64::try_from(n).unwrap_or(i64::MAX))
}

/// Changes the catalog of the models.
fn change<N: ModelNode + ?Sized>(
    node: &mut N,
    cmd: Group0Command,
) -> Result<Result<(), ModelError>, CommandError> {
    match node.change(cmd)? {
        Ok(()) => Ok(Ok(())),
        Err(Group0Error::EmbeddingModel(e)) => Ok(Err(e)),
        Err(other) => Err(refused("the change of the catalog of models", &other)),
    }
}

fn rejected(msg: impl Into<String>) -> CommandError {
    CommandError::new(EMBEDDING_MODEL_REJECTED, msg)
}

/// A non-negative whole number field of `cmd`.
fn field_u64(cmd: &Document, field: &str) -> Result<Option<u64>, CommandError> {
    match int(cmd, LOAD, field)? {
        None => Ok(None),
        Some(n) => u64::try_from(n)
            .map(Some)
            .map_err(|_| bad(format!("{LOAD}.{field} must not be negative"))),
    }
}

fn binary<'a>(cmd: &'a Document, field: &str) -> Result<&'a [u8], CommandError> {
    match cmd.get(field) {
        Some(Value::Binary { bytes, .. }) => Ok(bytes),
        _ => Err(bad(format!("{LOAD}.{field} must be binary data"))),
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
    let name =
        crate::admin_fields::string(cmd, LOAD, "name")?.ok_or_else(|| missing(LOAD, "name"))?;
    let need = |f: &str| field_u64(cmd, f)?.ok_or_else(|| missing(LOAD, f));
    let (offset, total) = (need("offset")?, need("totalBytes")?);
    let sha256: [u8; 32] = binary(cmd, "sha256")?
        .try_into()
        .map_err(|_| bad(format!("{LOAD}.sha256 takes 32 bytes")))?;
    let data = binary(cmd, "data")?;
    if data.len() > MAX_PORTION {
        return Err(bad(format!("a portion of {} bytes, over 4 MiB", data.len())));
    }
    if data.is_empty() || offset.saturating_add(data.len() as u64) > total {
        return Err(bad(format!("a portion has to lie inside the file of {total} bytes")));
    }
    Ok(Portion {
        name: name.to_owned(),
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

/// Takes a portion of a model.
///
/// # Errors
///
/// The portion or its model is refused, or the node does not answer.
pub fn load<N: ModelNode + ?Sized>(node: &mut N, cmd: &Document) -> Result<Document, CommandError> {
    let p = portion_of(cmd)?;
    let view = node.models()?;
    if let Some(e) = view.models.models.values().find(|e| e.sha256 == p.sha256) {
        // The file is in the catalog already: a portion after the end changes nothing.
        if e.name == p.name {
            return Ok(answer(&p, p.total).with("state", e.state.name()).with("ok", 1.0));
        }
    }
    let now = node.now_ms();
    let mut rec = match node.load(&p.sha256)? {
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
            let wait = match int(cmd, LOAD, "maxTimeMS")? {
                Some(ms) if ms > 0 => ms.unsigned_abs(),
                _ => ANNOUNCE_WAIT_MS,
            };
            start(&announced(node, wait)?, &p, now)?
        }
    };
    node.put_portion(&p.sha256, p.offset, p.data)?;
    rec.next = p.offset + p.data.len() as u64;
    rec.last_ms = now;
    node.put_load(&rec)?;
    if rec.next < rec.total {
        return Ok(answer(&p, rec.next).with("ok", 1.0));
    }
    match finish(node, &rec) {
        Ok(entry) => {
            node.end_load(&rec.sha256)?;
            let param = teseladb_auth::audit_param::embedding_model(
                &entry.name,
                i64::from(entry.version),
                &entry.sha256,
                &entry.origin,
            );
            node.audit(AuditType::LoadEmbeddingModel, param);
            Ok(answer(&p, rec.total)
                .with("version", i64::from(entry.version))
                .with("state", ModelState::Registering.name())
                .with("ok", 1.0))
        }
        Err(e) => {
            node.forget(&rec.sha256)?;
            Err(e)
        }
    }
}

/// How long a first portion without `maxTimeMS` waits for the live nodes that have not announced their inference.
pub const ANNOUNCE_WAIT_MS: u64 = 30_000;

/// The view a first portion checks (`contracts/model-catalog.md`, «Carga»): a node that has just joined is live before
/// what it announces of its inference reaches Group 0, so the portion waits for every live node's announcement up to
/// `wait_ms`, then counts the nodes that announced. With none announced it counts them all, and nothing fits.
fn announced<N: ModelNode + ?Sized>(
    node: &mut N,
    wait_ms: u64,
) -> Result<EmbedModelsView, CommandError> {
    let until = node.now_ms().saturating_add(wait_ms);
    loop {
        let view = node.models()?;
        let silent = view.live.iter().any(|n| !view.models.nodes.contains_key(n));
        if !silent || node.now_ms() >= until || !node.pause() {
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
fn start(view: &EmbedModelsView, p: &Portion<'_>, now: u64) -> Result<Load, CommandError> {
    if p.total > MAX_FILE {
        return Err(rejected(format!("a file of {} bytes is over the limit of 4 GiB", p.total)));
    }
    let memory =
        p.memory.ok_or_else(|| bad("the first portion of a model needs memoryBytes".to_owned()))?;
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
fn finish<N: ModelNode + ?Sized>(node: &mut N, rec: &Load) -> Result<ModelEntry, CommandError> {
    let mut at = 0u64;
    while at < rec.total {
        let bytes = node
            .portion(&rec.sha256, at)?
            .ok_or_else(|| CommandError::new(INTERNAL_ERROR, format!("no portion at {at}")))?;
        node.copy_put(&rec.sha256, at, &bytes)?;
        at += bytes.len() as u64;
    }
    let entry = node
        .copy_check(&rec.sha256, rec.total)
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
    let view = announced(node, 0)?;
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
    match change(node, Group0Command::RegisterEmbeddingModel(Box::new(entry.clone())))? {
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

/// The models of the cluster, its loads in progress and what its nodes have left.
///
/// # Errors
///
/// The node does not answer.
pub fn list<N: ModelNode + ?Sized>(node: &mut N) -> Result<Document, CommandError> {
    let view = node.models()?;
    let mut models: Vec<Value> =
        view.models.models.values().map(|e| Value::Document(model_doc(&view, e))).collect();
    for name in view.models.provider_models.get(&DEFAULT_TENANT).into_iter().flatten() {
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
    let loads: Vec<Value> = node
        .loads()?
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

/// A model of the catalog as the list gives it.
fn model_doc(view: &EmbedModelsView, e: &ModelEntry) -> Document {
    let missing = view.models.missing_on(&e.key(), &view.live);
    let pinned: Vec<Value> = e.pinned_by.keys().map(|id| Value::from(hex(id))).collect();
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

/// Retires a model, with its portions and the loads of its name.
///
/// # Errors
///
/// There is none of that name, an index pins it, it comes with the binary, or the node does not answer.
pub fn drop_model<N: ModelNode + ?Sized>(
    node: &mut N,
    name: &str,
) -> Result<Document, CommandError> {
    let view = node.models()?;
    let entries: Vec<ModelEntry> =
        view.models.models.values().filter(|e| e.name == name).cloned().collect();
    let pending: Vec<Load> = node.loads()?.into_iter().filter(|l| l.name == name).collect();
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
                return Err(in_use(e));
            }
            continue;
        }
        let cmd =
            Group0Command::SetEmbeddingModelState { model: e.key(), change: StateChange::Retiring };
        match change(node, cmd)? {
            Ok(()) | Err(ModelError::BadTransition) => {}
            Err(ModelError::InUse) => return Err(in_use(e)),
            Err(ModelError::NotFound) => {}
            Err(other) => {
                return Err(CommandError::new(
                    INTERNAL_ERROR,
                    format!("Group 0 refused the drop of {name}: {other:?}"),
                ));
            }
        }
        node.forget(&e.sha256)?;
        let param = teseladb_auth::audit_param::embedding_model(
            &e.name,
            i64::from(e.version),
            &e.sha256,
            &e.origin,
        );
        node.audit(AuditType::DropEmbeddingModel, param);
    }
    for l in &pending {
        node.forget(&l.sha256)?;
    }
    Ok(Document::new().with("ok", 1.0))
}

fn in_use(e: &ModelEntry) -> CommandError {
    let names: Vec<String> = e.pinned_by.keys().map(|id| hex(id)).collect();
    CommandError::new(
        EMBEDDING_MODEL_IN_USE,
        format!("{} is pinned by the search indexes {}", e.name, names.join(", ")),
    )
}

/// Deletes the loads whose last portion is older than `abandon_ms` at `now_ms`, with their portions; how many went. Without a
/// time none goes: the one of a clock that jumped ahead would take away a load that goes on.
///
/// # Errors
///
/// The store of the node does not answer.
pub fn sweep<N: ModelNode + ?Sized>(
    node: &mut N,
    now_ms: Option<u64>,
    abandon_ms: u64,
) -> Result<usize, CommandError> {
    let Some(now_ms) = now_ms else { return Ok(0) };
    let limit = now_ms.saturating_sub(abandon_ms);
    let old: Vec<Load> = node.loads()?.into_iter().filter(|l| l.last_ms < limit).collect();
    for l in &old {
        node.forget(&l.sha256)?;
    }
    Ok(old.len())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
