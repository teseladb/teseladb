// Origin: 0001ca8a6eb9d6f01a1885656939bee7f60d7484445f4dfe385c5d264bf8f61e
// Origin: f2182308499a452561aa678b6b0ef1fd6eafb78c76f85167fac80efec651927f
//! Tests of the function bodies of the operators the format defines as functions (026 T220): each body parses into a
//! function of its schema's inputs, outputs and attributes, and the body of an opset is chosen as the format's
//! `OpSchema::GetFunction` chooses it. Then the expansion of the original's `function_utils` (T221): names that do
//! not clash, attribute references, functions inside one another down to the limit and a recursive one refused, and
//! the inference through a body of a schema with no inference function. Last, the functions of a model, with the
//! models of the original's `FunctionTest` (its cases that run a model check here the nodes the expansion writes).

use std::collections::BTreeMap;

use teseladb_names::ONNX_DOMAIN_DEFAULT as STD;

use super::bodies::{function_body, has_function, schema_body};
use super::function::{
    FunctionError, FunctionSource, MAX_EXPANDED_NODES, MAX_FUNCTION_DEPTH, body_graph, expand,
    expand_model, expand_up_to,
};
use super::parser::Parser;
use super::parser::proto::{AttrText, AttrTextValue, FunctionText};
use crate::model::section::write_section;
use crate::model::{
    AttrValue, Attribute, Graph, GraphError, Model, Node, Opset, TensorValue, ValueType,
};
use crate::schema::{self, OpSchema};

mod calls;

/// The function's attribute a body attribute refers to, if it is a reference.
fn ref_attr_name(a: &AttrText) -> Option<&str> {
    match &a.value {
        AttrTextValue::Ref { name, .. } => Some(name),
        _ => None,
    }
}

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
    ("ReduceL1", 18),
    ("ReduceL2", 18),
    ("ReduceLogSum", 18),
    ("ReduceLogSumExp", 18),
    ("ReduceSumSquare", 18),
];

#[test]
fn every_text_body_parses_into_a_function_of_its_schema() {
    for &(name, since) in crate::miri_sample::sample(TEXT_BODIES, BODIES_MIRI_STRIDE) {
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
    assert_eq!(ref_attr_name(&at13.nodes[2].attributes[0]), Some("axes"));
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
    let refs: Vec<&str> =
        selu.nodes.iter().flat_map(|n| &n.attributes).filter_map(ref_attr_name).collect();
    assert_eq!(refs, ["alpha", "gamma"]);
    let range = function_body(op("Range", 11), None).expect("a body");
    let AttrTextValue::Graph(body) = &range.nodes[8].attributes[0].value else {
        panic!("the loop body")
    };
    assert_eq!(body.inputs.len(), 3);
}

/// Test functions of a domain of their own, by operator, besides the schemas' bodies at each node's version.
struct Source(BTreeMap<String, FunctionText>);

impl FunctionSource for Source {
    fn body(&self, node: &Node, input_types: &[Option<ValueType>]) -> Option<FunctionText> {
        if node.domain == TEST {
            return self.0.get(&node.op_type).cloned();
        }
        schema_body(node, input_types)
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
        overload: String::new(),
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

/// `levels` functions, each calling the next `fan_out` times in a row, the last one `Identity`.
fn fan_out_tree(levels: usize, fan_out: usize) -> Vec<String> {
    (0..levels)
        .map(|i| {
            let callee = if i + 1 == levels { "Identity".to_string() } else { format!("{TEST}.F{}", i + 1) };
            let calls: Vec<String> = (0..fan_out)
                .map(|k| {
                    let input = if k == 0 { "a".to_string() } else { format!("t{}", k - 1) };
                    let output = if k + 1 == fan_out { "b".to_string() } else { format!("t{k}") };
                    format!("{output} = {callee} ({input})")
                })
                .collect();
            format!(
                "<domain: \"{TEST}\", opset_import: [\"\" : 22, \"{TEST}\" : 1]> F{i} (a) => (b) {{ {} }}",
                calls.join(" ")
            )
        })
        .collect()
}

// FunctionTest of the original's cumulative expansion limit (fix between 1.29.0 and 1.31.1, 026 T338): a tree of
// calls within the depth limit that would expand past a million nodes is refused while it expands. Under Miri, where
// expanding a million nodes takes hours, the same rule with a limit of 2,000 nodes and a tree of 11,110
// ([`crate::miri_sample::both`]: a native run checks both).
#[test]
fn function_expansion_past_the_node_limit_is_refused() {
    let g = main_graph(&format!("y = {TEST}.F0 (x)"));
    let small = expand(&g, &source(&fan_out_tree(3, 10))).expect("a thousand nodes expand");
    assert_eq!(small.nodes.len(), 1000);
    for (limit, levels) in crate::miri_sample::both((MAX_EXPANDED_NODES, 6), (2_000, 4)) {
        let small =
            expand_up_to(&g, &source(&fan_out_tree(3, 10)), limit).expect("under the limit");
        assert_eq!(small.nodes.len(), 1000, "limit {limit}");
        let e = expand_up_to(&g, &source(&fan_out_tree(levels, 10)), limit)
            .expect_err("past the limit");
        assert!(matches!(e, FunctionError::ExpansionLimit { .. }), "{e}");
        assert!(e.to_string().contains("expansion limit"), "{e}");
    }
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

// The functions of a model (FunctionTest).

/// A model from the text of its main graph, written as a function, and of its functions.
fn local_model(main: &str, functions: &[&str]) -> Model {
    let f = function(main);
    let graph = body_graph(&f, &call_of_nothing()).expect("a graph");
    let opsets =
        f.opset_import.iter().map(|o| Opset { domain: o.domain.clone(), version: o.version });
    Model {
        opsets: opsets.collect(),
        graph,
        functions: functions.iter().map(|t| function(t)).collect(),
    }
}

fn call_of_nothing() -> Node {
    Node {
        name: String::new(),
        domain: String::new(),
        op_type: String::new(),
        overload: String::new(),
        version: 1,
        inputs: vec![],
        outputs: vec![],
        attributes: vec![],
    }
}

fn ops(g: &Graph) -> Vec<&str> {
    g.nodes.iter().map(|n| n.op_type.as_str()).collect()
}

fn float_constant(n: &Node) -> f32 {
    let Some(AttrValue::Tensor(TensorValue::Inline { data, .. })) =
        n.attribute("value").map(|a| &a.value)
    else {
        panic!("a constant tensor in {n:?}");
    };
    f32::from_le_bytes(data[..4].try_into().expect("4 bytes"))
}

const MAIN_ONE_CALL: &str = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) {
    y = local.myfun (x)
}"#;

const MYFUN_TWICE: &str = r#"<opset_import: [ "" : 16 ], domain: "local"> myfun (lx) => (ly) {
    two = Constant <value = float[1] {2.0}> ()
    ly = Mul (lx, two)
}"#;

#[test]
fn function_test_basic() {
    let out = expand_model(&local_model(MAIN_ONE_CALL, &[MYFUN_TWICE])).expect("expands");
    assert!(out.functions.is_empty());
    let g = &out.graph;
    assert_eq!(ops(g), ["Constant", "Mul"]);
    assert_eq!(names(g, &g.nodes[1].inputs), ["x", "_inlfunc_myfun_two"]);
    assert_eq!(names(g, &g.nodes[1].outputs), ["y"]);
    assert!(g.nodes.iter().all(|n| n.domain.is_empty() && n.version == 16));
    assert_eq!(float_constant(&g.nodes[0]), 2.0);
}

#[test]
fn function_test_renaming() {
    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) {
        y1 = local.myfun (x)
        y = local.myfun (y1)
    }"#;
    let out = expand_model(&local_model(main, &[MYFUN_TWICE])).expect("expands");
    let g = &out.graph;
    assert_eq!(ops(g), ["Constant", "Mul", "Constant", "Mul"]);
    assert_eq!(names(g, &g.nodes[1].inputs), ["x", "_inlfunc_myfun_two"]);
    assert_eq!(names(g, &g.nodes[1].outputs), ["y1"]);
    assert_eq!(names(g, &g.nodes[3].inputs), ["y1", "_inlfunc_myfun_token_0_two"]);
    assert_eq!(names(g, &g.nodes[3].outputs), ["y"]);
}

const MAIN_TWO_CALLS_WITH_CONDITION: &str = r#"<opset_import: [ "" : 16, "local" : 1 ]>
agraph (x) => (y) {
    f = Constant <value = bool {0}> ()
    t = Constant <value = bool {1}> ()
    y1 = local.myfun (f, x)
    y = local.myfun (t, y1)
}"#;

/// The inputs of the first node of a branch of an `If`.
fn branch_reads(n: &Node, branch: &str) -> Vec<String> {
    let Some(AttrValue::Graph(g)) = n.attribute(branch).map(|a| &a.value) else {
        panic!("{branch} of {n:?}");
    };
    let last = g.nodes.last().expect("a node");
    names(g, &last.inputs)
}

#[test]
fn function_test_input_in_subgraph() {
    let myfun = r#"<opset_import: [ "" : 16 ], domain: "local"> myfun (b, lx) => (ly) {
        ly = If (b) <
            then_branch = g1 () => (z_then) {
                two = Constant <value = float[1] {2.0}> ()
                z_then = Mul (lx, two)
            },
            else_branch = g2 () => (z_else) {
                three = Constant <value = float[1] {3.0}> ()
                z_else = Mul (lx, three)
            }
        >
    }"#;
    let out = expand_model(&local_model(MAIN_TWO_CALLS_WITH_CONDITION, &[myfun])).expect("expands");
    let g = &out.graph;
    assert_eq!(ops(g), ["Constant", "Constant", "If", "If"]);
    assert_eq!(names(g, &g.nodes[2].inputs), ["f"]);
    assert_eq!(branch_reads(&g.nodes[2], "then_branch"), ["x", "_inlfunc_myfun_two"]);
    assert_eq!(branch_reads(&g.nodes[2], "else_branch"), ["x", "_inlfunc_myfun_three"]);
    assert_eq!(branch_reads(&g.nodes[3], "then_branch"), ["y1", "_inlfunc_myfun_token_0_two"]);
}

#[test]
fn function_test_temp_in_subgraph() {
    let myfun = r#"<opset_import: [ "" : 16 ], domain: "local"> myfun (b, lx) => (ly) {
        temp = Identity (lx)
        ly = If (b) <
            then_branch = g1 () => (z_then) {
                two = Constant <value = float[1] {2.0}> ()
                z_then = Mul (temp, two)
            },
            else_branch = g2 () => (z_else) {
                three = Constant <value = float[1] {3.0}> ()
                z_else = Mul (temp, three)
            }
        >
    }"#;
    let out = expand_model(&local_model(MAIN_TWO_CALLS_WITH_CONDITION, &[myfun])).expect("expands");
    let g = &out.graph;
    assert_eq!(ops(g), ["Constant", "Constant", "Identity", "If", "Identity", "If"]);
    assert_eq!(names(g, &g.nodes[2].outputs), ["_inlfunc_myfun_temp"]);
    assert_eq!(branch_reads(&g.nodes[3], "then_branch")[0], "_inlfunc_myfun_temp");
    assert_eq!(names(g, &g.nodes[4].outputs), ["_inlfunc_myfun_token_0_temp"]);
    assert_eq!(branch_reads(&g.nodes[5], "else_branch")[0], "_inlfunc_myfun_token_0_temp");
}

#[test]
fn function_test_nested_call() {
    let myfun = r#"<opset_import: [ "" : 16, "local" : 1], domain: "local"> myfun (lx) => (ly) {
        one = Constant <value = float[1] {1.0}> ()
        tmp = local.twice (lx)
        ly = Add (tmp, one)
    }"#;
    let twice = r#"<opset_import: [ "" : 16 ], domain: "local"> twice (lx) => (ly) {
        two = Constant <value = float[1] {2.0}> ()
        ly = Mul (lx, two)
    }"#;
    let out = expand_model(&local_model(MAIN_ONE_CALL, &[myfun, twice])).expect("expands");
    let g = &out.graph;
    assert_eq!(ops(g), ["Constant", "Constant", "Mul", "Add"]);
    assert_eq!(names(g, &g.nodes[2].inputs), ["x", "_inlfunc_twice_two"]);
    assert_eq!(names(g, &g.nodes[2].outputs), ["_inlfunc_myfun_tmp"]);
    assert_eq!(names(g, &g.nodes[3].inputs), ["_inlfunc_myfun_tmp", "_inlfunc_myfun_one"]);
    assert_eq!(names(g, &g.nodes[3].outputs), ["y"]);
}

#[test]
fn function_test_call_in_conditional() {
    let myfun = r#"<opset_import: [ "" : 16, "local" : 1], domain: "local"> myfun (b, lx) => (ly) {
        temp = Identity (lx)
        ly = If (b) <
            then_branch = g1 () => (z_then) {
                two = Constant <value = float[1] {2.0}> ()
                z_then = local.MulFun (temp, two)
            },
            else_branch = g2 () => (z_else) {
                three = Constant <value = float[1] {3.0}> ()
                z_else = local.MulFun (temp, three)
            }
        >
    }"#;
    let mul_fun = r#"<opset_import: [ "" : 16 ], domain: "local"> MulFun (ax, bx) => (cx) {
        cx = Mul (ax, bx)
    }"#;
    let out = expand_model(&local_model(MAIN_TWO_CALLS_WITH_CONDITION, &[myfun, mul_fun]))
        .expect("expands");
    let g = &out.graph;
    let Some(AttrValue::Graph(then)) = g.nodes[3].attribute("then_branch").map(|a| &a.value) else {
        panic!("a branch");
    };
    assert_eq!(ops(then), ["Constant", "Mul"]);
    assert_eq!(names(then, &then.nodes[1].inputs), ["_inlfunc_myfun_temp", "_inlfunc_myfun_two"]);
    assert_eq!(names(then, &then.nodes[1].outputs), ["_inlfunc_myfun_z_then"]);
}

#[test]
fn function_test_rejects_recursive_local_functions() {
    let main = |op: &str| {
        format!(
            r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) {{ y = local.{op} (x) }}"#
        )
    };
    let header = r#"<opset_import: [ "" : 16, "local" : 1 ], domain: "local">"#;
    let self_recursive =
        format!("{header} self_recursive (lx) => (ly) {{ ly = local.self_recursive (lx) }}");
    let e = expand_model(&local_model(&main("self_recursive"), &[&self_recursive]))
        .expect_err("refused");
    assert_eq!(e, FunctionError::Recursive { op: "self_recursive".into() });
    let first = format!("{header} first (lx) => (ly) {{ ly = local.second (lx) }}");
    let second = format!("{header} second (lx) => (ly) {{ ly = local.first (lx) }}");
    let e = expand_model(&local_model(&main("first"), &[&first, &second])).expect_err("refused");
    assert_eq!(e, FunctionError::Recursive { op: "first".into() });
    // Through a subgraph.
    let recursive_if = format!(
        r#"{header} recursive_if (lx) => (ly) {{
            temp = Identity (lx)
            cond = Constant <value = bool {{1}}> ()
            ly = If (cond) <
                then_branch = then_graph () => (then_out) {{ then_out = local.recursive_if (temp) }},
                else_branch = else_graph () => (else_out) {{ else_out = Identity (temp) }}
            >
        }}"#
    );
    let e =
        expand_model(&local_model(&main("recursive_if"), &[&recursive_if])).expect_err("refused");
    assert_eq!(e, FunctionError::Recursive { op: "recursive_if".into() });
}

/// The original's `FunctionTest.RejectFunctionConstantWithUnexpectedOutputCount`,
/// `RejectFunctionNodeWithUnexpectedInputCount` and `RejectFunctionWithInvalidOpsetImports`: a node of a function body
/// with more outputs or inputs than its schema takes, or a body without the opset of its nodes, is refused; one
/// Constant of one output loads.
#[test]
fn function_test_rejects_function_nodes_with_unexpected_counts() {
    let main =
        r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) { y = local.fun (x) }"#;
    let body = |opset: &str, node: &str| {
        format!(r#"<opset_import: [ {opset} ], domain: "local"> fun (lx) => (ly) {{ {node} }}"#)
    };
    // The load expands the functions and then infers the types, which checks each node against its schema.
    let expand = |f: String| super::infer_model(&local_model(main, &[f.as_str()]), &[]);
    let one = r#"ly = Constant <value = float[1] {2.0}> ()"#;
    assert!(expand(body(r#""" : 16"#, one)).is_ok());
    for refused in [
        r#"ly, extra = Constant <value = float[1] {2.0}> ()"#,
        r#"ly = Constant <value = float[1] {2.0}> (lx)"#,
    ] {
        assert!(expand(body(r#""" : 16"#, refused)).is_err(), "{refused}");
    }
    assert!(expand(body(r#""other" : 1"#, one)).is_err(), "no opset of the standard domain");
}

/// The original's `FunctionTest.RejectsZeroInputFunctionCalledWithInput`: a call may not give inputs to a function
/// that declares none. The expansion refuses more actual than formal inputs, with its own message.
#[test]
fn function_test_rejects_zero_input_function_called_with_input() {
    let main =
        r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) { y = local.zerofun (x) }"#;
    let zerofun = r#"<opset_import: [ "" : 16 ], domain: "local"> zerofun () => (ly) {
        ly = Constant <value = float[1] {2.0}> ()
    }"#;
    let e = expand_model(&local_model(main, &[zerofun])).expect_err("refused");
    assert!(
        e.to_string().contains("cannot exceed number of formal parameters in a call of 'zerofun'"),
        "{e}"
    );
}

#[test]
fn function_test_attr_name() {
    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) {
        y = local.myfun <s = 0> (x)
    }"#;
    let myfun = r#"<opset_import: [ "" : 16 ], domain: "local"> myfun <s> (lx) => (ly) {
        d = Shape <start : int = @s> (lx)
        df = Cast <to = 1> (d)
        ly = Mul (lx, df)
    }"#;
    let out = expand_model(&local_model(main, &[myfun])).expect("expands");
    let g = &out.graph;
    assert_eq!(ops(g), ["Shape", "Cast", "Mul"]);
    assert_eq!(
        g.nodes[0].attributes,
        [Attribute { name: "start".into(), value: AttrValue::Int(0) }]
    );
}

#[test]
fn function_test_attr_with_default() {
    let main = r#"<opset_import: [ "" : 16, "local" : 1 ]> agraph (x) => (y) {
        y0 = local.myfun <a = 2.0> (x)
        y1 = local.myfun (x)
        y = Add (y0, y1)
    }"#;
    let myfun = r#"<opset_import: [ "" : 16 ], domain: "local"> myfun <a: float=1.0> (x) => (y) {
        x2 = Constant <value_float: float=@a>()
        x3 = CastLike (x2, x)
        y = Add (x, x3)
    }"#;
    let out = expand_model(&local_model(main, &[myfun])).expect("expands");
    let g = &out.graph;
    assert_eq!(ops(g), ["Constant", "CastLike", "Add", "Constant", "CastLike", "Add", "Add"]);
    let value = |n: &Node| n.attribute("value_float").map(|a| a.value.clone());
    assert_eq!(value(&g.nodes[0]), Some(AttrValue::Float(2.0)), "the call's value");
    assert_eq!(value(&g.nodes[3]), Some(AttrValue::Float(1.0)), "the function's default");
}

#[test]
fn function_test_variadics_non_input_output_and_unused_inputs() {
    let main =
        r#"<opset_import: ["" : 17, "local" : 1]> mymodel (x) => (y) { y = local.func (x) }"#;
    let func = r#"<opset_import: ["" : 17 ], domain: "local"> func (a) => (y) {
        b = Identity(a)
        z = Concat <axis = 0> (b, a, b)
        y, w = Split (z)
    }"#;
    let out = expand_model(&local_model(main, &[func])).expect("expands");
    let g = &out.graph;
    assert_eq!(names(g, &g.nodes[1].inputs), ["_inlfunc_func_b", "x", "_inlfunc_func_b"]);
    assert_eq!(names(g, &g.nodes[2].outputs), ["y", "_inlfunc_func_w"]);
    let main = r#"<opset_import: ["" : 17, "local" : 1]> mymodel (x) => (y) {
        y = local.func (x, x, x)
    }"#;
    let func = r#"<opset_import: ["" : 17 ], domain: "local"> func (a, b, c) => (y) {
        y = Mul (a, b)
    }"#;
    let out = expand_model(&local_model(main, &[func])).expect("expands");
    assert_eq!(names(&out.graph, &out.graph.nodes[0].inputs), ["x", "x"]);
}

#[test]
fn function_test_overloaded_functions() {
    let main = r#"<opset_import: [ "" : 17, "local" : 1 ]> agraph (x) => (y, z) {
        y = local.myfun:double_it (x)
        z = local.myfun:triple_it (x)
    }"#;
    let overload = |name: &str, factor: &str| {
        format!(
            r#"<opset_import: [ "" : 17 ], domain: "local", overload: "{name}"> myfun (lx) => (ly) {{
                k = Constant <value = float[1] {{{factor}}}> ()
                ly = Mul (lx, k)
            }}"#
        )
    };
    let (double, triple) = (overload("double_it", "2.0"), overload("triple_it", "3.0"));
    let out = expand_model(&local_model(main, &[&double, &triple])).expect("expands");
    let g = &out.graph;
    assert_eq!(ops(g), ["Constant", "Mul", "Constant", "Mul"]);
    assert_eq!(float_constant(&g.nodes[0]), 2.0);
    assert_eq!(names(g, &g.nodes[1].outputs), ["y"]);
    assert_eq!(float_constant(&g.nodes[2]), 3.0);
    assert_eq!(names(g, &g.nodes[3].outputs), ["z"]);
}

/// The model the reader loads carries its functions, with their overload, their attributes with a default and their
/// references; the expansion empties the list, and a model with functions left is not written to a model file.
#[test]
fn a_loaded_model_carries_its_functions_until_they_are_expanded() {
    use crate::model::load;
    use crate::onnx::build::{
        FLOAT, attr_float, function as function_proto, graph, model, node, opset, value_info,
    };
    use crate::onnx::wire::Writer;
    use crate::onnx::{Limits, NoExternalFiles};

    let mut reference = Writer::new();
    reference.string(1, "value_float").int(20, 1).string(21, "a");
    let mut constant = node("Constant", &[], &["c"]);
    constant.message(5, &reference);
    let body =
        [constant, node("CastLike", &["c", "lx"], &["c2"]), node("Add", &["lx", "c2"], &["ly"])];
    let mut f = function_proto("local", "myfun", &["lx"], &["ly"], &body, &[opset("", 16)]);
    f.message(11, &attr_float("a", 1.0)).string(13, "plus");
    let mut call = node("myfun", &["x"], &["y"]);
    call.string(7, "local").string(8, "plus");
    let g =
        graph("g", &[call], &[], &[value_info("x", FLOAT, &[3])], &[value_info("y", FLOAT, &[3])]);
    let mut m = model(8, &[opset("", 16), opset("local", 1)], &g);
    m.message(25, &f);
    let file = m.finish();
    let loaded = load(&file, &Limits::default(), &NoExternalFiles).expect("loads").model;
    let f = &loaded.functions[0];
    assert_eq!(
        (f.domain.as_str(), f.name.as_str(), f.overload.as_str()),
        ("local", "myfun", "plus")
    );
    assert_eq!(f.attribute_proto[0].value, AttrTextValue::Float(1.0));
    assert_eq!(ref_attr_name(&f.nodes[0].attributes[0]), Some("a"));
    assert_eq!(loaded.graph.nodes[0].overload, "plus");
    assert_eq!(write_section(&loaded), Err(GraphError::FunctionsNotExpanded { count: 1 }));
    let out = expand_model(&loaded).expect("expands");
    assert!(out.functions.is_empty());
    assert_eq!(ops(&out.graph), ["Constant", "CastLike", "Add"]);
    assert_eq!(out.graph.nodes[0].attributes[0].value, AttrValue::Float(1.0));
    assert!(write_section(&out).is_ok());
}

/// A default of a function attribute that is itself a reference is refused. The format's IR allows `ref_attr_name`
/// only inside the function body and calls `attribute_proto` the attributes «with default values»; the original
/// copies the default as it is into the body (`function_utils` `Specialize`) without resolving it again, so the
/// node is left with a typed attribute without a value, read as a zero. A reference has no value to give.
#[test]
fn a_default_that_refers_to_another_attribute_is_refused() {
    use crate::model::load;
    use crate::onnx::build::{
        FLOAT, function as function_proto, graph, model, node, opset, value_info,
    };
    use crate::onnx::wire::Writer;
    use crate::onnx::{Limits, NoExternalFiles};

    let mut reference = Writer::new();
    reference.string(1, "value_float").int(20, 1).string(21, "a");
    let mut constant = node("Constant", &[], &["c"]);
    constant.message(5, &reference);
    let body = [constant, node("Add", &["lx", "c"], &["ly"])];
    let mut f = function_proto("local", "myfun", &["lx"], &["ly"], &body, &[opset("", 16)]);
    let mut default_ref = Writer::new();
    default_ref.string(1, "a").int(20, 1).string(21, "b");
    f.message(11, &default_ref).message(11, &crate::onnx::build::attr_float("b", 2.0));
    let mut call = node("myfun", &["x"], &["y"]);
    call.string(7, "local");
    let g =
        graph("g", &[call], &[], &[value_info("x", FLOAT, &[3])], &[value_info("y", FLOAT, &[3])]);
    let mut m = model(8, &[opset("", 16), opset("local", 1)], &g);
    m.message(25, &f);
    let file = m.finish();
    let loaded = load(&file, &Limits::default(), &NoExternalFiles).expect("loads").model;
    assert_eq!(ref_attr_name(&loaded.functions[0].attribute_proto[0]), Some("b"));
    assert_eq!(
        expand_model(&loaded).map(|_| ()),
        Err(FunctionError::Unsupported("attribute 'a' of a function body is not supported".into()))
    );
}

// CastLike: a schema whose body the format builds for each call, a `Cast` to the element type of `target_type`.

fn typed(dtype: crate::tensor::DataType) -> Option<ValueType> {
    Some(ValueType { dtype, shape: None })
}

fn cast_like_call(version: i64) -> Node {
    Node {
        op_type: "CastLike".into(),
        version,
        inputs: vec![Some(0), Some(1)],
        outputs: vec![Some(2)],
        ..call_of_nothing()
    }
}

#[test]
fn cast_like_resolves_and_builds_a_cast_to_the_target_type() {
    use super::builders::{BuildContext, context_body, has_context_function};
    use crate::tensor::DataType;
    let versions = [(15, 15), (18, 15), (19, 19), (20, 19), (21, 21), (23, 23), (24, 24), (26, 25)];
    for (opset, since) in versions {
        let r = schema::schema("CastLike", opset, STD).expect("in scope");
        assert_eq!(r.schema.since_version, since, "opset {opset}");
        assert!(has_context_function(r.schema) && r.inference.is_some(), "opset {opset}");
    }
    let types = [None, typed(DataType::I64)];
    let s19 = schema::schema("CastLike", 19, STD).expect("19").schema;
    let call = cast_like_call(20);
    let f = context_body(s19, Some(20), &BuildContext::new(&call, &types)).expect("a body");
    assert_eq!(
        (f.inputs.as_slice(), f.outputs.as_slice()),
        (&["input".to_string(), "target_type".into()][..], &["output".to_string()][..])
    );
    assert_eq!(f.opset_import[0].version, 20, "the opset requested");
    assert_eq!(f.nodes.len(), 1);
    let cast = &f.nodes[0];
    assert_eq!(
        (cast.op_type.as_str(), cast.inputs.as_slice()),
        ("Cast", &["input".to_string()][..])
    );
    assert_eq!(
        (cast.attributes[0].name.as_str(), &cast.attributes[0].value),
        ("to", &AttrTextValue::Int(7))
    );
    assert_eq!(ref_attr_name(&cast.attributes[1]), Some("saturate"));
    let s15 = schema::schema("CastLike", 15, STD).expect("15").schema;
    let f = context_body(s15, Some(15), &BuildContext::new(&call, &types)).expect("a body");
    assert_eq!(f.nodes[0].attributes.len(), 1, "no saturate at 15");
    // With the target's type unknown there is no body.
    assert!(context_body(s19, Some(19), &BuildContext::new(&call, &[None, None])).is_none());
}

#[test]
fn a_body_that_uses_cast_like_expands_to_operators_in_scope() {
    use super::function::SchemaFunctions;
    use crate::tensor::DataType;
    let mut g = main_graph("y = Elu (x)");
    let x = g.value_id("x").expect("x") as usize;
    g.values[x].ty = typed(DataType::F32);
    let source = SchemaFunctions(|n: &Node| n.op_type == "Elu" || n.op_type == "CastLike");
    let out = expand(&g, &source).expect("expands");
    assert_eq!(ops(&out).iter().filter(|op| **op == "Cast").count(), 3, "{:?}", ops(&out));
    assert!(!ops(&out).contains(&"CastLike") && !ops(&out).contains(&"Elu"));
    for n in &out.nodes {
        assert!(schema::resolve(n).is_ok(), "{} {} in scope", n.op_type, n.version);
        if n.op_type == "Cast" {
            assert_eq!(n.attribute("to").map(|a| &a.value), Some(&AttrValue::Int(1)));
        }
    }
}

// Inference through a call of a model's function (the format's `ProcessCall`): the data of the call's constant
// inputs and the shape data propagated to them go into the body, and the shape data of the body's outputs come back.

#[test]
fn a_call_passes_the_data_and_the_shape_data_of_its_inputs_into_its_body() {
    use super::infer_model;
    use crate::tensor::{DataType, Dim, SymbolicShape};
    let main = r#"<opset_import: [ "" : 18, "local" : 1 ]> agraph (x) => (y, z, w) {
        s = Constant <value = int64[2] {3, 2}> ()
        y = local.reshape (x, s)
        t = Shape (x)
        z = local.reshape (y, t)
        u = local.shape_of (y)
        w = Reshape (x, u)
    }"#;
    let reshape = r#"<opset_import: [ "" : 18 ], domain: "local"> reshape (data, shape) => (out) {
        out = Reshape (data, shape)
    }"#;
    let shape_of = r#"<opset_import: [ "" : 18 ], domain: "local"> shape_of (data) => (out) {
        out = Shape (data)
    }"#;
    let mut m = local_model(main, &[reshape, shape_of]);
    let shaped = |dims: &[usize]| ValueType {
        dtype: DataType::F32,
        shape: Some(
            SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).expect("a shape"),
        ),
    };
    let x = m.graph.value_id("x").expect("x") as usize;
    m.graph.values[x].ty = Some(shaped(&[6]));
    let out = infer_model(&m, &[]).expect("infers");
    let ty = |name: &str| {
        out.graph.values[out.graph.value_id(name).expect("a value") as usize].ty.clone()
    };
    assert_eq!(ty("y"), Some(shaped(&[3, 2])), "the data of the constant `s`");
    assert_eq!(ty("z"), Some(shaped(&[6])), "the shape data of `t`");
    assert_eq!(ty("w"), Some(shaped(&[3, 2])), "the shape data of the body's output");
}

/// A builder serves the opsets from its own on, and the body imports the opset requested
/// (`BuildContextDependentFunction`).
#[test]
fn a_builder_serves_later_opsets_with_the_opset_requested() {
    use crate::tensor::DataType;
    let call = |op: &str, version| Node {
        op_type: op.into(),
        version,
        inputs: vec![Some(0)],
        outputs: vec![Some(1)],
        ..call_of_nothing()
    };
    let types = [typed(DataType::F32)];
    let celu = schema_body(&call("Celu", 18), &types).expect("a body");
    assert_eq!((celu.opset_import[0].version, celu.nodes.len()), (18, 4));
    let at17 = schema_body(&call("Softmax", 17), &types).expect("a body");
    assert_eq!(at17.nodes[1].inputs, ["input"], "axes as an attribute up to 17");
    let at21 = schema_body(&call("Softmax", 21), &types).expect("a body");
    assert_eq!(at21.nodes[1].inputs, ["input", "axes"], "axes as an input from 18");
    assert_eq!(at21.opset_import[0].version, 21);
}

/// A Gelu of another approximation than `tanh` builds the `Erf` form; a normalization whose `stash_type` its builder
/// does not take has no body, one of bfloat16 has; a schema of another domain has no builder.
#[test]
fn builders_read_their_attributes_and_refuse_a_stash_type_they_do_not_take() {
    use super::builders::has_context_function;
    use crate::tensor::DataType;
    let call = |op: &str, version, attributes: Vec<Attribute>| Node {
        op_type: op.into(),
        version,
        inputs: vec![Some(0), Some(1)],
        outputs: vec![Some(2)],
        attributes,
        ..call_of_nothing()
    };
    let string = |name: &str, v: &str| Attribute {
        name: name.into(),
        value: AttrValue::String(v.as_bytes().to_vec()),
    };
    let int = |name: &str, v: i64| Attribute { name: name.into(), value: AttrValue::Int(v) };
    let types = [typed(DataType::F32), typed(DataType::F32)];
    let gelu = schema_body(&call("Gelu", 20, vec![string("approximate", "none")]), &types)
        .expect("a body");
    assert!(gelu.nodes.iter().any(|n| n.op_type == "Erf"), "the Erf form");
    let layer = |stash| call("LayerNormalization", 17, vec![int("stash_type", stash)]);
    assert!(schema_body(&layer(16), &types).is_some(), "bfloat16");
    assert!(schema_body(&layer(7), &types).is_none(), "int64");
    let rms = call("RMSNormalization", 23, vec![int("stash_type", 7)]);
    assert!(schema_body(&rms, &types).is_none(), "int64");
    let contrib = schema::schema("Gelu", 1, teseladb_names::ONNX_DOMAIN_CONTRIB).expect("in scope");
    assert!(!has_context_function(contrib.schema));
}

// The bodies the pinned format gives fixed calls (compat `embed/reference/onnx/function_bodies.py`): each one is
// compared with the body built here, node by node.

const FUNCTION_BODIES: &str = include_str!("testdata/function_bodies.txt");
/// Under Miri, every this many cases of `FUNCTION_BODIES` run ([`crate::miri_sample`]); natively, all of them.
const BODIES_MIRI_STRIDE: usize = 5;

/// A call of a case's header: `case <op> <opset> <attributes> <inputs> <outputs>`.
fn case_call(header: &str) -> (Node, Vec<Option<ValueType>>) {
    use crate::tensor::DataType;
    let parts: Vec<&str> = header.split(' ').collect();
    let list =
        |s: &str| if s == "-" { Vec::new() } else { s.split(',').map(str::to_string).collect() };
    let mut node = Node {
        op_type: parts[1].to_string(),
        version: parts[2].parse().expect("an opset"),
        ..call_of_nothing()
    };
    for a in list(parts[3]) {
        let [name, kind, value] = a.splitn(3, ':').collect::<Vec<_>>()[..] else { panic!("{a}") };
        let value = match kind {
            "int" => AttrValue::Int(value.parse().expect("an int")),
            "float" => AttrValue::Float(value.parse().expect("a float")),
            _ => AttrValue::String(value.as_bytes().to_vec()),
        };
        node.attributes.push(Attribute { name: name.to_string(), value });
    }
    let mut types = Vec::new();
    for (k, input) in list(parts[4]).iter().enumerate() {
        let (name, ty) = input.split_once(':').expect("name:type");
        node.inputs.push((!name.is_empty()).then_some(k as u32));
        let (code, rank) = match ty.split_once(':') {
            Some((code, rank)) => (code, Some(rank.parse::<usize>().expect("a rank"))),
            None => (ty, None),
        };
        let dtype = code.parse().ok().and_then(|c| DataType::from_format_code(c).ok());
        types.push(dtype.map(|dtype| ValueType { dtype, shape: rank.map(unknown_shape) }));
    }
    node.outputs = list(parts[5])
        .iter()
        .enumerate()
        .map(|(k, o)| (!o.is_empty()).then_some(k as u32))
        .collect();
    (node, types)
}

/// A shape of `rank` dimensions of no known size.
fn unknown_shape(rank: usize) -> crate::tensor::SymbolicShape {
    use crate::tensor::{Dim, SymbolicShape};
    SymbolicShape::new(vec![Dim::Unknown; rank]).expect("a shape")
}

/// A node with its floats at six significant digits: the reference is printed and read back, and the printer writes
/// floats with six significant digits, so floats are compared at that precision.
fn by_type(n: &super::parser::proto::NodeText) -> super::parser::proto::NodeText {
    let six = |v: f32| format!("{v:.5e}").parse::<f32>().expect("a float");
    let mut n = n.clone();
    for a in &mut n.attributes {
        match &mut a.value {
            AttrTextValue::Float(f) => *f = six(*f),
            AttrTextValue::Tensor(t) => {
                t.float_data = t.float_data.iter().map(|&v| six(v)).collect();
            }
            _ => {}
        }
    }
    n
}

#[test]
fn each_body_is_the_one_the_pinned_format_gives_the_call() {
    let mut lines = FUNCTION_BODIES.lines();
    let (mut total, mut checked) = (0, 0);
    while let Some(header) = lines.next() {
        let text: Vec<&str> = lines.by_ref().take_while(|l| *l != "end").collect();
        total += 1;
        if !crate::miri_sample::runs(total - 1, BODIES_MIRI_STRIDE) {
            continue;
        }
        let reference = function(&text.join("\n"));
        let (node, types) = case_call(header);
        let ours = schema_body(&node, &types).unwrap_or_else(|| panic!("no body for {header}"));
        assert_eq!(ours.opset_import, reference.opset_import, "{header}");
        // The format lists a schema's attributes in the order of its hash map; the names are compared as a set.
        let sorted = |v: &[String]| {
            let mut v = v.to_vec();
            v.sort();
            v
        };
        assert_eq!(
            (&ours.inputs, &ours.outputs, sorted(&ours.attribute)),
            (&reference.inputs, &reference.outputs, sorted(&reference.attribute)),
            "{header}"
        );
        assert_eq!(ours.nodes.len(), reference.nodes.len(), "{header}");
        for (k, (a, b)) in ours.nodes.iter().zip(&reference.nodes).enumerate() {
            assert_eq!(by_type(a), by_type(b), "{header}: node {k}");
        }
        checked += 1;
    }
    assert_eq!(total, 35);
    assert_eq!(checked, crate::miri_sample::sample(0..total, BODIES_MIRI_STRIDE).count());
}
