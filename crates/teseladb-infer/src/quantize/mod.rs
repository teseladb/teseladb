// Origin: b96538a6a4f2311cf9af9ece760170b3d90c527cd7dfc4760ad8cafbbf694324
// Origin: e6a397c6f48639307150aa6d495826b3a3f3229220748a095837a592c9beac8c
//! Dynamic quantization (026 FR-127), the importer's step 7 with `--quantize dynamic`: a Rust translation of the
//! original's `quantize_dynamic` and the parts of its quantization tool that run under it.
//!
//! The weights of MatMul, Conv, Attention, LSTM, Gather and EmbedLayerNormalization go to 8 bits, per tensor or per
//! channel, and the activations are quantized at each run with the range of their tensor. [`DynamicOptions::default`]
//! is the original tool's default configuration: signed symmetric 8-bit weights per tensor, unsigned activations, a
//! MatMul only when its B is a weight. The graph comes in with the types of its values inferred (step 5); the values
//! the quantizer adds have no type, and the importer infers them again.
//!
//! - [`quant_utils`], ranges, scales, zero points and the quantization of the values.
//! - [`onnx_model`], the graph being quantized, its order and the weights nothing reads.
//! - [`subgraph`], the Gemm nodes inside subgraphs, which become a MatMul and an Add as in the main graph.
//! - [`quantizer`], the quantizer: weights, activations and the way back to floats.
//! - [`operators`], what each operator becomes.
//!
//! A Constant node is a weight once the graph is loaded; the quantizer gets the names of those weights
//! ([`crate::model::Loaded::constants`]) and takes them as Constant nodes again, as the tool does, which looks only at
//! the file's weights: a MatMul whose B is a Constant's output stays in floats.
//!
//! Where the importer differs from the original's tool: a model of opset 9 or older is refused where the tool converts
//! it to opset 11 first; and float-16 weights do not reach here, because step 4 converts them to `f32`.

pub(crate) mod onnx_model;
pub(crate) mod operators;
pub(crate) mod quant_utils;
pub(crate) mod quantizer;
pub(crate) mod subgraph;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod graph_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use onnx_model::{QInit, QModel, QNode, outer_reads, topological_sort};
use operators::CONTRIB_DOMAIN;
use quantizer::Quantizer;

use crate::model::{
    AttrValue, Attribute, Graph, Initializer, Model, Node, Opset, TensorValue, Value, ValueType,
    Weight,
};
use crate::tensor::{DataType, Dim, SymbolicShape};

/// The first opset the quantizer takes as it is.
const FIRST_OPSET: i64 = 10;
/// The opset of the contrib domain the quantizer imports when it adds one of its operators.
const CONTRIB_OPSET: i64 = 1;
/// The operator of a Constant node and the attribute of its value.
const CONSTANT: &str = "Constant";
const CONSTANT_VALUE: &str = "value";
/// The index a reference to a tensor outside the table keeps in the quantized model's table.
const OUTSIDE_TABLE: u32 = u32::MAX;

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

/// The options of dynamic quantization, those of the original's `quantize_dynamic` and its `extra_options`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynamicOptions {
    /// Weights quantized per channel (`per_channel`).
    pub per_channel: bool,
    /// Weights quantized with 7 bits (`reduce_range`).
    pub reduce_range: bool,
    /// The type of the weights (`weight_type`).
    pub weight_type: WeightType,
    /// Only these nodes, by name, when not empty (`nodes_to_quantize`).
    pub nodes_to_quantize: Vec<String>,
    /// Never these nodes, by name (`nodes_to_exclude`).
    pub nodes_to_exclude: Vec<String>,
    /// Only these operators; empty for all those of the registry (`op_types_to_quantize`).
    pub op_types_to_quantize: Vec<String>,
    /// A MatMul is quantized only when its B is a weight (`MatMulConstBOnly`).
    pub matmul_const_b_only: bool,
    /// Weights quantized symmetrically; `None` for symmetric signed and asymmetric unsigned (`WeightSymmetric`).
    pub weight_symmetric: Option<bool>,
    /// Weights quantized to the activation type, symmetrically (`ActivationSymmetric`).
    pub activation_symmetric: bool,
    /// The type of a value whose type is not known (`DefaultTensorType`).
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
    /// A value whose element type is not known, without a default type.
    UnknownType {
        /// The value.
        value: String,
    },
    /// A model of opset 9 or older.
    OpsetTooOld {
        /// Its opset.
        version: i64,
    },
    /// A model without one opset of the standard domain.
    NoStandardOpset,
    /// Values read that no node, weight or input gives.
    UnknownTensors {
        /// The names.
        names: Vec<String>,
    },
    /// A weight the operator needs that is not one.
    NotAWeight {
        /// The value.
        value: String,
    },
    /// An axis outside the weight it quantizes.
    InvalidAxis {
        /// The weight.
        value: String,
        /// The axis.
        axis: i64,
    },
    /// A node without an input the operator needs.
    MissingInput {
        /// The node.
        node: String,
        /// The input.
        index: usize,
    },
    /// Nodes that depend on each other in a cycle.
    NotADag,
}

impl fmt::Display for QuantizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QuantizeError::UnknownType { value } => {
                write!(f, "unable to find data type for '{value}'")
            }
            QuantizeError::OpsetTooOld { version } => {
                // The reason's name is the contract's (`contracts/onnx-import.md`, «Cuantización»).
                write!(
                    f,
                    "OpsetTooOld: opset {version}: dynamic quantization needs opset {FIRST_OPSET} or later; export \
                     the model again at opset {FIRST_OPSET} or later"
                )
            }
            QuantizeError::NoStandardOpset => {
                f.write_str("failed to find the opset of the standard domain")
            }
            QuantizeError::UnknownTensors { names } => {
                write!(
                    f,
                    "invalid model with unknown initializers or tensors: {}",
                    names.join(", ")
                )
            }
            QuantizeError::NotAWeight { value } => {
                write!(f, "expected '{value}' to be an initializer")
            }
            QuantizeError::InvalidAxis { value, axis } => {
                write!(f, "weight '{value}' has a per-channel axis {axis} out of its bounds")
            }
            QuantizeError::MissingInput { node, index } => {
                write!(f, "node '{node}' has no input {index}")
            }
            QuantizeError::NotADag => f.write_str("graph is not a DAG"),
        }
    }
}

impl std::error::Error for QuantizeError {}

/// Quantizes a model with the original's dynamic quantization; `weights` is the table the graph refers to by index and
/// `constants` the names of the weights that were Constant nodes in the file ([`crate::model::Loaded::constants`]).
/// Returns the quantized model and its table, with the weights nothing reads dropped.
///
/// # Errors
///
/// [`QuantizeError`] for a model the original's tool refuses too, and for one of opset 9 or older.
pub fn quantize_dynamic<'a>(
    model: &Model,
    weights: &[Weight<'a>],
    constants: &BTreeSet<String>,
    options: &DynamicOptions,
) -> Result<(Model, Vec<Weight<'a>>), QuantizeError> {
    let mut standard = model.opsets.iter().filter(|o| o.domain.is_empty());
    let opset = match (standard.next(), standard.next()) {
        (Some(o), None) => o.version,
        _ => return Err(QuantizeError::NoStandardOpset),
    };
    if opset < FIRST_OPSET {
        return Err(QuantizeError::OpsetTooOld { version: opset });
    }
    let g = &model.graph;
    let (qmodel, types) = to_qmodel(g, weights, constants);
    let mut quantizer = Quantizer::new(qmodel, types, options, opset);
    quantizer.quantize_model()?;
    let qmodel = quantizer.model;

    let mut opsets = model.opsets.clone();
    if !opsets.iter().any(|o| o.domain == CONTRIB_DOMAIN)
        && qmodel.nodes.iter().any(|n| n.domain == CONTRIB_DOMAIN)
    {
        opsets.push(Opset { domain: CONTRIB_DOMAIN.to_string(), version: CONTRIB_OPSET });
    }
    let initializer_names: Vec<String> =
        qmodel.initializers.iter().map(|t| t.name.clone()).collect();
    let nodes = topological_sort(&qmodel.nodes, &initializer_names, &qmodel.inputs)?;
    let (graph, table) = to_graph(g, QModel { nodes, ..qmodel }, &opsets);
    Ok((Model { opsets, graph, functions: model.functions.clone() }, table))
}

/// The graph by names, and the element type of each value whose type is known. A weight that was a Constant node in
/// the file is a Constant node again, ahead of the others in the order of the weights, its value the weight's tensor in
/// the table: the original's tool takes it as a node.
fn to_qmodel<'a>(
    g: &Graph,
    weights: &[Weight<'a>],
    constants: &BTreeSet<String>,
) -> (QModel<'a>, BTreeMap<String, DataType>) {
    let name = |id: u32| g.values.get(id as usize).map_or(String::new(), |v| v.name.clone());
    let names = |ids: &[Option<u32>]| ids.iter().map(|v| v.map(name).unwrap_or_default()).collect();
    let mut nodes: Vec<QNode> = Vec::with_capacity(g.nodes.len());
    let mut initializers = Vec::with_capacity(g.initializers.len());
    for i in &g.initializers {
        let value = name(i.value);
        if constants.contains(&value) {
            nodes.push(constant_node(value, i.tensor));
        } else if let Some(w) = weights.get(i.tensor as usize) {
            initializers.push(QInit {
                name: value,
                dtype: w.dtype,
                dims: w.dims.clone(),
                data: w.data.clone(),
            });
        }
    }
    nodes.extend(g.nodes.iter().map(|n| QNode {
        name: n.name.clone(),
        domain: n.domain.clone(),
        op_type: n.op_type.clone(),
        inputs: names(&n.inputs),
        outputs: names(&n.outputs),
        attributes: n.attributes.clone(),
    }));
    let mut reads = BTreeSet::new();
    for node in &g.nodes {
        for sub in node.subgraphs() {
            reads.extend(outer_reads(sub));
        }
    }
    let types =
        g.values.iter().filter_map(|v| Some((v.name.clone(), v.ty.as_ref()?.dtype))).collect();
    let qmodel = QModel {
        nodes,
        initializers,
        inputs: g.inputs.iter().map(|&v| name(v)).collect(),
        outputs: g.outputs.iter().map(|&v| name(v)).collect(),
        outer_reads: reads,
        table: weights.to_vec(),
        constants: constants.clone(),
    };
    (qmodel, types)
}

/// The quantized graph and its table of tensors: its weights in order, then the tensors its subgraphs and attributes
/// refer to, taken from the table the model being quantized keeps.
fn to_graph<'a>(original: &Graph, q: QModel<'a>, opsets: &[Opset]) -> (Graph, Vec<Weight<'a>>) {
    let mut q = q;
    let weights = std::mem::take(&mut q.table);
    let weights = weights.as_slice();
    let known: BTreeMap<&str, &Option<ValueType>> =
        original.values.iter().map(|v| (v.name.as_str(), &v.ty)).collect();
    let mut values: Vec<Value> = Vec::new();
    let mut ids: BTreeMap<String, u32> = BTreeMap::new();
    let mut id = |name: &str, ty: Option<ValueType>| -> u32 {
        if let Some(&v) = ids.get(name) {
            return v;
        }
        let v = u32::try_from(values.len()).unwrap_or(u32::MAX);
        let ty = ty.or_else(|| known.get(name).and_then(|t| (*t).clone()));
        values.push(Value { name: name.to_string(), ty });
        ids.insert(name.to_string(), v);
        v
    };
    // The Constant nodes become weights again, after the others, as loading the original tool's result makes them;
    // one whose value nothing reads goes away, as loading drops it.
    let (constant_nodes, q_nodes): (Vec<QNode>, Vec<QNode>) =
        q.nodes.into_iter().partition(|n| constant_tensor(n).is_some());
    let mut reads: BTreeSet<&str> = q.outputs.iter().map(String::as_str).collect();
    reads.extend(q.outer_reads.iter().map(String::as_str));
    reads.extend(q_nodes.iter().flat_map(|n| n.inputs.iter().map(String::as_str)));
    let constant_weights: Vec<QInit<'a>> = constant_nodes
        .iter()
        .filter(|n| reads.contains(n.outputs[0].as_str()))
        .filter_map(|n| {
            let w = weights.get(constant_tensor(n)? as usize)?;
            Some(QInit {
                name: n.outputs[0].clone(),
                dtype: w.dtype,
                dims: w.dims.clone(),
                data: w.data.clone(),
            })
        })
        .collect();
    let mut table: Vec<Weight<'a>> = Vec::with_capacity(q.initializers.len());
    let mut initializers = Vec::with_capacity(q.initializers.len());
    for t in q.initializers.into_iter().chain(constant_weights) {
        let shape = SymbolicShape::new(t.dims.iter().map(|&d| Dim::Value(d)).collect()).ok();
        let value = id(&t.name, Some(ValueType { dtype: t.dtype, shape }));
        let tensor = u32::try_from(table.len()).unwrap_or(u32::MAX);
        table.push(Weight { name: t.name, dtype: t.dtype, dims: t.dims, data: t.data });
        initializers.push(Initializer { value, tensor });
    }
    let inputs = q.inputs.iter().map(|n| id(n, None)).collect();
    let mut remap: BTreeMap<u32, u32> = BTreeMap::new();
    let mut nodes = Vec::with_capacity(q_nodes.len());
    for n in q_nodes {
        let version = opsets.iter().find(|o| o.domain == n.domain).map_or(0, |o| o.version);
        let mut values_of = |names: &[String]| -> Vec<Option<u32>> {
            names.iter().map(|s| if s.is_empty() { None } else { Some(id(s, None)) }).collect()
        };
        let node_inputs = values_of(&n.inputs);
        let node_outputs = values_of(&n.outputs);
        let mut attributes = n.attributes;
        for a in &mut attributes {
            remap_attribute(&mut a.value, &mut remap, weights, &mut table);
        }
        nodes.push(Node {
            name: n.name,
            domain: n.domain,
            op_type: n.op_type,
            overload: String::new(),
            version,
            inputs: node_inputs,
            outputs: node_outputs,
            attributes,
        });
    }
    let outputs = q.outputs.iter().map(|n| id(n, None)).collect();
    let graph = Graph { name: original.name.clone(), values, inputs, outputs, initializers, nodes };
    (graph, table)
}

/// A Constant node whose value is a tensor of the table.
fn constant_node(output: String, tensor: u32) -> QNode {
    QNode {
        name: String::new(),
        domain: String::new(),
        op_type: CONSTANT.to_string(),
        inputs: Vec::new(),
        outputs: vec![output],
        attributes: vec![Attribute {
            name: CONSTANT_VALUE.to_string(),
            value: AttrValue::Tensor(TensorValue::Table(tensor)),
        }],
    }
}

/// The tensor of a Constant node that [`constant_node`] made.
fn constant_tensor(node: &QNode) -> Option<u32> {
    if node.op_type != CONSTANT || !node.domain.is_empty() || node.outputs.len() != 1 {
        return None;
    }
    match node.attribute(CONSTANT_VALUE)?.value {
        AttrValue::Tensor(TensorValue::Table(i)) => Some(i),
        _ => None,
    }
}

/// The index in the new table of a tensor of the old one, copied there the first time. An index outside the old table
/// stays outside the new one ([`OUTSIDE_TABLE`]): it does not take the place of the next tensor copied.
fn remap_tensor<'a>(
    old: u32,
    remap: &mut BTreeMap<u32, u32>,
    weights: &[Weight<'a>],
    table: &mut Vec<Weight<'a>>,
) -> u32 {
    if let Some(&new) = remap.get(&old) {
        return new;
    }
    let Some(w) = weights.get(old as usize) else {
        return OUTSIDE_TABLE;
    };
    let new = u32::try_from(table.len()).unwrap_or(OUTSIDE_TABLE);
    table.push(w.clone());
    remap.insert(old, new);
    new
}

/// Points the tensors an attribute keeps in the table, and those of its subgraphs, at the new table.
fn remap_attribute<'a>(
    value: &mut AttrValue,
    remap: &mut BTreeMap<u32, u32>,
    weights: &[Weight<'a>],
    table: &mut Vec<Weight<'a>>,
) {
    match value {
        AttrValue::Tensor(TensorValue::Table(i)) => *i = remap_tensor(*i, remap, weights, table),
        AttrValue::Tensors(ts) => {
            for t in ts {
                if let TensorValue::Table(i) = t {
                    *i = remap_tensor(*i, remap, weights, table);
                }
            }
        }
        AttrValue::Graph(g) => remap_graph(g, remap, weights, table),
        AttrValue::Graphs(gs) => {
            for g in gs {
                remap_graph(g, remap, weights, table);
            }
        }
        _ => {}
    }
}

fn remap_graph<'a>(
    g: &mut Graph,
    remap: &mut BTreeMap<u32, u32>,
    weights: &[Weight<'a>],
    table: &mut Vec<Weight<'a>>,
) {
    for i in &mut g.initializers {
        i.tensor = remap_tensor(i.tensor, remap, weights, table);
    }
    for n in &mut g.nodes {
        for a in &mut n.attributes {
            remap_attribute(&mut a.value, remap, weights, table);
        }
    }
}
