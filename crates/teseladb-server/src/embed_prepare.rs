//! The check and the preparation of a model of the executor `graph` in the node (026 FR-014, FR-120, FR-121,
//! `contracts/graph-runtime.md`, «Carga y preparación en el nodo»). Red stub of T312.

use std::sync::Arc;

use teseladb_embed::encoder::graph_model::GraphModel;
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_sys::model_map::ModelMap;

/// The bytes of a copy: a mapped file, or memory on a node without a data directory.
pub enum ModelBytes {
    /// The mapped copy of the data directory.
    Map(ModelMap),
    /// The file in memory.
    Heap(Vec<u8>),
}

/// A model of the executor `graph` prepared for the node's CPU.
pub struct PreparedGraph {
    _bytes: ModelBytes,
}

impl PreparedGraph {
    /// The memory of the prepared model.
    #[must_use]
    pub fn prepared_bytes(&self) -> u64 {
        0
    }

    /// Runs `f` with the prepared model.
    pub fn with_model<R>(&self, _f: impl for<'q> FnOnce(&'q GraphModel<'q>) -> R) -> R {
        unreachable!("T313 prepares the model")
    }
}

/// Prepares the model of `bytes` for `cpu`.
///
/// # Errors
///
/// Why the model is not prepared.
pub fn prepare(_bytes: ModelBytes, _cpu: CpuTarget) -> Result<Arc<PreparedGraph>, String> {
    Err("T313 prepares the model".to_owned())
}

/// The prepared model of the file of SHA-256 `sha`, if this process holds it.
#[must_use]
pub fn prepared(_sha: &[u8; 32]) -> Option<Arc<PreparedGraph>> {
    None
}
