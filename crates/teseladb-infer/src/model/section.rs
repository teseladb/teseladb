//! The graph section of the model file (026 FR-119, `contracts/graph-runtime.md`, «Sección de grafo del fichero de
//! modelo»): its writing and its reading over the borrowed bytes the reader of the model file lends.
//!
//! The section is the executor's own encoding, with little-endian integers and lengths before what they count, and
//! no field names another file: a weight is the index of its tensor in the table of tensors of the same model file.
//! Its parts, in order: the version of the encoding, the opsets by domain, and the main graph. A graph is its name,
//! its values with their type and shape (fixed, named or unknown dimensions), its inputs and outputs, its weights, and
//! its nodes in topological order, each with its operator by domain, name and version, the indices of the values it
//! reads and writes (`u32::MAX` for none) and its attributes with their type; a subgraph has the same form, nested.
//!
//! The same model gives the same bytes. Reading checks every length against the bytes left before it takes them,
//! reserves nothing for a count the bytes do not hold, limits the depth of subgraphs and the nodes as it goes, refuses
//! bytes after the end, and passes the graph read through [`super::check::check_model`]. Names and inline tensors are
//! copied out of the section; the weights stay in the model file.
//!
//! ```text
//! section   = u32 version, u32 count, opset*, graph
//! opset     = str domain, i64 version
//! graph     = str name, u32 count, value*, ids inputs, ids outputs, u32 count, (u32 value, u32 tensor)*,
//!             u32 count, node*
//! value     = str name, u8 0 | u8 1 type
//! type      = u8 element type (format code), u8 0 | u8 1 u8 rank dim*
//! dim       = u8 0 u64 size | u8 1 str name | u8 2
//! node      = str name, str domain, str operator, i64 version, ids inputs, ids outputs, u32 count, attribute*
//! attribute = str name, u8 type (format code), value
//! tensor    = u8 0 u8 element type u8 rank u64* bytes | u8 1 u32 index
//! str       = u32 length, UTF-8 bytes;  bytes = u32 length, bytes;  ids = u32 count, u32*
//! ```

use super::GraphError;
use super::attribute::{AttrValue, Attribute, TensorValue};
use super::check::{GraphLimits, check_model};
use super::graph::{Graph, Initializer, Model, Opset, Value, ValueType};
use super::node::Node;
use crate::tensor::{DataType, Dim, MAX_RANK, SymbolicShape};

/// Version of the encoding.
pub const SECTION_VERSION: u32 = 1;

/// Index written for a missing optional value.
const NONE: u32 = u32::MAX;

const DIM_VALUE: u8 = 0;
const DIM_PARAM: u8 = 1;
const DIM_UNKNOWN: u8 = 2;
const TENSOR_INLINE: u8 = 0;
const TENSOR_TABLE: u8 = 1;

/// Codes of the attribute types, those of the format.
const A_FLOAT: u8 = 1;
const A_INT: u8 = 2;
const A_STRING: u8 = 3;
const A_TENSOR: u8 = 4;
const A_GRAPH: u8 = 5;
const A_FLOATS: u8 = 6;
const A_INTS: u8 = 7;
const A_STRINGS: u8 = 8;
const A_TENSORS: u8 = 9;
const A_GRAPHS: u8 = 10;
const A_TYPE: u8 = 13;
const A_TYPES: u8 = 14;

/// Writes the graph section of a model, with the default limits.
///
/// # Errors
///
/// [`GraphError::SectionTooLarge`] for a section over 64 MiB.
pub fn write_section(model: &Model) -> Result<Vec<u8>, GraphError> {
    write_section_with(model, &GraphLimits::default())
}

/// Writes the graph section of a model.
///
/// # Errors
///
/// [`GraphError::SectionTooLarge`] for a section over the limit, [`GraphError::FunctionsNotExpanded`] for a model
/// with functions (the section holds the graph with its functions expanded).
pub fn write_section_with(model: &Model, limits: &GraphLimits) -> Result<Vec<u8>, GraphError> {
    if !model.functions.is_empty() {
        return Err(GraphError::FunctionsNotExpanded { count: model.functions.len() });
    }
    let mut w = Writer(Vec::new());
    w.u32(SECTION_VERSION);
    w.len(model.opsets.len());
    for o in &model.opsets {
        w.str(&o.domain);
        w.i64(o.version);
    }
    w.graph(&model.graph);
    if w.0.len() > limits.max_section_bytes {
        return Err(GraphError::SectionTooLarge {
            len: w.0.len(),
            limit: limits.max_section_bytes,
        });
    }
    Ok(w.0)
}

/// Reads a graph section whose weights point into a table of `tensor_count` tensors, with the default limits.
///
/// # Errors
///
/// [`GraphError`] for a section cut short, with a false length or tag, or whose graph does not pass its checks.
pub fn read_section(bytes: &[u8], tensor_count: usize) -> Result<Model, GraphError> {
    read_section_with(bytes, tensor_count, &GraphLimits::default())
}

/// Reads a graph section, as [`read_section`] with the given limits.
///
/// # Errors
///
/// As [`read_section`].
pub fn read_section_with(
    bytes: &[u8],
    tensor_count: usize,
    limits: &GraphLimits,
) -> Result<Model, GraphError> {
    if bytes.len() > limits.max_section_bytes {
        return Err(GraphError::SectionTooLarge {
            len: bytes.len(),
            limit: limits.max_section_bytes,
        });
    }
    let mut r = Reader { data: bytes, pos: 0, limits, nodes: 0 };
    let version = r.u32()?;
    if version != SECTION_VERSION {
        return Err(GraphError::SectionVersion { version });
    }
    let mut opsets = Vec::new();
    for _ in 0..r.u32()? {
        opsets.push(Opset { domain: r.str()?, version: r.i64()? });
    }
    let graph = r.graph(0)?;
    let left = bytes.len() - r.pos;
    if left > 0 {
        return Err(GraphError::SectionTrailing { len: left });
    }
    let model = Model { opsets, graph, functions: Vec::new() };
    check_model(&model, tensor_count, limits)?;
    Ok(model)
}

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn len(&mut self, n: usize) {
        // Every count of a model is far under u32::MAX: the limits of nodes, tensors and section bytes bound them.
        self.u32(n as u32);
    }

    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn bytes(&mut self, b: &[u8]) {
        self.len(b.len());
        self.0.extend_from_slice(b);
    }

    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    fn ids(&mut self, ids: &[u32]) {
        self.len(ids.len());
        ids.iter().for_each(|&i| self.u32(i));
    }

    fn optional_ids(&mut self, ids: &[Option<u32>]) {
        self.len(ids.len());
        ids.iter().for_each(|i| self.u32(i.unwrap_or(NONE)));
    }

    fn value_type(&mut self, ty: &ValueType) {
        // A format code of the eleven types fits in a byte.
        self.u8(ty.dtype.format_code() as u8);
        match &ty.shape {
            None => self.u8(0),
            Some(shape) => {
                self.u8(1);
                // A shape has at most eight dimensions.
                self.u8(shape.rank() as u8);
                for d in shape.dims() {
                    match d {
                        Dim::Value(v) => {
                            self.u8(DIM_VALUE);
                            self.u64(*v as u64);
                        }
                        Dim::Param(p) => {
                            self.u8(DIM_PARAM);
                            self.str(p);
                        }
                        Dim::Unknown => self.u8(DIM_UNKNOWN),
                    }
                }
            }
        }
    }

    fn tensor(&mut self, t: &TensorValue) {
        match t {
            TensorValue::Inline { dtype, dims, data } => {
                self.u8(TENSOR_INLINE);
                self.u8(dtype.format_code() as u8);
                self.u8(dims.len() as u8);
                dims.iter().for_each(|&d| self.u64(d as u64));
                self.bytes(data);
            }
            TensorValue::Table(index) => {
                self.u8(TENSOR_TABLE);
                self.u32(*index);
            }
        }
    }

    fn graph(&mut self, g: &Graph) {
        self.str(&g.name);
        self.len(g.values.len());
        for v in &g.values {
            self.str(&v.name);
            match &v.ty {
                None => self.u8(0),
                Some(ty) => {
                    self.u8(1);
                    self.value_type(ty);
                }
            }
        }
        self.ids(&g.inputs);
        self.ids(&g.outputs);
        self.len(g.initializers.len());
        for i in &g.initializers {
            self.u32(i.value);
            self.u32(i.tensor);
        }
        self.len(g.nodes.len());
        for n in &g.nodes {
            self.node(n);
        }
    }

    fn node(&mut self, n: &Node) {
        self.str(&n.name);
        self.str(&n.domain);
        self.str(&n.op_type);
        self.i64(n.version);
        self.optional_ids(&n.inputs);
        self.optional_ids(&n.outputs);
        self.len(n.attributes.len());
        for a in &n.attributes {
            self.str(&a.name);
            self.attribute(&a.value);
        }
    }

    fn attribute(&mut self, v: &AttrValue) {
        match v {
            AttrValue::Float(f) => {
                self.u8(A_FLOAT);
                self.u32(f.to_bits());
            }
            AttrValue::Int(i) => {
                self.u8(A_INT);
                self.i64(*i);
            }
            AttrValue::String(s) => {
                self.u8(A_STRING);
                self.bytes(s);
            }
            AttrValue::Tensor(t) => {
                self.u8(A_TENSOR);
                self.tensor(t);
            }
            AttrValue::Graph(g) => {
                self.u8(A_GRAPH);
                self.graph(g);
            }
            AttrValue::Type(t) => {
                self.u8(A_TYPE);
                self.value_type(t);
            }
            AttrValue::Floats(v) => {
                self.u8(A_FLOATS);
                self.len(v.len());
                v.iter().for_each(|f| self.u32(f.to_bits()));
            }
            AttrValue::Ints(v) => {
                self.u8(A_INTS);
                self.len(v.len());
                v.iter().for_each(|&i| self.i64(i));
            }
            AttrValue::Strings(v) => {
                self.u8(A_STRINGS);
                self.len(v.len());
                v.iter().for_each(|s| self.bytes(s));
            }
            AttrValue::Tensors(v) => {
                self.u8(A_TENSORS);
                self.len(v.len());
                v.iter().for_each(|t| self.tensor(t));
            }
            AttrValue::Graphs(v) => {
                self.u8(A_GRAPHS);
                self.len(v.len());
                v.iter().for_each(|g| self.graph(g));
            }
            AttrValue::Types(v) => {
                self.u8(A_TYPES);
                self.len(v.len());
                v.iter().for_each(|t| self.value_type(t));
            }
        }
    }
}

struct Reader<'b, 'l> {
    data: &'b [u8],
    pos: usize,
    limits: &'l GraphLimits,
    nodes: usize,
}

impl Reader<'_, '_> {
    fn take(&mut self, n: usize) -> Result<&[u8], GraphError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or(GraphError::SectionTruncated)?;
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], GraphError> {
        let mut out = [0u8; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, GraphError> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> Result<u32, GraphError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, GraphError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, GraphError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn bytes(&mut self) -> Result<Vec<u8>, GraphError> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }

    fn str(&mut self) -> Result<String, GraphError> {
        String::from_utf8(self.bytes()?).map_err(|_| GraphError::SectionUtf8)
    }

    fn ids(&mut self) -> Result<Vec<u32>, GraphError> {
        (0..self.u32()?).map(|_| self.u32()).collect()
    }

    fn optional_ids(&mut self) -> Result<Vec<Option<u32>>, GraphError> {
        (0..self.u32()?).map(|_| self.u32().map(|i| (i != NONE).then_some(i))).collect()
    }

    fn dtype(&mut self) -> Result<DataType, GraphError> {
        let code = self.u8()?;
        DataType::from_format_code(i32::from(code))
            .map_err(|_| GraphError::SectionTag { what: "element type", tag: code })
    }

    fn rank(&mut self) -> Result<usize, GraphError> {
        let rank = usize::from(self.u8()?);
        if rank > MAX_RANK {
            return Err(GraphError::SectionTag { what: "rank", tag: rank as u8 });
        }
        Ok(rank)
    }

    fn size(&mut self) -> Result<usize, GraphError> {
        usize::try_from(self.u64()?)
            .map_err(|_| GraphError::SectionTag { what: "dimension", tag: 0 })
    }

    fn value_type(&mut self) -> Result<ValueType, GraphError> {
        let dtype = self.dtype()?;
        let shape = match self.u8()? {
            0 => None,
            1 => {
                let rank = self.rank()?;
                let mut dims = Vec::with_capacity(rank);
                for _ in 0..rank {
                    dims.push(match self.u8()? {
                        DIM_VALUE => Dim::Value(self.size()?),
                        DIM_PARAM => Dim::Param(self.str()?),
                        DIM_UNKNOWN => Dim::Unknown,
                        tag => return Err(GraphError::SectionTag { what: "dimension", tag }),
                    });
                }
                Some(
                    SymbolicShape::new(dims)
                        .map_err(|error| GraphError::Shape { value: String::new(), error })?,
                )
            }
            tag => return Err(GraphError::SectionTag { what: "shape", tag }),
        };
        Ok(ValueType { dtype, shape })
    }

    fn tensor(&mut self) -> Result<TensorValue, GraphError> {
        match self.u8()? {
            TENSOR_INLINE => {
                let dtype = self.dtype()?;
                let rank = self.rank()?;
                let dims = (0..rank).map(|_| self.size()).collect::<Result<Vec<_>, _>>()?;
                Ok(TensorValue::Inline { dtype, dims, data: self.bytes()? })
            }
            TENSOR_TABLE => Ok(TensorValue::Table(self.u32()?)),
            tag => Err(GraphError::SectionTag { what: "tensor", tag }),
        }
    }

    fn graph(&mut self, depth: usize) -> Result<Graph, GraphError> {
        if depth > self.limits.max_subgraph_depth {
            return Err(GraphError::SubgraphTooDeep { limit: self.limits.max_subgraph_depth });
        }
        let name = self.str()?;
        let mut values = Vec::new();
        for _ in 0..self.u32()? {
            let name = self.str()?;
            let ty = match self.u8()? {
                0 => None,
                1 => Some(self.value_type()?),
                tag => return Err(GraphError::SectionTag { what: "value type", tag }),
            };
            values.push(Value { name, ty });
        }
        let inputs = self.ids()?;
        let outputs = self.ids()?;
        let mut initializers = Vec::new();
        for _ in 0..self.u32()? {
            initializers.push(Initializer { value: self.u32()?, tensor: self.u32()? });
        }
        let mut nodes = Vec::new();
        for _ in 0..self.u32()? {
            self.nodes += 1;
            if self.nodes > self.limits.max_nodes {
                return Err(GraphError::TooManyNodes { limit: self.limits.max_nodes });
            }
            nodes.push(self.node(depth)?);
        }
        Ok(Graph { name, values, inputs, outputs, initializers, nodes })
    }

    fn node(&mut self, depth: usize) -> Result<Node, GraphError> {
        let name = self.str()?;
        let domain = self.str()?;
        let op_type = self.str()?;
        let version = self.i64()?;
        let inputs = self.optional_ids()?;
        let outputs = self.optional_ids()?;
        let mut attributes = Vec::new();
        for _ in 0..self.u32()? {
            let name = self.str()?;
            let value = self.attribute(depth)?;
            attributes.push(Attribute { name, value });
        }
        Ok(Node {
            name,
            domain,
            op_type,
            overload: String::new(),
            version,
            inputs,
            outputs,
            attributes,
        })
    }

    fn attribute(&mut self, depth: usize) -> Result<AttrValue, GraphError> {
        Ok(match self.u8()? {
            A_FLOAT => AttrValue::Float(f32::from_bits(self.u32()?)),
            A_INT => AttrValue::Int(self.i64()?),
            A_STRING => AttrValue::String(self.bytes()?),
            A_TENSOR => AttrValue::Tensor(self.tensor()?),
            A_GRAPH => AttrValue::Graph(self.graph(depth + 1)?),
            A_TYPE => AttrValue::Type(self.value_type()?),
            A_FLOATS => AttrValue::Floats(
                (0..self.u32()?)
                    .map(|_| self.u32().map(f32::from_bits))
                    .collect::<Result<_, _>>()?,
            ),
            A_INTS => {
                AttrValue::Ints((0..self.u32()?).map(|_| self.i64()).collect::<Result<_, _>>()?)
            }
            A_STRINGS => AttrValue::Strings(
                (0..self.u32()?).map(|_| self.bytes()).collect::<Result<_, _>>()?,
            ),
            A_TENSORS => AttrValue::Tensors(
                (0..self.u32()?).map(|_| self.tensor()).collect::<Result<_, _>>()?,
            ),
            A_GRAPHS => AttrValue::Graphs(
                (0..self.u32()?).map(|_| self.graph(depth + 1)).collect::<Result<_, _>>()?,
            ),
            A_TYPES => AttrValue::Types(
                (0..self.u32()?).map(|_| self.value_type()).collect::<Result<_, _>>()?,
            ),
            tag => return Err(GraphError::SectionTag { what: "attribute type", tag }),
        })
    }
}
