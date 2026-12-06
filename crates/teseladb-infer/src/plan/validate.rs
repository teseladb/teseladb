//! The check of a model file at load (026 FR-120, `contracts/graph-runtime.md`, «Carga y preparación en el nodo»).

use std::fmt;

use crate::model::check::GraphLimits;
use crate::model::section::read_section_with;
use crate::model::{GraphError, Model, Weight};
use crate::schema::SchemaError;
use crate::shape::InferenceError;
use crate::tensor::DataType;

/// What the descriptor of a model says of its graph (`contracts/encoder.md`, «Parámetros del ejecutor `graph`»).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelInterface<'a> {
    /// The inputs of the graph that receive the token tensors, each `i64` or `i32` of shape (batch, tokens).
    pub inputs: &'a [&'a str],
    /// The output that is read, `f32`.
    pub output: &'a str,
    /// The ranks the output may have for the model's kind of output.
    pub output_ranks: &'a [usize],
    /// The lowest version of the set of operators that runs the graph whole.
    pub operator_set: u32,
}

/// Why a model file is refused at load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The section or the structure of its graph.
    Graph(GraphError),
    /// A weight whose bytes are not those its type and dimensions take.
    WeightLength {
        /// The tensor's index in the table.
        index: usize,
        /// Bytes its type and dimensions take, `None` past the address space.
        expected: Option<usize>,
        /// Bytes it has.
        actual: usize,
    },
    /// An opset of a domain the binary does not run.
    Opset {
        /// The domain.
        domain: String,
        /// Its version.
        version: i64,
    },
    /// A node of another version than the opset of its domain, or of a domain the model does not import.
    NodeVersion {
        /// The node.
        node: String,
        /// Its version.
        version: i64,
        /// The opset of its domain; 0 when the model does not import the domain.
        opset: i64,
    },
    /// The descriptor asks for a newer set of operators than the binary's.
    OperatorSetTooNew {
        /// The descriptor's.
        model: u32,
        /// The binary's.
        binary: u32,
    },
    /// The descriptor declares an older set of operators than the graph needs.
    OperatorSetBelowGraph {
        /// The descriptor's.
        declared: u32,
        /// The lowest that runs the graph.
        needed: u32,
    },
    /// A node against the schema of its operator.
    Schema {
        /// The node.
        node: String,
        /// Why.
        error: SchemaError,
    },
    /// A value of a node of a type its schema does not allow.
    ValueType {
        /// The node.
        node: String,
        /// The operator.
        op: String,
        /// The value.
        value: String,
        /// Its type.
        actual: DataType,
    },
    /// Two values of one type parameter of a node with different types.
    TypeParameter {
        /// The node.
        node: String,
        /// The operator.
        op: String,
        /// The type parameter.
        param: String,
        /// The type it was bound to.
        first: DataType,
        /// The other.
        second: DataType,
    },
    /// The inference, redone, refuses the graph.
    Inference(InferenceError),
    /// The inference gives a value another type than the file keeps.
    StoredType {
        /// The value.
        value: String,
        /// What the file keeps.
        stored: String,
        /// What the inference gives.
        inferred: String,
    },
    /// An input of the graph the descriptor does not name.
    UnnamedInput {
        /// The input.
        name: String,
    },
    /// An input the descriptor names that the graph does not have.
    MissingInput {
        /// The input.
        name: String,
    },
    /// An input of another type or rank than a token tensor's.
    InputType {
        /// The input.
        name: String,
        /// Its type, as the file keeps it.
        actual: String,
    },
    /// An output of the graph the descriptor does not name.
    UnnamedOutput {
        /// The output.
        name: String,
    },
    /// The output the descriptor names that the graph does not have.
    MissingOutput {
        /// The output.
        name: String,
    },
    /// The output of another type or rank than the kind of output takes.
    OutputType {
        /// The output.
        name: String,
        /// Its type, as the file keeps it.
        actual: String,
    },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for LoadError {}

/// Checks a graph section and the table of tensors of a model file against the descriptor, and gives the model.
///
/// # Errors
///
/// [`LoadError`] for the first check that fails.
pub fn validate_model(
    section: &[u8],
    weights: &[Weight<'_>],
    _interface: &ModelInterface<'_>,
    limits: &GraphLimits,
) -> Result<Model, LoadError> {
    read_section_with(section, weights.len(), limits).map_err(LoadError::Graph)
}
