// Origin: 332412d484f1b159f9e2019083e447f6348f344ac11b0129785e019699b8b24c
// Origin: 8f6cff9b19900aaa1d94322be826056c2ff53cc84596c57d6d614285813b05fe
// Origin: 21259012d444add7f35f681eead5ea79fdafbafa69d24978b70877509cd8a1f3
// Origin: 0a3e4f80fda1c27524e435d795bb249d5eaeed17493fc7bafbf5b5f39a3078f7
//! The graph of a model (026 FR-119, FR-120), from the original's graph and its view in topological order.
//!
//! A graph has a table of values (each with its name and, when known, its type and shape), its inputs and outputs,
//! its weights (each a value and the index of its tensor in the table of tensors of the model file) and its nodes in
//! topological order. Subgraphs are graphs of their own, held by the attributes of their node, and may read values of
//! the graphs around them by name.
//!
//! [`from_onnx`] builds the graph of a model the reader of [`crate::onnx`] read, as the original builds its graph
//! when it loads one: each Constant node becomes a weight named after its output, listed in [`Loaded::constants`],
//! and the node goes away; the nodes
//! are put in topological order, the first of the file first; weights and types of values that nothing reads are
//! dropped, except a weight that backs a graph input; and in a model of IR version 3 or older every weight of the file
//! must be a graph input, a node's input or output or a typed graph output, and is a constant all the same. The weights go out in the order of their index, borrowed from the file where they lie, for
//! the importer to write them into the model file. A tensor attribute over 1 MiB goes to that table too. The model's
//! functions go with it as [`super::function`] converts them. The result passes [`super::check::check_model`].

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::GraphError;
use super::attribute::{AttrValue, Attribute, MAX_INLINE_TENSOR_BYTES, TensorValue};
use super::check::{GraphLimits, check_model};
use super::function::functions_of;
use super::node::Node;
use crate::onnx::{self, ElemType, ExternalFiles, Limits, normalize_domain};
use crate::shape::parser::proto::FunctionText;
use crate::tensor::{DataType, Dim, SymbolicShape};

/// Operator of a Constant node.
const CONSTANT: &str = "Constant";
/// The first IR version where a weight need not be a graph input.
const IR_VERSION_WEIGHTS_NOT_INPUTS: i64 = 4;

/// An opset the model imports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opset {
    /// The domain; empty for the standard one.
    pub domain: String,
    /// The version.
    pub version: i64,
}

/// The type of a value: its element type and, when known, its shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueType {
    /// Element type.
    pub dtype: DataType,
    /// Shape; `None` when not even the rank is known.
    pub shape: Option<SymbolicShape>,
}

/// A value of a graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    /// Name.
    pub name: String,
    /// Type, when known.
    pub ty: Option<ValueType>,
}

/// A weight of a graph: a value and its tensor in the table of tensors of the model file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Initializer {
    /// The value, by index.
    pub value: u32,
    /// The tensor, by index in the table.
    pub tensor: u32,
}

/// A graph.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Graph {
    /// Name.
    pub name: String,
    /// Values, referred to by their index.
    pub values: Vec<Value>,
    /// Inputs.
    pub inputs: Vec<u32>,
    /// Outputs.
    pub outputs: Vec<u32>,
    /// Weights.
    pub initializers: Vec<Initializer>,
    /// Nodes, in topological order.
    pub nodes: Vec<Node>,
}

impl Graph {
    /// The index of the value of a name.
    #[must_use]
    pub fn value_id(&self, name: &str) -> Option<u32> {
        self.values.iter().position(|v| v.name == name).and_then(|i| u32::try_from(i).ok())
    }

    /// The value of an index.
    #[must_use]
    pub fn value(&self, id: u32) -> Option<&Value> {
        self.values.get(id as usize)
    }

    /// The name of the value of an index, for a message; the index itself for one past the table.
    #[must_use]
    pub fn value_name(&self, id: u32) -> String {
        self.value(id).map_or_else(|| id.to_string(), |x| x.name.clone())
    }
}

/// A model: its opsets, its main graph and its functions.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// Opsets by domain, the standard one with an empty domain.
    pub opsets: Vec<Opset>,
    /// The main graph.
    pub graph: Graph,
    /// The functions of the model, until [`crate::shape::function::expand_model`] expands their calls.
    pub functions: Vec<FunctionText>,
}

/// A tensor for the table of tensors of the model file.
#[derive(Clone, Debug, PartialEq)]
pub struct Weight<'a> {
    /// Name.
    pub name: String,
    /// Element type.
    pub dtype: DataType,
    /// Dimensions.
    pub dims: Vec<usize>,
    /// Elements, little-endian, borrowed from the file of the format where they lie.
    pub data: Cow<'a, [u8]>,
}

/// A model loaded from a file of the format, with the weights its graph refers to by index.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded<'a> {
    /// The model.
    pub model: Model,
    /// Its weights, in the order of their index.
    pub weights: Vec<Weight<'a>>,
    /// The names of the weights that were Constant nodes in the file, in every graph: the original's quantization
    /// tool takes them as nodes and not as weights.
    pub constants: BTreeSet<String>,
}

/// Reads a file of the format and builds its graph.
///
/// # Errors
///
/// [`GraphError`] for a file the reader refuses or a graph that does not pass its checks.
pub fn load<'a>(
    bytes: &'a [u8],
    limits: &Limits,
    files: &dyn ExternalFiles<'a>,
) -> Result<Loaded<'a>, GraphError> {
    from_onnx(onnx::read_model(bytes, limits, files)?)
}

/// Builds the graph of a model read from a file of the format.
///
/// # Errors
///
/// [`GraphError`] for a graph that does not pass its checks.
pub fn from_onnx(model: onnx::Model<'_>) -> Result<Loaded<'_>, GraphError> {
    let opsets: Vec<Opset> = model
        .opset_import
        .iter()
        .map(|o| Opset { domain: normalize_domain(o.domain).to_string(), version: o.version })
        .collect();
    let mut convert = Convert {
        versions: opsets.iter().map(|o| (o.domain.clone(), o.version)).collect(),
        ir_version: model.ir_version,
        weights: Vec::new(),
        constants: BTreeSet::new(),
    };
    let functions = functions_of(&model)?;
    let graph = convert.graph(model.graph)?;
    let model = Model { opsets, graph, functions };
    check_model(&model, convert.weights.len(), &GraphLimits::default())?;
    Ok(Loaded { model, weights: convert.weights, constants: convert.constants })
}

struct Convert<'a> {
    versions: BTreeMap<String, i64>,
    ir_version: i64,
    weights: Vec<Weight<'a>>,
    constants: BTreeSet<String>,
}

/// The table of values of a graph under construction.
#[derive(Default)]
struct Values {
    values: Vec<Value>,
    ids: BTreeMap<String, u32>,
}

impl Values {
    fn id(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        // A graph holds far fewer values than u32::MAX: the reader limits its nodes and its bytes.
        let id = self.values.len() as u32;
        self.values.push(Value { name: name.to_string(), ty: None });
        self.ids.insert(name.to_string(), id);
        id
    }

    fn optional(&mut self, name: &str) -> Option<u32> {
        if name.is_empty() { None } else { Some(self.id(name)) }
    }

    fn set_type(&mut self, id: u32, ty: Option<ValueType>) {
        let value = &mut self.values[id as usize];
        if value.ty.is_none() {
            value.ty = ty;
        }
    }
}

fn data_type(elem: ElemType, value: &str) -> Result<DataType, GraphError> {
    match elem {
        ElemType::Tensor(t) => Ok(t),
        ElemType::Float16 => {
            Err(GraphError::UnsupportedElementType { value: value.to_string(), code: 10 })
        }
        ElemType::BFloat16 => {
            Err(GraphError::UnsupportedElementType { value: value.to_string(), code: 16 })
        }
    }
}

fn value_type(ty: &onnx::TypeInfo<'_>, value: &str) -> Result<ValueType, GraphError> {
    let dtype = data_type(ty.elem, value)?;
    let shape = ty
        .shape
        .as_ref()
        .map(|dims| {
            let dims = dims
                .iter()
                .map(|d| match d {
                    // The reader refuses a negative dimension.
                    onnx::DimProto::Value(v) => {
                        Dim::Value(usize::try_from(*v).unwrap_or(usize::MAX))
                    }
                    onnx::DimProto::Param(p) => Dim::Param((*p).to_string()),
                    onnx::DimProto::Unknown => Dim::Unknown,
                })
                .collect();
            SymbolicShape::new(dims)
                .map_err(|error| GraphError::Shape { value: value.to_string(), error })
        })
        .transpose()?;
    Ok(ValueType { dtype, shape })
}

fn dims(t: &onnx::TensorProto<'_>) -> Vec<usize> {
    // The reader refuses a negative dimension and one whose product does not fit.
    t.dims.iter().map(|&d| usize::try_from(d).unwrap_or(usize::MAX)).collect()
}

fn tensor_type(t: &onnx::TensorProto<'_>, value: &str) -> Result<ValueType, GraphError> {
    let shape = SymbolicShape::new(dims(t).into_iter().map(Dim::Value).collect())
        .map_err(|error| GraphError::Shape { value: value.to_string(), error })?;
    Ok(ValueType { dtype: data_type(t.elem, value)?, shape: Some(shape) })
}

/// The weight of a Constant node, as the original's conversion of a Constant node to a tensor: its first attribute
/// is its value, named after its output.
fn constant_weight<'a>(node: &onnx::Node<'a>) -> Result<onnx::TensorProto<'a>, GraphError> {
    let label = || onnx_label(node);
    if node.outputs.len() != 1 {
        return Err(GraphError::ConstantOutputs { node: label(), outputs: node.outputs.len() });
    }
    let name = node.outputs[0];
    let attribute = node
        .attributes
        .first()
        .ok_or_else(|| GraphError::ConstantWithoutValue { node: label() })?;
    let scalar = |elem, bytes: Vec<u8>, dims: Vec<i64>| onnx::TensorProto {
        name,
        elem: ElemType::Tensor(elem),
        dims,
        data: Cow::Owned(bytes),
    };
    let unsupported = |kind| GraphError::UnsupportedConstant { node: label(), kind };
    match &attribute.value {
        Some(onnx::AttributeValue::Tensor(t)) => Ok(onnx::TensorProto { name, ..t.clone() }),
        Some(onnx::AttributeValue::Float(f)) => {
            Ok(scalar(DataType::F32, f.to_le_bytes().to_vec(), vec![]))
        }
        Some(onnx::AttributeValue::Floats(v)) => Ok(scalar(
            DataType::F32,
            v.iter().flat_map(|f| f.to_le_bytes()).collect(),
            vec![v.len() as i64],
        )),
        Some(onnx::AttributeValue::Int(i)) => {
            Ok(scalar(DataType::I64, i.to_le_bytes().to_vec(), vec![]))
        }
        Some(onnx::AttributeValue::Ints(v)) => Ok(scalar(
            DataType::I64,
            v.iter().flat_map(|i| i.to_le_bytes()).collect(),
            vec![v.len() as i64],
        )),
        Some(onnx::AttributeValue::String(_) | onnx::AttributeValue::Strings(_)) => {
            Err(unsupported("strings"))
        }
        Some(other) => Err(unsupported(kind_name(other.kind()))),
        None => Err(GraphError::ConstantWithoutValue { node: label() }),
    }
}

fn kind_name(kind: onnx::AttributeKind) -> &'static str {
    match kind {
        onnx::AttributeKind::Float | onnx::AttributeKind::Floats => "floats",
        onnx::AttributeKind::Int | onnx::AttributeKind::Ints => "integers",
        onnx::AttributeKind::String | onnx::AttributeKind::Strings => "strings",
        onnx::AttributeKind::Tensor | onnx::AttributeKind::Tensors => "tensors",
        onnx::AttributeKind::Graph | onnx::AttributeKind::Graphs => "graphs",
        onnx::AttributeKind::TypeProto | onnx::AttributeKind::TypeProtos => "types",
    }
}

fn onnx_label(node: &onnx::Node<'_>) -> String {
    if node.name.is_empty() { node.op_type.to_string() } else { node.name.to_string() }
}

fn is_constant(node: &onnx::Node<'_>) -> bool {
    node.op_type == CONSTANT && normalize_domain(node.domain).is_empty()
}

/// The original's graph constructor in IR version 3 or older: a weight does not make a value of its own, so each
/// weight needs one from a graph input, from a node of the graph that reads or writes it, or from a graph output with
/// a type. Such a weight is a constant like any other; one without a value fails the load.
fn old_ir_weights_have_values(
    g: &onnx::Graph<'_>,
    input_names: &BTreeSet<&str>,
) -> Result<(), GraphError> {
    let mut named: BTreeSet<&str> = input_names.clone();
    for node in g.nodes.iter().filter(|n| !is_constant(n)) {
        named.extend(node.inputs.iter().chain(&node.outputs).copied().filter(|n| !n.is_empty()));
    }
    named.extend(g.outputs.iter().filter(|v| v.ty.is_some()).map(|v| v.name));
    match g.initializers.iter().find(|t| !named.contains(t.name)) {
        Some(t) => Err(GraphError::InitializerNotInput { name: t.name.to_string() }),
        None => Ok(()),
    }
}

impl<'a> Convert<'a> {
    fn weight(&mut self, name: String, t: onnx::TensorProto<'a>) -> Result<u32, GraphError> {
        let dtype = data_type(t.elem, &name)?;
        let dims = dims(&t);
        // The reader limits the tensors of a model far under u32::MAX.
        let index = self.weights.len() as u32;
        self.weights.push(Weight { name, dtype, dims, data: t.data });
        Ok(index)
    }

    fn graph(&mut self, g: onnx::Graph<'a>) -> Result<Graph, GraphError> {
        let input_names: BTreeSet<&str> = g.inputs.iter().map(|v| v.name).collect();
        if self.ir_version < IR_VERSION_WEIGHTS_NOT_INPUTS {
            old_ir_weights_have_values(&g, &input_names)?;
        }
        let mut weights = g.initializers;
        let mut nodes = Vec::with_capacity(g.nodes.len());
        for node in g.nodes {
            if is_constant(&node) {
                let weight = constant_weight(&node)?;
                self.constants.insert(weight.name.to_string());
                weights.push(weight);
            } else {
                nodes.push(node);
            }
        }
        let sorted = onnx::Graph { name: g.name, nodes, ..onnx::Graph::default() };
        let order = onnx::topological_order(&sorted)?;
        let mut slots: Vec<Option<onnx::Node<'a>>> = sorted.nodes.into_iter().map(Some).collect();
        let nodes: Vec<onnx::Node<'a>> = order.iter().filter_map(|&i| slots[i].take()).collect();

        // What the graph reads: node inputs, what subgraphs read from outside, outputs and inputs.
        let mut used: BTreeSet<&str> = input_names.clone();
        used.extend(g.outputs.iter().map(|v| v.name));
        for node in &nodes {
            used.extend(onnx::order::node_reads(node));
        }

        let mut values = Values::default();
        for v in &g.inputs {
            let id = values.id(v.name);
            values.set_type(id, v.ty.as_ref().map(|t| value_type(t, v.name)).transpose()?);
        }
        let mut initializers = Vec::new();
        for t in weights {
            if !used.contains(t.name) {
                continue;
            }
            let id = values.id(t.name);
            values.set_type(id, Some(tensor_type(&t, t.name)?));
            let tensor = self.weight(t.name.to_string(), t)?;
            initializers.push(Initializer { value: id, tensor });
        }
        let mut converted = Vec::with_capacity(nodes.len());
        for node in nodes {
            converted.push(self.node(node, &mut values)?);
        }
        let mut outputs = Vec::with_capacity(g.outputs.len());
        for v in &g.outputs {
            let id = values.id(v.name);
            values.set_type(id, v.ty.as_ref().map(|t| value_type(t, v.name)).transpose()?);
            outputs.push(id);
        }
        for v in &g.value_info {
            if let Some(&id) = values.ids.get(v.name) {
                values.set_type(id, v.ty.as_ref().map(|t| value_type(t, v.name)).transpose()?);
            }
        }
        let inputs = g.inputs.iter().map(|v| values.id(v.name)).collect();
        Ok(Graph {
            name: g.name.to_string(),
            values: values.values,
            inputs,
            outputs,
            initializers,
            nodes: converted,
        })
    }

    fn node(&mut self, node: onnx::Node<'a>, values: &mut Values) -> Result<Node, GraphError> {
        let label = onnx_label(&node);
        let domain = normalize_domain(node.domain).to_string();
        let version = self.versions.get(&domain).copied().unwrap_or(0);
        let inputs = node.inputs.iter().map(|n| values.optional(n)).collect();
        let outputs = node.outputs.iter().map(|n| values.optional(n)).collect();
        let mut attributes = Vec::with_capacity(node.attributes.len());
        for a in node.attributes {
            let value = a.value.ok_or_else(|| GraphError::AttributeWithoutValue {
                node: label.clone(),
                attribute: a.name.to_string(),
            })?;
            let value = self.attribute(value, &label, a.name)?;
            attributes.push(Attribute { name: a.name.to_string(), value });
        }
        Ok(Node {
            name: node.name.to_string(),
            domain,
            op_type: node.op_type.to_string(),
            overload: node.overload.to_string(),
            version,
            inputs,
            outputs,
            attributes,
        })
    }

    fn tensor(
        &mut self,
        t: onnx::TensorProto<'a>,
        node: &str,
        attribute: &str,
    ) -> Result<TensorValue, GraphError> {
        if t.data.len() <= MAX_INLINE_TENSOR_BYTES {
            let dtype = data_type(t.elem, attribute)?;
            return Ok(TensorValue::Inline { dtype, dims: dims(&t), data: t.data.into_owned() });
        }
        let name = format!("{node}/{attribute}/{}", self.weights.len());
        Ok(TensorValue::Table(self.weight(name, t)?))
    }

    fn attribute(
        &mut self,
        value: onnx::AttributeValue<'a>,
        node: &str,
        name: &str,
    ) -> Result<AttrValue, GraphError> {
        Ok(match value {
            onnx::AttributeValue::Float(f) => AttrValue::Float(f),
            onnx::AttributeValue::Int(i) => AttrValue::Int(i),
            onnx::AttributeValue::String(s) => AttrValue::String(s.to_vec()),
            onnx::AttributeValue::Tensor(t) => AttrValue::Tensor(self.tensor(t, node, name)?),
            onnx::AttributeValue::Graph(g) => AttrValue::Graph(self.graph(g)?),
            onnx::AttributeValue::TypeProto(t) => AttrValue::Type(value_type(&t, name)?),
            onnx::AttributeValue::Floats(v) => AttrValue::Floats(v),
            onnx::AttributeValue::Ints(v) => AttrValue::Ints(v),
            onnx::AttributeValue::Strings(v) => {
                AttrValue::Strings(v.into_iter().map(<[u8]>::to_vec).collect())
            }
            onnx::AttributeValue::Tensors(v) => AttrValue::Tensors(
                v.into_iter().map(|t| self.tensor(t, node, name)).collect::<Result<_, _>>()?,
            ),
            onnx::AttributeValue::Graphs(v) => {
                AttrValue::Graphs(v.into_iter().map(|g| self.graph(g)).collect::<Result<_, _>>()?)
            }
            onnx::AttributeValue::TypeProtos(v) => {
                AttrValue::Types(v.iter().map(|t| value_type(t, name)).collect::<Result<_, _>>()?)
            }
        })
    }
}
