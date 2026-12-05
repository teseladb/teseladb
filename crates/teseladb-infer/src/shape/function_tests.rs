// Origin: 0001ca8a6eb9d6f01a1885656939bee7f60d7484445f4dfe385c5d264bf8f61e
//! Tests of the function bodies of the operators the format defines as functions (026 T220): each body parses into a
//! function of its schema's inputs, outputs and attributes, and the body of an opset is chosen as the format's
//! `OpSchema::GetFunction` chooses it. Then the expansion of the original's `function_utils` (T221): names that do
//! not clash, attribute references, functions inside one another down to the limit and a recursive one refused, and
//! the inference through a body of a schema with no inference function.

use std::collections::BTreeMap;

use teseladb_names::ONNX_DOMAIN_DEFAULT as STD;

use super::bodies::{function_body, has_function};
use super::function::{FunctionError, FunctionSource, MAX_FUNCTION_DEPTH, body_graph, expand};
use super::parser::Parser;
use super::parser::proto::FunctionText;
use crate::model::{AttrValue, Attribute, Graph, Node};
use crate::schema::{self, OpSchema};

fn op(name: &str, since: i64) -> &'static OpSchema {
    schema::registry::all()
        .map(|r| r.schema)
        .find(|s| s.domain == STD && s.name == name && s.since_version == since)
        .unwrap_or_else(|| panic!("{name} {since} in scope"))
}

/// The schemas marked as functions that have a body written in the text syntax.
const TEXT_BODIES: &[(&str, i64)] = &[
    ("Range", 11),
    ("GreaterOrEqual", 12),
    ("GreaterOrEqual", 16),
    ("LessOrEqual", 12),
    ("LessOrEqual", 16),
    ("Elu", 6),
    ("Elu", 22),
    ("HardSigmoid", 6),
    ("HardSigmoid", 22),
    ("LeakyRelu", 16),
    ("PRelu", 16),
    ("Relu", 14),
    ("Selu", 6),
    ("Selu", 22),
    ("Softplus", 1),
    ("Softplus", 22),
    ("Softsign", 1),
    ("Softsign", 22),
    ("ThresholdedRelu", 10),
    ("ThresholdedRelu", 22),
    ("MeanVarianceNormalization", 9),
    ("MeanVarianceNormalization", 13),
    ("Shrink", 9),
    ("DynamicQuantizeLinear", 11),
];

#[test]
fn every_text_body_parses_into_a_function_of_its_schema() {
    for &(name, since) in TEXT_BODIES {
        let s = op(name, since);
        assert!(s.function, "{name} {since} is marked as a function");
        assert!(has_function(s), "{name} {since}");
        let f = function_body(s, None).expect("a body");
        let inputs: Vec<&str> = s.inputs.iter().map(|i| i.name).collect();
        let outputs: Vec<&str> = s.outputs.iter().map(|o| o.name).collect();
        assert_eq!(f.inputs, inputs, "{name} {since}");
        assert_eq!(f.outputs, outputs, "{name} {since}");
        assert_eq!(f.opset_import.len(), 1);
        // Every value a node reads is an input of the function or an output of an earlier node.
        let mut known: Vec<String> = f.inputs.clone();
        for n in &f.nodes {
            for i in n.inputs.iter().filter(|i| !i.is_empty()) {
                assert!(known.contains(i), "{name} {since}: {i} read before it is written");
            }
            known.extend(n.outputs.iter().cloned());
        }
        for o in &f.outputs {
            assert!(known.contains(o), "{name} {since}: output {o} never written");
        }
    }
}

#[test]
fn the_body_of_an_opset_is_the_newest_not_newer_than_it() {
    let elu = op("Elu", 6);
    assert_eq!(function_body(elu, Some(17)), None, "Elu 6 has a body from opset 18 only");
    let f = function_body(elu, Some(18)).expect("a body at 18");
    assert_eq!(f.opset_import[0].version, 18);
    let mvn = op("MeanVarianceNormalization", 13);
    let at13 = function_body(mvn, Some(13)).expect("a body at 13");
    assert_eq!(at13.opset_import[0].version, 13);
    assert_eq!(at13.nodes[2].op_type, "ReduceMean");
    assert_eq!(at13.nodes[2].attributes[0].ref_attr_name.as_deref(), Some("axes"));
    let newest = function_body(mvn, None).expect("the newest body");
    assert_eq!(newest.opset_import[0].version, 18);
    assert_eq!(newest.nodes[3].inputs, ["X", "axes"]);
}

#[test]
fn a_body_older_than_the_opset_needs_the_same_schemas_at_both() {
    let range = op("Range", 11);
    assert!(function_body(range, Some(11)).is_some());
    // Sub, Cast and others changed at opset 13: the body of 11 is not valid there.
    assert_eq!(function_body(range, Some(13)), None);
    let less_or_equal = op("LessOrEqual", 12);
    assert!(function_body(less_or_equal, Some(12)).is_some());
    assert_eq!(function_body(less_or_equal, Some(13)), None, "Less and Equal changed at 13");
}

#[test]
fn the_function_lists_the_schema_attributes_and_keeps_their_references() {
    let selu = function_body(op("Selu", 22), None).expect("a body");
    assert_eq!(selu.attribute, ["alpha", "gamma"]);
    let refs: Vec<&str> = selu
        .nodes
        .iter()
        .flat_map(|n| &n.attributes)
        .filter_map(|a| a.ref_attr_name.as_deref())
        .collect();
    assert_eq!(refs, ["alpha", "gamma"]);
    let range = function_body(op("Range", 11), None).expect("a body");
    let body = range.nodes[8].attributes[0].g.as_ref().expect("the loop body");
    assert_eq!(body.inputs.len(), 3);
}

/// Test functions of a domain of their own, by operator, besides the schemas' bodies at each node's version.
struct Source(BTreeMap<String, FunctionText>);

impl FunctionSource for Source {
    fn body(&self, node: &Node) -> Option<FunctionText> {
        if node.domain == TEST {
            return self.0.get(&node.op_type).cloned();
        }
        let s = schema::schema(&node.op_type, node.version, &node.domain)?.schema;
        function_body(s, Some(node.version))
    }
}

const TEST: &str = "test";

fn function(text: &str) -> FunctionText {
    let mut p = Parser::new(text);
    let f = p.parse_function().unwrap_or_else(|e| panic!("{e}"));
    assert!(p.end_of_input());
    f
}

fn source(texts: &[String]) -> Source {
    Source(texts.iter().map(|t| function(t)).map(|f| (f.name.clone(), f)).collect())
}

/// A graph from the text of a function (its inputs, outputs and nodes), at opset 18 of the standard domain, the
/// opset of the bodies of `Selu` (at 22 `Constant` and others have changed since the body's 18, so it has none).
fn main_graph(nodes: &str) -> Graph {
    let f = function(&format!(
        "<opset_import: [\"\" : 18, \"{TEST}\" : 1]> main (x) => (y) {{ {nodes} }}"
    ));
    let call = Node {
        name: String::new(),
        domain: String::new(),
        op_type: String::new(),
        version: 1,
        inputs: vec![],
        outputs: vec![],
        attributes: vec![],
    };
    body_graph(&f, &call).expect("a graph")
}

fn names(g: &Graph, ids: &[Option<u32>]) -> Vec<String> {
    ids.iter()
        .map(|i| i.and_then(|i| g.value(i)).map(|v| v.name.clone()).unwrap_or_default())
        .collect()
}

#[test]
fn an_expanded_body_takes_the_call_names_and_a_prefix_for_the_rest() {
    let g = main_graph("t = Selu (x) y = Selu (t)");
    let out = expand(&g, &source(&[])).expect("expands");
    assert_eq!(out.nodes.len(), 26);
    // The first body reads `x` and writes `t`; its own values carry the first prefix.
    let first = &out.nodes[..13];
    assert_eq!(names(&out, &first[1].inputs), ["_inlfunc_Selu_Alpha", "x"]);
    assert_eq!(names(&out, &first[12].outputs), ["t"]);
    // The second call takes the next free name.
    let second = &out.nodes[13..];
    assert_eq!(names(&out, &second[0].outputs), ["_inlfunc_Selu_token_0_Alpha"]);
    assert_eq!(names(&out, &second[12].outputs), ["y"]);
    assert!(out.nodes.iter().all(|n| n.version == 18), "the body's opset");
}

#[test]
fn a_reference_takes_the_call_value_or_is_left_out() {
    let mut g = main_graph("y = Selu (x)");
    g.nodes[0].attributes.push(Attribute { name: "alpha".into(), value: AttrValue::Float(2.0) });
    let out = expand(&g, &source(&[])).expect("expands");
    assert_eq!(
        out.nodes[0].attributes,
        [Attribute { name: "value_float".into(), value: AttrValue::Float(2.0) }]
    );
    // `gamma` is not given: its constant has no attribute.
    assert!(out.nodes[2].attributes.is_empty());
}

#[test]
fn a_missing_output_takes_the_prefix_and_its_formal_name() {
    let g = main_graph("y, , = DynamicQuantizeLinear (x)");
    let mut g = g;
    for n in &mut g.nodes {
        n.version = 11;
    }
    let out = expand(&g, &source(&[])).expect("expands");
    let all: Vec<&str> = out.values.iter().map(|v| v.name.as_str()).collect();
    assert!(all.contains(&"_inlfunc_DynamicQuantizeLinear_y_scale"), "{all:?}");
    assert!(all.contains(&"_inlfunc_DynamicQuantizeLinear_y_zero_point"), "{all:?}");
}

#[test]
fn a_subgraph_of_a_body_takes_the_prefix_and_reads_the_call_values() {
    let mut g = main_graph("y = Range (x, x, x)");
    g.nodes[0].version = 11;
    let out = expand(&g, &source(&[])).expect("expands");
    let lp = out.nodes.iter().find(|n| n.op_type == "Loop").expect("the loop");
    let AttrValue::Graph(body) = &lp.attributes[0].value else { panic!("a graph") };
    let inputs: Vec<&str> =
        body.inputs.iter().map(|&i| body.values[i as usize].name.as_str()).collect();
    assert_eq!(inputs, ["_inlfunc_Range_i", "_inlfunc_Range_cond", "_inlfunc_Range_prev"]);
    // `delta` is the function's input, bound to the call's `x`.
    assert_eq!(names(body, &body.nodes[1].inputs), ["_inlfunc_Range_prev", "x"]);
}

/// A chain of `n` functions, each calling the next, the last one `Identity`.
fn chain(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| {
            let call = if i + 1 == n { "Identity".to_string() } else { format!("{TEST}.F{}", i + 1) };
            format!(
                "<domain: \"{TEST}\", opset_import: [\"\" : 22, \"{TEST}\" : 1]> F{i} (a) => (b) {{ b = {call} (a) }}"
            )
        })
        .collect()
}

#[test]
fn functions_nest_down_to_the_limit() {
    let g = main_graph(&format!("y = {TEST}.F0 (x)"));
    let out = expand(&g, &source(&chain(MAX_FUNCTION_DEPTH))).expect("16 levels expand");
    assert_eq!(out.nodes.len(), 1);
    assert_eq!(out.nodes[0].op_type, "Identity");
    assert_eq!(names(&out, &out.nodes[0].outputs), ["y"]);
    let e = expand(&g, &source(&chain(MAX_FUNCTION_DEPTH + 1))).expect_err("17 levels");
    assert_eq!(e, FunctionError::TooDeep { op: format!("F{MAX_FUNCTION_DEPTH}") });
}

#[test]
fn a_recursive_function_is_refused() {
    let g = main_graph(&format!("y = {TEST}.R (x)"));
    let fs = [
        format!(
            "<domain: \"{TEST}\", opset_import: [\"{TEST}\" : 1]> R (a) => (b) {{ b = {TEST}.S (a) }}"
        ),
        format!(
            "<domain: \"{TEST}\", opset_import: [\"{TEST}\" : 1]> S (a) => (b) {{ b = {TEST}.R (a) }}"
        ),
    ];
    let e = expand(&g, &source(&fs)).expect_err("refused");
    assert_eq!(e, FunctionError::Recursive { op: "R".into() });
}

/// A schema with no inference function is inferred through its newest body, as the format's inference does.
#[test]
fn a_schema_with_no_inference_function_is_inferred_through_its_body() {
    use super::tests::{OneNode, fixed};
    use crate::tensor::DataType;
    for version in [9, 13] {
        let out = OneNode::new(STD, "MeanVarianceNormalization")
            .version(version)
            .input("x", DataType::F32, &[2, 3, 4, 5])
            .ints("axes", &[0, 2, 3])
            .infer()
            .expect("infers");
        assert_eq!(out, vec![Some((DataType::F32, fixed(&[2, 3, 4, 5])))], "{version}");
    }
    for op in ["LessOrEqual", "GreaterOrEqual"] {
        let out = OneNode::new(STD, op)
            .version(12)
            .input("a", DataType::F32, &[2, 3])
            .input("b", DataType::F32, &[3])
            .infer()
            .expect("infers");
        assert_eq!(out, vec![Some((DataType::Bool, fixed(&[2, 3])))], "{op}");
    }
}
