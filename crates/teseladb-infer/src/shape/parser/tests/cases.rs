//! Texts the translated tests leave out (026 T374): tensors of every element type, attributes of each value form,
//! empty lists and the literals the parser refuses.

use super::{fails, parse};
use crate::schema::AttrType;
use crate::shape::parser::Parser;
use crate::shape::parser::proto::code;

fn error(text: &str, f: impl FnOnce(&mut Parser<'_>) -> super::ParseResult<()>) -> String {
    let mut p = Parser::new(text);
    f(&mut p).expect_err("refused").to_string()
}

fn tensor(p: &mut Parser<'_>) -> super::ParseResult<()> {
    p.parse_tensor().map(|_| ())
}

fn attribute(p: &mut Parser<'_>) -> super::ParseResult<()> {
    p.parse_attribute().map(|_| ())
}

#[test]
fn tensors_of_the_narrow_integer_and_float_types_keep_their_values_as_int32() {
    for ty in ["int8", "int16", "uint8", "uint16", "float16", "bfloat16", "bool", "float8e4m3fn"] {
        let text = format!("{ty}[2] {{1, 0}}");
        let t = parse(&text, Parser::parse_tensor);
        assert_eq!(t.int32_data, vec![1, 0], "{ty}");
    }
    assert!(
        error("int8[1] {99999999999}", tensor).contains("Mismatch between data type and value")
    );
}

#[test]
fn tensors_of_wide_unsigned_and_double_elements() {
    let t = parse("uint64[2] {1, 18446744073709551615}", Parser::parse_tensor);
    assert_eq!(t.uint64_data, vec![1, u64::MAX]);
    let t = parse("uint32[1] {3}", Parser::parse_tensor);
    assert_eq!((t.data_type, t.uint64_data), (code::UINT32, vec![3]));
    let t = parse("double[3] {1, -2.5, 4e2}", Parser::parse_tensor);
    assert_eq!(t.double_data, vec![1.0, -2.5, 400.0]);
    for text in ["uint64[1] {1.5}", "uint64[1] {-1}", "double[1] {\"s\"}", "int64[1] {1.5}"] {
        fails(text, Parser::parse_tensor);
    }
    fails("int64[1] {99999999999999999999}", Parser::parse_tensor);
    fails("string[1] {1}", Parser::parse_tensor);
}

#[test]
fn a_tensor_with_no_data_or_empty_data() {
    let t = parse("float[0] {}", Parser::parse_tensor);
    assert!(t.float_data.is_empty());
    let t = parse("float[2]", Parser::parse_tensor);
    assert_eq!(t.dims, vec![2]);
    fails("seq(float[]) {1}", Parser::parse_tensor);
}

#[test]
fn map_and_sparse_tensor_types_need_a_primitive_element() {
    assert!(
        error("map(seq, float)", |p| p.parse_type().map(|_| ()))
            .contains("Expecting primitive type as map key type.")
    );
    assert!(
        error("sparse_tensor(seq[2])", |p| p.parse_type().map(|_| ()))
            .contains("Unexpected type in sparse-tensor element type.")
    );
}

#[test]
fn attribute_values_of_each_form() {
    let a = parse("a = float[1] = {2.5}", Parser::parse_attribute);
    assert_eq!((a.ty, a.t.map(|t| t.float_data)), (Some(AttrType::Tensor), Some(vec![2.5])));
    let n = parse("[\"node 1\"] x = foo(y)", Parser::parse_node);
    assert_eq!(n.name.as_deref(), Some("node 1"));
    let a = parse("a = inf", Parser::parse_attribute);
    assert_eq!((a.ty, a.f), (Some(AttrType::Float), f32::INFINITY));
    let a = parse(
        "a = _body (float[N] x) => (float[N] y) { y = Identity(x) }",
        Parser::parse_attribute,
    );
    assert_eq!(a.ty, Some(AttrType::Graph));
    let a = parse("a: float = 3", Parser::parse_attribute);
    assert_eq!((a.ty, a.f), (Some(AttrType::Float), 3.0));
}

#[test]
fn attribute_values_the_parser_refuses() {
    assert!(error("a: bogus = 1", attribute).contains("Unexpected attribute type."));
    assert!(
        error("a: int = []", attribute).contains("Singleton attribute value cannot be specified")
    );
    assert!(error("a: string = 3", attribute).contains("Mismatch between expected type"));
    assert!(error("a: float = \"x\"", attribute).contains("Mismatch between expected type"));
    assert!(error("a = 99999999999999999999", attribute).contains("Internal error"));
}

#[test]
fn literals_the_parser_refuses() {
    assert!(error("float[1] {-abc}", tensor).contains("Encountered invalid float literal!"));
    assert!(error("string[1] {\"abc\\", tensor).contains("Incomplete string literal."));
    assert!(error("string[1] {\"abc", tensor).contains("Incomplete string literal."));
    fails("float[1] {1.2.3}", Parser::parse_tensor);
    fails("[2]", Parser::parse_type);
    let mut p = Parser::new("");
    assert!(p.parse_node().is_err());
}

#[test]
fn empty_lists_of_a_graph_a_function_and_a_model() {
    let g = parse("g () => () {}", Parser::parse_graph);
    assert!(g.inputs.is_empty() && g.outputs.is_empty());
    let g = parse("g (float[N] x) => (float[N] y) <> { y = Identity(x) }", Parser::parse_graph);
    assert!(g.initializers.is_empty());
    let f = parse(
        "<domain: \"d\", opset_import: [\"\" : 17]> f <a = 1> (x) => (y) { y = Identity(x) }",
        Parser::parse_function,
    );
    assert_eq!(f.attribute_proto.len(), 1);
    let m = parse(
        "<ir_version: 7, opset_import: [], metadata_props: []> g () => () {}",
        Parser::parse_model,
    );
    assert!(m.opset_import.is_empty() && m.metadata_props.is_empty());
    let m = parse("g () => () {}", Parser::parse_model);
    assert_eq!(m.graph.name, "g");
}
