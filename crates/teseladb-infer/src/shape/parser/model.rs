//! A model written in the text syntax as the reader of the format gives the same model read from its bytes (026 T295):
//! the original's tests parse a model with its parser, serialize the message and load it in a session; here
//! [`to_onnx`] turns what [`Parser::parse_model`] builds into the reader's [`onnx::Model`], which
//! [`crate::onnx::check_model`] and [`crate::model::from_onnx`] then take as they take a file.
//!
//! The text has no element types beyond those of the format, and the reader takes the executor's eleven and the two
//! 16-bit floats: a tensor or a type of another one (`string`, the complex types), a sparse tensor, a sequence, a map,
//! an optional and a tensor whose data lies in another file are refused.

use std::borrow::Cow;

use super::proto::{
    AttrText, AttrTextValue, DimText, FunctionText, GraphText, ModelText, NodeText, OpsetText,
    TensorText, TypeText, ValueInfoText, code,
};
use super::{ParseError, ParseResult, Parser};
use crate::onnx::{
    self, Attribute, AttributeKind, AttributeValue, DimProto, ElemType, Function, Graph, Node,
    OpsetId, TensorProto, TypeInfo, ValueInfo,
};
use crate::schema::AttrType;

/// The model of a text that holds one model and nothing after it, as the original's tests check (`EndOfInput`):
/// [`Parser::parse_model`] reads functions up to the end of the text, so whatever follows the model is a function
/// or fails the parse.
///
/// # Errors
///
/// [`ParseError`] for a text that is not one model.
pub fn parse_model_text(text: &str) -> ParseResult<ModelText> {
    Parser::new(text).parse_model()
}

/// The reader's model of a model of the text, its names borrowed from it.
///
/// # Errors
///
/// [`ParseError`] for an element type, a type or an attribute the reader does not take.
pub fn to_onnx(m: &ModelText) -> ParseResult<onnx::Model<'_>> {
    Ok(onnx::Model {
        ir_version: m.ir_version,
        opset_import: opsets(&m.opset_import),
        producer_name: &m.producer_name,
        producer_version: &m.producer_version,
        domain: &m.domain,
        model_version: m.model_version,
        graph: graph(&m.graph)?,
        functions: m.functions.iter().map(function).collect::<ParseResult<_>>()?,
        metadata: m.metadata_props.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect(),
    })
}

/// The little-endian bytes of a tensor's elements from the field of its element type; the format keeps the integer
/// types narrower than 32 bits, the booleans and the 16-bit floats in 32-bit elements, each truncated to its width.
pub(crate) fn tensor_bytes(t: &TensorText) -> Vec<u8> {
    match t.data_type {
        code::FLOAT => t.float_data.iter().flat_map(|v| v.to_le_bytes()).collect(),
        code::DOUBLE => t.double_data.iter().flat_map(|v| v.to_le_bytes()).collect(),
        code::INT64 => t.int64_data.iter().flat_map(|v| v.to_le_bytes()).collect(),
        code::UINT64 => t.uint64_data.iter().flat_map(|v| v.to_le_bytes()).collect(),
        code::UINT32 => t.uint64_data.iter().flat_map(|&v| (v as u32).to_le_bytes()).collect(),
        code::INT32 => t.int32_data.iter().flat_map(|v| v.to_le_bytes()).collect(),
        code::INT16 | code::UINT16 | code::FLOAT16 | code::BFLOAT16 => {
            t.int32_data.iter().flat_map(|&v| (v as u16).to_le_bytes()).collect()
        }
        _ => t.int32_data.iter().map(|&v| v as u8).collect(),
    }
}

fn opsets(list: &[OpsetText]) -> Vec<OpsetId<'_>> {
    list.iter().map(|o| OpsetId { domain: &o.domain, version: o.version }).collect()
}

fn elem(code: i32, what: &str) -> ParseResult<ElemType> {
    ElemType::from_code(code)
        .ok_or_else(|| ParseError(format!("{what}: element type {code} is not supported")))
}

fn tensor(t: &TensorText) -> ParseResult<TensorProto<'_>> {
    if t.external_data.is_some() {
        return Err(ParseError(format!("tensor '{}': external data is not supported", t.name)));
    }
    Ok(TensorProto {
        name: &t.name,
        elem: elem(t.data_type, &format!("tensor '{}'", t.name))?,
        dims: t.dims.clone(),
        data: Cow::Owned(tensor_bytes(t)),
    })
}

fn type_info<'a>(t: &'a TypeText, what: &str) -> ParseResult<TypeInfo<'a>> {
    let TypeText::Tensor { elem: code, shape } = t else {
        return Err(ParseError(format!("{what}: only tensor types are supported")));
    };
    let dim = |d: &'a DimText| match d {
        DimText::Unknown => DimProto::Unknown,
        DimText::Value(v) => DimProto::Value(*v),
        DimText::Param(p) => DimProto::Param(p),
    };
    Ok(TypeInfo {
        elem: elem(*code, what)?,
        shape: shape.as_ref().map(|dims| dims.iter().map(dim).collect()),
    })
}

fn value_info(v: &ValueInfoText) -> ParseResult<ValueInfo<'_>> {
    let ty = v.ty.as_ref().map(|t| type_info(t, &format!("value '{}'", v.name))).transpose()?;
    Ok(ValueInfo { name: &v.name, ty })
}

fn value_infos(list: &[ValueInfoText]) -> ParseResult<Vec<ValueInfo<'_>>> {
    list.iter().map(value_info).collect()
}

fn graph(g: &GraphText) -> ParseResult<Graph<'_>> {
    Ok(Graph {
        name: &g.name,
        nodes: g.nodes.iter().map(node).collect::<ParseResult<_>>()?,
        initializers: g.initializers.iter().map(tensor).collect::<ParseResult<_>>()?,
        inputs: value_infos(&g.inputs)?,
        outputs: value_infos(&g.outputs)?,
        value_info: value_infos(&g.value_info)?,
    })
}

fn node(n: &NodeText) -> ParseResult<Node<'_>> {
    Ok(Node {
        name: n.name.as_deref().unwrap_or(""),
        op_type: &n.op_type,
        domain: &n.domain,
        overload: &n.overload,
        inputs: n.inputs.iter().map(String::as_str).collect(),
        outputs: n.outputs.iter().map(String::as_str).collect(),
        attributes: n.attributes.iter().map(attribute).collect::<ParseResult<_>>()?,
    })
}

fn function(f: &FunctionText) -> ParseResult<Function<'_>> {
    Ok(Function {
        name: &f.name,
        domain: &f.domain,
        overload: &f.overload,
        inputs: f.inputs.iter().map(String::as_str).collect(),
        outputs: f.outputs.iter().map(String::as_str).collect(),
        attributes: f.attribute.iter().map(String::as_str).collect(),
        attribute_protos: f.attribute_proto.iter().map(attribute).collect::<ParseResult<_>>()?,
        nodes: f.nodes.iter().map(node).collect::<ParseResult<_>>()?,
        opset_import: opsets(&f.opset_import),
        value_info: value_infos(&f.value_info)?,
    })
}

/// An attribute with its value, or with none when it refers to an attribute of the enclosing function.
fn attribute(a: &AttrText) -> ParseResult<Attribute<'_>> {
    let unsupported = || ParseError(format!("attribute '{}': its type is not supported", a.name));
    let (kind, value) = match &a.value {
        AttrTextValue::Float(f) => (AttributeKind::Float, AttributeValue::Float(*f)),
        AttrTextValue::Int(i) => (AttributeKind::Int, AttributeValue::Int(*i)),
        AttrTextValue::String(s) => (AttributeKind::String, AttributeValue::String(s.as_bytes())),
        AttrTextValue::Tensor(t) => (AttributeKind::Tensor, AttributeValue::Tensor(tensor(t)?)),
        AttrTextValue::Graph(g) => (AttributeKind::Graph, AttributeValue::Graph(graph(g)?)),
        AttrTextValue::TypeProto(t) => (
            AttributeKind::TypeProto,
            AttributeValue::TypeProto(type_info(t, &format!("attribute '{}'", a.name))?),
        ),
        AttrTextValue::Floats(v) => (AttributeKind::Floats, AttributeValue::Floats(v.clone())),
        AttrTextValue::Ints(v) => (AttributeKind::Ints, AttributeValue::Ints(v.clone())),
        AttrTextValue::Strings(v) => (
            AttributeKind::Strings,
            AttributeValue::Strings(v.iter().map(String::as_bytes).collect()),
        ),
        AttrTextValue::Ref { name, ty } => {
            let kind = ty.and_then(kept_kind).ok_or_else(unsupported)?;
            return Ok(Attribute { name: &a.name, ref_attr_name: Some(name), kind, value: None });
        }
        AttrTextValue::Unkept(_) => return Err(unsupported()),
    };
    Ok(Attribute { name: &a.name, ref_attr_name: None, kind, value: Some(value) })
}

/// The reader's kind of an attribute type the text keeps a value of; `None` for a list of tensors, graphs, types or
/// sparse tensors.
fn kept_kind(ty: AttrType) -> Option<AttributeKind> {
    Some(match ty {
        AttrType::Float => AttributeKind::Float,
        AttrType::Int => AttributeKind::Int,
        AttrType::String => AttributeKind::String,
        AttrType::Tensor => AttributeKind::Tensor,
        AttrType::Graph => AttributeKind::Graph,
        AttrType::TypeProto => AttributeKind::TypeProto,
        AttrType::Floats => AttributeKind::Floats,
        AttrType::Ints => AttributeKind::Ints,
        AttrType::Strings => AttributeKind::Strings,
        AttrType::Tensors
        | AttrType::Graphs
        | AttrType::TypeProtos
        | AttrType::SparseTensor
        | AttrType::SparseTensors => return None,
    })
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::super::proto::AttrTextValue;
    use super::{parse_model_text, to_onnx};
    use crate::model::{Attribute, from_onnx};
    use crate::onnx::check_model;
    use crate::tensor::{DataType, Dim};

    /// A model of the original's tests of the folding of an If (`ConstantFoldingIfConstantInlining`, reduced): a
    /// call of a function of the model whose body holds an If with two branches.
    const TEXT: &str = r#"
      <
      ir_version: 8,
      opset_import: [ "" : 16, "local" : 1 ]
      >
      agraph (float[128] x, float[128] x1) => (float[N] y)
      {
          y = local.aten_gather <dim: int = 1, sparse_grad: int = 0> (x, x1)
      }
      <
        opset_import: [ "" : 16, "local" : 1],
        domain: "local"
      >
      aten_gather <dim>(self, index) => (result_16)
      {
         tmp_0 = Size (index)
         int64_0 = Constant <value: tensor = int64 int64_0 {0}> ()
         cond = Equal (tmp_0, int64_0)
         result_16 = If (cond) <then_branch: graph = thenGraph_10 () => ( result) {
            result = Identity (self)
         }, else_branch: graph = elseGraph_10 () => ( result_14) {
            index_13 = Cast <to: int = 7> (index)
            result_14 = GatherElements <axis: int = @dim> (self, index_13)
         }>
      }
    "#;

    #[test]
    fn a_model_of_the_text_loads_as_the_same_model_read_from_a_file() {
        let text = parse_model_text(TEXT).expect("the text parses");
        let model = to_onnx(&text).expect("the reader's model");
        check_model(&model).expect("the model passes the reader's checks");
        let loaded = from_onnx(model).expect("the model loads");

        let graph = &loaded.model.graph;
        assert_eq!(graph.nodes.len(), 1);
        let call = &graph.nodes[0];
        assert_eq!((call.domain.as_str(), call.op_type.as_str()), ("local", "aten_gather"));
        assert_eq!(call.attribute("dim").and_then(Attribute::as_int), Some(1));
        let x = graph.value(graph.inputs[0]).expect("an input");
        let ty = x.ty.as_ref().expect("a type");
        assert_eq!(ty.dtype, DataType::F32);
        assert_eq!(ty.shape.as_ref().map(|s| s.dims().to_vec()), Some(vec![Dim::Value(128)]));
        let y = graph.value(graph.outputs[0]).expect("an output");
        let dims = y.ty.as_ref().and_then(|t| t.shape.as_ref()).map(|s| s.dims().len());
        assert_eq!(dims, Some(1));

        assert_eq!(loaded.model.functions.len(), 1);
        let function = &loaded.model.functions[0];
        assert_eq!((function.domain.as_str(), function.name.as_str()), ("local", "aten_gather"));
        let ops: Vec<&str> = function.nodes.iter().map(|n| n.op_type.as_str()).collect();
        assert_eq!(ops, ["Size", "Constant", "Equal", "If"]);
        let branch = function.nodes[3].attributes.iter().find(|a| a.name == "else_branch");
        let Some(AttrTextValue::Graph(g)) = branch.map(|a| &a.value) else {
            panic!("the else branch is a graph")
        };
        assert!(
            matches!(&g.nodes[1].attributes[0].value, AttrTextValue::Ref { name, .. } if name == "dim")
        );
    }

    #[test]
    fn a_text_with_more_after_the_model_or_a_type_the_reader_does_not_take_is_refused() {
        let extra = format!("{TEXT} trailing");
        assert!(parse_model_text(&extra).is_err());
        let strings = parse_model_text("<ir_version: 8, opset_import: [\"\" : 16]> g (string[2] s) => (string[2] t) { t = Identity (s) }")
            .expect("the text parses");
        assert!(to_onnx(&strings).is_err());
    }

    /// The bytes of each field of elements, little-endian and narrowed to the element's width.
    #[test]
    fn the_elements_of_a_tensor_of_the_text_become_little_endian_bytes() {
        use super::super::proto::{TensorText, code};
        use super::tensor_bytes;
        let t = |data_type| TensorText { data_type, ..TensorText::default() };
        let doubles = TensorText { double_data: vec![1.5], ..t(code::DOUBLE) };
        assert_eq!(tensor_bytes(&doubles), 1.5f64.to_le_bytes());
        let u64s = TensorText { uint64_data: vec![7], ..t(code::UINT64) };
        assert_eq!(tensor_bytes(&u64s), 7u64.to_le_bytes());
        let u32s = TensorText { uint64_data: vec![9], ..t(code::UINT32) };
        assert_eq!(tensor_bytes(&u32s), 9u32.to_le_bytes());
        let i32s = TensorText { int32_data: vec![-2], ..t(code::INT32) };
        assert_eq!(tensor_bytes(&i32s), (-2i32).to_le_bytes());
        let u16s = TensorText { int32_data: vec![0x1_0203], ..t(code::UINT16) };
        assert_eq!(tensor_bytes(&u16s), 0x0203u16.to_le_bytes());
    }

    /// The model's metadata passes to the reader's model; a tensor of external data, a value of a sequence type and
    /// an attribute of no type or of a list of tensors are refused.
    #[test]
    fn metadata_passes_and_what_the_reader_does_not_take_is_refused() {
        use super::super::proto::{AttrText, TensorText, TypeText, ValueInfoText, code};
        use crate::schema::AttrType;
        let text = "<ir_version: 8, opset_import: [\"\" : 16], metadata_props: [\"k\" : \"v\"]> g (float[2] x) => \
                    (float[2] y) { y = Identity (x) }";
        let parsed = parse_model_text(text).expect("the text parses");
        assert_eq!(to_onnx(&parsed).expect("the reader's model").metadata, vec![("k", "v")]);

        let mut external = parsed.clone();
        external.graph.initializers.push(TensorText {
            name: "w".into(),
            data_type: code::FLOAT,
            external_data: Some(vec![("location".into(), "w.bin".into())]),
            ..TensorText::default()
        });
        let e = to_onnx(&external).expect_err("external data");
        assert!(e.0.contains("external data"), "{e:?}");

        let mut sequence = parsed.clone();
        sequence.graph.inputs[0] = ValueInfoText {
            name: "x".into(),
            ty: Some(TypeText::Sequence(Box::new(TypeText::Tensor {
                elem: code::FLOAT,
                shape: None,
            }))),
        };
        let e = to_onnx(&sequence).expect_err("a sequence");
        assert!(e.0.contains("only tensor types"), "{e:?}");

        let unread = [
            AttrTextValue::Unkept(None),
            AttrTextValue::Unkept(Some(AttrType::Tensors)),
            AttrTextValue::Ref { name: "r".into(), ty: None },
            AttrTextValue::Ref { name: "r".into(), ty: Some(AttrType::Graphs) },
        ];
        for value in unread {
            let mut attribute = parsed.clone();
            attribute.graph.nodes[0].attributes.push(AttrText { name: "a".into(), value });
            let e = to_onnx(&attribute).expect_err("an attribute of no supported type");
            assert!(e.0.contains("its type is not supported"), "{e:?}");
        }
    }
}
