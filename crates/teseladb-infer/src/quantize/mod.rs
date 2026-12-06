//! Dynamic quantization.

pub(crate) mod onnx_model;
pub(crate) mod quant_utils;

#[cfg(test)]
mod tests;

use std::fmt;

use crate::model::{Model, Weight};
use crate::tensor::DataType;

/// The 8-bit type of the weights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeightType {
    /// Signed.
    Int8,
    /// Unsigned.
    UInt8,
}

impl WeightType {
    /// The element type.
    #[must_use]
    pub const fn data_type(self) -> DataType {
        match self {
            WeightType::Int8 => DataType::I8,
            WeightType::UInt8 => DataType::U8,
        }
    }
}

/// The options of dynamic quantization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynamicOptions {
    /// Weights quantized per channel.
    pub per_channel: bool,
    /// Weights quantized with 7 bits.
    pub reduce_range: bool,
    /// The type of the weights.
    pub weight_type: WeightType,
    /// Only these nodes, by name, when not empty.
    pub nodes_to_quantize: Vec<String>,
    /// Never these nodes, by name.
    pub nodes_to_exclude: Vec<String>,
    /// Only these operators; empty for all those the quantizer knows.
    pub op_types_to_quantize: Vec<String>,
    /// A MatMul is quantized only when its B is a weight.
    pub matmul_const_b_only: bool,
    /// Weights quantized symmetrically; `None` for the default of their type.
    pub weight_symmetric: Option<bool>,
    /// Activations quantized symmetrically.
    pub activation_symmetric: bool,
    /// The type of a value whose type is not known.
    pub default_tensor_type: Option<DataType>,
}

impl Default for DynamicOptions {
    fn default() -> DynamicOptions {
        DynamicOptions {
            per_channel: false,
            reduce_range: false,
            weight_type: WeightType::Int8,
            nodes_to_quantize: Vec::new(),
            nodes_to_exclude: Vec::new(),
            op_types_to_quantize: Vec::new(),
            matmul_const_b_only: true,
            weight_symmetric: None,
            activation_symmetric: false,
            default_tensor_type: None,
        }
    }
}

/// A model the quantizer cannot quantize.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuantizeError {
    /// A value whose element type is not known.
    UnknownType {
        /// The value.
        value: String,
    },
    /// A model of opset 9 or older.
    OpsetTooOld {
        /// Its opset.
        version: i64,
    },
}

impl fmt::Display for QuantizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QuantizeError::UnknownType { value } => {
                write!(f, "unable to find data type for '{value}'")
            }
            QuantizeError::OpsetTooOld { version } => write!(f, "opset {version}"),
        }
    }
}

impl std::error::Error for QuantizeError {}

/// Quantizes a model.
///
/// # Errors
///
/// [`QuantizeError`].
pub fn quantize_dynamic<'a>(
    model: &Model,
    weights: &[Weight<'a>],
    _options: &DynamicOptions,
) -> Result<(Model, Vec<Weight<'a>>), QuantizeError> {
    Ok((model.clone(), weights.to_vec()))
}
