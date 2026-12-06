//! The importer's pipeline (`contracts/onnx-import.md`, «Pasos»); written with T300.

use teseladb_infer::exec::KernelRegistry;
use teseladb_infer::model::GraphError;
use teseladb_infer::onnx::ExternalFiles;

use super::{ImportError, ImportOptions, ImportTokenizer};
use crate::weights::format::DIGEST_LEN;

/// A step of the pipeline, in the order the importer runs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// 1, the reading.
    Read,
    /// 2, the check of the scope.
    Scope,
    /// 4, the conversion of the 16-bit floats.
    ConvertTypes,
    /// 3, the expansion of the functions.
    ExpandFunctions,
    /// 5, the inference of types and shapes.
    InferTypes,
    /// 6, the optimizers.
    Optimize,
    /// 7, the dynamic quantization.
    Quantize,
    /// 8, the inputs, the output and the descriptor's figures.
    Descriptor,
    /// 9, the run on the fixed set of texts.
    SelfTest,
    /// 10, the writing of the model file.
    Write,
}

/// An imported model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Imported {
    /// The model file.
    pub file: Vec<u8>,
    /// Its SHA-256, the last bytes of the file.
    pub sha256: [u8; DIGEST_LEN],
    /// The memory the descriptor declares: the bound of the prepared model.
    pub memory_bytes: u64,
    /// What the importer changed that whoever imports should know, in order.
    pub warnings: Vec<String>,
    /// The steps run, in order.
    pub steps: Vec<Step>,
}

/// Imports a model; written with T300.
///
/// # Errors
///
/// Every model, until T300.
pub fn import_onnx<'a>(
    _bytes: &'a [u8],
    _files: &dyn ExternalFiles<'a>,
    _tokenizer: &dyn ImportTokenizer,
    _options: &ImportOptions,
    _registry: &KernelRegistry,
) -> Result<Imported, ImportError> {
    Err(ImportError::Read(GraphError::SectionTruncated))
}
