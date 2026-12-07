// Origin: f958b49d4155d1e86fe6bca3ffe091619b20b1192783c4d5a5cf59039648ed50
//! What the text syntax describes, with the fields of the format's messages it fills: types, tensors, attributes,
//! nodes, graphs, functions and models, every value named as the text names it.

use crate::schema::AttrType;

/// Codes of the format's element types (`TensorProto.DataType`) the parser reads.
pub mod code {
    /// `float`.
    pub const FLOAT: i32 = 1;
    /// `uint8`.
    pub const UINT8: i32 = 2;
    /// `int8`.
    pub const INT8: i32 = 3;
    /// `uint16`.
    pub const UINT16: i32 = 4;
    /// `int16`.
    pub const INT16: i32 = 5;
    /// `int32`.
    pub const INT32: i32 = 6;
    /// `int64`.
    pub const INT64: i32 = 7;
    /// `string`.
    pub const STRING: i32 = 8;
    /// `bool`.
    pub const BOOL: i32 = 9;
    /// `float16`.
    pub const FLOAT16: i32 = 10;
    /// `double`.
    pub const DOUBLE: i32 = 11;
    /// `uint32`.
    pub const UINT32: i32 = 12;
    /// `uint64`.
    pub const UINT64: i32 = 13;
    /// `complex64`.
    pub const COMPLEX64: i32 = 14;
    /// `complex128`.
    pub const COMPLEX128: i32 = 15;
    /// `bfloat16`.
    pub const BFLOAT16: i32 = 16;
    /// The last code the format defines (`int2`).
    pub const LAST: i32 = 26;
}

/// One dimension of a shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DimText {
    /// `?`: neither a size nor a name.
    Unknown,
    /// A size.
    Value(i64),
    /// A name.
    Param(String),
}

/// A type (`TypeProto`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeText {
    /// A tensor of an element type; no shape for an unknown rank, an empty one for a scalar.
    Tensor {
        /// Element type code.
        elem: i32,
        /// Shape.
        shape: Option<Vec<DimText>>,
    },
    /// A sparse tensor.
    SparseTensor {
        /// Element type code.
        elem: i32,
        /// Shape.
        shape: Option<Vec<DimText>>,
    },
    /// A sequence of a type.
    Sequence(Box<TypeText>),
    /// A map from a primitive type to a type.
    Map {
        /// Key element type code.
        key: i32,
        /// Value type.
        value: Box<TypeText>,
    },
    /// An optional value of a type.
    Optional(Box<TypeText>),
}

/// A tensor (`TensorProto`): its data in the field of its element type.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TensorText {
    /// Name; may be empty.
    pub name: String,
    /// Element type code.
    pub data_type: i32,
    /// Dimensions.
    pub dims: Vec<i64>,
    /// Elements of the types of 32 bits or fewer that are not float.
    pub int32_data: Vec<i32>,
    /// Elements of `int64`.
    pub int64_data: Vec<i64>,
    /// Elements of `uint32` and `uint64`.
    pub uint64_data: Vec<u64>,
    /// Elements of `float` and `complex64`.
    pub float_data: Vec<f32>,
    /// Elements of `double` and `complex128`.
    pub double_data: Vec<f64>,
    /// Elements of `string`.
    pub string_data: Vec<String>,
    /// Where an external tensor is, as key and value pairs; `None` for data in the text.
    pub external_data: Option<Vec<(String, String)>>,
}

/// An attribute (`AttributeProto`): a value, or a reference to an attribute of the enclosing function.
#[derive(Clone, Debug, PartialEq)]
pub struct AttrText {
    /// Name.
    pub name: String,
    /// Its value, which carries its type.
    pub value: AttrTextValue,
}

/// The value of an attribute, of the type of its variant: a value of a type always has it.
#[derive(Clone, Debug, PartialEq)]
pub enum AttrTextValue {
    /// One float.
    Float(f32),
    /// One integer.
    Int(i64),
    /// One string.
    String(String),
    /// One tensor.
    Tensor(TensorText),
    /// One graph.
    Graph(Box<GraphText>),
    /// One type.
    TypeProto(TypeText),
    /// Floats.
    Floats(Vec<f32>),
    /// Integers.
    Ints(Vec<i64>),
    /// Strings.
    Strings(Vec<String>),
    /// The attribute of the enclosing function it refers to (`@name`), of the type the text annotates, if any.
    Ref {
        /// The function's attribute.
        name: String,
        /// The annotated type.
        ty: Option<AttrType>,
    },
    /// A list whose elements the parser does not keep (tensors, graphs, types or sparse tensors), of the type the text
    /// annotates; `None` for a list of no type the parser keeps and no annotation.
    Unkept(Option<AttrType>),
}

impl AttrTextValue {
    /// The type of the value; `None` for an unannotated reference or list of no kept type.
    #[must_use]
    pub fn ty(&self) -> Option<AttrType> {
        match self {
            AttrTextValue::Float(_) => Some(AttrType::Float),
            AttrTextValue::Int(_) => Some(AttrType::Int),
            AttrTextValue::String(_) => Some(AttrType::String),
            AttrTextValue::Tensor(_) => Some(AttrType::Tensor),
            AttrTextValue::Graph(_) => Some(AttrType::Graph),
            AttrTextValue::TypeProto(_) => Some(AttrType::TypeProto),
            AttrTextValue::Floats(_) => Some(AttrType::Floats),
            AttrTextValue::Ints(_) => Some(AttrType::Ints),
            AttrTextValue::Strings(_) => Some(AttrType::Strings),
            AttrTextValue::Ref { ty, .. } | AttrTextValue::Unkept(ty) => *ty,
        }
    }
}

/// A node (`NodeProto`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeText {
    /// Label; `None` when the text gives none.
    pub name: Option<String>,
    /// Domain; empty for the standard one.
    pub domain: String,
    /// Operator.
    pub op_type: String,
    /// Overload of a function, after `:`.
    pub overload: String,
    /// Inputs; an empty name is a missing one.
    pub inputs: Vec<String>,
    /// Outputs.
    pub outputs: Vec<String>,
    /// Attributes.
    pub attributes: Vec<AttrText>,
}

/// A value with an optional type (`ValueInfoProto`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValueInfoText {
    /// Name.
    pub name: String,
    /// Type.
    pub ty: Option<TypeText>,
}

/// A graph (`GraphProto`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphText {
    /// Name.
    pub name: String,
    /// Inputs.
    pub inputs: Vec<ValueInfoText>,
    /// Outputs.
    pub outputs: Vec<ValueInfoText>,
    /// Types of inner values.
    pub value_info: Vec<ValueInfoText>,
    /// Initializers.
    pub initializers: Vec<TensorText>,
    /// Nodes.
    pub nodes: Vec<NodeText>,
}

/// An opset a function or a model imports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpsetText {
    /// Domain.
    pub domain: String,
    /// Version.
    pub version: i64,
}

/// A function (`FunctionProto`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FunctionText {
    /// Domain.
    pub domain: String,
    /// Name.
    pub name: String,
    /// Overload.
    pub overload: String,
    /// Description.
    pub doc_string: String,
    /// Opsets its nodes use.
    pub opset_import: Vec<OpsetText>,
    /// Attributes without a default value.
    pub attribute: Vec<String>,
    /// Attributes with a default value.
    pub attribute_proto: Vec<AttrText>,
    /// Inputs.
    pub inputs: Vec<String>,
    /// Outputs.
    pub outputs: Vec<String>,
    /// Types of inputs, outputs and inner values.
    pub value_info: Vec<ValueInfoText>,
    /// Nodes.
    pub nodes: Vec<NodeText>,
}

/// A model (`ModelProto`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelText {
    /// Version of the format's representation.
    pub ir_version: i64,
    /// Opsets.
    pub opset_import: Vec<OpsetText>,
    /// Producer.
    pub producer_name: String,
    /// Producer's version.
    pub producer_version: String,
    /// Domain.
    pub domain: String,
    /// Version of the model.
    pub model_version: i64,
    /// Description.
    pub doc_string: String,
    /// Key and value pairs.
    pub metadata_props: Vec<(String, String)>,
    /// Main graph.
    pub graph: GraphText,
    /// Local functions.
    pub functions: Vec<FunctionText>,
}
