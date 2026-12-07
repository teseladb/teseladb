// Origin: 332412d484f1b159f9e2019083e447f6348f344ac11b0129785e019699b8b24c
//! The functions of a model (026 FR-090, FR-117), as the original keeps them with the model to expand them at load
//! (`Model::model_local_functions_` and `Graph::InlineFunctionProto`).
//!
//! The model carries each function of the file as the format's message, with its overload, its attributes with and
//! without a default, its opsets and its body; the body keeps every name and every reference to an attribute of the
//! function (`@alpha`), which the expansion of [`crate::shape::function`] resolves call by call. An attribute of a
//! type the executor does not hold (a 16-bit float tensor, a string that is not UTF-8, a list of tensors, graphs or
//! types) is refused here, with the function and the attribute.

use super::GraphError;
use crate::onnx::{self, AttributeKind, AttributeValue, DimProto, ElemType, normalize_domain};
use crate::schema::AttrType;
use crate::shape::parser::proto::{
    AttrText, AttrTextValue, DimText, FunctionText, GraphText, NodeText, OpsetText, TensorText,
    TypeText, ValueInfoText, code,
};
use crate::tensor::DataType;

/// The functions of a model read from a file of the format.
///
/// # Errors
///
/// [`GraphError::UnsupportedFunctionAttribute`] for an attribute the executor cannot hold.
pub fn functions_of(model: &onnx::Model<'_>) -> Result<Vec<FunctionText>, GraphError> {
    model.functions.iter().map(function).collect()
}

fn function(f: &onnx::Function<'_>) -> Result<FunctionText, GraphError> {
    let at = Ctx { function: f.name };
    Ok(FunctionText {
        domain: normalize_domain(f.domain).to_string(),
        name: f.name.to_string(),
        overload: f.overload.to_string(),
        doc_string: String::new(),
        opset_import: f
            .opset_import
            .iter()
            .map(|o| OpsetText { domain: o.domain.to_string(), version: o.version })
            .collect(),
        attribute: f.attributes.iter().map(|a| (*a).to_string()).collect(),
        attribute_proto: f
            .attribute_protos
            .iter()
            .map(|a| at.attribute(a))
            .collect::<Result<_, _>>()?,
        inputs: f.inputs.iter().map(|i| (*i).to_string()).collect(),
        outputs: f.outputs.iter().map(|o| (*o).to_string()).collect(),
        value_info: f.value_info.iter().map(value_info).collect(),
        nodes: f.nodes.iter().map(|n| at.node(n)).collect::<Result<_, _>>()?,
    })
}

/// The function being converted, for the messages.
struct Ctx<'f> {
    function: &'f str,
}

impl Ctx<'_> {
    fn refuse(&self, attribute: &str, reason: &str) -> GraphError {
        GraphError::UnsupportedFunctionAttribute {
            function: self.function.to_string(),
            attribute: attribute.to_string(),
            reason: reason.to_string(),
        }
    }

    fn node(&self, n: &onnx::Node<'_>) -> Result<NodeText, GraphError> {
        Ok(NodeText {
            name: (!n.name.is_empty()).then(|| n.name.to_string()),
            domain: n.domain.to_string(),
            op_type: n.op_type.to_string(),
            overload: n.overload.to_string(),
            inputs: n.inputs.iter().map(|i| (*i).to_string()).collect(),
            outputs: n.outputs.iter().map(|o| (*o).to_string()).collect(),
            attributes: n.attributes.iter().map(|a| self.attribute(a)).collect::<Result<_, _>>()?,
        })
    }

    fn attribute(&self, a: &onnx::Attribute<'_>) -> Result<AttrText, GraphError> {
        let utf8 = |b: &[u8]| {
            String::from_utf8(b.to_vec())
                .map_err(|_| self.refuse(a.name, "a string that is not UTF-8"))
        };
        // A reference takes the call's value when the function is expanded: a value it carries is not read.
        let value = match (a.ref_attr_name, &a.value) {
            (Some(r), _) => AttrTextValue::Ref { name: r.to_string(), ty: Some(attr_type(a.kind)) },
            (None, None) => AttrTextValue::Unkept(Some(attr_type(a.kind))),
            (None, Some(value)) => match value {
                AttributeValue::Float(f) => AttrTextValue::Float(*f),
                AttributeValue::Int(i) => AttrTextValue::Int(*i),
                AttributeValue::String(s) => AttrTextValue::String(utf8(s)?),
                AttributeValue::Tensor(t) => AttrTextValue::Tensor(self.tensor(t, a.name)?),
                AttributeValue::Graph(g) => AttrTextValue::Graph(Box::new(self.graph(g)?)),
                AttributeValue::TypeProto(t) => AttrTextValue::TypeProto(type_text(t)),
                AttributeValue::Floats(v) => AttrTextValue::Floats(v.clone()),
                AttributeValue::Ints(v) => AttrTextValue::Ints(v.clone()),
                AttributeValue::Strings(v) => {
                    AttrTextValue::Strings(v.iter().map(|s| utf8(s)).collect::<Result<_, _>>()?)
                }
                AttributeValue::Tensors(_)
                | AttributeValue::Graphs(_)
                | AttributeValue::TypeProtos(_) => {
                    return Err(
                        self.refuse(a.name, "a list of tensors, graphs or types in a function")
                    );
                }
            },
        };
        Ok(AttrText { name: a.name.to_string(), value })
    }

    fn graph(&self, g: &onnx::Graph<'_>) -> Result<GraphText, GraphError> {
        Ok(GraphText {
            name: g.name.to_string(),
            inputs: g.inputs.iter().map(value_info).collect(),
            outputs: g.outputs.iter().map(value_info).collect(),
            value_info: g.value_info.iter().map(value_info).collect(),
            initializers: g
                .initializers
                .iter()
                .map(|t| self.tensor(t, t.name))
                .collect::<Result<_, _>>()?,
            nodes: g.nodes.iter().map(|n| self.node(n)).collect::<Result<_, _>>()?,
        })
    }

    /// A tensor in the field of its element type, as the format's message keeps it.
    fn tensor(&self, t: &onnx::TensorProto<'_>, attribute: &str) -> Result<TensorText, GraphError> {
        let ElemType::Tensor(dtype) = t.elem else {
            return Err(self.refuse(attribute, "a 16-bit float tensor in a function"));
        };
        let mut out = TensorText {
            name: t.name.to_string(),
            data_type: dtype.format_code(),
            dims: t.dims.clone(),
            ..TensorText::default()
        };
        let data: &[u8] = &t.data;
        match dtype {
            DataType::F32 => out.float_data = words(data, f32::from_le_bytes),
            DataType::F64 => out.double_data = words(data, f64::from_le_bytes),
            DataType::I64 => out.int64_data = words(data, i64::from_le_bytes),
            DataType::U64 => out.uint64_data = words(data, u64::from_le_bytes),
            DataType::U32 => out.uint64_data = words(data, |c| u64::from(u32::from_le_bytes(c))),
            DataType::I32 => out.int32_data = words(data, i32::from_le_bytes),
            DataType::I16 => out.int32_data = words(data, |c| i32::from(i16::from_le_bytes(c))),
            DataType::U16 => out.int32_data = words(data, |c| i32::from(u16::from_le_bytes(c))),
            DataType::I8 => out.int32_data = data.iter().map(|&b| i32::from(b as i8)).collect(),
            DataType::U8 | DataType::Bool => {
                out.int32_data = data.iter().map(|&b| i32::from(b)).collect()
            }
        }
        Ok(out)
    }
}

/// The elements of `N` bytes of a tensor's data.
fn words<T, const N: usize>(data: &[u8], f: impl Fn([u8; N]) -> T) -> Vec<T> {
    data.as_chunks::<N>().0.iter().map(|&c| f(c)).collect()
}

fn attr_type(kind: AttributeKind) -> AttrType {
    match kind {
        AttributeKind::Float => AttrType::Float,
        AttributeKind::Int => AttrType::Int,
        AttributeKind::String => AttrType::String,
        AttributeKind::Tensor => AttrType::Tensor,
        AttributeKind::Graph => AttrType::Graph,
        AttributeKind::TypeProto => AttrType::TypeProto,
        AttributeKind::Floats => AttrType::Floats,
        AttributeKind::Ints => AttrType::Ints,
        AttributeKind::Strings => AttrType::Strings,
        AttributeKind::Tensors => AttrType::Tensors,
        AttributeKind::Graphs => AttrType::Graphs,
        AttributeKind::TypeProtos => AttrType::TypeProtos,
    }
}

fn elem_code(elem: ElemType) -> i32 {
    match elem {
        ElemType::Tensor(t) => t.format_code(),
        ElemType::Float16 => code::FLOAT16,
        ElemType::BFloat16 => code::BFLOAT16,
    }
}

fn type_text(t: &onnx::TypeInfo<'_>) -> TypeText {
    TypeText::Tensor {
        elem: elem_code(t.elem),
        shape: t.shape.as_ref().map(|dims| {
            dims.iter()
                .map(|d| match d {
                    DimProto::Value(v) => DimText::Value(*v),
                    DimProto::Param(p) => DimText::Param((*p).to_string()),
                    DimProto::Unknown => DimText::Unknown,
                })
                .collect()
        }),
    }
}

fn value_info(v: &onnx::ValueInfo<'_>) -> ValueInfoText {
    ValueInfoText { name: v.name.to_string(), ty: v.ty.as_ref().map(type_text) }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    //! The conversion of a function of the file (026 T374): every kind of attribute value and of tensor its body may
    //! hold, and the refusals with the function and the attribute.

    use std::borrow::Cow;

    use super::functions_of;
    use crate::model::GraphError;
    use crate::onnx::{
        self, Attribute, AttributeValue, DimProto, ElemType, TensorProto, TypeInfo, ValueInfo,
    };
    use crate::shape::parser::proto::{AttrTextValue, DimText, TypeText, code};
    use crate::tensor::DataType;

    fn attribute<'a>(name: &'a str, value: AttributeValue<'a>) -> Attribute<'a> {
        Attribute { name, ref_attr_name: None, kind: value.kind(), value: Some(value) }
    }

    fn tensor(elem: ElemType, data: &[u8]) -> TensorProto<'_> {
        TensorProto { name: "", elem, dims: vec![2], data: Cow::Borrowed(data) }
    }

    /// A model whose one function `f` has one node `n` of `attributes`.
    fn model(attributes: Vec<Attribute<'_>>) -> onnx::Model<'_> {
        let node = onnx::Node {
            name: "n",
            op_type: "Op",
            domain: "",
            overload: "",
            inputs: vec!["x"],
            outputs: vec!["y"],
            attributes,
        };
        let function = onnx::Function {
            name: "f",
            domain: "local",
            overload: "",
            inputs: vec!["x"],
            outputs: vec!["y"],
            attributes: Vec::new(),
            attribute_protos: Vec::new(),
            nodes: vec![node],
            opset_import: Vec::new(),
            value_info: Vec::new(),
        };
        onnx::Model {
            ir_version: 10,
            opset_import: Vec::new(),
            producer_name: "",
            producer_version: "",
            domain: "",
            model_version: 0,
            graph: onnx::Graph::default(),
            functions: vec![function],
            metadata: Vec::new(),
        }
    }

    #[test]
    fn a_function_body_keeps_every_value_its_nodes_hold() {
        let ty = TypeInfo {
            elem: ElemType::Float16,
            shape: Some(vec![DimProto::Value(2), DimProto::Param("n"), DimProto::Unknown]),
        };
        let graph = onnx::Graph {
            name: "g",
            initializers: vec![TensorProto {
                name: "w",
                ..tensor(ElemType::Tensor(DataType::I8), &[255, 1])
            }],
            inputs: vec![ValueInfo { name: "i", ty: Some(ty.clone()) }],
            ..onnx::Graph::default()
        };
        let u32s: Vec<u8> = [7u32, 8].iter().flat_map(|v| v.to_le_bytes()).collect();
        let i16s: Vec<u8> = [-3i16, 4].iter().flat_map(|v| v.to_le_bytes()).collect();
        let u16s: Vec<u8> = [65535u16, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
        let m = model(vec![
            attribute("names", AttributeValue::Strings(vec![b"a", b"b"])),
            attribute("type", AttributeValue::TypeProto(ty)),
            attribute("body", AttributeValue::Graph(graph)),
            attribute(
                "u32",
                AttributeValue::Tensor(tensor(ElemType::Tensor(DataType::U32), &u32s)),
            ),
            attribute(
                "i16",
                AttributeValue::Tensor(tensor(ElemType::Tensor(DataType::I16), &i16s)),
            ),
            attribute(
                "u16",
                AttributeValue::Tensor(tensor(ElemType::Tensor(DataType::U16), &u16s)),
            ),
            attribute(
                "u8",
                AttributeValue::Tensor(tensor(ElemType::Tensor(DataType::U8), &[9, 10])),
            ),
        ]);
        let f = functions_of(&m).expect("converted").swap_remove(0);
        let node = &f.nodes[0];
        assert_eq!(node.name.as_deref(), Some("n"));
        let a = |name: &str| {
            &node.attributes.iter().find(|a| a.name == name).expect("an attribute").value
        };
        assert_eq!(a("names"), &AttrTextValue::Strings(vec!["a".into(), "b".into()]));
        assert_eq!(
            a("type"),
            &AttrTextValue::TypeProto(TypeText::Tensor {
                elem: code::FLOAT16,
                shape: Some(vec![DimText::Value(2), DimText::Param("n".into()), DimText::Unknown]),
            })
        );
        let AttrTextValue::Graph(body) = a("body") else { panic!("a graph") };
        assert_eq!(body.initializers[0].int32_data, [-1, 1]);
        assert!(matches!(&body.inputs[0].ty, Some(TypeText::Tensor { elem: code::FLOAT16, .. })));
        let t = |name: &str| match a(name) {
            AttrTextValue::Tensor(t) => t.clone(),
            other => panic!("a tensor, not {other:?}"),
        };
        assert_eq!(t("u32").uint64_data, [7, 8]);
        assert_eq!(t("i16").int32_data, [-3, 4]);
        assert_eq!(t("u16").int32_data, [65535, 1]);
        assert_eq!(t("u8").int32_data, [9, 10]);
    }

    #[test]
    fn a_function_attribute_the_executor_cannot_hold_is_refused_with_its_names() {
        let refused = |value: AttributeValue<'_>, reason: &str| {
            let e = functions_of(&model(vec![attribute("a", value)])).expect_err("refused");
            assert_eq!(
                e,
                GraphError::UnsupportedFunctionAttribute {
                    function: "f".into(),
                    attribute: "a".into(),
                    reason: reason.into(),
                }
            );
        };
        refused(AttributeValue::String(&[0xff, 0xfe]), "a string that is not UTF-8");
        refused(AttributeValue::Strings(vec![b"ok", &[0xff]]), "a string that is not UTF-8");
        refused(
            AttributeValue::Tensor(tensor(ElemType::BFloat16, &[0, 0, 0, 0])),
            "a 16-bit float tensor in a function",
        );
        refused(
            AttributeValue::Tensors(Vec::new()),
            "a list of tensors, graphs or types in a function",
        );
    }
}
