//! The model of the `graph` executor (026 FR-016, FR-118, FR-120, `contracts/graph-runtime.md`, «Carga y preparación
//! en el nodo»): loaded from its model file, checked and prepared once, and lent to the embedding jobs.
//!
//! 1. The weights of the graph are the tensors `graph/0`, `graph/1`… of the file, in the order of their index, which
//!    the graph section refers to; they stay borrowed from the file's pages ([`graph_weights`]).
//! 2. The parameters of `architecture` give the token inputs, the output, the padding token, the operator set, the
//!    bound of memory and the activation of a cross encoder's score. The load check of `teseladb-infer` reads the graph section within its limits and checks the
//!    weights, each node against its operator, the inference redone over the whole graph, and the inputs and the
//!    output against the descriptor: the inputs it names, of `i64` or `i32` and rank 2, and the output of `f32` with
//!    the rank of the kind of output. A fixed last dimension of the output is then checked against the descriptor's
//!    dimensions (the vocabulary of a sparse model, 1 for a cross encoder).
//! 3. The model is prepared for the node's CPU with the kernels of the registry, the constants each kernel reads at
//!    creation, and the bound the descriptor declares: a model that takes more is refused.
//!
//! A descriptor whose operator set is later than the binary's does not get here: the reader of the model file refuses
//! it with the operators of the graph this node does not run ([`crate::executor`]). The prepared model does not change
//! after; the inference threads share it, each with its own [`SequentialExecutor`] over it.

use std::borrow::Cow;
use std::fmt;

use teseladb_infer::exec::{KernelRegistry, SequentialExecutor};
use teseladb_infer::model::Weight;
use teseladb_infer::model::check::GraphLimits;
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_infer::plan::prepare::{PrepareError, PreparedModel, prepare};
use teseladb_infer::plan::validate::{LoadError, ModelInterface, validate_model};
use teseladb_infer::tensor::{DataType, Dim};

use super::input::{GraphInput, Prefixes, TokenInput};
use crate::executor::{
    ACTIVATION_IDENTITY, ACTIVATION_SIGMOID, Executor, GRAPH_WEIGHT_PREFIX, PARAM_ATTENTION_MASK,
    PARAM_INPUT_IDS, PARAM_MEMORY_BYTES, PARAM_OPERATOR_SET, PARAM_OUTPUT, PARAM_PADDING_TOKEN,
    PARAM_SCORE_ACTIVATION, PARAM_SPARSE_ACTIVATION, PARAM_TOKEN_TYPE_IDS,
};
use crate::import::{ScoreActivation, SparseActivation};
use crate::weights::descriptor::{Descriptor, Kind, Pooling};
use crate::weights::format::DType;
use crate::weights::model_file::ModelFile;

/// Why a model file of the `graph` executor is not loaded.
#[derive(Clone, Debug, PartialEq)]
pub enum GraphModelError {
    /// The file is of another executor.
    NotGraph {
        /// Its executor.
        executor: &'static str,
    },
    /// The weights of the graph are not `graph/0` to `graph/<n - 1>`: the one of this index is missing.
    MissingWeight {
        /// The index.
        index: usize,
    },
    /// A parameter of `architecture` the load reads is missing or of another type.
    Parameter(&'static str),
    /// The load check refuses the file.
    Load(LoadError),
    /// The output has a fixed last dimension other than the descriptor's.
    OutputDimension {
        /// The output.
        output: String,
        /// Its last dimension.
        actual: usize,
        /// What the descriptor says.
        expected: usize,
    },
    /// The model cannot be prepared, or takes more memory than its bound.
    Prepare(PrepareError),
}

impl fmt::Display for GraphModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphModelError::NotGraph { executor } => {
                write!(f, "the model file is of executor '{executor}', not of the graph executor")
            }
            GraphModelError::MissingWeight { index } => {
                write!(f, "the model file has no weight {GRAPH_WEIGHT_PREFIX}{index} of its graph")
            }
            GraphModelError::Parameter(key) => {
                write!(f, "parameter {key} of the descriptor is missing or has a wrong type")
            }
            GraphModelError::Load(e) => write!(f, "{e}"),
            GraphModelError::OutputDimension { output, actual, expected } => write!(
                f,
                "output '{output}' has a last dimension of {actual} and the descriptor says {expected}"
            ),
            GraphModelError::Prepare(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GraphModelError {}

/// The element type of the graph of a type of the model file's table.
#[must_use]
pub fn data_type(t: DType) -> DataType {
    match t {
        DType::Bool => DataType::Bool,
        DType::I8 => DataType::I8,
        DType::U8 => DataType::U8,
        DType::I16 => DataType::I16,
        DType::U16 => DataType::U16,
        DType::I32 => DataType::I32,
        DType::U32 => DataType::U32,
        DType::I64 => DataType::I64,
        DType::U64 => DataType::U64,
        DType::F32 => DataType::F32,
        DType::F64 => DataType::F64,
    }
}

/// The weights of the graph of a model file, in the order of their index, borrowed from the file.
///
/// # Errors
///
/// [`GraphModelError::MissingWeight`] when the tensors named `graph/…` are not `graph/0` to `graph/<n - 1>`.
pub fn graph_weights<'f>(file: &ModelFile<'f>) -> Result<Vec<Weight<'f>>, GraphModelError> {
    let count = file.tensors().iter().filter(|t| t.name().starts_with(GRAPH_WEIGHT_PREFIX)).count();
    (0..count)
        .map(|index| {
            let name = format!("{GRAPH_WEIGHT_PREFIX}{index}");
            let t = file.tensor(&name).ok_or(GraphModelError::MissingWeight { index })?;
            let dims = t
                .shape()
                .dims()
                .iter()
                .map(|&d| usize::try_from(d).map_err(|_| GraphModelError::MissingWeight { index }))
                .collect::<Result<Vec<usize>, _>>()?;
            Ok(Weight { name, dtype: data_type(t.dtype()), dims, data: Cow::Borrowed(t.bytes()) })
        })
        .collect()
}

/// The ranks the output may have for a kind of output and its pooling (`contracts/encoder.md`, «Tipos de salida»).
#[must_use]
pub fn output_ranks(kind: Kind, pooling: Pooling) -> &'static [usize] {
    match (kind, pooling) {
        (Kind::Embedding, Pooling::None) | (Kind::CrossEncoder, _) => &[2],
        (Kind::Embedding | Kind::Sparse, _) => &[3],
    }
}

/// The names of `architecture` the load reads.
struct Architecture<'a> {
    input_ids: &'a str,
    attention_mask: &'a str,
    token_type_ids: Option<&'a str>,
    output: &'a str,
    padding_token: u32,
    operator_set: u32,
    memory_bytes: usize,
    score_activation: ScoreActivation,
}

impl<'a> Architecture<'a> {
    fn read(d: &Descriptor<'a>) -> Result<Architecture<'a>, GraphModelError> {
        let text =
            |key| d.parameter(key).and_then(|v| v.as_text()).ok_or(GraphModelError::Parameter(key));
        let uint =
            |key| d.parameter(key).and_then(|v| v.as_uint()).ok_or(GraphModelError::Parameter(key));
        let narrow = |key, v: u64| u32::try_from(v).map_err(|_| GraphModelError::Parameter(key));
        // The reader of the model file requires it of a cross encoder alone, with one of the two names.
        let score_activation = match d.kind {
            Kind::CrossEncoder => match text(PARAM_SCORE_ACTIVATION)? {
                ACTIVATION_IDENTITY => ScoreActivation::Identity,
                ACTIVATION_SIGMOID => ScoreActivation::Sigmoid,
                _ => return Err(GraphModelError::Parameter(PARAM_SCORE_ACTIVATION)),
            },
            Kind::Embedding | Kind::Sparse => ScoreActivation::Identity,
        };
        Ok(Architecture {
            score_activation,
            input_ids: text(PARAM_INPUT_IDS)?,
            attention_mask: text(PARAM_ATTENTION_MASK)?,
            token_type_ids: d.parameter(PARAM_TOKEN_TYPE_IDS).and_then(|v| v.as_text()),
            output: text(PARAM_OUTPUT)?,
            padding_token: narrow(PARAM_PADDING_TOKEN, uint(PARAM_PADDING_TOKEN)?)?,
            operator_set: narrow(PARAM_OPERATOR_SET, uint(PARAM_OPERATOR_SET)?)?,
            memory_bytes: usize::try_from(uint(PARAM_MEMORY_BYTES)?)
                .map_err(|_| GraphModelError::Parameter(PARAM_MEMORY_BYTES))?,
        })
    }

    /// What input `name` of the graph receives.
    fn role(&self, name: &str) -> Option<TokenInput> {
        if name == self.input_ids {
            Some(TokenInput::Ids)
        } else if name == self.attention_mask {
            Some(TokenInput::Mask)
        } else if Some(name) == self.token_type_ids {
            Some(TokenInput::TokenTypes)
        } else {
            None
        }
    }
}

/// A model of the `graph` executor, checked and prepared for the node's CPU.
#[derive(Debug)]
pub struct GraphModel<'w> {
    prepared: PreparedModel<'w>,
    inputs: Vec<GraphInput>,
    output: usize,
    kind: Kind,
    pooling: Pooling,
    normalize: bool,
    dimensions: u32,
    matryoshka: Vec<u32>,
    max_tokens: u32,
    padding_token: u32,
    prefixes: Prefixes<'w>,
    sparse_activation: SparseActivation,
    score_activation: ScoreActivation,
}

impl<'w> GraphModel<'w> {
    /// Checks the model file `file` with the weights of its graph ([`graph_weights`]) and prepares it for `cpu` with
    /// the kernels of `registry`.
    ///
    /// # Errors
    ///
    /// [`GraphModelError`] for the first check that fails, or a model that cannot be prepared within its bound.
    pub fn load(
        file: &ModelFile<'w>,
        weights: &'w [Weight<'w>],
        registry: &KernelRegistry,
        cpu: CpuTarget,
    ) -> Result<GraphModel<'w>, GraphModelError> {
        let executor = file.executor();
        if executor != Executor::Graph {
            return Err(GraphModelError::NotGraph { executor: executor.name() });
        }
        let d = file.descriptor();
        let arch = Architecture::read(d)?;
        let mut names = vec![arch.input_ids, arch.attention_mask];
        names.extend(arch.token_type_ids);
        let interface = ModelInterface {
            inputs: &names,
            output: arch.output,
            output_ranks: output_ranks(d.kind, d.pooling),
            operator_set: arch.operator_set,
        };
        let mut model = validate_model(file.graph(), weights, &interface, &GraphLimits::default())
            .map_err(GraphModelError::Load)?;
        let initialized: Vec<u32> = model.graph.initializers.iter().map(|i| i.value).collect();
        model.graph.inputs.retain(|v| !initialized.contains(v));
        let graph = &model.graph;
        let mut inputs = Vec::with_capacity(graph.inputs.len());
        for value in graph.inputs.iter().filter_map(|&v| graph.value(v)) {
            let unnamed =
                || GraphModelError::Load(LoadError::UnnamedInput { name: value.name.clone() });
            let role = arch.role(&value.name).ok_or_else(unnamed)?;
            let dtype = value.ty.as_ref().map(|t| t.dtype).ok_or_else(unnamed)?;
            inputs.push(GraphInput { role, dtype });
        }
        let output = graph
            .outputs
            .iter()
            .position(|&v| graph.value(v).is_some_and(|x| x.name == arch.output))
            .ok_or_else(|| {
                GraphModelError::Load(LoadError::MissingOutput { name: arch.output.to_string() })
            })?;
        check_output_dimension(d, graph, output, arch.output)?;
        // The reader of the model file checked that a sparse model names one of the activations.
        let sparse_activation = match d.kind {
            Kind::Sparse => d
                .parameter(PARAM_SPARSE_ACTIVATION)
                .and_then(|v| v.as_text())
                .and_then(SparseActivation::from_name)
                .ok_or(GraphModelError::Parameter(PARAM_SPARSE_ACTIVATION))?,
            Kind::Embedding | Kind::CrossEncoder => SparseActivation::Relu,
        };
        let prepared = prepare(model, weights, registry, cpu, arch.memory_bytes)
            .map_err(GraphModelError::Prepare)?;
        Ok(GraphModel {
            prepared,
            inputs,
            output,
            kind: d.kind,
            pooling: d.pooling,
            normalize: d.normalize,
            dimensions: d.dimensions,
            matryoshka: d.matryoshka_dimensions.clone(),
            max_tokens: d.max_tokens,
            padding_token: arch.padding_token,
            prefixes: Prefixes { query: d.query_prefix, document: d.document_prefix },
            sparse_activation,
            score_activation: arch.score_activation,
        })
    }

    /// The activation of a sparse model's output; `relu` for the other kinds, which do not read it.
    #[must_use]
    pub fn sparse_activation(&self) -> SparseActivation {
        self.sparse_activation
    }

    /// The prepared model.
    #[must_use]
    pub fn prepared(&self) -> &PreparedModel<'w> {
        &self.prepared
    }

    /// An executor of the prepared model, for one inference thread.
    #[must_use]
    pub fn executor(&self) -> SequentialExecutor<'_, 'w> {
        SequentialExecutor::new(&self.prepared)
    }

    /// The token inputs of the graph, in its order.
    #[must_use]
    pub fn inputs(&self) -> &[GraphInput] {
        &self.inputs
    }

    /// The position of the output that is read among the outputs of the graph.
    #[must_use]
    pub fn output(&self) -> usize {
        self.output
    }

    /// What the model produces.
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// How the vectors of the tokens become the vector of the text.
    #[must_use]
    pub fn pooling(&self) -> Pooling {
        self.pooling
    }

    /// Whether the vector is normalized.
    #[must_use]
    pub fn normalize(&self) -> bool {
        self.normalize
    }

    /// The dimensions of the output.
    #[must_use]
    pub fn dimensions(&self) -> u32 {
        self.dimensions
    }

    /// The Matryoshka dimensions a vector may be cut to.
    #[must_use]
    pub fn matryoshka_dimensions(&self) -> &[u32] {
        &self.matryoshka
    }

    /// The most tokens of a text, its special tokens included.
    #[must_use]
    pub fn max_tokens(&self) -> u32 {
        self.max_tokens
    }

    /// The token of the padding.
    #[must_use]
    pub fn padding_token(&self) -> u32 {
        self.padding_token
    }

    /// The prefixes of a query and of a document.
    #[must_use]
    pub fn prefixes(&self) -> Prefixes<'w> {
        self.prefixes
    }

    /// The activation of the score of a cross encoder; `identity` for the other kinds.
    #[must_use]
    pub fn score_activation(&self) -> ScoreActivation {
        self.score_activation
    }
}

/// A fixed last dimension of the output is the descriptor's: the dimensions of an embedding, the vocabulary of a
/// sparse model, 1 for a cross encoder.
fn check_output_dimension(
    d: &Descriptor<'_>,
    graph: &teseladb_infer::model::Graph,
    output: usize,
    name: &str,
) -> Result<(), GraphModelError> {
    let last = graph
        .outputs
        .get(output)
        .and_then(|&v| graph.value(v))
        .and_then(|v| v.ty.as_ref())
        .and_then(|t| t.shape.as_ref())
        .and_then(|s| s.dims().last().cloned());
    let expected = match d.kind {
        Kind::CrossEncoder => 1,
        Kind::Embedding | Kind::Sparse => d.dimensions as usize,
    };
    match last {
        Some(Dim::Value(actual)) if actual != expected => {
            Err(GraphModelError::OutputDimension { output: name.to_string(), actual, expected })
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod tests;
