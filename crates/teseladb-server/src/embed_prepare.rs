//! The check and the preparation of a model of the executor `graph` in the node (026 FR-014, FR-120, FR-121,
//! `contracts/graph-runtime.md`, «Carga y preparación en el nodo»).
//!
//! - [`check`] is what `loadEmbeddingModel` runs on the whole file before the catalog entry exists: the load check of
//!   the graph against its descriptor and the preparation for the node's CPU within the bound the descriptor declares.
//!   A file that does not pass is refused with its reason.
//! - [`prepare`] is what the keeper of the copies runs before it announces a copy: the model prepared over the copy's
//!   bytes, once per process. The weights the kernels do not pack stay borrowed from the copy, whose pages the keeper
//!   locked; the weights the kernels packed and the constants copied from the file live on the heap, and are locked
//!   too, all counted in `--embed-model-memory-bytes`. The prepared model does not change after, and the inference
//!   threads share it ([`PreparedGraph`]).
//! - Both run in the pool of blocking calls (023 FR-029) and refuse to run on a reactor's thread, so a model that
//!   reaches `READY` was checked and prepared there.
//! - The node's CPU ([`node_cpu`]) picks the math kernels of each product; `/metrics` gives each prepared model's time
//!   of preparation and its bytes (`teseladb_embed_model_prepare_seconds`, `teseladb_embed_model_prepared_bytes`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Instant;

use teseladb_embed::encoder::graph_model::{GraphModel, graph_weights};
use teseladb_embed::encoder::input::TextTokenizer;
use teseladb_embed::encoder::job::Encoder;
use teseladb_embed::tokenizer::bpe::Merges;
use teseladb_embed::tokenizer::graph::{GraphTokenizer, file_merges};
use teseladb_embed::weights::model_file::ModelFile;
use teseladb_infer::exec::KernelRegistry;
use teseladb_infer::exec::Parallel;
use teseladb_infer::model::Weight;
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_sys::model_map::{LockedRanges, ModelMap};
use teseladb_sys::self_ref::{Chain, Family};

/// The bytes of a copy: a mapped file, or memory on a node without a data directory.
pub enum ModelBytes {
    /// The mapped copy of the data directory.
    Map(ModelMap),
    /// The file in memory.
    Heap(Vec<u8>),
    /// The file of a built-in model, in the binary's read-only pages.
    Static(&'static [u8]),
}

impl ModelBytes {
    /// The bytes of the file.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        match self {
            ModelBytes::Map(m) => m.bytes(),
            ModelBytes::Heap(v) => v,
            ModelBytes::Static(s) => s,
        }
    }
}

/// The model file read from the copy's bytes, with the weights of its graph borrowed from them and the merges of a BPE
/// tokenizer, read once.
struct FileWeights;

impl Family for FileWeights {
    type Of<'a> = (ModelFile<'a>, Vec<Weight<'a>>, Option<Merges>);
}

/// The model prepared over the file's weights, and the tokenizer the file carries.
struct Prepared;

impl Family for Prepared {
    type Of<'a> = (GraphModel<'a>, GraphTokenizer<'a>);
}

/// A model of the executor `graph` prepared for the node's CPU, once per process, with the copy it reads.
pub struct PreparedGraph {
    /// The lock of the memory of the model outside the copy, dropped before the model (fields drop in order).
    locked: Option<LockedRanges>,
    heap_bytes: u64,
    chain: Chain<ModelBytes, FileWeights, Prepared>,
    sha256: [u8; 32],
    name: String,
    prepared_bytes: u64,
    prepare_seconds: f64,
}

impl PreparedGraph {
    /// The SHA-256 of its file.
    #[must_use]
    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }

    /// The memory of the prepared model: the file's tensors that no kernel packs and the packed weights, what counts
    /// in `--embed-model-memory-bytes`.
    #[must_use]
    pub fn prepared_bytes(&self) -> u64 {
        self.prepared_bytes
    }

    /// The bytes of the prepared model outside the copy: the weights its kernels packed and the constants it copied.
    #[must_use]
    pub fn heap_bytes(&self) -> u64 {
        self.heap_bytes
    }

    /// Whether those bytes are locked in memory.
    #[must_use]
    pub fn heap_locked(&self) -> bool {
        self.locked.is_some()
    }

    /// How long its preparation took.
    #[must_use]
    pub fn prepare_seconds(&self) -> f64 {
        self.prepare_seconds
    }

    /// Runs `f` with the prepared model: an inference thread makes its executor from it.
    pub fn with_model<R>(&self, f: impl for<'q> FnOnce(&'q GraphModel<'q>) -> R) -> R {
        self.chain.with(|_, _, (model, _)| f(model))
    }

    /// Runs `f` with the tokenizer the model file carries (`contracts/model-catalog.md`, «Tensores de cada
    /// ejecutor»), built once with the model.
    pub fn with_tokenizer<R>(&self, f: impl for<'q> FnOnce(&'q GraphTokenizer<'q>) -> R) -> R {
        self.chain.with(|_, _, (_, tokenizer)| f(tokenizer))
    }

    /// Runs `f` with the model file and the prepared model: an inference thread reads the tokenizer from the first and
    /// makes its executor from the second.
    pub fn with_file_model<R>(
        &self,
        f: impl for<'q> FnOnce(&'q ModelFile<'q>, &'q GraphModel<'q>) -> R,
    ) -> R {
        self.chain.with(|_, (file, _, _), (model, _)| f(file, model))
    }
}

impl Drop for PreparedGraph {
    fn drop(&mut self) {
        crate::embed_metrics::forget_prepared(&self.name);
    }
}

/// The prepared models of this process, by the SHA-256 of their file. The keeper holds each one while the model is
/// loaded; a model it dropped is gone from here once no inference thread holds it.
static PREPARED: Mutex<BTreeMap<[u8; 32], Weak<PreparedGraph>>> = Mutex::new(BTreeMap::new());

/// What the node reads of its CPU at the start (026 FR-009).
#[derive(Clone, Debug)]
pub struct NodeCpu {
    /// The math kernels its models are prepared for.
    pub target: CpuTarget,
    /// The instructions of FR-009 it has.
    pub instructions: Vec<&'static str>,
    /// The size of its second-level cache, 0 when the system does not report it.
    pub l2_cache_size: usize,
}

impl NodeCpu {
    /// Reads this CPU: its instructions, the fastest math kernels it runs, and the size of its second-level cache as
    /// the original's `PosixEnv::GetL2CacheSize` reads it on Linux (`core/platform/posix/env.cc`, lines 308 to 328):
    /// the identification words of the CPU, which glibc's `sysconf(_SC_LEVEL2_CACHE_SIZE)` reads on x86, and when they
    /// give none the caches of the first core in sysfs.
    #[must_use]
    pub fn read() -> NodeCpu {
        use teseladb_infer_math::platform::cache::{SysfsCache, l2_cache_size, l2_from_sysfs};
        let l2_cache_size = match l2_cache_size() {
            0 => {
                let files = teseladb_sys::cpu::cache_files();
                let caches: Vec<SysfsCache<'_>> = files
                    .iter()
                    .map(|c| SysfsCache {
                        level: &c.level,
                        cache_type: &c.cache_type,
                        size: &c.size,
                    })
                    .collect();
                l2_from_sysfs(&caches)
            }
            identified => identified,
        };
        let target = teseladb_infer_ops::cpu::detected_cpu();
        NodeCpu { target, instructions: instructions_of(target), l2_cache_size }
    }
}

/// The name of AMX among the instructions the node announces.
const AMX: &str = "amx";

/// The instructions of FR-009 of this CPU: those the system reports, and AMX when the 8-bit kernel of `target` runs on
/// it, since only the math crate asks the system for its tiles.
fn instructions_of(target: CpuTarget) -> Vec<&'static str> {
    let mut have = teseladb_sys::cpu::instructions();
    if target.quant_kernel().contains(AMX) {
        have.push(AMX);
    }
    have
}

/// The CPU of the node, read once at the start.
static NODE_CPU: OnceLock<NodeCpu> = OnceLock::new();

/// Sets the CPU of the node; `false` when it was already set.
pub fn set_node_cpu(cpu: NodeCpu) -> bool {
    NODE_CPU.set(cpu).is_ok()
}

/// The CPU of the node: the one set at the start, or this CPU read now.
#[must_use]
pub fn node_machine() -> &'static NodeCpu {
    NODE_CPU.get_or_init(NodeCpu::read)
}

/// The math kernels the node prepares its models for.
#[must_use]
pub fn node_cpu() -> CpuTarget {
    node_machine().target
}

/// The encoder of `model` on an inference thread, whose jobs get the node's second-level cache (`Job::l2_cache_size`).
#[must_use]
pub fn encoder<'a, 'w>(
    model: &'a GraphModel<'w>,
    tokenizer: &'a dyn TextTokenizer,
    parallel: &'a dyn Parallel,
) -> Encoder<'a, 'w> {
    Encoder::new(model, tokenizer, parallel, node_machine().l2_cache_size)
}

/// The kernels of the binary.
fn registry() -> Result<&'static KernelRegistry, String> {
    static REGISTRY: OnceLock<Result<KernelRegistry, String>> = OnceLock::new();
    REGISTRY
        .get_or_init(|| teseladb_infer_ops::cpu_kernels().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(Clone::clone)
}

/// Fails on a reactor's thread: the check and the preparation of a model run in the pool of blocking calls.
fn off_the_reactors(what: &str) -> Result<(), String> {
    match teseladb_io::engine::wait::this_shard() {
        Some(shard) => {
            Err(format!("the {what} of a graph model ran on the reactor of shard {shard}"))
        }
        None => Ok(()),
    }
}

/// The model of `file` with the weights of its graph, prepared for `cpu`, and the tokenizer the file carries.
fn load<'a>(
    file: &'a (ModelFile<'a>, Vec<Weight<'a>>, Option<Merges>),
    cpu: CpuTarget,
) -> Result<(GraphModel<'a>, GraphTokenizer<'a>), String> {
    let model = GraphModel::load(&file.0, &file.1, registry()?, cpu).map_err(|e| e.to_string())?;
    let tokenizer = GraphTokenizer::of_file(&file.0, file.2.as_ref())
        .map_err(|e| format!("the tokenizer of the model file: {e}"))?;
    Ok((model, tokenizer))
}

fn read(bytes: &[u8]) -> Result<(ModelFile<'_>, Vec<Weight<'_>>, Option<Merges>), String> {
    let file = ModelFile::parse(bytes).map_err(|e| e.to_string())?;
    let weights = graph_weights(&file).map_err(|e| e.to_string())?;
    let merges = file_merges(&file).map_err(|e| format!("the tokenizer of the model file: {e}"))?;
    Ok((file, weights, merges))
}

/// Checks the whole model file `bytes` of the executor `graph` and prepares it for `cpu` (FR-120, FR-121): the bytes
/// it takes once prepared, within the bound of its descriptor. A file whose tokenizer the node cannot build is
/// refused too.
///
/// # Errors
///
/// Why the file is refused; also on a reactor's thread.
pub fn check(bytes: &[u8], cpu: CpuTarget) -> Result<u64, String> {
    off_the_reactors("check")?;
    let file = read(bytes)?;
    let (model, _) = load(&file, cpu)?;
    Ok(model.prepared().memory_bytes() as u64)
}

/// The prepared model of the copy `bytes` for `cpu`: the one this process holds for the same file, or a new one
/// (FR-121).
///
/// # Errors
///
/// Why the model is not prepared; also on a reactor's thread.
pub fn prepare(bytes: ModelBytes, cpu: CpuTarget) -> Result<Arc<PreparedGraph>, String> {
    off_the_reactors("preparation")?;
    let tail = bytes.bytes().len().checked_sub(32).ok_or("the file is too short")?;
    let sha256: [u8; 32] = bytes.bytes()[tail..].try_into().map_err(|_| "the file is too short")?;
    if let Some(held) = prepared(&sha256) {
        return Ok(held);
    }
    let began = Instant::now();
    let chain = Chain::<ModelBytes, FileWeights, Prepared>::new(
        bytes,
        |b| read(b.bytes()),
        |_, file| {
            if file.0.digest() == &sha256 {
                load(file, cpu)
            } else {
                Err("the file's digest is not its SHA-256".to_owned())
            }
        },
    )?;
    let (name, prepared_bytes) = chain.with(|_, (file, ..), (model, _)| {
        (file.descriptor().name.to_owned(), model.prepared().memory_bytes() as u64)
    });
    // The packed weights and the copied constants are locked as the keeper locks the copy's pages (FR-014, FR-121).
    let (locked, heap_bytes) = chain.with(|_, _, (model, _)| {
        let heap = model.prepared().heap_buffers();
        let bytes = heap.iter().map(|b| b.len() as u64).sum::<u64>();
        (teseladb_sys::model_map::lock_ranges(&heap), bytes)
    });
    let locked = match locked {
        Ok(l) => Some(l),
        Err(e) => {
            crate::embed_models::warn(
                crate::embed_models::MLOCK_REFUSED_ID,
                "The system did not lock the packed weights of an embedding model",
                format!(
                    "{{\"model\":{name:?},\"bytes\":{heap_bytes},\"error\":{:?}}}",
                    e.to_string()
                ),
            );
            None
        }
    };
    let prepare_seconds = began.elapsed().as_secs_f64();
    let mut all = PREPARED.lock().unwrap_or_else(PoisonError::into_inner);
    all.retain(|_, w| w.strong_count() > 0);
    // Another thread may have prepared the same file meanwhile: its model stays the only one.
    if let Some(held) = all.get(&sha256).and_then(Weak::upgrade) {
        return Ok(held);
    }
    let made = Arc::new(PreparedGraph {
        locked,
        heap_bytes,
        chain,
        sha256,
        name,
        prepared_bytes,
        prepare_seconds,
    });
    all.insert(sha256, Arc::downgrade(&made));
    crate::embed_metrics::set_prepared(&made.name, prepare_seconds, prepared_bytes);
    Ok(made)
}

/// The prepared model of the file of SHA-256 `sha`, if this process holds it.
#[must_use]
pub fn prepared(sha: &[u8; 32]) -> Option<Arc<PreparedGraph>> {
    PREPARED.lock().unwrap_or_else(PoisonError::into_inner).get(sha).and_then(Weak::upgrade)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_infer_math::platform::cache::{SysfsCache, l2_cache_size, l2_from_sysfs};

    use super::NodeCpu;

    /// 026 T314: the size of the second-level cache as the original's `GetL2CacheSize` reads it on Linux: the
    /// identification words of the CPU (glibc's `sysconf` on x86) and, when they give none, the caches of the first
    /// core in sysfs.
    #[test]
    fn the_node_reads_its_second_level_cache_as_the_original_does() {
        let dir = "/sys/devices/system/cpu/cpu0/cache";
        let read = |i: usize, f: &str| std::fs::read_to_string(format!("{dir}/index{i}/{f}"));
        let mut texts = Vec::new();
        for i in 0.. {
            let (Ok(level), Ok(kind), Ok(size)) =
                (read(i, "level"), read(i, "type"), read(i, "size"))
            else {
                break;
            };
            texts.push((level, kind, size));
        }
        let caches: Vec<SysfsCache<'_>> = texts
            .iter()
            .map(|(level, cache_type, size)| SysfsCache { level, cache_type, size })
            .collect();
        let expected = match l2_cache_size() {
            0 => l2_from_sysfs(&caches),
            identified => identified,
        };
        assert_eq!(NodeCpu::read().l2_cache_size, expected);
    }

    /// 026 T314 (FR-009): the instructions of the CPU and the math kernels picked with them.
    #[test]
    fn the_node_reads_the_instructions_of_its_cpu() {
        let cpu = NodeCpu::read();
        assert_eq!(cpu.target, teseladb_infer_ops::cpu::detected_cpu());
        let mut expected = teseladb_sys::cpu::instructions();
        if cpu.target.quant_kernel().contains("amx") {
            expected.push("amx");
        }
        assert_eq!(cpu.instructions, expected);
        #[cfg(target_arch = "aarch64")]
        assert!(cpu.instructions.contains(&"neon"), "{:?}", cpu.instructions);
    }
}
