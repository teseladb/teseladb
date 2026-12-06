//! The inputs and the output of the graph against the kind of output, and the descriptor of the model file
//! (`contracts/onnx-import.md`, step 8; `contracts/encoder.md`, «Parámetros del ejecutor `graph`» and «Tipos de
//! salida»).
//!
//! Every input of the graph that is not a weight is a token input the options name, of `i64` or `i32` and rank 2
//! (batch, tokens), and the options name no input the graph lacks. The output is `f32` with the rank of its kind:
//! (batch, tokens, d) for an embedding with a pooling, (batch, d) for one without, (batch, 1) for a cross encoder and
//! (batch, tokens, vocabulary) for a sparse model. The descriptor carries in `architecture` the names of the inputs
//! and of the output, the padding token, the activation of a cross encoder, the lowest set of operators that runs the
//! graph and the bound of the memory of the prepared model. In the table of tensors the weights of the graph go first,
//! named `graph/<index>` in the order of the indices the graph section refers to, and the vocabulary last.

use teseladb_infer::model::{Graph, Value, ValueType, Weight};
use teseladb_infer::tensor::{DataType, Dim};

use super::SparseActivation;
use super::{
    DEFAULT_EMBEDDING_OUTPUTS, DEFAULT_LOGITS_OUTPUT, DEFAULT_TOKEN_TYPE_IDS, ImportError,
    ImportOptions, ImportTokenizer,
};
use crate::executor::{
    self, GRAPH_NAME, GRAPH_WEIGHT_PREFIX, PARAM_ATTENTION_MASK, PARAM_INPUT_IDS,
    PARAM_MEMORY_BYTES, PARAM_OPERATOR_SET, PARAM_OUTPUT, PARAM_PADDING_TOKEN,
    PARAM_SCORE_ACTIVATION, PARAM_SPARSE_ACTIVATION, PARAM_TOKEN_TYPE_IDS, TENSOR_VOCABULARY,
};
use crate::weights::descriptor::{Descriptor, Kind, Level, ParamValue, Parameter, Pooling};
use crate::weights::format::DType;
use crate::weights::model_writer::TensorData;

/// The rank of a token tensor: batch by tokens.
pub const TOKEN_RANK: usize = 2;

/// The names of the inputs and of the output the descriptor gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    /// The input of the token identifiers.
    pub input_ids: String,
    /// The input of the attention mask.
    pub attention_mask: String,
    /// The input of the token types, when the graph takes them.
    pub token_type_ids: Option<String>,
    /// The output that is read.
    pub output: String,
}

impl Interface {
    /// The names of the token inputs.
    #[must_use]
    pub fn inputs(&self) -> Vec<&str> {
        let mut out = vec![self.input_ids.as_str(), self.attention_mask.as_str()];
        out.extend(self.token_type_ids.as_deref());
        out
    }
}

fn value_names(graph: &Graph, ids: &[u32]) -> Vec<String> {
    ids.iter().filter_map(|&id| graph.value(id)).map(|v| v.name.clone()).collect()
}

/// The names the descriptor gives, from the options and, where they give none, from the names the exporters write.
///
/// # Errors
///
/// [`ImportError::MissingOutput`] when the graph has no output of the name the options give or of a default one.
pub fn interface(graph: &Graph, options: &ImportOptions) -> Result<Interface, ImportError> {
    let inputs = value_names(graph, &graph.inputs);
    let outputs = value_names(graph, &graph.outputs);
    let token_type_ids = options.token_type_ids.clone().or_else(|| {
        inputs
            .iter()
            .any(|n| n == DEFAULT_TOKEN_TYPE_IDS)
            .then(|| DEFAULT_TOKEN_TYPE_IDS.to_string())
    });
    let output = match (&options.output, options.kind) {
        (Some(name), _) => name.clone(),
        (None, Kind::Embedding) => DEFAULT_EMBEDDING_OUTPUTS
            .iter()
            .find(|n| outputs.iter().any(|o| o == *n))
            .unwrap_or(&DEFAULT_EMBEDDING_OUTPUTS[0])
            .to_string(),
        (None, Kind::CrossEncoder | Kind::Sparse) => DEFAULT_LOGITS_OUTPUT.to_string(),
    };
    if !outputs.contains(&output) {
        return Err(ImportError::MissingOutput { name: output });
    }
    Ok(Interface {
        input_ids: options.input_ids.clone(),
        attention_mask: options.attention_mask.clone(),
        token_type_ids,
        output,
    })
}

/// The rank of the output for the kind of output and the pooling.
#[must_use]
pub fn output_rank(options: &ImportOptions) -> usize {
    match (options.kind, options.pooling) {
        (Kind::Embedding, Pooling::None) | (Kind::CrossEncoder, _) => 2,
        (Kind::Embedding | Kind::Sparse, _) => 3,
    }
}

/// A type as a message gives it: `tensor(int64) of shape [batch, tokens]`.
#[must_use]
pub fn describe(ty: Option<&ValueType>) -> String {
    let Some(ty) = ty else { return "a value without a type".to_string() };
    let Some(shape) = &ty.shape else {
        return format!("{} of unknown shape", ty.dtype.type_string());
    };
    let dims: Vec<String> = shape
        .dims()
        .iter()
        .map(|d| match d {
            Dim::Value(v) => v.to_string(),
            Dim::Param(p) => p.clone(),
            Dim::Unknown => "?".to_string(),
        })
        .collect();
    format!("{} of shape [{}]", ty.dtype.type_string(), dims.join(", "))
}

/// Checks the inputs and the output of the main graph against the interface and the kind of output.
///
/// # Errors
///
/// The [`ImportError`] of the first input or output that does not fit, with its name.
pub fn check_interface(
    graph: &Graph,
    interface: &Interface,
    options: &ImportOptions,
) -> Result<(), ImportError> {
    let weight = |id: u32| graph.initializers.iter().any(|i| i.value == id);
    let inputs: Vec<&Value> =
        graph.inputs.iter().filter(|&&id| !weight(id)).filter_map(|&id| graph.value(id)).collect();
    let named = interface.inputs();
    for v in &inputs {
        if !named.contains(&v.name.as_str()) {
            return Err(ImportError::UnnamedInput { name: v.name.clone() });
        }
        let token = v.ty.as_ref().is_some_and(|t| {
            matches!(t.dtype, DataType::I64 | DataType::I32)
                && t.shape.as_ref().is_some_and(|s| s.rank() == TOKEN_RANK)
        });
        if !token {
            return Err(ImportError::InputType {
                name: v.name.clone(),
                actual: describe(v.ty.as_ref()),
            });
        }
    }
    if let Some(name) = named.iter().find(|n| !inputs.iter().any(|v| v.name == **n)) {
        return Err(ImportError::MissingInput { name: (*name).to_string() });
    }
    let output = graph
        .outputs
        .iter()
        .filter_map(|&id| graph.value(id))
        .find(|v| v.name == interface.output)
        .ok_or_else(|| ImportError::MissingOutput { name: interface.output.clone() })?;
    let rank = output_rank(options);
    let fits = output.ty.as_ref().is_some_and(|t| {
        t.dtype == DataType::F32
            && t.shape.as_ref().is_some_and(|s| {
                s.rank() == rank
                    && (options.kind != Kind::CrossEncoder
                        || matches!(s.dims()[1], Dim::Value(1) | Dim::Param(_) | Dim::Unknown))
            })
    });
    if !fits {
        return Err(ImportError::OutputShape {
            name: output.name.clone(),
            actual: describe(output.ty.as_ref()),
            expected: format!("a tensor of float of rank {rank}"),
        });
    }
    Ok(())
}

/// What the descriptor holds beside the options.
pub struct DescriptorParts<'a> {
    /// The names of the inputs and of the output.
    pub interface: &'a Interface,
    /// The tokenizer.
    pub tokenizer: &'a dyn ImportTokenizer,
    /// Dimensions of the output.
    pub dimensions: u32,
    /// Lowest set of operators that runs the graph.
    pub operator_set: u32,
    /// Bound of the memory of the prepared model.
    pub memory_bytes: u64,
    /// Origin of the model.
    pub origin: &'a str,
}

/// The descriptor of the model file.
#[must_use]
pub fn build_descriptor<'a>(options: &'a ImportOptions, p: &DescriptorParts<'a>) -> Descriptor<'a> {
    let text = |key, value: &'a str| Parameter { key, value: ParamValue::Text(value) };
    let uint = |key, value: u64| Parameter { key, value: ParamValue::UInt(value) };
    let mut architecture = vec![
        text(PARAM_INPUT_IDS, &p.interface.input_ids),
        text(PARAM_ATTENTION_MASK, &p.interface.attention_mask),
    ];
    if let Some(t) = &p.interface.token_type_ids {
        architecture.push(text(PARAM_TOKEN_TYPE_IDS, t));
    }
    architecture.push(text(PARAM_OUTPUT, &p.interface.output));
    architecture.push(uint(PARAM_PADDING_TOKEN, u64::from(p.tokenizer.padding_token())));
    if options.kind == Kind::CrossEncoder {
        architecture.push(text(PARAM_SCORE_ACTIVATION, options.score_activation.name()));
    }
    architecture.push(uint(PARAM_OPERATOR_SET, u64::from(p.operator_set)));
    architecture.push(uint(PARAM_MEMORY_BYTES, p.memory_bytes));
    if options.kind == Kind::Sparse {
        let activation = options.sparse_activation.unwrap_or(SparseActivation::Relu);
        architecture.push(text(PARAM_SPARSE_ACTIVATION, activation.name()));
    }
    architecture.extend(p.tokenizer.settings().parameters());
    Descriptor {
        name: &options.name,
        version: options.version,
        level: Level::Encoder,
        kind: options.kind,
        executor: GRAPH_NAME,
        architecture,
        dimensions: p.dimensions,
        matryoshka_dimensions: options.matryoshka_dimensions.clone(),
        tokenizer: p.tokenizer.kind(),
        tokenizer_version: p.tokenizer.version(),
        max_tokens: options.max_tokens,
        pooling: options.pooling,
        normalize: options.normalize,
        query_prefix: &options.query_prefix,
        document_prefix: &options.document_prefix,
        license: &options.license,
        origin: p.origin,
    }
}

/// The type of the table of the model file of an element type of the graph.
#[must_use]
pub fn dtype_of(t: DataType) -> DType {
    match t {
        DataType::Bool => DType::Bool,
        DataType::I8 => DType::I8,
        DataType::U8 => DType::U8,
        DataType::I16 => DType::I16,
        DataType::U16 => DType::U16,
        DataType::I32 => DType::I32,
        DataType::U32 => DType::U32,
        DataType::I64 => DType::I64,
        DataType::U64 => DType::U64,
        DataType::F32 => DType::F32,
        DataType::F64 => DType::F64,
    }
}

/// The names of the weights of the graph in the table: `graph/<index>`.
#[must_use]
pub fn weight_names(count: usize) -> Vec<String> {
    (0..count).map(|i| format!("{GRAPH_WEIGHT_PREFIX}{i}")).collect()
}

/// The shapes of the weights in the table.
#[must_use]
pub fn weight_shapes(weights: &[Weight<'_>]) -> Vec<Vec<u64>> {
    weights.iter().map(|w| w.dims.iter().map(|&d| d as u64).collect()).collect()
}

/// The tensors of the model file: the weights of the graph in the order of their index, the tensors of the
/// tokenizer beside the vocabulary, then the vocabulary.
#[must_use]
pub fn tensors<'t>(
    weights: &'t [Weight<'_>],
    names: &'t [String],
    shapes: &'t [Vec<u64>],
    tokenizer: Vec<TensorData<'t>>,
    vocabulary: &'t [u8],
    vocabulary_shape: &'t [u64],
) -> Vec<TensorData<'t>> {
    let mut out: Vec<TensorData<'t>> = weights
        .iter()
        .zip(names)
        .zip(shapes)
        .map(|((w, name), shape)| TensorData {
            name,
            dtype: dtype_of(w.dtype),
            shape,
            bytes: &w.data,
        })
        .collect();
    out.extend(tokenizer);
    out.push(TensorData {
        name: TENSOR_VOCABULARY,
        dtype: DType::U8,
        shape: vocabulary_shape,
        bytes: vocabulary,
    });
    out
}

/// The most tokens a model of the executor takes.
pub const MAX_TOKENS: u32 = executor::GRAPH_MAX_TOKENS;
