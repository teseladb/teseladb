//! What a sparse model carries beside its graph (`contracts/onnx-import.md`, `--query-weights` and
//! `--sparse-activation`; `contracts/encoder.md`, «Tipos de salida»; `contracts/embed-index.md`, operator `sparse`).
//!
//! - The query weight table, from the original's static query module (`model.safetensors` with `weight`, one finite
//!   value per token of the vocabulary, in float32, float16 or bfloat16): the model file carries it in float32 as
//!   `query_weights`, and the operator `sparse` of `$search` reads each query token's weight from it without running a
//!   model.
//! - The activation of the document side's output, as the original's pooling module names it: `relu` gives
//!   `log(1 + ReLU(x))` and `log1p_relu` gives `log(1 + log(1 + ReLU(x)))`.

use super::ImportError;
use super::halfs::{bf16_to_f32, f16_to_f32};
use crate::executor::{SPARSE_LOG1P_RELU, SPARSE_RELU};
use crate::weights::safetensors::{SafeDType, SafeTensors};

/// The tensor of the query module's `model.safetensors` with the weights.
pub const QUERY_WEIGHT_TENSOR: &str = "weight";
/// The option of the query weight table, as a refusal names it.
pub const QUERY_WEIGHTS_OPTION: &str = "--query-weights";
/// The option of the activation, as a refusal names it.
pub const SPARSE_ACTIVATION_OPTION: &str = "--sparse-activation";

/// The activation of a sparse model's output before the maximum over the tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SparseActivation {
    /// `log(1 + ReLU(x))`, the original's `relu`.
    Relu,
    /// `log(1 + log(1 + ReLU(x)))`, the original's `log1p_relu`.
    Log1pRelu,
}

impl SparseActivation {
    /// The two activations.
    pub const ALL: [SparseActivation; 2] = [SparseActivation::Relu, SparseActivation::Log1pRelu];

    /// Its name in the descriptor and on the command line, the original's.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SparseActivation::Relu => SPARSE_RELU,
            SparseActivation::Log1pRelu => SPARSE_LOG1P_RELU,
        }
    }

    /// The activation of a name.
    #[must_use]
    pub fn from_name(name: &str) -> Option<SparseActivation> {
        SparseActivation::ALL.into_iter().find(|a| a.name() == name)
    }

    /// The weight of a logit.
    #[must_use]
    pub fn apply(self, x: f32) -> f32 {
        let once = x.max(0.0).ln_1p();
        match self {
            SparseActivation::Relu => once,
            SparseActivation::Log1pRelu => once.ln_1p(),
        }
    }
}

/// The query weight table of `weights`, the query module's `model.safetensors`, as float32 in little-endian. The
/// importer checks that it has one weight per term of the graph's output.
///
/// # Errors
///
/// [`ImportError::QueryWeights`] for a file that is not safetensors, without `weight`, of another type or of
/// another rank than 1, or with a value that is not finite.
pub fn read_query_weights(weights: &[u8]) -> Result<Vec<u8>, ImportError> {
    let refused = |reason: String| ImportError::QueryWeights { reason };
    let tensors = SafeTensors::parse(weights).map_err(|e| refused(e.to_string()))?;
    let tensor = tensors
        .tensor(QUERY_WEIGHT_TENSOR)
        .ok_or_else(|| refused(format!("the table has no tensor {QUERY_WEIGHT_TENSOR}")))?;
    let dims = tensor.shape().dims();
    if dims.len() != 1 {
        return Err(refused(format!(
            "{QUERY_WEIGHT_TENSOR} has shape {dims:?}, not one weight per token"
        )));
    }
    let bytes = tensor.bytes();
    let halves = || bytes.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b));
    let values: Vec<f32> = match tensor.dtype() {
        SafeDType::F32 => bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect(),
        SafeDType::F16 => halves().map(f16_to_f32).collect(),
        SafeDType::BF16 => halves().map(bf16_to_f32).collect(),
        other => {
            return Err(refused(format!(
                "{QUERY_WEIGHT_TENSOR} is {}, not a float of 32 or 16 bits",
                other.name()
            )));
        }
    };
    if let Some(i) = values.iter().position(|v| !v.is_finite()) {
        return Err(refused(format!("weight {i} is not a finite number")));
    }
    Ok(values.iter().flat_map(|v| v.to_le_bytes()).collect())
}
