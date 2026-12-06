//! This node's side of the catalog of embedding models (026 FR-013, FR-014, FR-015, `contracts/model-catalog.md`,
//! «Copia en cada nodo»).
//!
//! - The copy of each loaded model lives in the data directory under [`COPIES_DIR`], named by the file's SHA-256
//!   ([`copy_path`]). `loadEmbeddingModel` writes the coordinator's copy as it reads the portions back
//!   ([`put_part`]) and has the whole file checked here ([`check_part`]); the other nodes make theirs from the system
//!   collection. A node kept in memory holds its copies in memory.
//! - The keeper ([`spawn`]), a task of shard 0, reads the catalog every [`EVERY`]: it checks the copy of each loaded
//!   model at its start, makes it again from the system collection when it is missing or does not match, maps it once
//!   per process read-only, and in the pool of blocking calls (023 FR-029) pages it in and locks it with `mlock`, with
//!   a warning in the log when the system refuses the lock, before it announces the copy with its memory of models
//!   left; it drops the copies of the models that retire, and deletes the loads that got no portion for
//!   [`Keep::abandon`].
//! - The copy of a static model is also read as a level-1 model ([`LoadedStatic`]: its tokenizer and table, checked
//!   once) and found by its SHA-256 from any core with [`static_model`], so that a core embeds a query text with the
//!   file alone (026 FR-039). The keeper holds it while the model is loaded; a copy that does not read as a static
//!   model is not made, and the model does not reach `READY`.
//! - The file of a `graph` model is checked and prepared when it is loaded, and its copy prepared by the keeper before
//!   it is announced, once per process ([`crate::embed_prepare`]); it counts the prepared model's bytes in the memory
//!   of models.
//! - As Group 0's leader the node moves a model to `READY` once every node has its whole copy and its executor, and
//!   out of the catalog once a `RETIRING` one is on no node ([`due_state_change`]).
//! - The built-in models' files ([`builtin_files`], the default model's of `teseladb-embed-default`) are paged in and
//!   locked at the start, before any port takes a client ([`pin_builtin_tables`]), and their static models are held
//!   for the process ([`hold_builtins`]). The node announces every row of the closed list ([`listed_rows`]) and gives
//!   Group 0's leader the built-in entries to register ([`builtin_entries`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use teseladb_embed::executor::{self as exec, Executor};
use teseladb_embed::query::StaticQueryModel;
use teseladb_embed::static_model::file::{StaticFileError, StaticModelFile};
use teseladb_embed::static_model::kernels::RowSums;
use teseladb_embed::weights::descriptor::{Kind, Level, ParamValue};
use teseladb_embed::weights::model_file::ModelFile;
use teseladb_io::engine::CoreInput;
use teseladb_io::engine::wait::off_shard;
use teseladb_meta::command::{Group0Command, NodeState};
use teseladb_meta::embedding_models::{
    ArchValue, ModelCopy, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState, StateChange,
};
use teseladb_meta::group0::Group0Sm;
use teseladb_sys::model_map::ModelMap;
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::embedding_models::{EmbedModelsView, hex, read_portion, sweep};

use crate::backend::{NodeHandle, ServerBackend};
use crate::catalog_ops::{CatalogAnswer, CatalogReq};
use crate::embed_prepare::{ModelBytes, PreparedGraph};
use crate::logic::NodeMsg;

/// The folder of the copies in the data directory.
pub const COPIES_DIR: &str = "embed-models";
/// The extension of a whole copy.
const COPY_EXT: &str = "tmodel";
/// The extension of a copy being written.
const PART_EXT: &str = "part";
/// How often the keeper reads the catalog.
pub const EVERY: Duration = Duration::from_millis(500);
/// How often it sweeps the loads left without portions.
const SWEEP_EVERY: Duration = Duration::from_secs(5);
/// How long core 0 may take to take the copies.
const CORE_WAIT: Duration = Duration::from_secs(5);
/// The log line of a lock the system refused.
pub const MLOCK_REFUSED_ID: i32 = 9_026_014;
/// The log line of a copy that could not be made.
pub const COPY_FAILED_ID: i32 = 9_026_015;
/// The log line of what the node read of its CPU at the start (FR-009).
pub const CPU_READ_ID: i32 = 9_026_016;
/// Where the header of a model file gives the file's length (`contracts/model-catalog.md`, «Fichero de modelo»).
const HEADER_TOTAL: std::ops::Range<usize> = 32..40;

/// The files of the built-in models the binary carries (FR-013): the default model's (`teseladb-embed-default`).
#[must_use]
pub fn builtin_files() -> [&'static [u8]; 1] {
    [teseladb_embed_default::default_model()]
}

/// The catalog entries of the built-in models (FR-012): each file's, built-in and `READY`, with no memory of models
/// counted, since the binary's pages hold it. Group 0's leader registers one once every node announces it.
#[must_use]
pub fn builtin_entries() -> Vec<ModelEntry> {
    builtin_files()
        .iter()
        .filter_map(|f| entry_of(f).ok())
        .map(|e| ModelEntry {
            source: ModelSource::Builtin,
            state: ModelState::Ready,
            memory_bytes: 0,
            ..e
        })
        .collect()
}

/// The rows of the closed list this node announces (FR-012, FR-014): every row with its version and SHA-256, built-in
/// when the binary carries the row's file, loadable otherwise.
#[must_use]
pub fn listed_rows() -> Vec<teseladb_meta::embedding_models::ListedModel> {
    let carried: Vec<[u8; 32]> = builtin_entries().iter().map(|e| e.sha256).collect();
    teseladb_embed::builtin_list::CLOSED_LIST
        .iter()
        .map(|r| teseladb_meta::embedding_models::ListedModel {
            name: r.name.to_owned(),
            version: r.version,
            sha256: r.sha256,
            builtin: carried.contains(&r.sha256),
        })
        .collect()
}

/// Makes the static models of the built-in files findable by [`static_model`] for the whole process, read in place
/// from the binary's pages; once.
pub fn hold_builtins() {
    static HELD: std::sync::OnceLock<Vec<Arc<LoadedStatic>>> = std::sync::OnceLock::new();
    HELD.get_or_init(|| {
        builtin_files()
            .into_iter()
            .filter_map(|f| LoadedStatic::new(ModelBytes::Static(f)).ok())
            .collect()
    });
}

/// The copy of the file `sha` in the data directory `dir`.
#[must_use]
pub fn copy_path(dir: &Path, sha: &[u8; 32]) -> PathBuf {
    dir.join(COPIES_DIR).join(format!("{}.{COPY_EXT}", hex(sha)))
}

fn part_path(dir: &Path, sha: &[u8; 32]) -> PathBuf {
    dir.join(COPIES_DIR).join(format!("{}.{PART_EXT}", hex(sha)))
}

pub(crate) fn warn(id: i32, msg: &str, attr: String) {
    crate::log::defer(crate::log::Pending { id, msg: msg.to_owned(), attr });
}

/// Pages in and locks `tables` (FR-014), each in the pool of blocking calls, with a warning when the system refuses
/// the lock; the node goes on.
pub fn pin_builtin_tables(tables: &[&'static [u8]]) {
    for &t in tables {
        match off_shard(move || teseladb_sys::model_map::pin_static(t)) {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => warn(
                MLOCK_REFUSED_ID,
                "The system did not lock the pages of a built-in model",
                format!("{{\"bytes\":{},\"error\":{:?}}}", t.len(), e.to_string()),
            ),
            Err(e) => warn(
                COPY_FAILED_ID,
                "A built-in model was not paged in",
                format!("{{\"error\":{:?}}}", e.to_string()),
            ),
        }
    }
}

/// What the commands read of `sm`: the catalog, the nodes that are not removed, and the namespace and name of the
/// search indexes the models' pins name.
#[must_use]
pub fn view_of(sm: &Group0Sm) -> EmbedModelsView {
    let live = sm.nodes.values().filter(|n| n.state != NodeState::Removed).map(|n| n.id).collect();
    let pins: BTreeSet<_> =
        sm.embedding_models.models.values().flat_map(|e| e.pinned_by.keys().copied()).collect();
    let mut pinned_names = BTreeMap::new();
    for s in sm.indexes.search.values().filter(|s| pins.contains(&s.id)) {
        let ns = sm.catalog.by_number(s.collection).map(|(ns, _)| format!("{}.{}", ns.db, ns.coll));
        pinned_names.insert(s.id, (ns.unwrap_or_default(), s.name.clone()));
    }
    EmbedModelsView {
        models: (*sm.embedding_models).clone(),
        live,
        pinned_names,
        providers: (*sm.embedding_providers).clone(),
    }
}

/// The change of state Group 0's leader proposes now, if one is due: a loaded model to `READY` once every node runs
/// its executor and has its whole copy, a `RETIRING` one out once no node has it.
#[must_use]
pub fn due_state_change(sm: &Group0Sm) -> Option<Group0Command> {
    let live: Vec<_> =
        sm.nodes.values().filter(|n| n.state != NodeState::Removed).map(|n| n.id).collect();
    sm.embedding_models.models.values().find_map(|e| {
        let change = match e.state {
            ModelState::Registering => StateChange::Ready,
            ModelState::Retiring => StateChange::Gone,
            ModelState::Ready => return None,
        };
        let mut trial = sm.embedding_models.clone();
        trial.set_state(&e.key(), change, &live).ok()?;
        Some(Group0Command::SetEmbeddingModelState { model: e.key(), change })
    })
}

/// The catalog entry the descriptor of a whole model file gives (`REGISTERING`, as a model of the closed list), or why
/// the file is refused: the checks of the reader, and of the executor `graph` its declared memory.
///
/// # Errors
///
/// The reason the file is refused.
pub fn entry_of(file: &[u8]) -> Result<ModelEntry, String> {
    let m = ModelFile::parse(file).map_err(|e| e.to_string())?;
    let d = m.descriptor();
    // A static model is tokenized by the node's own code: a tokenizer, or a version of it, the node does not run is
    // refused as an executor it does not have is (`contracts/model-catalog.md`, «Ejecutores»).
    let tokenizer = (d.tokenizer.code(), d.tokenizer_version);
    let runs = crate::node_versions::TOKENIZERS.contains(&tokenizer);
    if matches!(m.executor(), Executor::Static) && !runs {
        return Err(format!(
            "tokenizer {:?} version {} is not in this node",
            d.tokenizer, d.tokenizer_version
        ));
    }
    let param = |k: &str| d.parameter(k).and_then(ParamValue::as_uint);
    let memory_bytes = match m.executor() {
        Executor::Static => file.len() as u64,
        Executor::Graph => {
            let bound = param(exec::PARAM_MEMORY_BYTES)
                .ok_or_else(|| format!("parameter {} is missing", exec::PARAM_MEMORY_BYTES))?;
            // The graph checked against its descriptor and prepared within that bound, off the reactors (FR-120,
            // FR-121): a file that does not pass has no entry.
            crate::embed_prepare::check(file, crate::embed_prepare::node_cpu())?;
            bound
        }
    };
    let operator_set = u32::try_from(param(exec::PARAM_OPERATOR_SET).unwrap_or(0))
        .map_err(|_| "the operator set is out of range".to_owned())?;
    Ok(ModelEntry {
        name: d.name.to_owned(),
        version: d.version,
        level: match d.level {
            Level::Static => ModelLevel::Static,
            Level::Encoder => ModelLevel::Encoder,
        },
        kind: match d.kind {
            Kind::Embedding => ModelKind::Embedding,
            Kind::CrossEncoder => ModelKind::CrossEncoder,
            Kind::Sparse => ModelKind::Sparse,
        },
        executor: d.executor.to_owned(),
        architecture: d
            .architecture
            .iter()
            .map(|p| {
                let v = match p.value {
                    ParamValue::UInt(v) => ArchValue::UInt(v),
                    ParamValue::Text(s) => ArchValue::Text(s.to_owned()),
                    ParamValue::Float(f) => ArchValue::Float(f.to_bits()),
                };
                (p.key.to_owned(), v)
            })
            .collect(),
        sha256: *m.digest(),
        dimensions: d.dimensions,
        matryoshka_dimensions: d.matryoshka_dimensions.clone(),
        tokenizer: d.tokenizer.code(),
        tokenizer_version: d.tokenizer_version,
        max_tokens: d.max_tokens,
        pooling: d.pooling.code(),
        normalize: d.normalize,
        query_prefix: d.query_prefix.to_owned(),
        document_prefix: d.document_prefix.to_owned(),
        license: d.license.to_owned(),
        origin: d.origin.to_owned(),
        source: ModelSource::Loaded,
        state: ModelState::Registering,
        pinned_by: BTreeMap::new(),
        memory_bytes,
        operator_set,
    })
}

/// The copies being written by the nodes kept in memory, by node and file.
static MEMORY_PARTS: Mutex<BTreeMap<(u64, [u8; 32]), Vec<u8>>> = Mutex::new(BTreeMap::new());

/// Writes `bytes` at `offset` of the copy of the file `sha` being written (`loadEmbeddingModel`): a file of the data
/// directory `dir`, in the pool of blocking calls, or the memory of node `node` without one.
///
/// # Errors
///
/// When the file cannot be written.
pub fn put_part(
    dir: Option<&Path>,
    node: u64,
    sha: &[u8; 32],
    offset: u64,
    bytes: &[u8],
) -> Result<(), String> {
    let Some(dir) = dir else {
        let mut parts = MEMORY_PARTS.lock().unwrap_or_else(PoisonError::into_inner);
        let part = parts.entry((node, *sha)).or_default();
        part.truncate(usize::try_from(offset).map_err(|e| e.to_string())?);
        part.extend_from_slice(bytes);
        return Ok(());
    };
    let path = part_path(dir, sha);
    let data = bytes.to_vec();
    off_shard(move || write_at(&path, offset, &data)).map_err(|e| e.to_string())?
}

fn write_at(path: &Path, offset: u64, data: &[u8]) -> Result<(), String> {
    use std::io::{Seek, SeekFrom, Write};
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(offset == 0)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.set_len(offset).map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
    f.write_all(data).map_err(|e| e.to_string())
}

/// Checks the whole copy of the file `sha` of `total` bytes that [`put_part`] wrote: the entry its descriptor gives.
/// A copy of a data directory that passes becomes the node's copy, which the keeper maps; one that does not goes.
///
/// # Errors
///
/// Why the file is refused.
pub fn check_part(
    dir: Option<&Path>,
    node: u64,
    sha: &[u8; 32],
    total: u64,
) -> Result<ModelEntry, String> {
    let Some(dir) = dir else {
        let part =
            MEMORY_PARTS.lock().unwrap_or_else(PoisonError::into_inner).remove(&(node, *sha));
        let part = part.ok_or_else(|| "no copy of the file was written".to_owned())?;
        if part.len() as u64 != total {
            return Err(format!("the copy has {} bytes of {total}", part.len()));
        }
        // Checked in the pool of blocking calls, as the copy of a data directory is.
        return off_shard(move || entry_of(&part)).map_err(|e| e.to_string())?;
    };
    let (part, path) = (part_path(dir, sha), copy_path(dir, sha));
    let sha = *sha;
    off_shard(move || {
        let checked = std::fs::metadata(&part)
            .map_err(|e| e.to_string())
            .and_then(|m| match m.len() == total {
                true => ModelMap::open(&part).map_err(|e| e.to_string()),
                false => Err(format!("the copy has {} bytes of {total}", m.len())),
            })
            .and_then(|map| entry_of(map.bytes()));
        match checked {
            Ok(e) if e.sha256 == sha => {
                std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
                Ok(e)
            }
            other => {
                let _ = std::fs::remove_file(&part);
                other
            }
        }
    })
    .map_err(|e| e.to_string())?
}

/// What the keeper keeps of the node.
#[derive(Clone, Copy, Debug)]
pub struct Keep {
    /// The memory of models (`--embed-model-memory-bytes`).
    pub budget: u64,
    /// How long a load waits for its next portion.
    pub abandon: Duration,
}

/// A static model this process holds: the bytes of its file and where its tokenizer and table lie in them.
pub struct LoadedStatic {
    bytes: ModelBytes,
    model: StaticModelFile,
}

/// The static models this process holds, by the SHA-256 of their file. The keeper holds each one; a model it dropped
/// is gone from here when no query holds it any more.
static STATIC_MODELS: Mutex<BTreeMap<[u8; 32], Weak<LoadedStatic>>> = Mutex::new(BTreeMap::new());

impl LoadedStatic {
    /// Reads `bytes` as a static model whole and makes it findable by its SHA-256 while it lives.
    fn new(bytes: ModelBytes) -> Result<Arc<LoadedStatic>, String> {
        let model = StaticModelFile::read(bytes.bytes()).map_err(|e| e.to_string())?;
        let loaded = Arc::new(LoadedStatic { bytes, model });
        let mut all = STATIC_MODELS.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, w| w.strong_count() > 0);
        all.insert(*loaded.model.digest(), Arc::downgrade(&loaded));
        Ok(loaded)
    }

    /// A static model from the bytes of its file, kept in memory: what a node without a data directory holds, and
    /// what the tests load.
    ///
    /// # Errors
    ///
    /// The reason the file is not a static model.
    pub fn from_file(file: Vec<u8>) -> Result<Arc<LoadedStatic>, String> {
        LoadedStatic::new(ModelBytes::Heap(file))
    }

    /// What was read of the file.
    #[must_use]
    pub fn model(&self) -> &StaticModelFile {
        &self.model
    }

    /// The bytes of the file, which the views of [`LoadedStatic::model`] read.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        self.bytes.bytes()
    }

    /// The model as a query embeds with it, over the file's bytes.
    ///
    /// # Errors
    ///
    /// The reason a view of the file does not build, which a file read whole does not have.
    pub fn query_model(&self, kernel: RowSums) -> Result<StaticQueryModel<'_>, StaticFileError> {
        self.model.query_model(self.bytes.bytes(), kernel)
    }
}

/// The static model of the file of SHA-256 `sha`, if this process holds it.
#[must_use]
pub fn static_model(sha: &[u8; 32]) -> Option<Arc<LoadedStatic>> {
    STATIC_MODELS.lock().unwrap_or_else(PoisonError::into_inner).get(sha).and_then(Weak::upgrade)
}

/// A copy the node holds, alive while it is here: the model read from its bytes, static or prepared (`graph`).
struct Held {
    copy: ModelCopy,
    /// What it counts in the memory of models: the declared memory of a static model, the bytes of a prepared one.
    memory: u64,
    _static: Option<Arc<LoadedStatic>>,
    _graph: Option<Arc<PreparedGraph>>,
}

/// Starts the keeper of the node of `h` in the background of shard 0.
#[must_use]
pub fn spawn(h: NodeHandle, keep: Keep) -> Option<crate::client_tasks::Task> {
    let body = Box::new(move |stop: &crate::client_tasks::TaskStop| {
        let mut k = Keeper {
            dir: h.data_dir.clone(),
            backend: ServerBackend::new(h.clone(), u64::MAX - 26).cancelled_by(stop.flag()),
            h,
            keep,
            held: BTreeMap::new(),
            announced: None,
            failed: BTreeSet::new(),
            cleaned: false,
            next_sweep: Instant::now(),
        };
        while !stop.stopped() {
            k.pass();
            stop.pause(EVERY);
        }
    });
    crate::client_tasks::spawn_background(0, body)
}

struct Keeper {
    h: NodeHandle,
    dir: Option<PathBuf>,
    backend: ServerBackend,
    keep: Keep,
    held: BTreeMap<[u8; 32], Held>,
    announced: Option<(BTreeSet<ModelCopy>, u64)>,
    /// The models whose copy failed, said once in the log.
    failed: BTreeSet<[u8; 32]>,
    cleaned: bool,
    next_sweep: Instant,
}

impl Keeper {
    fn pass(&mut self) {
        let view = self.backend.embed_models();
        self.backend.end_operation();
        let Ok(view) = view else { return };
        let wanted: BTreeMap<[u8; 32], ModelEntry> = view
            .models
            .models
            .values()
            .filter(|e| e.source != ModelSource::Builtin && e.state != ModelState::Retiring)
            .map(|e| (e.sha256, e.clone()))
            .collect();
        self.held.retain(|sha, _| wanted.contains_key(sha));
        self.clean(&wanted, !self.cleaned);
        self.cleaned = true;
        for (sha, e) in &wanted {
            if self.held.contains_key(sha) {
                continue;
            }
            match self.make(e) {
                Ok(Some(held)) => {
                    self.failed.remove(sha);
                    self.held.insert(*sha, held);
                }
                Ok(None) => {}
                // Said once per model, not on every pass.
                Err(err) if self.failed.insert(*sha) => warn(
                    COPY_FAILED_ID,
                    "The copy of an embedding model was not made",
                    format!("{{\"model\":{:?},\"error\":{err:?}}}", e.name),
                ),
                Err(_) => {}
            }
        }
        self.announce();
        if Instant::now() >= self.next_sweep {
            let now = i64::try_from(self.backend.wall_ms()).unwrap_or(i64::MAX);
            let abandon = u64::try_from(self.keep.abandon.as_millis()).unwrap_or(u64::MAX);
            let _ = sweep(&mut self.backend, &self.h.sessions, now, abandon);
            self.backend.end_operation();
            self.next_sweep = Instant::now() + SWEEP_EVERY;
        }
    }

    /// The copies of the folder that belong to no loaded model go on every pass: a model that retired, even one that
    /// left the catalog between two passes. At the start the copies being written go too: a load writes its copy again
    /// from its first portion when its last one arrives.
    fn clean(&self, wanted: &BTreeMap<[u8; 32], ModelEntry>, start: bool) {
        let Some(dir) = self.dir.clone() else { return };
        let keep: BTreeSet<String> =
            wanted.keys().map(|s| format!("{}.{COPY_EXT}", hex(s))).collect();
        let _ = off_shard(move || {
            let Ok(entries) = std::fs::read_dir(dir.join(COPIES_DIR)) else { return };
            for f in entries.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                let copy = name.ends_with(&format!(".{COPY_EXT}"));
                if (copy || start) && !keep.contains(&name) {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        });
    }

    /// The copy of `e`: the file of the data directory if it matches, else made again from the system collection;
    /// `None` while the collection does not have every portion yet.
    fn make(&mut self, e: &ModelEntry) -> Result<Option<Held>, String> {
        let copy = ModelCopy { name: e.name.clone(), version: e.version, sha256: e.sha256 };
        let sha = e.sha256;
        let bytes = match self.dir.clone() {
            Some(dir) => {
                let path = copy_path(&dir, &sha);
                let p = path.clone();
                let found = off_shard(move || open_checked(&p, &sha)).map_err(|e| e.to_string())?;
                match found {
                    Ok(map) => ModelBytes::Map(map),
                    Err(_) => {
                        let part = part_path(&dir, &sha);
                        if !self.rebuild(&sha, |at, data| {
                            let (p, d) = (part.clone(), data.to_vec());
                            off_shard(move || write_at(&p, at, &d)).map_err(|e| e.to_string())?
                        })? {
                            return Ok(None);
                        }
                        let (from, to) = (part.clone(), path.clone());
                        let map = off_shard(move || {
                            std::fs::rename(&from, &to).map_err(|e| e.to_string())?;
                            open_checked(&to, &sha)
                        })
                        .map_err(|e| e.to_string())??;
                        ModelBytes::Map(map)
                    }
                }
            }
            None => {
                let mut heap = Vec::new();
                if !self.rebuild(&sha, |_, data| {
                    heap.extend_from_slice(data);
                    Ok(())
                })? {
                    return Ok(None);
                }
                let b = ModelBytes::Heap(heap);
                if !ModelFile::parse(b.bytes()).is_ok_and(|m| *m.digest() == sha) {
                    return Err("the system collection's portions do not make the file".to_owned());
                }
                b
            }
        };
        let bytes = pin(bytes, &e.name)?;
        let held = match e.level {
            // Read whole once, off the shard: the queries of every core then embed with it.
            ModelLevel::Static => {
                let loaded =
                    off_shard(move || LoadedStatic::new(bytes)).map_err(|e| e.to_string())??;
                Held { copy, memory: e.memory_bytes, _static: Some(loaded), _graph: None }
            }
            // Prepared once per process in the pool of blocking calls, before the copy is announced (FR-121).
            ModelLevel::Encoder | ModelLevel::Provider => {
                let cpu = crate::embed_prepare::node_cpu();
                let graph = off_shard(move || crate::embed_prepare::prepare(bytes, cpu))
                    .map_err(|e| e.to_string())??;
                Held { copy, memory: graph.prepared_bytes(), _static: None, _graph: Some(graph) }
            }
        };
        Ok(Some(held))
    }

    /// Reads the portions of the file `sha` from the system collection in order, up to the length its header gives,
    /// and hands each to `put`; `false` while one is missing.
    fn rebuild(
        &mut self,
        sha: &[u8; 32],
        mut put: impl FnMut(u64, &[u8]) -> Result<(), String>,
    ) -> Result<bool, String> {
        let shared = self.h.sessions.clone();
        let (mut at, mut head) = (0u64, Vec::with_capacity(HEADER_TOTAL.end));
        loop {
            let total = head
                .get(HEADER_TOTAL)
                .and_then(|b: &[u8]| b.try_into().ok())
                .map(u64::from_le_bytes);
            if total.is_some_and(|t| at >= t) {
                return Ok(true);
            }
            let portion = read_portion(&mut self.backend, &shared, sha, at);
            self.backend.end_operation();
            let Some(bytes) = portion.map_err(|e| e.errmsg)?.filter(|b| !b.is_empty()) else {
                return Ok(false);
            };
            let room = HEADER_TOTAL.end.saturating_sub(head.len()).min(bytes.len());
            head.extend_from_slice(&bytes[..room]);
            put(at, &bytes)?;
            at += bytes.len() as u64;
        }
    }

    /// Tells core 0 what it holds, when it changed.
    fn announce(&mut self) {
        let copies: BTreeSet<ModelCopy> = self.held.values().map(|h| h.copy.clone()).collect();
        let used: u64 = self.held.values().map(|h| h.memory).fold(0, u64::saturating_add);
        crate::embed_metrics::set_model_bytes(used);
        let now = (copies, self.keep.budget.saturating_sub(used));
        if self.announced.as_ref() == Some(&now) {
            return;
        }
        let Some(core0) = self.h.senders.first().map(teseladb_io::engine::CoreSenders::sender)
        else {
            return;
        };
        let (tx, rx) = teseladb_io::engine::answer::channel();
        let req = CatalogReq::EmbedCopies { copies: now.0.clone(), free: now.1 };
        if core0.send(CoreInput::App(NodeMsg::Catalog(req, tx))).is_err() {
            return;
        }
        if matches!(rx.recv_timeout(CORE_WAIT), Ok(CatalogAnswer::Done(_))) {
            self.announced = Some(now);
        }
    }
}

/// Maps the file at `path` and checks it whole against `sha`.
fn open_checked(path: &Path, sha: &[u8; 32]) -> Result<ModelMap, String> {
    let map = ModelMap::open(path).map_err(|e| e.to_string())?;
    match ModelFile::parse(map.bytes()) {
        Ok(m) if m.digest() == sha => Ok(map),
        Ok(_) => Err("the copy is of another file".to_owned()),
        Err(e) => Err(e.to_string()),
    }
}

/// Pages a mapped copy in and locks it in the pool of blocking calls, with a warning when the system refuses the lock.
fn pin(bytes: ModelBytes, name: &str) -> Result<ModelBytes, String> {
    let ModelBytes::Map(mut map) = bytes else { return Ok(bytes) };
    let (map, locked) = off_shard(move || {
        map.page_in();
        let locked = map.lock().map_err(|e| e.to_string());
        (map, locked)
    })
    .map_err(|e| e.to_string())?;
    if let Err(e) = locked {
        warn(
            MLOCK_REFUSED_ID,
            "The system did not lock the pages of an embedding model",
            format!("{{\"model\":{name:?},\"error\":{e:?}}}"),
        );
    }
    Ok(ModelBytes::Map(map))
}
