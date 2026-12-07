// Origin: 302268d30493e999196398b6d03ac998da7e42029dada5063d30d2ef830ae679
// Origin: 8839be516867ac51181df2057c94d970c0953381ffa3ccfdd8beb02eadb90488
// Origin: 6e920ee54040a909a53f161e3392ef0416da9a12bcb606dd226f97250159df63
//! The crate's own reader of the graph format's files, external data included (026 FR-090, FR-130, T210).
//!
//! [`read_model`] reads a file of the format over its borrowed bytes into [`proto::Model`]: the model, its opsets,
//! its graph with its subgraphs, its nodes, their attributes of every type, its functions and its weights. A file is
//! untrusted input: every field is checked against the bytes that are left, nothing is reserved for a length the file
//! declares before its bytes are there, the nesting of messages and of subgraphs, the number of nodes, of tensors and
//! of bytes have their limits ([`Limits`]), and no input makes the reader panic. Names, strings and the bytes of a
//! weight stay borrowed from the file.
//!
//! The data of a weight written outside the file comes, by name, from whoever calls the reader ([`ExternalFiles`]),
//! which is who opens files: the reader opens none (principle II). A name with a path separator, an absolute path, a
//! directory of its own or a span outside its file is refused.
//!
//! After reading, the model is checked as the original checks it when it loads one ([`check_model`]): it has a graph,
//! an IR version it knows and its opsets; the standard domain's opset is within 7 and 26
//! (`contracts/graph-runtime.md`); each node's domain is imported; the model's functions do not call each other in a
//! cycle; and the nodes of each graph and subgraph, with what their subgraphs read from outside, have no cycle.

pub mod external;
pub(crate) mod order;
pub mod proto;
mod tensor_proto;
pub(crate) mod wire;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod build;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

pub use external::{ExternalFiles, ExternalRefusal, NoExternalFiles};
pub use order::topological_order;
pub use proto::{
    Attribute, AttributeKind, AttributeValue, DimProto, ElemType, Function, Graph, Model, Node,
    OpsetId, TensorProto, TypeInfo, ValueInfo, read_tensor,
};

use teseladb_names::{
    ONNX_DOMAIN_CONTRIB, ONNX_DOMAIN_DEFAULT, ONNX_DOMAIN_ML, ONNX_DOMAIN_STANDARD,
};

/// The newest IR version the reader knows (the format's `IR_VERSION` in the pinned version).
pub const MAX_IR_VERSION: i64 = 13;
/// The lowest opset of the standard domain the executor runs (`contracts/graph-runtime.md`, «Operadores»).
pub const MIN_STANDARD_OPSET: i64 = 7;
/// The highest opset of the standard domain the executor runs.
pub const MAX_STANDARD_OPSET: i64 = 26;
/// The opset of the original's own domain.
pub const CONTRIB_OPSET: i64 = 1;

/// Limits of the reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Most bytes of a file: the format's own limit of 2 GiB.
    pub max_bytes: usize,
    /// Most nodes of the model, in its graph, its subgraphs and its functions (`contracts/graph-runtime.md`).
    pub max_nodes: usize,
    /// Most tensors of the model, weights and tensor attributes.
    pub max_tensors: usize,
    /// Deepest nesting of subgraphs under the main graph.
    pub max_subgraph_depth: usize,
    /// Deepest nesting of messages.
    pub max_message_depth: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_bytes: 2 << 30,
            max_nodes: 100_000,
            max_tensors: 100_000,
            max_subgraph_depth: 8,
            max_message_depth: 64,
        }
    }
}

/// A file the reader refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OnnxError {
    /// A field cut short by the end of its message.
    Truncated,
    /// A variable-length integer longer than ten bytes.
    VarintTooLong,
    /// A variable-length integer over 64 bits.
    VarintOverflow,
    /// A length longer than the bytes left in its message.
    LengthPastEnd {
        /// The length written.
        len: u64,
        /// The bytes left.
        left: usize,
    },
    /// Field number 0 or over the largest.
    BadFieldNumber,
    /// A field with a wire type that is not its own, or a group.
    BadWireType {
        /// The field.
        field: u32,
        /// Its wire type.
        wire_type: u8,
    },
    /// An `int32` field with a value out of its range.
    IntOutOfRange {
        /// The field.
        field: u32,
    },
    /// A string field that is not UTF-8.
    InvalidUtf8 {
        /// The field.
        field: u32,
    },
    /// A message nested deeper than the limit.
    TooDeep {
        /// The limit.
        limit: usize,
    },
    /// Subgraphs nested deeper than the limit.
    SubgraphTooDeep {
        /// The limit.
        limit: usize,
    },
    /// More nodes than the limit.
    TooManyNodes {
        /// The limit.
        limit: usize,
    },
    /// More tensors than the limit.
    TooManyTensors {
        /// The limit.
        limit: usize,
    },
    /// A file over the limit of bytes.
    TooLarge {
        /// Its length.
        len: usize,
        /// The limit.
        limit: usize,
    },
    /// A singular message field written twice.
    DuplicateField {
        /// The message.
        message: &'static str,
        /// The field.
        field: &'static str,
    },
    /// A model without a graph.
    MissingGraph,
    /// A model without opsets.
    MissingOpset,
    /// A model without its IR version.
    MissingIrVersion,
    /// An IR version newer than the reader knows.
    IrVersionTooNew {
        /// The version.
        version: i64,
    },
    /// Two opsets of the same domain.
    DuplicateOpset {
        /// The domain.
        domain: String,
    },
    /// An opset outside what the executor runs.
    OpsetOutOfRange {
        /// The domain.
        domain: String,
        /// The version.
        version: i64,
    },
    /// An opset of a domain the executor does not know.
    UnknownDomain {
        /// The domain.
        domain: String,
    },
    /// A node of a domain the model does not import.
    DomainNotImported {
        /// The node.
        node: String,
        /// Its domain.
        domain: String,
    },
    /// A value of an element type the executor does not take.
    UnsupportedElementType {
        /// The value.
        value: String,
        /// Code of the type in the format.
        code: i32,
    },
    /// A value that is not a dense tensor: a sequence, a map, an optional value or a sparse tensor.
    UnsupportedValueType {
        /// The value.
        value: String,
        /// What it is.
        kind: &'static str,
    },
    /// A tensor with more than eight dimensions.
    RankTooLarge {
        /// The value.
        value: String,
        /// Its number of dimensions.
        rank: usize,
    },
    /// A tensor with a negative dimension.
    NegativeDim {
        /// The value.
        value: String,
        /// The dimension.
        dim: i64,
    },
    /// A tensor whose number of elements or bytes overflows, or over the format's 2 GiB.
    TensorTooLarge {
        /// The tensor.
        tensor: String,
    },
    /// A tensor whose data does not match its shape and type.
    TensorDataMismatch {
        /// The tensor.
        tensor: String,
        /// Elements or bytes the shape asks for.
        expected: usize,
        /// Elements or bytes the file has.
        actual: usize,
    },
    /// A tensor with its data in a field of another type, in two fields, or in a segment.
    TensorDataField {
        /// The tensor.
        tensor: String,
    },
    /// An entry of the external data of a tensor that is not valid.
    ExternalEntry {
        /// The tensor.
        tensor: String,
        /// Why.
        reason: String,
    },
    /// The location of external data is not a plain file name.
    ExternalLocation {
        /// The tensor.
        tensor: String,
        /// The location.
        location: String,
        /// Why.
        reason: &'static str,
    },
    /// The caller does not hand the file of external data.
    ExternalRefused {
        /// The tensor.
        tensor: String,
        /// The location.
        location: String,
        /// Why.
        refusal: ExternalRefusal,
    },
    /// A span of external data outside its file.
    ExternalOutOfBounds {
        /// The tensor.
        tensor: String,
        /// The name of its file.
        location: String,
        /// Its offset.
        offset: u64,
        /// Its length.
        length: u64,
        /// Length of the file.
        file_len: usize,
    },
    /// An attribute whose fields do not match its type.
    AttributeType {
        /// The attribute.
        attribute: String,
    },
    /// An attribute of a type the executor does not take.
    UnsupportedAttribute {
        /// The attribute.
        attribute: String,
        /// Its type.
        kind: &'static str,
    },
    /// Nodes that depend on each other in a cycle.
    Cycle {
        /// A node of the cycle.
        node: String,
    },
    /// Functions of the model that call each other in a cycle.
    FunctionCycle {
        /// A function of the cycle.
        function: String,
    },
    /// Two functions of the model with the same domain, name and overload.
    DuplicateFunction {
        /// The identifier, `domain:name:overload` as the original writes it.
        function: String,
    },
}

impl fmt::Display for OnnxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OnnxError::Truncated => f.write_str("a field is cut short"),
            OnnxError::VarintTooLong => f.write_str("a variable-length integer has no end"),
            OnnxError::VarintOverflow => f.write_str("a variable-length integer over 64 bits"),
            OnnxError::LengthPastEnd { len, left } => {
                write!(f, "a length of {len} with {left} bytes left")
            }
            OnnxError::BadFieldNumber => f.write_str("a field number out of range"),
            OnnxError::BadWireType { field, wire_type } => {
                write!(f, "field {field} with wire type {wire_type}")
            }
            OnnxError::IntOutOfRange { field } => {
                write!(f, "field {field} out of the range of int32")
            }
            OnnxError::InvalidUtf8 { field } => write!(f, "field {field} is not UTF-8"),
            OnnxError::TooDeep { limit } => write!(f, "messages nested deeper than {limit}"),
            OnnxError::SubgraphTooDeep { limit } => {
                write!(f, "subgraphs nested deeper than {limit}")
            }
            OnnxError::TooManyNodes { limit } => write!(f, "more than {limit} nodes"),
            OnnxError::TooManyTensors { limit } => write!(f, "more than {limit} tensors"),
            OnnxError::TooLarge { len, limit } => write!(f, "a file of {len} bytes, over {limit}"),
            OnnxError::DuplicateField { message, field } => {
                write!(f, "{message}.{field} written twice")
            }
            OnnxError::MissingGraph => f.write_str("the model has no graph"),
            OnnxError::MissingOpset => f.write_str("the model imports no opset"),
            OnnxError::MissingIrVersion => f.write_str("the model has no IR version"),
            OnnxError::IrVersionTooNew { version } => {
                write!(f, "IR version {version}, newer than {MAX_IR_VERSION}")
            }
            OnnxError::DuplicateOpset { domain } => write!(f, "domain '{domain}' imported twice"),
            OnnxError::OpsetOutOfRange { domain, version } => {
                write!(f, "opset {version} of domain '{domain}' is not supported")
            }
            OnnxError::UnknownDomain { domain } => write!(f, "unknown domain '{domain}'"),
            OnnxError::DomainNotImported { node, domain } => {
                write!(f, "node '{node}' of domain '{domain}', which the model does not import")
            }
            OnnxError::UnsupportedElementType { value, code } => write!(
                f,
                "value '{value}' has element type {} ({code})",
                crate::tensor::dtype::format_type_name(*code)
            ),
            OnnxError::UnsupportedValueType { value, kind } => {
                write!(f, "value '{value}' is a {kind}")
            }
            OnnxError::RankTooLarge { value, rank } => {
                write!(f, "value '{value}' has {rank} dimensions")
            }
            OnnxError::NegativeDim { value, dim } => {
                write!(f, "value '{value}' has negative dimensions ({dim})")
            }
            OnnxError::TensorTooLarge { tensor } => {
                write!(f, "tensor '{tensor}' exceeds the 2147483648 byte limit")
            }
            OnnxError::TensorDataMismatch { tensor, expected, actual } => write!(
                f,
                "data of tensor '{tensor}' ({actual}) does not match expected size from shape and data type \
                 ({expected})"
            ),
            OnnxError::TensorDataField { tensor } => {
                write!(f, "tensor '{tensor}' has its data in the wrong field")
            }
            OnnxError::ExternalEntry { tensor, reason } => {
                write!(f, "external data of tensor '{tensor}': {reason}")
            }
            OnnxError::ExternalLocation { tensor, location, reason } => {
                write!(f, "external data of tensor '{tensor}' at '{location}': {reason}")
            }
            OnnxError::ExternalRefused { tensor, location, refusal } => {
                write!(f, "external data of tensor '{tensor}' at '{location}': {refusal}")
            }
            OnnxError::ExternalOutOfBounds { tensor, location, offset, length, file_len } => {
                write!(
                    f,
                    "external data of tensor '{tensor}' at '{location}': offset {offset} and length {length} are out \
                 of bounds of a file of {file_len} bytes"
                )
            }
            OnnxError::AttributeType { attribute } => {
                write!(f, "attribute '{attribute}' does not match its type")
            }
            OnnxError::UnsupportedAttribute { attribute, kind } => {
                write!(f, "attribute '{attribute}' is a {kind}")
            }
            OnnxError::Cycle { node } => write!(f, "the graph has a cycle through node '{node}'"),
            OnnxError::DuplicateFunction { function } => {
                write!(f, "Duplicate model-local function identifier: {function}")
            }
            OnnxError::FunctionCycle { function } => {
                write!(f, "the model's functions call each other in a cycle through '{function}'")
            }
        }
    }
}

impl std::error::Error for OnnxError {}

/// The domain of the standard operators as the model's opsets and nodes name it: empty and `ai.onnx` are the same.
#[must_use]
pub fn normalize_domain(domain: &str) -> &str {
    if domain == ONNX_DOMAIN_STANDARD { ONNX_DOMAIN_DEFAULT } else { domain }
}

/// Reads a file of the format and checks it as a model to load ([`check_model`]).
///
/// # Errors
///
/// [`OnnxError`] for a file the reader refuses, with what and where.
pub fn read_model<'a>(
    bytes: &'a [u8],
    limits: &Limits,
    files: &dyn ExternalFiles<'a>,
) -> Result<Model<'a>, OnnxError> {
    if bytes.len() > limits.max_bytes {
        return Err(OnnxError::TooLarge { len: bytes.len(), limit: limits.max_bytes });
    }
    let model = proto::parse_model(bytes, limits, files)?;
    check_model(&model)?;
    Ok(model)
}

/// Checks a model read from a file as the original does when it loads one.
///
/// # Errors
///
/// [`OnnxError`] for the first check that fails.
pub fn check_model(model: &Model<'_>) -> Result<(), OnnxError> {
    let opsets = model_opsets(model)?;
    // The original's check of 1.31.1: a function identifier names one function, never two.
    let mut identifiers = BTreeSet::new();
    for f in &model.functions {
        if !identifiers.insert((normalize_domain(f.domain), f.name, f.overload)) {
            return Err(OnnxError::DuplicateFunction {
                function: format!("{}:{}:{}", f.domain, f.name, f.overload),
            });
        }
    }
    let functions: BTreeMap<(&str, &str), &Function<'_>> =
        model.functions.iter().map(|f| ((normalize_domain(f.domain), f.name), f)).collect();
    for node in nodes_of_graph(&model.graph) {
        check_node_domain(node, &opsets, &BTreeMap::new())?;
    }
    for f in &model.functions {
        let own: BTreeMap<&str, i64> =
            f.opset_import.iter().map(|o| (normalize_domain(o.domain), o.version)).collect();
        for node in f.nodes.iter().flat_map(nodes_of_node) {
            check_node_domain(node, &opsets, &own)?;
        }
    }
    check_functions_acyclic(&functions)?;
    check_graph_order(&model.graph)?;
    Ok(())
}

/// The opsets of the model by domain, checked.
fn model_opsets<'m>(model: &Model<'m>) -> Result<BTreeMap<&'m str, i64>, OnnxError> {
    if model.opset_import.is_empty() {
        return Err(OnnxError::MissingOpset);
    }
    let function_domains: BTreeSet<&str> =
        model.functions.iter().map(|f| normalize_domain(f.domain)).collect();
    let mut opsets = BTreeMap::new();
    for o in &model.opset_import {
        let domain = normalize_domain(o.domain);
        let range = match domain {
            ONNX_DOMAIN_DEFAULT => Some((MIN_STANDARD_OPSET, MAX_STANDARD_OPSET)),
            ONNX_DOMAIN_CONTRIB => Some((CONTRIB_OPSET, CONTRIB_OPSET)),
            ONNX_DOMAIN_ML => None,
            d if function_domains.contains(d) => None,
            _ => return Err(OnnxError::UnknownDomain { domain: o.domain.to_string() }),
        };
        if range.is_some_and(|(lo, hi)| o.version < lo || o.version > hi) {
            return Err(OnnxError::OpsetOutOfRange {
                domain: o.domain.to_string(),
                version: o.version,
            });
        }
        if opsets.insert(domain, o.version).is_some() {
            return Err(OnnxError::DuplicateOpset { domain: o.domain.to_string() });
        }
    }
    Ok(opsets)
}

fn check_node_domain(
    node: &Node<'_>,
    model: &BTreeMap<&str, i64>,
    own: &BTreeMap<&str, i64>,
) -> Result<(), OnnxError> {
    let domain = normalize_domain(node.domain);
    if model.contains_key(domain) || own.contains_key(domain) {
        Ok(())
    } else {
        Err(OnnxError::DomainNotImported {
            node: node_label(node),
            domain: node.domain.to_string(),
        })
    }
}

/// The name of a node for a message, or its operator when it has none.
pub(crate) fn node_label(node: &Node<'_>) -> String {
    if node.name.is_empty() { node.op_type.to_string() } else { node.name.to_string() }
}

/// Every node of a graph and of its subgraphs.
fn nodes_of_graph<'g, 'a>(graph: &'g Graph<'a>) -> Box<dyn Iterator<Item = &'g Node<'a>> + 'g> {
    Box::new(graph.nodes.iter().flat_map(nodes_of_node))
}

/// A node and every node of its subgraphs.
fn nodes_of_node<'g, 'a>(node: &'g Node<'a>) -> Box<dyn Iterator<Item = &'g Node<'a>> + 'g> {
    Box::new(std::iter::once(node).chain(node.subgraphs().flat_map(nodes_of_graph)))
}

/// The model's functions do not call each other in a cycle (the original's check of local functions).
fn check_functions_acyclic(
    functions: &BTreeMap<(&str, &str), &Function<'_>>,
) -> Result<(), OnnxError> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Open,
        Done,
    }
    let mut marks: BTreeMap<(&str, &str), Mark> = BTreeMap::new();
    for &start in functions.keys() {
        if marks.contains_key(&start) {
            continue;
        }
        // Depth-first with an explicit stack: (function, index of the next node to follow).
        let mut stack: Vec<((&str, &str), usize)> = vec![(start, 0)];
        marks.insert(start, Mark::Open);
        while let Some(top) = stack.len().checked_sub(1) {
            let (key, next) = stack[top];
            let calls: Vec<(&str, &str)> = functions[&key]
                .nodes
                .iter()
                .flat_map(nodes_of_node)
                .map(|n| (normalize_domain(n.domain), n.op_type))
                .filter(|k| functions.contains_key(k))
                .collect();
            if let Some(&callee) = calls.get(next) {
                stack[top].1 += 1;
                match marks.get(&callee) {
                    Some(Mark::Open) => {
                        return Err(OnnxError::FunctionCycle { function: callee.1.to_string() });
                    }
                    Some(Mark::Done) => {}
                    None => {
                        marks.insert(callee, Mark::Open);
                        stack.push((callee, 0));
                    }
                }
            } else {
                marks.insert(key, Mark::Done);
                stack.pop();
            }
        }
    }
    Ok(())
}

/// The nodes of the graph and of each subgraph have no cycle.
fn check_graph_order(graph: &Graph<'_>) -> Result<(), OnnxError> {
    topological_order(graph)?;
    for g in graph.nodes.iter().flat_map(Node::subgraphs) {
        check_graph_order(g)?;
    }
    Ok(())
}
