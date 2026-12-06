//! Why an import is refused (`contracts/onnx-import.md`, «Rechazos»): each case with what it names.

use std::fmt;

use teseladb_infer::model::GraphError;
use teseladb_infer::optimize::OptimizeError;
use teseladb_infer::plan::prepare::PrepareError;
use teseladb_infer::plan::validate::LoadError;
use teseladb_infer::quantize::QuantizeError;
use teseladb_infer::shape::InferenceError;
use teseladb_infer::shape::function::FunctionError;

use crate::convert::static_table::ConvertError;
use crate::convert::tokenizer::TokenizerJsonError;
use crate::static_model::file::StaticFileError;
use crate::weights::model_writer::WriteError;
use crate::weights::safetensors::SafetensorsError;

/// An import the importer refuses.
#[derive(Clone, Debug, PartialEq)]
pub enum ImportError {
    /// The file, its external data or the structure of its graph (step 1); the message names what fails.
    Read(GraphError),
    /// A node of a domain that is neither the standard one nor the original's own.
    UnsupportedDomain {
        /// The domain.
        domain: String,
        /// The node.
        node: String,
    },
    /// An operator, or a version of it, out of the executor's scope.
    OutOfScope {
        /// The domain.
        domain: String,
        /// The operator.
        op: String,
        /// The opset of its domain.
        version: i64,
        /// The node.
        node: String,
    },
    /// The expansion of a function.
    Function(FunctionError),
    /// A shape the inference cannot square; the message names the node.
    Inference(InferenceError),
    /// An optimizer.
    Optimize(OptimizeError),
    /// The dynamic quantization.
    Quantize(QuantizeError),
    /// An input of the graph the options do not name.
    UnnamedInput {
        /// The input.
        name: String,
    },
    /// An input the options name that the graph does not have.
    MissingInput {
        /// The input.
        name: String,
    },
    /// An input that is not a token tensor of `i64` or `i32` and rank 2.
    InputType {
        /// The input.
        name: String,
        /// Its type.
        actual: String,
    },
    /// The output the options name that the graph does not have.
    MissingOutput {
        /// The output.
        name: String,
    },
    /// The output with another type or shape than its kind of output takes.
    OutputShape {
        /// The output.
        name: String,
        /// Its type.
        actual: String,
        /// What its kind of output takes.
        expected: String,
    },
    /// A size over a limit of `contracts/graph-runtime.md` or `contracts/encoder.md`.
    Limit {
        /// What.
        what: &'static str,
        /// Its value.
        value: u64,
        /// The limit.
        limit: u64,
    },
    /// The preparation of the model for its memory bound: a node without a kernel for its types.
    Prepare(PrepareError),
    /// The run of step 9 on a text of the fixed set.
    SelfTest {
        /// The text.
        text: &'static str,
        /// What failed.
        reason: String,
    },
    /// The graph section.
    Section(GraphError),
    /// The model file.
    Write(WriteError),
    /// The strict check of load on the file written.
    Load(LoadError),
    /// The tokenizer's `tokenizer.json`: a component or a parameter the node does not run, named.
    Tokenizer(TokenizerJsonError),
    /// The `config.json` of a static model, with what fails.
    Config(String),
    /// The `model.safetensors` of a static model.
    Weights(SafetensorsError),
    /// The table of a static model.
    Table(ConvertError),
    /// What a static model cannot be: another kind or pooling, or parts that do not match one another.
    NotStatic(String),
    /// The check of the static model file written.
    StaticFile(StaticFileError),
    /// The query weight table of `--query-weights`, with what fails in it.
    QueryWeights {
        /// What fails.
        reason: String,
    },
    /// An option of a sparse model that is missing on one or given to another kind of output.
    SparseOption {
        /// The option.
        option: &'static str,
        /// What fails.
        reason: String,
    },
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::Read(e) => write!(f, "the model cannot be read: {e}"),
            ImportError::UnsupportedDomain { domain, node } => {
                write!(f, "node '{node}' is of domain '{domain}', which the executor does not run")
            }
            ImportError::OutOfScope { domain, op, version, node } => write!(
                f,
                "node '{node}': operator {domain}:{op} of opset {version} is out of the executor's scope"
            ),
            ImportError::Function(e) => write!(f, "function expansion: {e}"),
            ImportError::Inference(e) => write!(f, "shape inference: {e}"),
            ImportError::Optimize(e) => write!(f, "optimization: {e}"),
            ImportError::Quantize(e) => write!(f, "dynamic quantization: {e}"),
            ImportError::UnnamedInput { name } => {
                write!(f, "graph input '{name}' is not one the options name")
            }
            ImportError::MissingInput { name } => {
                write!(f, "input '{name}' of the options is not an input of the graph")
            }
            ImportError::InputType { name, actual } => {
                write!(f, "input '{name}' is {actual}, not a tensor of int64 or int32 of rank 2")
            }
            ImportError::MissingOutput { name } => {
                write!(f, "output '{name}' is not an output of the graph")
            }
            ImportError::OutputShape { name, actual, expected } => {
                write!(f, "output '{name}' is {actual}; its kind of output takes {expected}")
            }
            ImportError::Limit { what, value, limit } => {
                write!(f, "{what} is {value}, over the limit of {limit}")
            }
            ImportError::Prepare(e) => write!(f, "preparation: {e}"),
            ImportError::SelfTest { text, reason } => {
                write!(f, "the test run on the text {text:?} fails: {reason}")
            }
            ImportError::Section(e) => write!(f, "graph section: {e}"),
            ImportError::Write(e) => write!(f, "{e}"),
            ImportError::Load(e) => write!(f, "the model file fails its load check: {e}"),
            ImportError::Tokenizer(e) => write!(f, "{e}"),
            ImportError::Config(reason) => write!(f, "config.json: {reason}"),
            ImportError::Weights(e) => write!(f, "model.safetensors: {e}"),
            ImportError::Table(e) => write!(f, "model.safetensors: the table: {e}"),
            ImportError::NotStatic(reason) => write!(f, "static model: {reason}"),
            ImportError::StaticFile(e) => write!(f, "the static model file fails its check: {e}"),
            ImportError::QueryWeights { reason } => {
                write!(f, "the query weight table (--query-weights): {reason}")
            }
            ImportError::SparseOption { option, reason } => write!(f, "{option}: {reason}"),
        }
    }
}

impl std::error::Error for ImportError {}
