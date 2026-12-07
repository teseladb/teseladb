// Origin: b66b3ae539fb05a2c3241fc07bf49555ccbb3580b2ced14487b767baa6945121
//! The graph, its nodes and attributes, and the graph section of the model file (026 FR-119, FR-120).
//!
//! - [`graph`], the graph with its values, weights and nodes in topological order, and its load from a model read by
//!   [`crate::onnx`]: Constant nodes turned into weights, nodes sorted, unused weights and values dropped.
//! - [`node`], a node: its operator, its values and its attributes.
//! - [`attribute`], an attribute's value, with a tensor kept in the node up to 1 MiB and in the table of tensors past
//!   it.
//! - [`check`], the checks of structure and of limits of `contracts/graph-runtime.md` that a graph passes at load.
//! - [`section`], the writing and the reading of the graph section of the model file.

pub mod attribute;
pub mod check;
pub mod constants;
pub mod function;
pub mod graph;
pub mod node;
pub mod section;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use std::fmt;

pub use attribute::{AttrValue, Attribute, TensorValue};
pub use constants::lift_constants;
pub use graph::{
    Graph, Initializer, Loaded, Model, Opset, Value, ValueType, Weight, from_onnx, load,
};
pub use node::Node;

use crate::onnx::OnnxError;
use crate::tensor::ShapeError;

/// A graph that the executor refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphError {
    /// The file of the format is refused.
    Onnx(OnnxError),
    /// Two nodes of a graph with the same name.
    DuplicateNodeName {
        /// The name.
        node: String,
    },
    /// A value written by two nodes, or by a node and as an input or a weight.
    ValueWrittenTwice {
        /// The value.
        value: String,
    },
    /// A node reads a value no input, weight or earlier node writes.
    ReadBeforeWritten {
        /// The node.
        node: String,
        /// The value.
        value: String,
    },
    /// An output of the graph that nothing writes.
    OutputNotWritten {
        /// The value.
        value: String,
    },
    /// An output of a subgraph that is a value of the graph around it.
    OuterScopeOutput {
        /// The value.
        value: String,
    },
    /// A subgraph without outputs.
    NoOutputs {
        /// The subgraph.
        graph: String,
    },
    /// A weight that is not an input of its graph, nor read or written by one of its nodes, nor a typed graph
    /// output, in a model of IR version 3 or older.
    InitializerNotInput {
        /// The weight.
        name: String,
    },
    /// A Constant node without its value.
    ConstantWithoutValue {
        /// The node.
        node: String,
    },
    /// A Constant node with other than one output.
    ConstantOutputs {
        /// The node.
        node: String,
        /// Its number of outputs.
        outputs: usize,
    },
    /// A Constant node with a value the executor does not take.
    UnsupportedConstant {
        /// The node.
        node: String,
        /// The kind of value.
        kind: &'static str,
    },
    /// An attribute without a value outside a function.
    AttributeWithoutValue {
        /// The node.
        node: String,
        /// The attribute.
        attribute: String,
    },
    /// A value or a weight of an element type the executor does not take.
    UnsupportedElementType {
        /// The value.
        value: String,
        /// Its code in the format.
        code: i32,
    },
    /// A shape the executor refuses.
    Shape {
        /// The value.
        value: String,
        /// Why.
        error: ShapeError,
    },
    /// An index of a value outside its graph.
    ValueOutOfRange {
        /// The graph.
        graph: String,
        /// The index.
        index: u32,
    },
    /// A weight whose index is outside the table of tensors of the file.
    WeightOutOfTable {
        /// The value of the weight.
        value: String,
        /// Its index.
        index: u32,
        /// Tensors of the file.
        count: usize,
    },
    /// More nodes than the limit, subgraphs included.
    TooManyNodes {
        /// The limit.
        limit: usize,
    },
    /// Subgraphs nested deeper than the limit.
    SubgraphTooDeep {
        /// The limit.
        limit: usize,
    },
    /// More weights than the limit.
    TooManyTensors {
        /// The limit.
        limit: usize,
    },
    /// A tensor kept in a node over the limit.
    AttributeTooLarge {
        /// The node.
        node: String,
        /// The attribute.
        attribute: String,
        /// Its bytes.
        len: usize,
    },
    /// A tensor kept in a node whose bytes do not match its type and dimensions.
    TensorLength {
        /// The node.
        node: String,
        /// The attribute.
        attribute: String,
    },
    /// A section over its limit.
    SectionTooLarge {
        /// Its length.
        len: usize,
        /// The limit.
        limit: usize,
    },
    /// A section cut short.
    SectionTruncated,
    /// Bytes after the end of the section.
    SectionTrailing {
        /// How many.
        len: usize,
    },
    /// A section of a version the executor does not read.
    SectionVersion {
        /// The version.
        version: u32,
    },
    /// A tag of the section that is not valid where it is.
    SectionTag {
        /// What the tag says.
        what: &'static str,
        /// The tag.
        tag: u8,
    },
    /// A name in the section that is not UTF-8.
    SectionUtf8,
    /// An attribute of a function of the model the executor cannot hold.
    UnsupportedFunctionAttribute {
        /// The function.
        function: String,
        /// The attribute.
        attribute: String,
        /// Why.
        reason: String,
    },
    /// A model written to a model file with its functions not expanded.
    FunctionsNotExpanded {
        /// How many functions the model still has.
        count: usize,
    },
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::Onnx(e) => write!(f, "{e}"),
            GraphError::DuplicateNodeName { node } => {
                write!(f, "two nodes with same node name ({node})")
            }
            GraphError::ValueWrittenTwice { value } => {
                write!(f, "Duplicate definition of value '{value}'")
            }
            GraphError::ReadBeforeWritten { node, value } => write!(
                f,
                "Invalid model. Node input '{value}' is not a graph input, initializer, or output of a previous \
                 node (node '{node}')."
            ),
            GraphError::OutputNotWritten { value } => {
                write!(f, "graph output '{value}' is not written")
            }
            GraphError::OuterScopeOutput { value } => {
                write!(
                    f,
                    "Subgraph output ({value}) is an outer scope value being returned directly."
                )
            }
            GraphError::NoOutputs { graph } => write!(f, "subgraph '{graph}' has no outputs"),
            GraphError::InitializerNotInput { name } => {
                write!(
                    f,
                    "initializer '{name}' has no value: in IR version 3 it must be a graph input, a node's input \
                     or output, or a typed graph output"
                )
            }
            GraphError::ConstantWithoutValue { node } => {
                write!(f, "Constant node '{node}' has no data attributes")
            }
            GraphError::ConstantOutputs { node, outputs } => {
                write!(f, "Constant node '{node}' has {outputs} outputs and should have 1")
            }
            GraphError::UnsupportedConstant { node, kind } => {
                write!(f, "Constant node '{node}' has a value of {kind}")
            }
            GraphError::AttributeWithoutValue { node, attribute } => {
                write!(f, "attribute '{attribute}' of node '{node}' has no value")
            }
            GraphError::UnsupportedElementType { value, code } => write!(
                f,
                "value '{value}' has element type {} ({code})",
                crate::tensor::dtype::format_type_name(*code)
            ),
            GraphError::Shape { value, error } => write!(f, "value '{value}': {error}"),
            GraphError::ValueOutOfRange { graph, index } => {
                write!(f, "value {index} outside graph '{graph}'")
            }
            GraphError::WeightOutOfTable { value, index, count } => {
                write!(f, "weight '{value}' is tensor {index} of a table of {count}")
            }
            GraphError::TooManyNodes { limit } => write!(f, "more than {limit} nodes"),
            GraphError::SubgraphTooDeep { limit } => {
                write!(f, "subgraphs nested deeper than {limit}")
            }
            GraphError::TooManyTensors { limit } => write!(f, "more than {limit} weights"),
            GraphError::AttributeTooLarge { node, attribute, len } => {
                write!(f, "attribute '{attribute}' of node '{node}' holds {len} bytes")
            }
            GraphError::TensorLength { node, attribute } => {
                write!(
                    f,
                    "tensor of attribute '{attribute}' of node '{node}' does not match its shape"
                )
            }
            GraphError::SectionTooLarge { len, limit } => {
                write!(f, "graph section of {len} bytes, over {limit}")
            }
            GraphError::SectionTruncated => f.write_str("the graph section is cut short"),
            GraphError::SectionTrailing { len } => write!(f, "{len} bytes after the graph section"),
            GraphError::SectionVersion { version } => {
                write!(f, "graph section of version {version}")
            }
            GraphError::SectionTag { what, tag } => write!(f, "{what} {tag} in the graph section"),
            GraphError::SectionUtf8 => f.write_str("a name of the graph section is not UTF-8"),
            GraphError::UnsupportedFunctionAttribute { function, attribute, reason } => {
                write!(f, "attribute '{attribute}' of function '{function}': {reason}")
            }
            GraphError::FunctionsNotExpanded { count } => {
                write!(f, "the model still has {count} functions; they are expanded before writing")
            }
        }
    }
}

impl std::error::Error for GraphError {}

impl From<OnnxError> for GraphError {
    fn from(e: OnnxError) -> GraphError {
        GraphError::Onnx(e)
    }
}
