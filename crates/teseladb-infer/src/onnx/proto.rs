// Origin: a05cfbcd1370608b809c5b84c44e3198d3369036458e0b5f297e76ceaf9c4e1b
//! The messages of the format that the executor reads (026 FR-090, T210), from the format's schema: the model, its
//! opsets and functions, the graph, its nodes and attributes, the types and shapes of its values and its tensors.
//!
//! Fields the executor has no use for (documentation, metadata of nodes and graphs, annotations of quantization,
//! training and device configurations) are read past. Sparse tensors, sequences, maps and optional values are refused
//! with the name of their value (`contracts/graph-runtime.md`, «Tipos»). A singular message written twice is refused
//! where the format would merge the two, because a model that does it is ambiguous.

use std::borrow::Cow;

use super::external::{ExternalFiles, NoExternalFiles};
use super::tensor_proto;
use super::wire::{Reader, Repeated};
use super::{Limits, OnnxError};
use crate::tensor::DataType;
use crate::tensor::shape::MAX_RANK;

/// The element type of a tensor of the format that the reader takes: the executor's eleven types and the two 16-bit
/// floats, which the importer turns into `f32`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ElemType {
    /// One of the executor's types.
    Tensor(DataType),
    /// IEEE 754 binary16.
    Float16,
    /// The upper half of a binary32.
    BFloat16,
}

/// Code of binary16 in the format.
const FLOAT16: i32 = 10;
/// Code of bfloat16 in the format.
const BFLOAT16: i32 = 16;

impl ElemType {
    /// The element type of a code of the format, or `None` for one the reader does not take.
    #[must_use]
    pub fn from_code(code: i32) -> Option<ElemType> {
        match code {
            FLOAT16 => Some(ElemType::Float16),
            BFLOAT16 => Some(ElemType::BFloat16),
            c => DataType::from_format_code(c).ok().map(ElemType::Tensor),
        }
    }

    /// Bytes of an element.
    #[must_use]
    pub fn size(self) -> usize {
        match self {
            ElemType::Tensor(t) => t.size(),
            ElemType::Float16 | ElemType::BFloat16 => 2,
        }
    }

    pub(crate) fn of(code: i32, value: &str) -> Result<ElemType, OnnxError> {
        ElemType::from_code(code)
            .ok_or_else(|| OnnxError::UnsupportedElementType { value: value.to_string(), code })
    }
}

/// An opset the model or a function imports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpsetId<'a> {
    /// The domain; empty for the standard one.
    pub domain: &'a str,
    /// The version.
    pub version: i64,
}

/// A dimension of a shape in the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DimProto<'a> {
    /// A fixed size.
    Value(i64),
    /// A named size.
    Param(&'a str),
    /// No size and no name.
    Unknown,
}

/// The type of a value: a dense tensor, with its shape if the file gives one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeInfo<'a> {
    /// Element type.
    pub elem: ElemType,
    /// Shape; `None` when the rank is not known.
    pub shape: Option<Vec<DimProto<'a>>>,
}

/// A value with its name and its type.
#[derive(Clone, Debug, PartialEq)]
pub struct ValueInfo<'a> {
    /// Name.
    pub name: &'a str,
    /// Type, if the file gives one.
    pub ty: Option<TypeInfo<'a>>,
}

/// A dense tensor: a weight of the graph or the value of an attribute.
#[derive(Clone, Debug, PartialEq)]
pub struct TensorProto<'a> {
    /// Name; empty in an attribute.
    pub name: &'a str,
    /// Element type.
    pub elem: ElemType,
    /// Dimensions, each 0 or more.
    pub dims: Vec<i64>,
    /// The elements little-endian in row-major order: borrowed from the file or from its external data, or decoded
    /// from the typed fields of the format. Bools are 0 or 1.
    pub data: Cow<'a, [u8]>,
}

/// Type of an attribute, with its code in the format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributeKind {
    /// One float.
    Float,
    /// One integer.
    Int,
    /// One string of bytes.
    String,
    /// One tensor.
    Tensor,
    /// One graph.
    Graph,
    /// One type.
    TypeProto,
    /// Floats.
    Floats,
    /// Integers.
    Ints,
    /// Strings.
    Strings,
    /// Tensors.
    Tensors,
    /// Graphs.
    Graphs,
    /// Types.
    TypeProtos,
}

const SPARSE_TENSOR: i64 = 11;
const SPARSE_TENSORS: i64 = 12;

impl AttributeKind {
    /// Code of the type in the format.
    #[must_use]
    pub const fn code(self) -> i64 {
        match self {
            AttributeKind::Float => 1,
            AttributeKind::Int => 2,
            AttributeKind::String => 3,
            AttributeKind::Tensor => 4,
            AttributeKind::Graph => 5,
            AttributeKind::Floats => 6,
            AttributeKind::Ints => 7,
            AttributeKind::Strings => 8,
            AttributeKind::Tensors => 9,
            AttributeKind::Graphs => 10,
            AttributeKind::TypeProto => 13,
            AttributeKind::TypeProtos => 14,
        }
    }

    /// Every type.
    pub const ALL: [AttributeKind; 12] = [
        AttributeKind::Float,
        AttributeKind::Int,
        AttributeKind::String,
        AttributeKind::Tensor,
        AttributeKind::Graph,
        AttributeKind::TypeProto,
        AttributeKind::Floats,
        AttributeKind::Ints,
        AttributeKind::Strings,
        AttributeKind::Tensors,
        AttributeKind::Graphs,
        AttributeKind::TypeProtos,
    ];

    /// The type of a code.
    #[must_use]
    pub fn from_code(code: i64) -> Option<AttributeKind> {
        AttributeKind::ALL.into_iter().find(|k| k.code() == code)
    }

    /// The field of the attribute message that holds a value of this type.
    const fn field(self) -> u32 {
        match self {
            AttributeKind::Float => 2,
            AttributeKind::Int => 3,
            AttributeKind::String => 4,
            AttributeKind::Tensor => 5,
            AttributeKind::Graph => 6,
            AttributeKind::TypeProto => 14,
            AttributeKind::Floats => 7,
            AttributeKind::Ints => 8,
            AttributeKind::Strings => 9,
            AttributeKind::Tensors => 10,
            AttributeKind::Graphs => 11,
            AttributeKind::TypeProtos => 15,
        }
    }

    fn from_field(field: u32) -> Option<AttributeKind> {
        AttributeKind::ALL.into_iter().find(|k| k.field() == field)
    }
}

/// The value of an attribute.
#[derive(Clone, Debug, PartialEq)]
pub enum AttributeValue<'a> {
    /// One float.
    Float(f32),
    /// One integer.
    Int(i64),
    /// One string of bytes.
    String(&'a [u8]),
    /// One tensor.
    Tensor(TensorProto<'a>),
    /// One graph.
    Graph(Graph<'a>),
    /// One type.
    TypeProto(TypeInfo<'a>),
    /// Floats.
    Floats(Vec<f32>),
    /// Integers.
    Ints(Vec<i64>),
    /// Strings of bytes.
    Strings(Vec<&'a [u8]>),
    /// Tensors.
    Tensors(Vec<TensorProto<'a>>),
    /// Graphs.
    Graphs(Vec<Graph<'a>>),
    /// Types.
    TypeProtos(Vec<TypeInfo<'a>>),
}

impl AttributeValue<'_> {
    /// The type of the value.
    #[must_use]
    pub fn kind(&self) -> AttributeKind {
        match self {
            AttributeValue::Float(_) => AttributeKind::Float,
            AttributeValue::Int(_) => AttributeKind::Int,
            AttributeValue::String(_) => AttributeKind::String,
            AttributeValue::Tensor(_) => AttributeKind::Tensor,
            AttributeValue::Graph(_) => AttributeKind::Graph,
            AttributeValue::TypeProto(_) => AttributeKind::TypeProto,
            AttributeValue::Floats(_) => AttributeKind::Floats,
            AttributeValue::Ints(_) => AttributeKind::Ints,
            AttributeValue::Strings(_) => AttributeKind::Strings,
            AttributeValue::Tensors(_) => AttributeKind::Tensors,
            AttributeValue::Graphs(_) => AttributeKind::Graphs,
            AttributeValue::TypeProtos(_) => AttributeKind::TypeProtos,
        }
    }
}

/// An attribute of a node.
#[derive(Clone, Debug, PartialEq)]
pub struct Attribute<'a> {
    /// Name.
    pub name: &'a str,
    /// In a function's body, the attribute of the function whose value this one takes when the function is expanded.
    pub ref_attr_name: Option<&'a str>,
    /// Type.
    pub kind: AttributeKind,
    /// Value; `None` only for a reference to a function's attribute that carries none.
    pub value: Option<AttributeValue<'a>>,
}

/// A node of a graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Node<'a> {
    /// Name; may be empty.
    pub name: &'a str,
    /// Operator.
    pub op_type: &'a str,
    /// Domain of the operator; empty for the standard one.
    pub domain: &'a str,
    /// Overload of a function of the model.
    pub overload: &'a str,
    /// Names of the inputs; an empty name is a missing optional input.
    pub inputs: Vec<&'a str>,
    /// Names of the outputs; an empty name is an output not produced.
    pub outputs: Vec<&'a str>,
    /// Attributes.
    pub attributes: Vec<Attribute<'a>>,
}

impl<'a> Node<'a> {
    /// The graphs of the node's attributes.
    pub fn subgraphs(&self) -> impl Iterator<Item = &Graph<'a>> {
        self.attributes.iter().flat_map(|a| match &a.value {
            Some(AttributeValue::Graph(g)) => std::slice::from_ref(g),
            Some(AttributeValue::Graphs(gs)) => gs.as_slice(),
            _ => &[],
        })
    }

    /// The attribute of a name.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&Attribute<'a>> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

/// A graph: its nodes, its weights and its values.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Graph<'a> {
    /// Name.
    pub name: &'a str,
    /// Nodes, in the order of the file.
    pub nodes: Vec<Node<'a>>,
    /// Weights.
    pub initializers: Vec<TensorProto<'a>>,
    /// Inputs.
    pub inputs: Vec<ValueInfo<'a>>,
    /// Outputs.
    pub outputs: Vec<ValueInfo<'a>>,
    /// Types of other values.
    pub value_info: Vec<ValueInfo<'a>>,
}

/// A function of the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Function<'a> {
    /// Name, its operator.
    pub name: &'a str,
    /// Domain.
    pub domain: &'a str,
    /// Overload.
    pub overload: &'a str,
    /// Names of the inputs.
    pub inputs: Vec<&'a str>,
    /// Names of the outputs.
    pub outputs: Vec<&'a str>,
    /// Names of its attributes without a default.
    pub attributes: Vec<&'a str>,
    /// Its attributes with a default.
    pub attribute_protos: Vec<Attribute<'a>>,
    /// Body.
    pub nodes: Vec<Node<'a>>,
    /// Opsets of the body.
    pub opset_import: Vec<OpsetId<'a>>,
    /// Types of values of the body.
    pub value_info: Vec<ValueInfo<'a>>,
}

/// A model.
#[derive(Clone, Debug, PartialEq)]
pub struct Model<'a> {
    /// IR version.
    pub ir_version: i64,
    /// Opsets the model imports.
    pub opset_import: Vec<OpsetId<'a>>,
    /// Tool that wrote the model.
    pub producer_name: &'a str,
    /// Its version.
    pub producer_version: &'a str,
    /// Domain of the model.
    pub domain: &'a str,
    /// Version of the model.
    pub model_version: i64,
    /// The main graph.
    pub graph: Graph<'a>,
    /// Functions of the model.
    pub functions: Vec<Function<'a>>,
    /// Metadata, key and value.
    pub metadata: Vec<(&'a str, &'a str)>,
}

/// State of one read: its limits, the caller's external files and what has been counted.
pub(crate) struct Ctx<'a, 'c> {
    pub(crate) limits: &'c Limits,
    pub(crate) files: &'c dyn ExternalFiles<'a>,
    nodes: usize,
    tensors: usize,
}

impl Ctx<'_, '_> {
    /// One message deeper.
    pub(crate) fn deeper(&self, depth: usize) -> Result<usize, OnnxError> {
        let d = depth + 1;
        if d > self.limits.max_message_depth {
            return Err(OnnxError::TooDeep { limit: self.limits.max_message_depth });
        }
        Ok(d)
    }

    pub(crate) fn count_tensor(&mut self) -> Result<(), OnnxError> {
        self.tensors += 1;
        if self.tensors > self.limits.max_tensors {
            return Err(OnnxError::TooManyTensors { limit: self.limits.max_tensors });
        }
        Ok(())
    }

    fn count_node(&mut self) -> Result<(), OnnxError> {
        self.nodes += 1;
        if self.nodes > self.limits.max_nodes {
            return Err(OnnxError::TooManyNodes { limit: self.limits.max_nodes });
        }
        Ok(())
    }
}

/// Sets a singular message field, refusing a second one.
fn once<T>(
    slot: &mut Option<T>,
    value: T,
    message: &'static str,
    field: &'static str,
) -> Result<(), OnnxError> {
    if slot.replace(value).is_some() {
        return Err(OnnxError::DuplicateField { message, field });
    }
    Ok(())
}

/// Reads a tensor written alone in a file, as the format's test data writes the inputs and outputs of a case: its data
/// inside the file, with the same checks as a weight of a model.
///
/// # Errors
///
/// [`OnnxError`] for a tensor the reader refuses, its data in another file included.
pub fn read_tensor<'a>(bytes: &'a [u8], limits: &Limits) -> Result<TensorProto<'a>, OnnxError> {
    if bytes.len() > limits.max_bytes {
        return Err(OnnxError::TooLarge { len: bytes.len(), limit: limits.max_bytes });
    }
    let mut ctx = Ctx { limits, files: &NoExternalFiles, nodes: 0, tensors: 0 };
    tensor_proto::parse_tensor(bytes, &mut ctx, 0)
}

/// Reads a model.
pub(crate) fn parse_model<'a>(
    bytes: &'a [u8],
    limits: &Limits,
    files: &dyn ExternalFiles<'a>,
) -> Result<Model<'a>, OnnxError> {
    let mut ctx = Ctx { limits, files, nodes: 0, tensors: 0 };
    let depth = ctx.deeper(0)?;
    let mut r = Reader::new(bytes);
    let mut ir_version = None;
    let mut graph = None;
    let mut model = Model {
        ir_version: 0,
        opset_import: Vec::new(),
        producer_name: "",
        producer_version: "",
        domain: "",
        model_version: 0,
        graph: Graph::default(),
        functions: Vec::new(),
        metadata: Vec::new(),
    };
    while let Some((field, v)) = r.field()? {
        match field {
            1 => ir_version = Some(v.as_i64(field)?),
            2 => model.producer_name = v.as_str(field)?,
            3 => model.producer_version = v.as_str(field)?,
            4 => model.domain = v.as_str(field)?,
            5 => model.model_version = v.as_i64(field)?,
            7 => once(
                &mut graph,
                parse_graph(v.as_bytes(field)?, &mut ctx, depth, 0)?,
                "model",
                "graph",
            )?,
            8 => model.opset_import.push(parse_opset(v.as_bytes(field)?, &ctx, depth)?),
            14 => model.metadata.push(parse_entry(v.as_bytes(field)?, &ctx, depth)?),
            25 => model.functions.push(parse_function(v.as_bytes(field)?, &mut ctx, depth)?),
            _ => {}
        }
    }
    model.ir_version = ir_version.ok_or(OnnxError::MissingIrVersion)?;
    if model.ir_version > super::MAX_IR_VERSION {
        return Err(OnnxError::IrVersionTooNew { version: model.ir_version });
    }
    model.graph = graph.ok_or(OnnxError::MissingGraph)?;
    Ok(model)
}

fn parse_opset<'a>(
    bytes: &'a [u8],
    ctx: &Ctx<'a, '_>,
    depth: usize,
) -> Result<OpsetId<'a>, OnnxError> {
    ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut o = OpsetId { domain: "", version: 0 };
    while let Some((field, v)) = r.field()? {
        match field {
            1 => o.domain = v.as_str(field)?,
            2 => o.version = v.as_i64(field)?,
            _ => {}
        }
    }
    Ok(o)
}

/// A key and its value.
pub(crate) fn parse_entry<'a>(
    bytes: &'a [u8],
    ctx: &Ctx<'a, '_>,
    depth: usize,
) -> Result<(&'a str, &'a str), OnnxError> {
    parse_entry_with_presence(bytes, ctx, depth).map(|(k, v)| (k.unwrap_or(""), v.unwrap_or("")))
}

/// A key and its value, each `None` when the file does not write it.
pub(crate) fn parse_entry_with_presence<'a>(
    bytes: &'a [u8],
    ctx: &Ctx<'a, '_>,
    depth: usize,
) -> Result<(Option<&'a str>, Option<&'a str>), OnnxError> {
    ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let (mut key, mut value) = (None, None);
    while let Some((field, v)) = r.field()? {
        match field {
            1 => key = Some(v.as_str(field)?),
            2 => value = Some(v.as_str(field)?),
            _ => {}
        }
    }
    Ok((key, value))
}

fn parse_graph<'a>(
    bytes: &'a [u8],
    ctx: &mut Ctx<'a, '_>,
    depth: usize,
    graph_depth: usize,
) -> Result<Graph<'a>, OnnxError> {
    if graph_depth > ctx.limits.max_subgraph_depth {
        return Err(OnnxError::SubgraphTooDeep { limit: ctx.limits.max_subgraph_depth });
    }
    let depth = ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut g = Graph::default();
    while let Some((field, v)) = r.field()? {
        match field {
            1 => g.nodes.push(parse_node(v.as_bytes(field)?, ctx, depth, graph_depth)?),
            2 => g.name = v.as_str(field)?,
            5 => g.initializers.push(tensor_proto::parse_tensor(v.as_bytes(field)?, ctx, depth)?),
            11 => g.inputs.push(parse_value_info(v.as_bytes(field)?, ctx, depth)?),
            12 => g.outputs.push(parse_value_info(v.as_bytes(field)?, ctx, depth)?),
            13 => g.value_info.push(parse_value_info(v.as_bytes(field)?, ctx, depth)?),
            15 => {
                let name = sparse_name(v.as_bytes(field)?, ctx, depth)?;
                return Err(OnnxError::UnsupportedValueType {
                    value: name.to_string(),
                    kind: "sparse tensor",
                });
            }
            _ => {}
        }
    }
    Ok(g)
}

/// The name of a sparse tensor, from the name of its values.
fn sparse_name<'a>(bytes: &'a [u8], ctx: &Ctx<'a, '_>, depth: usize) -> Result<&'a str, OnnxError> {
    let depth = ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut name = "";
    while let Some((field, v)) = r.field()? {
        if field == 1 {
            ctx.deeper(depth)?;
            let mut t = Reader::new(v.as_bytes(field)?);
            while let Some((f, tv)) = t.field()? {
                if f == 8 {
                    name = tv.as_str(f)?;
                }
            }
        }
    }
    Ok(name)
}

fn parse_node<'a>(
    bytes: &'a [u8],
    ctx: &mut Ctx<'a, '_>,
    depth: usize,
    graph_depth: usize,
) -> Result<Node<'a>, OnnxError> {
    ctx.count_node()?;
    let depth = ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut n = Node {
        name: "",
        op_type: "",
        domain: "",
        overload: "",
        inputs: Vec::new(),
        outputs: Vec::new(),
        attributes: Vec::new(),
    };
    while let Some((field, v)) = r.field()? {
        match field {
            1 => n.inputs.push(v.as_str(field)?),
            2 => n.outputs.push(v.as_str(field)?),
            3 => n.name = v.as_str(field)?,
            4 => n.op_type = v.as_str(field)?,
            5 => n.attributes.push(parse_attribute(v.as_bytes(field)?, ctx, depth, graph_depth)?),
            7 => n.domain = v.as_str(field)?,
            8 => n.overload = v.as_str(field)?,
            _ => {}
        }
    }
    Ok(n)
}

fn parse_value_info<'a>(
    bytes: &'a [u8],
    ctx: &Ctx<'a, '_>,
    depth: usize,
) -> Result<ValueInfo<'a>, OnnxError> {
    let depth = ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut name = "";
    let mut ty_bytes = None;
    while let Some((field, v)) = r.field()? {
        match field {
            1 => name = v.as_str(field)?,
            2 => once(&mut ty_bytes, v.as_bytes(field)?, "value_info", "type")?,
            _ => {}
        }
    }
    let ty = ty_bytes.map(|b| parse_type_if_set(b, name, ctx, depth)).transpose()?.flatten();
    Ok(ValueInfo { name, ty })
}

/// A type of the format; only a dense tensor is taken.
fn parse_type<'a>(
    bytes: &'a [u8],
    value: &str,
    ctx: &Ctx<'a, '_>,
    depth: usize,
) -> Result<TypeInfo<'a>, OnnxError> {
    parse_type_if_set(bytes, value, ctx, depth)?.ok_or(OnnxError::UnsupportedValueType {
        value: value.to_string(),
        kind: "value without type",
    })
}

/// [`parse_type`] of a value's type, `None` for a type set to no kind (an empty `TypeProto`), which the original's
/// `NodeArg` keeps as no type.
fn parse_type_if_set<'a>(
    bytes: &'a [u8],
    value: &str,
    ctx: &Ctx<'a, '_>,
    depth: usize,
) -> Result<Option<TypeInfo<'a>>, OnnxError> {
    let depth = ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut tensor = None;
    while let Some((field, v)) = r.field()? {
        let kind = match field {
            1 => {
                once(&mut tensor, v.as_bytes(field)?, "type", "tensor_type")?;
                continue;
            }
            4 => "sequence",
            5 => "map",
            8 => "sparse tensor",
            9 => "optional value",
            _ => continue,
        };
        return Err(OnnxError::UnsupportedValueType { value: value.to_string(), kind });
    }
    let Some(bytes) = tensor else { return Ok(None) };
    let depth = ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut elem = 0i32;
    let mut shape = None;
    while let Some((field, v)) = r.field()? {
        match field {
            1 => elem = v.as_i32(field)?,
            2 => once(
                &mut shape,
                parse_shape(v.as_bytes(field)?, value, ctx, depth)?,
                "tensor_type",
                "shape",
            )?,
            _ => {}
        }
    }
    Ok(Some(TypeInfo { elem: ElemType::of(elem, value)?, shape }))
}

fn parse_shape<'a>(
    bytes: &'a [u8],
    value: &str,
    ctx: &Ctx<'a, '_>,
    depth: usize,
) -> Result<Vec<DimProto<'a>>, OnnxError> {
    let depth = ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut dims = Vec::new();
    while let Some((field, v)) = r.field()? {
        if field != 1 {
            continue;
        }
        if dims.len() == MAX_RANK {
            return Err(OnnxError::RankTooLarge { value: value.to_string(), rank: MAX_RANK + 1 });
        }
        ctx.deeper(depth)?;
        let mut d = Reader::new(v.as_bytes(field)?);
        let mut dim = DimProto::Unknown;
        while let Some((f, dv)) = d.field()? {
            match f {
                1 => {
                    // A negative size of a value's type is cleared, as the original's `RemoveInvalidValues`
                    // does when it loads a graph: the size is unknown.
                    let size = dv.as_i64(f)?;
                    dim = if size < 0 { DimProto::Unknown } else { DimProto::Value(size) };
                }
                2 => dim = DimProto::Param(dv.as_str(f)?),
                _ => {}
            }
        }
        dims.push(dim);
    }
    Ok(dims)
}

/// The fields of an attribute as read, before its type decides its value.
#[derive(Default)]
struct RawAttribute<'a> {
    name: &'a str,
    ref_attr_name: Option<&'a str>,
    kind: Option<i64>,
    seen: Vec<AttributeKind>,
    sparse: bool,
    f: f32,
    i: i64,
    s: &'a [u8],
    t: Option<TensorProto<'a>>,
    g: Option<Graph<'a>>,
    tp: Option<TypeInfo<'a>>,
    floats: Vec<f32>,
    ints: Vec<i64>,
    strings: Vec<&'a [u8]>,
    tensors: Vec<TensorProto<'a>>,
    graphs: Vec<Graph<'a>>,
    type_protos: Vec<TypeInfo<'a>>,
}

fn parse_attribute<'a>(
    bytes: &'a [u8],
    ctx: &mut Ctx<'a, '_>,
    depth: usize,
    graph_depth: usize,
) -> Result<Attribute<'a>, OnnxError> {
    let depth = ctx.deeper(depth)?;
    let mut a = RawAttribute::default();
    let mut r = Reader::new(bytes);
    while let Some((field, v)) = r.field()? {
        if let Some(kind) = AttributeKind::from_field(field)
            && !a.seen.contains(&kind)
        {
            a.seen.push(kind);
        }
        match field {
            1 => a.name = v.as_str(field)?,
            20 => a.kind = Some(v.as_i64(field)?),
            21 => a.ref_attr_name = Some(v.as_str(field)?),
            2 => a.f = v.as_f32(field)?,
            3 => a.i = v.as_i64(field)?,
            4 => a.s = v.as_bytes(field)?,
            5 => once(
                &mut a.t,
                tensor_proto::parse_tensor(v.as_bytes(field)?, ctx, depth)?,
                "attribute",
                "t",
            )?,
            6 => once(
                &mut a.g,
                parse_graph(v.as_bytes(field)?, ctx, depth, graph_depth + 1)?,
                "attribute",
                "g",
            )?,
            14 => once(
                &mut a.tp,
                parse_type(v.as_bytes(field)?, a.name, ctx, depth)?,
                "attribute",
                "tp",
            )?,
            7 => Repeated::of(v).fixed(field, 4, |b| {
                a.floats.push(f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            })?,
            8 => Repeated::of(v).varints(field, |x| a.ints.push(x as i64))?,
            9 => a.strings.push(v.as_bytes(field)?),
            10 => a.tensors.push(tensor_proto::parse_tensor(v.as_bytes(field)?, ctx, depth)?),
            11 => a.graphs.push(parse_graph(v.as_bytes(field)?, ctx, depth, graph_depth + 1)?),
            15 => a.type_protos.push(parse_type(v.as_bytes(field)?, a.name, ctx, depth)?),
            22 | 23 => a.sparse = true,
            _ => {}
        }
    }
    attribute_value(a)
}

/// The value of an attribute from its declared type, or from its only value field when the type is not written, as
/// the format's checker asks: one value field, and the one of its type.
fn attribute_value(a: RawAttribute<'_>) -> Result<Attribute<'_>, OnnxError> {
    let name = a.name;
    let mismatch = || OnnxError::AttributeType { attribute: name.to_string() };
    if a.sparse || matches!(a.kind, Some(SPARSE_TENSOR | SPARSE_TENSORS)) {
        return Err(OnnxError::UnsupportedAttribute {
            attribute: name.to_string(),
            kind: "sparse tensor",
        });
    }
    let kind = match a.kind.filter(|&k| k != 0) {
        Some(code) => AttributeKind::from_code(code).ok_or_else(mismatch)?,
        None => match a.seen.as_slice() {
            [only] => *only,
            _ => return Err(mismatch()),
        },
    };
    if a.seen.iter().any(|&k| k != kind) {
        return Err(mismatch());
    }
    // A reference to a function's attribute carries no value; a value of its type is required otherwise, except for
    // the repeated types, where no element is an empty list, and the scalar types, whose field a writer leaves out
    // when it holds the default (0, 0.0, no bytes): the original's checker allows no value field for them and its
    // reader takes the default.
    let has_value = a.seen.contains(&kind);
    let defaults_when_absent = matches!(
        kind,
        AttributeKind::Float
            | AttributeKind::Int
            | AttributeKind::String
            | AttributeKind::Floats
            | AttributeKind::Ints
            | AttributeKind::Strings
            | AttributeKind::Tensors
            | AttributeKind::Graphs
            | AttributeKind::TypeProtos
    );
    if !has_value && a.ref_attr_name.is_some() {
        return Ok(Attribute { name, ref_attr_name: a.ref_attr_name, kind, value: None });
    }
    if !has_value && !defaults_when_absent {
        return Err(mismatch());
    }
    let value = match kind {
        AttributeKind::Float => AttributeValue::Float(a.f),
        AttributeKind::Int => AttributeValue::Int(a.i),
        AttributeKind::String => AttributeValue::String(a.s),
        AttributeKind::Tensor => AttributeValue::Tensor(a.t.ok_or_else(mismatch)?),
        AttributeKind::Graph => AttributeValue::Graph(a.g.ok_or_else(mismatch)?),
        AttributeKind::TypeProto => AttributeValue::TypeProto(a.tp.ok_or_else(mismatch)?),
        AttributeKind::Floats => AttributeValue::Floats(a.floats),
        AttributeKind::Ints => AttributeValue::Ints(a.ints),
        AttributeKind::Strings => AttributeValue::Strings(a.strings),
        AttributeKind::Tensors => AttributeValue::Tensors(a.tensors),
        AttributeKind::Graphs => AttributeValue::Graphs(a.graphs),
        AttributeKind::TypeProtos => AttributeValue::TypeProtos(a.type_protos),
    };
    Ok(Attribute { name, ref_attr_name: a.ref_attr_name, kind, value: Some(value) })
}

fn parse_function<'a>(
    bytes: &'a [u8],
    ctx: &mut Ctx<'a, '_>,
    depth: usize,
) -> Result<Function<'a>, OnnxError> {
    let depth = ctx.deeper(depth)?;
    let mut r = Reader::new(bytes);
    let mut f = Function {
        name: "",
        domain: "",
        overload: "",
        inputs: Vec::new(),
        outputs: Vec::new(),
        attributes: Vec::new(),
        attribute_protos: Vec::new(),
        nodes: Vec::new(),
        opset_import: Vec::new(),
        value_info: Vec::new(),
    };
    while let Some((field, v)) = r.field()? {
        match field {
            1 => f.name = v.as_str(field)?,
            4 => f.inputs.push(v.as_str(field)?),
            5 => f.outputs.push(v.as_str(field)?),
            6 => f.attributes.push(v.as_str(field)?),
            7 => f.nodes.push(parse_node(v.as_bytes(field)?, ctx, depth, 0)?),
            9 => f.opset_import.push(parse_opset(v.as_bytes(field)?, ctx, depth)?),
            10 => f.domain = v.as_str(field)?,
            11 => f.attribute_protos.push(parse_attribute(v.as_bytes(field)?, ctx, depth, 0)?),
            12 => f.value_info.push(parse_value_info(v.as_bytes(field)?, ctx, depth)?),
            13 => f.overload = v.as_str(field)?,
            _ => {}
        }
    }
    Ok(f)
}
