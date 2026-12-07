// Origin: 013c469a5a35d9860bb97430c3bf45c405d64b13561467325ee767ac8e0cfcbd
//! Tests of the text syntax (026 T220), translated from the format's `test/cpp/parser_test.cc` of the pinned
//! version. The original's helper also prints each result back to text and parses it again; the printer is not part
//! of the executor, so each test checks the parse and that nothing is left after it. The original's `CheckModel`
//! runs the format's checker over a parsed model; the executor's checker works on the models it reads, so those
//! tests check the parse.

use super::proto::{AttrTextValue, DimText, TypeText, code};
use super::{ParseResult, Parser};
use crate::schema::AttrType;

mod cases;

/// Parses all of `text` with `f`, as the original's `Parse` helper: the parse succeeds and nothing is left.
fn parse<'t, T>(text: &'t str, f: impl FnOnce(&mut Parser<'t>) -> ParseResult<T>) -> T {
    let mut p = Parser::new(text);
    let out = f(&mut p).unwrap_or_else(|e| panic!("{e}"));
    assert!(p.end_of_input(), "Extra unparsed input unexpected.");
    out
}

fn fails<'t, T: std::fmt::Debug>(text: &'t str, f: impl FnOnce(&mut Parser<'t>) -> ParseResult<T>) {
    let mut p = Parser::new(text);
    assert!(f(&mut p).is_err(), "{text} parses");
}

fn tensor_shape(t: &TypeText) -> Option<&Vec<DimText>> {
    match t {
        TypeText::Tensor { shape, .. } => shape.as_ref(),
        _ => panic!("not a tensor: {t:?}"),
    }
}

#[test]
fn escape_string_literal() {
    let s = parse(
        r#"
    "123\"56\\89"
  "#,
        Parser::parse_string,
    );
    assert_eq!(s, "123\"56\\89");
}

#[test]
fn type_test() {
    let t = parse("float[N]", Parser::parse_type);
    assert_eq!(
        t,
        TypeText::Tensor { elem: code::FLOAT, shape: Some(vec![DimText::Param("N".into())]) }
    );
    let t = parse("float", Parser::parse_type);
    assert_eq!(t, TypeText::Tensor { elem: code::FLOAT, shape: Some(vec![]) });
    let t = parse("float[]", Parser::parse_type);
    assert_eq!(t, TypeText::Tensor { elem: code::FLOAT, shape: None });
    let t = parse("float[N,M,K]", Parser::parse_type);
    assert_eq!(tensor_shape(&t).map(Vec::len), Some(3));
    let t = parse("float[N,?,K]", Parser::parse_type);
    assert_eq!(tensor_shape(&t).map(|s| s[1].clone()), Some(DimText::Unknown));
    let t = parse("seq(float[])", Parser::parse_type);
    assert_eq!(
        t,
        TypeText::Sequence(Box::new(TypeText::Tensor { elem: code::FLOAT, shape: None }))
    );
    let t = parse("optional(float)", Parser::parse_type);
    assert_eq!(
        t,
        TypeText::Optional(Box::new(TypeText::Tensor { elem: code::FLOAT, shape: Some(vec![]) }))
    );
    let t = parse("sparse_tensor(float[1000])", Parser::parse_type);
    assert_eq!(
        t,
        TypeText::SparseTensor { elem: code::FLOAT, shape: Some(vec![DimText::Value(1000)]) }
    );
    let t = parse("map(int32, float[N])", Parser::parse_type);
    let TypeText::Map { key, value } = t else { panic!("not a map") };
    assert_eq!(key, code::INT32);
    assert_eq!(tensor_shape(&value).map(Vec::len), Some(1));
    let t = parse(r#"float["M + N"]"#, Parser::parse_type);
    assert_eq!(tensor_shape(&t), Some(&vec![DimText::Param("M + N".into())]));
}

#[test]
fn tensor_proto_test() {
    fails("int32[] {1, 2, 3, 4, 5}", Parser::parse_tensor);
    fails("int32[N] {1, 2, 3, 4, 5}", Parser::parse_tensor);
    let t = parse("int32[5] {1, 2, 3, 4, 5}", Parser::parse_tensor);
    assert_eq!((t.dims, t.int32_data), (vec![5], vec![1, 2, 3, 4, 5]));
    let t = parse("int32[5] T {1, 2, 3, 4, 5}", Parser::parse_tensor);
    assert_eq!(t.name, "T");
    let t = parse("float[5] {1, 2.0, 3.1, 4, 5.5}", Parser::parse_tensor);
    assert_eq!(t.float_data, vec![1.0, 2.0, 3.1, 4.0, 5.5]);
    let t = parse("float[5] {1e1, 2.0e-1, 3.1E-1, 4E+1, 5.5e-10}", Parser::parse_tensor);
    assert_eq!(t.float_data, vec![10.0, 0.2, 0.31, 40.0, 5.5e-10]);
    let t = parse(r#"string[2] { "Hello", "World" }"#, Parser::parse_tensor);
    assert_eq!(t.string_data, vec!["Hello", "World"]);
    let t = parse(
        r#"
    string[2] { "Use a \"quoted\" word", "Use a backslash \\ like this." }
  "#,
        Parser::parse_tensor,
    );
    assert_eq!(t.string_data, vec!["Use a \"quoted\" word", "Use a backslash \\ like this."]);
}

#[test]
fn attribute_test() {
    let a = parse("x = 2", Parser::parse_attribute);
    assert_eq!((a.name.as_str(), a.value), ("x", AttrTextValue::Int(2)));
    let a = parse("x = 0.625", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Float(0.625));
    let a = parse("x = [2, 4, 6]", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Ints(vec![2, 4, 6]));
    let a = parse("x = [0.125, 0.625]", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Floats(vec![0.125, 0.625]));
    let a = parse("x = float[3] {2.1, 4.1, 6.1}", Parser::parse_attribute);
    assert_eq!(a.value.ty(), Some(AttrType::Tensor));
    let a = parse("x = \"astring\"", Parser::parse_attribute);
    assert_eq!((a.name.as_str(), a.value), ("x", AttrTextValue::String("astring".into())));
    let a = parse(r#"x = ["abc", "def"]"#, Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Strings(vec!["abc".into(), "def".into()]));
    let a = parse("x : ints = @xyz", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Ref { name: "xyz".into(), ty: Some(AttrType::Ints) });
    let a = parse("x : ints = []", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Ints(vec![]));
    let a = parse(
        r"
    body = somegraph (float[N] y, float[N] z) => (float[N] w)
      {
        x = foo(y, z)
        w = bar(x, y)
      }
",
        Parser::parse_attribute,
    );
    assert!(matches!(a.value, AttrTextValue::Graph(g) if g.nodes.len() == 2));
    let a = parse("type = float[3]", Parser::parse_attribute);
    assert!(matches!(
        a.value,
        AttrTextValue::TypeProto(TypeText::Tensor { elem: code::FLOAT, .. })
    ));
}

/// The first element of a list sets the type of the rest, an integer read as a float where floats are expected; a
/// list of graphs or tensors keeps no elements, and a reference keeps the type annotated, if any.
#[test]
fn list_attributes_keep_the_elements_of_their_type() {
    let a = parse("x = [2.5, 1]", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Floats(vec![2.5, 1.0]));
    fails("x = [1, 2.5]", Parser::parse_attribute);
    let a = parse("x : floats = [1, 2]", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Floats(vec![1.0, 2.0]));
    let a = parse("x : tensors = [float[1] {1}]", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Unkept(Some(AttrType::Tensors)));
    let a = parse("x = [@y]", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Unkept(None));
    let a = parse("x = @y", Parser::parse_attribute);
    assert_eq!(a.value, AttrTextValue::Ref { name: "y".into(), ty: None });
    fails("x : int = 2.5", Parser::parse_attribute);
}

/// Numbers the text does not write as numbers are refused: a leading point, a word longer than `infinity`, an
/// exponent with no digits, in a float and in a tensor of doubles.
#[test]
fn malformed_numbers_are_refused() {
    fails("x : float = .5", Parser::parse_attribute);
    fails("x : float = infinityinfinity", Parser::parse_attribute);
    fails("x : float = 1e", Parser::parse_attribute);
    fails("x = double[1] {1e}", Parser::parse_attribute);
}

#[test]
fn attr_list_test() {
    let attrs = parse(
        r"
<
    x = 2,
    w = 3
>
",
        Parser::parse_attr_list,
    );
    let names: Vec<&str> = attrs.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["x", "w"]);
}

#[test]
fn domain_op_call_test() {
    parse("x = somedomain.foo(y, z)", Parser::parse_node);
}

#[test]
fn optional_input_tests() {
    let n = parse("x = SomeOp(y, , z)", Parser::parse_node);
    assert_eq!(n.inputs, ["y", "", "z"]);
    let n = parse("x = SomeOp( , z)", Parser::parse_node);
    assert_eq!(n.inputs, ["", "z"]);
    let n = parse("x = SomeOp(\"\" , z)", Parser::parse_node);
    assert_eq!(n.inputs, ["", "z"]);
    let n = parse("x = SomeOp(y, \"\", z)", Parser::parse_node);
    assert_eq!(n.inputs, ["y", "", "z"]);
}

#[test]
fn node_test() {
    let n = parse("x = foo(y, z)", Parser::parse_node);
    assert_eq!(
        (n.inputs, n.outputs, n.op_type.as_str()),
        (vec!["y".into(), "z".into()], vec!["x".to_string()], "foo")
    );
    let nl = parse(
        r"
      {
       sub_result = Sub(limit, start)
       sub_result_casted = Cast<to = 1>(sub_result)
       delta_casted = Cast<to = 1>(delta)
       div_result = Div(sub_result_casted, delta_casted)
       ceil_result = Ceil(div_result)
       ceil_result_relu = Relu(ceil_result)
       ceil_result_relu_int = Cast<to = 7>(ceil_result_relu)
       ceil_result_relu_bool = Cast<to = 9>(ceil_result_relu)
       variadic_output, output = Loop (ceil_result_relu_int, ceil_result_relu_bool, start)
       }
       ",
        Parser::parse_node_list,
    );
    assert_eq!(nl.len(), 9);
    assert_eq!(nl[8].outputs, ["variadic_output", "output"]);
}

#[test]
fn node_label_test() {
    let n = parse("[node1] x = foo(y, z)", Parser::parse_node);
    assert_eq!(n.name.as_deref(), Some("node1"));
    let nl = parse(
        r" {
     [node1] x = foo(y, z)
     [node2] w = bar(x, y)
     s = foobar(x, w)
  } ",
        Parser::parse_node_list,
    );
    assert_eq!(nl[0].name.as_deref(), Some("node1"));
    assert_eq!(nl[1].name.as_deref(), Some("node2"));
    assert_eq!(nl[2].name, None);
}

#[test]
fn qualified_op_name_test() {
    let n = parse("x = com.example.foo(y, z)", Parser::parse_node);
    assert_eq!((n.domain.as_str(), n.op_type.as_str()), ("com.example", "foo"));
}

#[test]
fn node_list_test() {
    let nodes = parse(
        r"
{
    x = foo(y, z)
    w = bar(x, y)
}
",
        Parser::parse_node_list,
    );
    let ops: Vec<&str> = nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(ops, ["foo", "bar"]);
}

#[test]
fn node_attr_tests() {
    let n = parse("x = foo <a = 100, b = 200.5, c = \"astring\"> (y, z)", Parser::parse_node);
    let names: Vec<&str> = n.attributes.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["a", "b", "c"]);
    let n = parse(
        r#"x = foo <d = [5, 10], e = [0.55, 0.66], f = ["str1", "str2"]> (y, z)"#,
        Parser::parse_node,
    );
    assert_eq!(n.attributes.len(), 3);
}

#[test]
fn graph_test() {
    let g = parse(
        r"
agraph (float[N] y, float[N] z) => (float[N] w)
<float[2] w1 = {1.0, 2.0}, float[3] w2 = {4.0, 5.0, 6.0}, float[N] x>
{
    # This is a comment.
    x = foo(y, z, w1) # More comments.
    w = bar(x, y, w2)
}
",
        Parser::parse_graph,
    );
    assert_eq!(g.name, "agraph");
    let sizes = (g.inputs.len(), g.outputs.len(), g.nodes.len(), g.initializers.len());
    assert_eq!(sizes, (2, 1, 2, 2));
    assert_eq!(g.value_info.len(), 1);
}

#[test]
fn graph_partial_type_test() {
    let g = parse(
        r"
agraph (float[N] y, z) => (float[N] w)
{
    x = foo(y, z)
    w = bar(x, y)
}
",
        Parser::parse_graph,
    );
    assert_eq!((g.name.as_str(), g.inputs.len(), g.outputs.len()), ("agraph", 2, 1));
    assert_eq!(g.inputs[1].ty, None);
}

const FUNCTION_HEADER: &str = r#"
<
  opset_import: [ "" : 10 ],
  domain: "ai.onnx.ml",
  doc_string: "A function test case."
>
"#;

#[test]
fn function_test() {
    let text =
        format!("{FUNCTION_HEADER}f (y, z) => (w)\n{{\n    x = Add(y, z)\n    w = Mul(x, y)\n}}\n");
    let f = parse(&text, Parser::parse_function);
    assert_eq!(f.name, "f");
    let sizes = (f.inputs.len(), f.outputs.len(), f.nodes.len(), f.attribute.len());
    assert_eq!(sizes, (2, 1, 2, 0));
    assert_eq!(f.opset_import.len(), 1);
    assert_eq!(f.domain, "ai.onnx.ml");
    assert_eq!(f.doc_string, "A function test case.");
}

#[test]
fn function_value_info_tests() {
    let names = |body: &str| {
        let f = parse(&format!("{FUNCTION_HEADER}{body}"), Parser::parse_function);
        (
            f.inputs.len(),
            f.outputs.len(),
            f.value_info.into_iter().map(|v| v.name).collect::<Vec<_>>(),
        )
    };
    let (i, o, vi) =
        names("f (float[N] y, float[N] z) => (float[N] w)\n{\n x = Add(y, z)\n w = Mul(x, y)\n}\n");
    assert_eq!((i, o, vi), (2, 1, vec!["y".into(), "z".into(), "w".into()]));
    let (i, o, vi) = names(
        "f (float[N] y, float[N] z) => (float[N] w)\n<float[N] x>\n{\n x = Add(y, z)\n w = Mul(x, y)\n}\n",
    );
    assert_eq!((i, o, vi), (2, 1, vec!["y".into(), "z".into(), "w".into(), "x".into()]));
    let (i, o, vi) = names(
        "f (float[N] y, z) => (float[N] w)\n<float[N] x, float[N] t>\n{\n x = Add(y, z)\n t = Add(x, x)\n w = Mul(t, y)\n}\n",
    );
    assert_eq!((i, o, vi), (2, 1, vec!["y".into(), "w".into(), "x".into(), "t".into()]));
}

#[test]
fn initializer_test() {
    let g = parse(
        r"
agraph (float y = {1.0}, float[N] z) => (float[N] w)
<float[2] w1 = {1.0, 2.0}, float[3] w2 = {4.0, 5.0, 6.0}, float[N] x>
{
    x = foo(y, z, w1)
    w = bar(x, y, w2)
}
",
        Parser::parse_graph,
    );
    let sizes = (g.inputs.len(), g.outputs.len(), g.initializers.len(), g.value_info.len());
    assert_eq!(sizes, (2, 1, 3, 1));
    assert_eq!(g.initializers[0].name, "y");
}

#[test]
fn if_node_test() {
    let n = parse(
        r"
z = If (b) <
    then_branch = g1 () => (float[N] z_then)
      {
        z_then = foo(y)
      },
    else_branch = g2 () => (float[N] z_else)
      {
        z_else = bar(x)
      }
    >
",
        Parser::parse_node,
    );
    assert_eq!((n.inputs.len(), n.outputs.len(), n.attributes.len()), (1, 1, 2));
}

#[test]
fn model_test() {
    let m = parse(
        r#"
<
  ir_version: 7,
  opset_import: [ "ai.onnx.ml" : 10 ],
  producer_name: "ParserTest",
  producer_version: "1.0",
  domain: "ai.onnx.ml",
  model_version: 1,
  doc_string: "A parser test case model.",
  metadata_props: [ "somekey" : "somevalue", "key2" : "value2" ]
>
agraph (float[N] y, float[N] z) => (float[N] w)
{
    x = foo(y, z)
    w = bar(x, y)
}
"#,
        Parser::parse_model,
    );
    assert_eq!((m.graph.inputs.len(), m.graph.outputs.len(), m.graph.nodes.len()), (2, 1, 2));
    assert_eq!(m.metadata_props.len(), 2);
    assert_eq!((m.ir_version, m.model_version), (7, 1));
}

#[test]
fn model_check_tests_parse() {
    let m = parse(
        r#"
<
  ir_version: 7,
  opset_import: [ "" : 10 ]
>
agraph (float[N, 128] X, float[128,10] W, float[10] B) => (float[N] C)
{
    T = MatMul(X, W)
    S = Add(T, B)
    C = Softmax(S)
}
"#,
        Parser::parse_model,
    );
    assert_eq!(m.graph.nodes.len(), 3);
    let m = parse(
        r#"
<
  ir_version: 7,
  opset_import: [ "" : 13 ]
>
iftest (bool b, float[128] X, float[128] Y) => (float[128] Z)
{
  Z = If (b) <
      then_branch = g1 () => (float[128] z_then) { z_then = Identity(X) },
      else_branch = g2 () => (float[128] z_else) { z_else = Identity(Y) }
      >
}
"#,
        Parser::parse_model,
    );
    assert_eq!(m.graph.nodes[0].attributes.len(), 2);
}

#[test]
fn fun_model_test() {
    let m = parse(
        r#"
<
  ir_version: 8,
  opset_import: [ "" : 10, "local" : 1 ]
>
agraph (float[N, 128] X, float[128,10] W, float[10] B) => (float[N] C)
{
  T = local.foo (X, W, B)
  C = local.square(T)
}

<
  opset_import: [ "" : 10 ],
  domain: "local",
  doc_string: "Function foo."
>
foo (x, w, b) => (c) {
  T = MatMul(x, w)
  S = Add(T, b)
  c = Softmax(S)
}

<
  opset_import: [ "" : 10 ],
  domain: "local",
  doc_string: "Function square."
>
square (x) => (y) {
  y = Mul (x, x)
}
"#,
        Parser::parse_model,
    );
    assert_eq!(m.functions.len(), 2);
    let m = parse(
        r#"
<
  ir_version: 9,
  opset_import: [ "" : 15, "custom_domain" : 1]
>
agraph (float[N] x) => (float[N] out)
{
  out = custom_domain.foo<alpha=2.0, gamma=3.0>(x)
}

<
domain: "custom_domain",
opset_import: [ "" : 15],
doc_string: "function foo"
>
  foo
  <alpha: float=4.0, gamma>
  (X) => (C)
  {
      constant_alpha = Constant<value_float: float=@alpha>()
      constant_gamma = Constant<value_float: float=@gamma>()
      constant_alpha_x = Mul(constant_alpha, X)
      C = Add(constant_alpha_x, constant_gamma)
  }
"#,
        Parser::parse_model,
    );
    let f = &m.functions[0];
    assert_eq!(f.attribute, ["gamma"]);
    assert_eq!(
        (f.attribute_proto[0].name.as_str(), &f.attribute_proto[0].value),
        ("alpha", &AttrTextValue::Float(4.0))
    );
    assert!(matches!(
        &f.nodes[0].attributes[0].value,
        AttrTextValue::Ref { name, .. } if name == "alpha"
    ));
}

#[test]
fn types_model_tests() {
    parse(
        r#"
    <
    ir_version: 8,
    opset_import: [ "" : 18 ]
    >
    agraph (seq(float[N]) seqX) => (float[M, N] X)
    {
        X = ConcatFromSequence < axis = 0, new_axis = 1 >(seqX)
    }
"#,
        Parser::parse_model,
    );
    let m = parse(
        r#"
    <
    ir_version: 8,
    opset_import: [ "" : 18 ]
    >
    agraph (float[N] tensorX, seq(float[N]) seqX, map(int32, float[N]) mapX, optional(float[N]) optionalX, sparse_tensor(float[N]) sparseX) => (float[N] X)
    {
        X = Identity (tensorX)
    }
"#,
        Parser::parse_model,
    );
    assert_eq!(m.graph.inputs.len(), 5);
}

#[test]
fn external_data_test() {
    let g = parse(
        r#"
agraph (float y = {1.0}, float[N] z) => (w) <
    float[3, 2] m1 = ["location": "weight_1.bin", "offset": "17"],
    float[2, 1] m2 = {1.0, 2.0}
>
{
    x = Add(y, z)
    m = Mul(m1, m1)
}
"#,
        Parser::parse_graph,
    );
    let sizes = (g.inputs.len(), g.outputs.len(), g.initializers.len(), g.value_info.len());
    assert_eq!(sizes, (2, 1, 3, 0));
    let external = g.initializers[1].external_data.clone().expect("external");
    assert_eq!(external[0], ("location".into(), "weight_1.bin".into()));
    assert_eq!(external[1], ("offset".into(), "17".into()));
}

#[test]
fn quoted_identifiers_test() {
    let g = parse(
        r#"
"a graph name" (float[N, 128] "input/X", float[128,10] "input W", float[10] B) => (float[N] C)
{
    "some/temp" = MatMul("input/X", "input W")
    S = Add("some/temp", B)
    C = Softmax(S)
}
"#,
        Parser::parse_graph,
    );
    assert_eq!(g.name, "a graph name");
    assert_eq!((g.inputs.len(), g.outputs.len(), g.nodes.len()), (3, 1, 3));
    assert_eq!(g.nodes[0].inputs, ["input/X", "input W"]);
    assert_eq!(g.nodes[0].outputs, ["some/temp"]);
}

#[test]
fn quoted_identifier_test2() {
    let text = format!(
        "{FUNCTION_HEADER}{}",
        r##""a function name" (float[N] "#y", "$z") => (float[N] "!w")
<float[N] "/layer/x", float[N] t>
{
    "/layer/x" = Add("#y", "$z")
    t = Add("/layer/x", "/layer/x")
    "!w" = Mul(t, "#y")
}
"##
    );
    let f = parse(&text, Parser::parse_function);
    assert_eq!(f.name, "a function name");
    assert_eq!(f.inputs, ["#y", "$z"]);
}

/// A failure names the line and column, the line it happened on and what was expected.
#[test]
fn a_failure_gives_the_original_message() {
    let mut p = Parser::new("x = foo(y, z\n");
    let e = p.parse_node().expect_err("refused");
    assert_eq!(
        e.0,
        "[ParseError at position (line: 2 column: 1)]\nError context: x = foo(y, z\nExpected character ) not found."
    );
}
