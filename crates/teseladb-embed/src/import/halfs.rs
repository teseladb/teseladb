//! The conversion of the 16-bit floats to `f32` (`contracts/onnx-import.md`, step 4; `contracts/graph-runtime.md`,
//! «Tipos»): the executor has no 16-bit kernels.
//!
//! It runs over the model as the reader read it, before its graph is built, because the graph has no 16-bit type:
//! every weight, every tensor of an attribute (the value of a `Constant` too), every declared type of a value and of
//! an attribute, and the element type an operator of the standard domain takes as an attribute (`to` of `Cast`,
//! `dtype`, `output_dtype`), in the main graph, its subgraphs and the bodies of the model's functions. Each binary16
//! and bfloat16 value becomes the `f32` of the same number, which is exact.

use std::borrow::Cow;

use teseladb_infer::onnx::{
    self, Attribute, AttributeValue, ElemType, Function, Graph, Model, Node, TensorProto, TypeInfo,
    ValueInfo,
};
use teseladb_infer::tensor::DataType;

/// Code of `f32` in the format.
const FLOAT: i64 = 1;
/// Code of binary16 in the format.
const FLOAT16: i64 = 10;
/// Code of bfloat16 in the format.
const BFLOAT16: i64 = 16;
/// The attributes of an operator of the standard domain that hold an element type.
const TYPE_ATTRIBUTES: [&str; 3] = ["to", "dtype", "output_dtype"];

/// The `f32` of a binary16.
#[must_use]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exponent = u32::from((bits >> 10) & 0x1f);
    let mantissa = u32::from(bits & 0x3ff);
    let magnitude = match (exponent, mantissa) {
        (0, 0) => 0,
        // A subnormal binary16 is mantissa × 2^-24, a normal f32.
        (0, m) => (m as f32 * f32::from_bits(0x3380_0000)).to_bits(),
        (0x1f, m) => 0x7f80_0000 | (m << 13),
        (e, m) => ((e + 112) << 23) | (m << 13),
    };
    f32::from_bits(sign | magnitude)
}

/// The `f32` of a bfloat16, the upper half of its bits.
#[must_use]
pub fn bf16_to_f32(bits: u16) -> f32 {
    f32::from_bits(u32::from(bits) << 16)
}

/// The model with its 16-bit floats in `f32`.
#[must_use]
pub fn convert_model(model: Model<'_>) -> Model<'_> {
    Model {
        graph: convert_graph(model.graph),
        functions: model.functions.into_iter().map(convert_function).collect(),
        ..model
    }
}

fn is_half(elem: ElemType) -> bool {
    matches!(elem, ElemType::Float16 | ElemType::BFloat16)
}

fn convert_tensor(t: TensorProto<'_>) -> TensorProto<'_> {
    let decode = match t.elem {
        ElemType::Float16 => f16_to_f32,
        ElemType::BFloat16 => bf16_to_f32,
        ElemType::Tensor(_) => return t,
    };
    // The reader checked that the data has two bytes per element.
    let (halves, _) = t.data.as_chunks::<2>();
    let data: Vec<u8> =
        halves.iter().flat_map(|b| decode(u16::from_le_bytes(*b)).to_le_bytes()).collect();
    TensorProto { elem: ElemType::Tensor(DataType::F32), data: Cow::Owned(data), ..t }
}

fn convert_type(t: TypeInfo<'_>) -> TypeInfo<'_> {
    if is_half(t.elem) { TypeInfo { elem: ElemType::Tensor(DataType::F32), ..t } } else { t }
}

fn convert_value(v: ValueInfo<'_>) -> ValueInfo<'_> {
    ValueInfo { ty: v.ty.map(convert_type), ..v }
}

fn convert_graph(g: Graph<'_>) -> Graph<'_> {
    Graph {
        nodes: g.nodes.into_iter().map(convert_node).collect(),
        initializers: g.initializers.into_iter().map(convert_tensor).collect(),
        inputs: g.inputs.into_iter().map(convert_value).collect(),
        outputs: g.outputs.into_iter().map(convert_value).collect(),
        value_info: g.value_info.into_iter().map(convert_value).collect(),
        ..g
    }
}

fn convert_function(f: Function<'_>) -> Function<'_> {
    Function {
        nodes: f.nodes.into_iter().map(convert_node).collect(),
        value_info: f.value_info.into_iter().map(convert_value).collect(),
        attribute_protos: f
            .attribute_protos
            .into_iter()
            .map(|a| convert_attribute(a, false))
            .collect(),
        ..f
    }
}

fn convert_node(n: Node<'_>) -> Node<'_> {
    let standard = onnx::normalize_domain(n.domain).is_empty();
    Node {
        attributes: n.attributes.into_iter().map(|a| convert_attribute(a, standard)).collect(),
        ..n
    }
}

fn convert_attribute(a: Attribute<'_>, standard: bool) -> Attribute<'_> {
    let value = a.value.map(|v| match v {
        AttributeValue::Int(code)
            if standard
                && TYPE_ATTRIBUTES.contains(&a.name)
                && (code == FLOAT16 || code == BFLOAT16) =>
        {
            AttributeValue::Int(FLOAT)
        }
        AttributeValue::Tensor(t) => AttributeValue::Tensor(convert_tensor(t)),
        AttributeValue::Tensors(ts) => {
            AttributeValue::Tensors(ts.into_iter().map(convert_tensor).collect())
        }
        AttributeValue::Graph(g) => AttributeValue::Graph(convert_graph(g)),
        AttributeValue::Graphs(gs) => {
            AttributeValue::Graphs(gs.into_iter().map(convert_graph).collect())
        }
        AttributeValue::TypeProto(t) => AttributeValue::TypeProto(convert_type(t)),
        AttributeValue::TypeProtos(ts) => {
            AttributeValue::TypeProtos(ts.into_iter().map(convert_type).collect())
        }
        other => other,
    });
    Attribute { value, ..a }
}
