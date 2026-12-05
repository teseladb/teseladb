// Origin: 6f949e69a10197f352856b3568cdadddcf8c51ed8301db3e3beee193c4b16022
// Origin: 0f1c3487703fe7098d783c6493fbd712f354a1ee35de1a5f74fb19feffce81c3
//! Attributes of a node (026 FR-119), from the original's attribute helpers.
//!
//! An attribute has a name and a value of one of the format's types the executor takes. A tensor is kept in the node
//! up to [`MAX_INLINE_TENSOR_BYTES`]; a larger one goes to the table of tensors of the model file and the node keeps
//! its index (`contracts/graph-runtime.md`, «Límites»).

use super::graph::{Graph, ValueType};
use crate::tensor::DataType;

/// Largest tensor kept in a node; a larger one goes to the table of tensors.
pub const MAX_INLINE_TENSOR_BYTES: usize = 1 << 20;

/// A tensor value of an attribute.
#[derive(Clone, Debug, PartialEq)]
pub enum TensorValue {
    /// Kept in the node: its type, its dimensions and its elements little-endian.
    Inline {
        /// Element type.
        dtype: DataType,
        /// Dimensions.
        dims: Vec<usize>,
        /// Elements.
        data: Vec<u8>,
    },
    /// In the table of tensors of the model file, by index.
    Table(u32),
}

/// The value of an attribute.
#[derive(Clone, Debug, PartialEq)]
pub enum AttrValue {
    /// One float.
    Float(f32),
    /// One integer.
    Int(i64),
    /// One string of bytes.
    String(Vec<u8>),
    /// One tensor.
    Tensor(TensorValue),
    /// One graph.
    Graph(Graph),
    /// One type.
    Type(ValueType),
    /// Floats.
    Floats(Vec<f32>),
    /// Integers.
    Ints(Vec<i64>),
    /// Strings of bytes.
    Strings(Vec<Vec<u8>>),
    /// Tensors.
    Tensors(Vec<TensorValue>),
    /// Graphs.
    Graphs(Vec<Graph>),
    /// Types.
    Types(Vec<ValueType>),
}

/// An attribute of a node.
#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    /// Name.
    pub name: String,
    /// Value.
    pub value: AttrValue,
}

impl Attribute {
    /// The value as one float.
    #[must_use]
    pub fn as_float(&self) -> Option<f32> {
        match self.value {
            AttrValue::Float(v) => Some(v),
            _ => None,
        }
    }

    /// The value as one integer.
    #[must_use]
    pub fn as_int(&self) -> Option<i64> {
        match self.value {
            AttrValue::Int(v) => Some(v),
            _ => None,
        }
    }

    /// The value as integers.
    #[must_use]
    pub fn as_ints(&self) -> Option<&[i64]> {
        match &self.value {
            AttrValue::Ints(v) => Some(v),
            _ => None,
        }
    }

    /// The value as floats.
    #[must_use]
    pub fn as_floats(&self) -> Option<&[f32]> {
        match &self.value {
            AttrValue::Floats(v) => Some(v),
            _ => None,
        }
    }

    /// The value as a string of bytes.
    #[must_use]
    pub fn as_string(&self) -> Option<&[u8]> {
        match &self.value {
            AttrValue::String(v) => Some(v),
            _ => None,
        }
    }

    /// The tensors of the value: one, several or none.
    pub fn tensors(&self) -> impl Iterator<Item = &TensorValue> {
        let tensors: &[TensorValue] = match &self.value {
            AttrValue::Tensor(t) => std::slice::from_ref(t),
            AttrValue::Tensors(ts) => ts,
            _ => &[],
        };
        tensors.iter()
    }
}
