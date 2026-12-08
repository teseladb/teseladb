// Origin: 332412d484f1b159f9e2019083e447f6348f344ac11b0129785e019699b8b24c
//! The check of a model file at load (026 FR-120, `contracts/graph-runtime.md`, «Carga y preparación en el nodo»).
//!
//! A model file is untrusted input, also when the importer wrote it. [`validate_model`] checks it in the contract's
//! order and refuses it whole, with its reason, at the first check that fails:
//!
//! 1. The structure: the graph section read within its limits ([`read_section_with`], which takes no length before it
//!    has its bytes and passes the graph through the checks of structure), and each tensor of the table with the bytes
//!    its type and dimensions take, worked out with checked products.
//! 2. Each node against its operator: the model's opsets are ones the binary runs, each node is of the opset of its
//!    domain, its schema is found and takes it (number of inputs and outputs, attributes, as the format's checker),
//!    and the types the file keeps for its values are among those of their formal parameters, a type parameter bound
//!    to one type, as the original's graph resolution checks them (`Graph::InferAndVerifyTypeMatch`). The set of
//!    operators the descriptor declares is the binary's or older, and not older than the graph needs.
//! 3. The inference of types and shapes redone over the whole graph, from the types the file keeps: it must accept
//!    them and add nothing to them. The fixed dimensions of each value take no more bytes than one allocation can.
//! 4. The inputs and the output against the descriptor: every input of the graph is a token input the descriptor
//!    names, of `i64` or `i32` and rank 2; the only output is the one it names, of `f32` and a rank of its kind of
//!    output.

use std::fmt;

use crate::model::check::GraphLimits;
use crate::model::section::read_section_with;
use crate::model::{Graph, GraphError, Model, Node, Value, ValueType, Weight};
use crate::onnx::normalize_domain;
use crate::schema::{
    FormalOption, OPERATOR_SET_VERSION, OpSchema, SchemaError, domain_range, min_operator_set,
    resolve,
};
use crate::shape::{InferenceError, infer_model};
use crate::tensor::{DataType, Dim};

/// The rank of a token tensor: batch by tokens.
const TOKEN_RANK: usize = 2;

/// The most bytes one allocation can take.
const MOST_VALUE_BYTES: usize = isize::MAX as usize;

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
    /// A node with an absent input in the variadic list of its operator, which no kernel reads: the original's checker
    /// lets it through and its kernels then read a null input.
    AbsentVariadicInput {
        /// The node.
        node: String,
        /// The position of the absent input.
        index: usize,
    },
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
    /// A value whose fixed dimensions take more bytes than the address space holds.
    ValueBytes {
        /// The value.
        value: String,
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
        match self {
            LoadError::Graph(e) => write!(f, "{e}"),
            LoadError::AbsentVariadicInput { node, index } => write!(
                f,
                "node '{node}': input {index} is absent from the list of inputs of its operator"
            ),
            LoadError::WeightLength { index, expected: Some(expected), actual } => write!(
                f,
                "tensor {index} of the table has {actual} bytes where its type and dimensions take {expected}"
            ),
            LoadError::WeightLength { index, expected: None, actual } => write!(
                f,
                "tensor {index} of the table has {actual} bytes and dimensions past the address space"
            ),
            LoadError::Opset { domain, version } => {
                write!(f, "opset {version} of domain '{domain}' is not one this binary runs")
            }
            LoadError::NodeVersion { node, version, opset } => write!(
                f,
                "node '{node}' is of version {version} and the model imports its domain at opset {opset}"
            ),
            LoadError::OperatorSetTooNew { model, binary } => write!(
                f,
                "the model needs set of operators {model} and this binary runs set {binary}"
            ),
            LoadError::OperatorSetBelowGraph { declared, needed } => write!(
                f,
                "the descriptor declares set of operators {declared} and the graph needs set {needed}"
            ),
            LoadError::Schema { node, error } => write!(f, "node '{node}': {error}"),
            LoadError::ValueType { node, op, value, actual } => write!(
                f,
                "Type Error: Type '{}' of parameter ({value}) of operator ({op}) in node ({node}) is invalid.",
                actual.type_string()
            ),
            LoadError::TypeParameter { node, op, param, first, second } => write!(
                f,
                "Type Error: Type parameter ({param}) of Optype ({op}) bound to different types ({} and {} in \
                 node ({node}).",
                first.type_string(),
                second.type_string()
            ),
            LoadError::Inference(e) => write!(f, "{e}"),
            LoadError::StoredType { value, stored, inferred } => {
                write!(f, "value '{value}' is kept as {stored} and the inference gives {inferred}")
            }
            LoadError::ValueBytes { value } => {
                write!(f, "value '{value}' has fixed dimensions whose bytes pass the address space")
            }
            LoadError::UnnamedInput { name } => {
                write!(f, "graph input '{name}' is not one the descriptor names")
            }
            LoadError::MissingInput { name } => {
                write!(f, "input '{name}' of the descriptor is not an input of the graph")
            }
            LoadError::InputType { name, actual } => write!(
                f,
                "input '{name}' is {actual}, not a tensor of int64 or int32 of rank {TOKEN_RANK}"
            ),
            LoadError::UnnamedOutput { name } => {
                write!(f, "graph output '{name}' is not the output the descriptor names")
            }
            LoadError::MissingOutput { name } => {
                write!(f, "output '{name}' of the descriptor is not an output of the graph")
            }
            LoadError::OutputType { name, actual } => write!(
                f,
                "output '{name}' is {actual}, not a tensor of float of a rank of its kind of output"
            ),
        }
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
    interface: &ModelInterface<'_>,
    limits: &GraphLimits,
) -> Result<Model, LoadError> {
    let model = read_section_with(section, weights.len(), limits).map_err(LoadError::Graph)?;
    check_weights(weights)?;
    check_operators(&model, interface)?;
    check_nodes(&model, &model.graph)?;
    let inferred = infer_model(&model, weights).map_err(LoadError::Inference)?;
    check_stored_types(&model.graph, &inferred.graph)?;
    check_value_bytes(&model.graph)?;
    check_interface(&model.graph, interface)?;
    Ok(model)
}

/// Each value of each graph has fixed dimensions whose bytes fit in the address space. A kept shape may fix a
/// dimension the inference names, and the inference keeps the fixed one; a value whose fixed sizes alone pass the
/// largest allocation would fail the plan of memory of every run.
fn check_value_bytes(graph: &Graph) -> Result<(), LoadError> {
    for v in &graph.values {
        let Some(ValueType { dtype, shape: Some(shape) }) = &v.ty else { continue };
        let fixed = shape.dims().iter().try_fold(dtype.size(), |acc, d| match d {
            Dim::Value(size) => acc.checked_mul(*size),
            Dim::Param(_) | Dim::Unknown => Some(acc),
        });
        if fixed.is_none_or(|bytes| bytes > MOST_VALUE_BYTES) {
            return Err(LoadError::ValueBytes { value: v.name.clone() });
        }
    }
    for node in &graph.nodes {
        for sub in node.subgraphs() {
            check_value_bytes(sub)?;
        }
    }
    Ok(())
}

/// Each tensor of the table has the bytes its type and dimensions take.
fn check_weights(weights: &[Weight<'_>]) -> Result<(), LoadError> {
    for (index, w) in weights.iter().enumerate() {
        let expected = w.dims.iter().try_fold(w.dtype.size(), |acc, &d| acc.checked_mul(d));
        if expected != Some(w.data.len()) {
            return Err(LoadError::WeightLength { index, expected, actual: w.data.len() });
        }
    }
    Ok(())
}

/// The model's opsets are ones the binary runs, and the descriptor's set of operators is the binary's or older and
/// not older than the graph needs.
fn check_operators(model: &Model, interface: &ModelInterface<'_>) -> Result<(), LoadError> {
    for o in &model.opsets {
        let runs = domain_range(&o.domain).is_some_and(|r| (r.min..=r.max).contains(&o.version));
        if !runs {
            return Err(LoadError::Opset { domain: o.domain.clone(), version: o.version });
        }
    }
    if interface.operator_set > OPERATOR_SET_VERSION {
        return Err(LoadError::OperatorSetTooNew {
            model: interface.operator_set,
            binary: OPERATOR_SET_VERSION,
        });
    }
    // An operator out of scope is the node's own refusal, with its name, in the check of the nodes.
    if let Ok(needed) = min_operator_set(model)
        && interface.operator_set < needed
    {
        return Err(LoadError::OperatorSetBelowGraph { declared: interface.operator_set, needed });
    }
    Ok(())
}

/// Each node of a graph and of its subgraphs against the schema of its operator.
fn check_nodes(model: &Model, graph: &Graph) -> Result<(), LoadError> {
    for node in &graph.nodes {
        let domain = normalize_domain(&node.domain);
        let opset = model
            .opsets
            .iter()
            .find(|o| normalize_domain(&o.domain) == domain)
            .map_or(0, |o| o.version);
        if node.version != opset {
            return Err(LoadError::NodeVersion {
                node: node.label().to_string(),
                version: node.version,
                opset,
            });
        }
        let schema_error = |error| LoadError::Schema { node: node.label().to_string(), error };
        let schema = resolve(node).map_err(schema_error)?.schema;
        schema.verify(node).map_err(schema_error)?;
        check_variadic_inputs(node, schema)?;
        check_value_types(graph, node, schema)?;
        for sub in node.subgraphs() {
            check_nodes(model, sub)?;
        }
    }
    Ok(())
}

/// Refuses a node with an absent input among those of its operator's variadic formal input (026 FR-113): the
/// original's checker stops at the variadic list and lets an absent input through, and the kernels read every input
/// of the list.
fn check_variadic_inputs(node: &Node, schema: &OpSchema) -> Result<(), LoadError> {
    let Some(variadic) = schema.inputs.iter().position(|p| p.option == FormalOption::Variadic)
    else {
        return Ok(());
    };
    match node.inputs.iter().skip(variadic).position(Option::is_none) {
        Some(offset) => Err(LoadError::AbsentVariadicInput {
            node: node.label().to_string(),
            index: variadic + offset,
        }),
        None => Ok(()),
    }
}

/// The types the file keeps for a node's values against its formal parameters, as the original's graph resolution
/// checks its inputs: each type among the parameter's, and the values of one homogeneous type parameter of one type.
/// A value without a kept type (one of a graph around a subgraph) is not checked.
fn check_value_types(graph: &Graph, node: &Node, schema: &OpSchema) -> Result<(), LoadError> {
    let mut bound: Vec<(&str, DataType)> = Vec::new();
    let sides = [(&node.inputs, schema.inputs), (&node.outputs, schema.outputs)];
    for (values, formal) in sides {
        // The values past the parameters are those of the last, variadic one (the count was checked first).
        let params = formal.iter().chain(formal.last().into_iter().cycle());
        for (id, param) in values.iter().zip(params) {
            let Some(value) = id.and_then(|id| graph.value(id)) else { continue };
            let Some(ty) = &value.ty else { continue };
            let allowed = schema.allowed_types(param);
            if !allowed.iter().any(|t| DataType::from_type_string(t) == Some(ty.dtype)) {
                return Err(LoadError::ValueType {
                    node: node.label().to_string(),
                    op: node.op_type.clone(),
                    value: value.name.clone(),
                    actual: ty.dtype,
                });
            }
            if !param.homogeneous {
                continue;
            }
            match bound.iter().find(|(p, _)| *p == param.type_str) {
                Some(&(_, first)) if first != ty.dtype => {
                    return Err(LoadError::TypeParameter {
                        node: node.label().to_string(),
                        op: node.op_type.clone(),
                        param: param.type_str.to_string(),
                        first,
                        second: ty.dtype,
                    });
                }
                Some(_) => {}
                None => bound.push((param.type_str, ty.dtype)),
            }
        }
    }
    Ok(())
}

/// The inference redone gives each value of each graph the type the file keeps for it.
fn check_stored_types(stored: &Graph, inferred: &Graph) -> Result<(), LoadError> {
    for (s, i) in stored.values.iter().zip(&inferred.values) {
        if s.ty != i.ty {
            return Err(LoadError::StoredType {
                value: s.name.clone(),
                stored: describe(s.ty.as_ref()),
                inferred: describe(i.ty.as_ref()),
            });
        }
    }
    for (s, i) in stored.nodes.iter().zip(&inferred.nodes) {
        for (sg, ig) in s.subgraphs().zip(i.subgraphs()) {
            check_stored_types(sg, ig)?;
        }
    }
    Ok(())
}

/// The inputs and the output of the main graph against the descriptor.
fn check_interface(graph: &Graph, interface: &ModelInterface<'_>) -> Result<(), LoadError> {
    let weight = |id: u32| graph.initializers.iter().any(|i| i.value == id);
    let inputs: Vec<&Value> =
        graph.inputs.iter().filter(|&&id| !weight(id)).filter_map(|&id| graph.value(id)).collect();
    for v in &inputs {
        if !interface.inputs.contains(&v.name.as_str()) {
            return Err(LoadError::UnnamedInput { name: v.name.clone() });
        }
        let token = v.ty.as_ref().is_some_and(|t| {
            matches!(t.dtype, DataType::I64 | DataType::I32)
                && t.shape.as_ref().is_some_and(|s| s.rank() == TOKEN_RANK)
        });
        if !token {
            return Err(LoadError::InputType {
                name: v.name.clone(),
                actual: describe(v.ty.as_ref()),
            });
        }
    }
    if let Some(name) = interface.inputs.iter().find(|n| !inputs.iter().any(|v| v.name == **n)) {
        return Err(LoadError::MissingInput { name: (*name).to_string() });
    }
    let outputs: Vec<&Value> = graph.outputs.iter().filter_map(|&id| graph.value(id)).collect();
    let output = outputs
        .iter()
        .find(|v| v.name == interface.output)
        .ok_or_else(|| LoadError::MissingOutput { name: interface.output.to_string() })?;
    if let Some(other) = outputs.iter().find(|v| v.name != interface.output) {
        return Err(LoadError::UnnamedOutput { name: other.name.clone() });
    }
    let fits = output.ty.as_ref().is_some_and(|t| {
        t.dtype == DataType::F32
            && t.shape.as_ref().is_some_and(|s| interface.output_ranks.contains(&s.rank()))
    });
    if !fits {
        return Err(LoadError::OutputType {
            name: output.name.clone(),
            actual: describe(output.ty.as_ref()),
        });
    }
    Ok(())
}

/// A type as a message gives it: `tensor(int64) of shape [batch, tokens]`.
fn describe(ty: Option<&ValueType>) -> String {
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
