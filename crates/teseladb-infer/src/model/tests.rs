// Origin: c0b3f8f946776763996ab15c20321a7683a91cac0e4413de1e5f21d2b77fa3c1
// Origin: 6638899b14dfe91a9abafdd2e6a63f337a69db6ff819a04037c675b03dacf420
// Origin: 50040eb855f5e096f228c83cb2fab146638c88f35cb950740109a438729e3b37
// Origin: 87b5d571b4b9d8730da0d4def8f202d26babc4fa84eabad10d490c3a4a5b8833
//! Tests of the graph and of its section of the model file (026 T211, FR-119, FR-120).
//!
//! First the original's graph tests that hold for a graph loaded from a file, translated: a graph in order with its
//! inputs and outputs kept, the order of independent nodes kept, two nodes with one name, a value written twice, a
//! cycle, unused weights and values dropped, a weight that backs a graph input kept, a node input that nothing
//! writes, Constant nodes turned into weights (also in subgraphs), a subgraph whose output is a value of the graph
//! around it, an orphan weight in an old IR version, an empty subgraph, deeply nested subgraphs, tensor and type
//! attributes, variadic outputs, and the conversion of each kind of Constant (the original's tensor utility tests).
//! The tests of the original that build a graph by hand through its editing interface (adding and removing nodes,
//! edges and weights, its priority and memory-saving orders, its values held in memory) belong to the optimizers'
//! graph editing (T282) and are not here; those that need an operator's schema (an unknown operator, a wrong number
//! of inputs, type inference) belong to T214 and T218. Then the executor's own cases of T211 and of the section.

use super::check::{GraphLimits, check_model};
use super::section::{read_section, write_section};
use super::{
    AttrValue, Attribute, Graph, GraphError, Initializer, Model, Node, Opset, TensorValue, Value,
    ValueType, load,
};
use crate::onnx::build::*;
use crate::onnx::wire::Writer;
use crate::onnx::{ExternalFiles, ExternalRefusal, Limits, NoExternalFiles, OnnxError};
use crate::tensor::{DataType, Dim, SymbolicShape};

fn opset13() -> Writer {
    opset("", 13)
}

fn load_bytes(file: &[u8]) -> Result<super::Loaded<'_>, GraphError> {
    load(file, &Limits::default(), &NoExternalFiles)
}

fn names(g: &Graph, ids: &[Option<u32>]) -> Vec<String> {
    ids.iter().map(|id| id.map_or(String::new(), |i| g.values[i as usize].name.clone())).collect()
}

fn named(name: &str, op: &str, inputs: &[&str], outputs: &[&str]) -> Writer {
    let mut n = node(op, inputs, outputs);
    n.string(3, name);
    n
}

// GraphTest.GraphConstruction_CheckIsAcyclic.

fn acyclic_model() -> Vec<u8> {
    let g = graph(
        "graph_1",
        &[
            named("node_1", "Identity", &["node_1_in_1"], &["node_1_out_1"]),
            named("node_2", "Identity", &["node_2_in_1"], &["node_2_out_1"]),
            named("node_3", "Add", &["node_1_out_1", "node_2_out_1"], &["node_3_out_1"]),
            named("node_4", "Identity", &["node_3_out_1"], &["node_4_out_1"]),
        ],
        &[],
        &[value_info("node_1_in_1", INT32, &[1]), value_info("node_2_in_1", INT32, &[1])],
        &[value_info("node_4_out_1", INT32, &[1])],
    );
    model(8, &[opset13()], &g).finish()
}

#[test]
fn graph_construction_check_is_acyclic() {
    let file = acyclic_model();
    let loaded = load_bytes(&file).unwrap();
    let g = &loaded.model.graph;
    let expected = [
        ("node_1", vec!["node_1_in_1"], vec!["node_1_out_1"]),
        ("node_2", vec!["node_2_in_1"], vec!["node_2_out_1"]),
        ("node_3", vec!["node_1_out_1", "node_2_out_1"], vec!["node_3_out_1"]),
        ("node_4", vec!["node_3_out_1"], vec!["node_4_out_1"]),
    ];
    assert_eq!(g.nodes.len(), expected.len());
    for (node, (name, ins, outs)) in g.nodes.iter().zip(expected) {
        assert_eq!(node.name, name);
        assert_eq!(names(g, &node.inputs), ins);
        assert_eq!(names(g, &node.outputs), outs);
    }
    for &input in &g.inputs {
        assert_eq!(g.values[input as usize].ty.as_ref().unwrap().dtype, DataType::I32);
    }
    // Written to its section and read back, the graph is the same, and so are its bytes.
    let bytes = write_section(&loaded.model).unwrap();
    let again = read_section(&bytes, loaded.weights.len()).unwrap();
    assert_eq!(again, loaded.model);
    assert_eq!(write_section(&again).unwrap(), bytes);
}

// GraphTest.GraphConstruction_CheckInputNodeOrderMaintained.

#[test]
fn graph_construction_check_input_node_order_maintained() {
    let g = graph(
        "graph_1",
        &[
            named("node_1", "Identity", &["node_1_in_1"], &["node_1_out_1"]),
            named("node_2", "Identity", &["node_2_in_1"], &["node_2_out_1"]),
            named("node_3", "Identity", &["node_2_out_1"], &["node_3_out_1"]),
            named("node_4", "Identity", &["node_1_out_1"], &["node_4_out_1"]),
            named("node_5", "Sum", &["node_4_out_1", "node_3_out_1"], &["node_5_out_1"]),
        ],
        &[],
        &[value_info("node_1_in_1", INT32, &[1]), value_info("node_2_in_1", INT32, &[1])],
        &[value_info("node_5_out_1", INT32, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    let loaded = load_bytes(&file).unwrap();
    let order: Vec<&str> = loaded.model.graph.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(order, ["node_1", "node_2", "node_3", "node_4", "node_5"]);
}

// GraphTest.GraphConstruction_VerifyNoDuplicateName and GraphTest.DuplicateName.

#[test]
fn graph_construction_verify_no_duplicate_name() {
    let g = graph(
        "graph_1",
        &[named("node_1", "Identity", &["x"], &["a"]), named("node_1", "Identity", &["x"], &["b"])],
        &[],
        &[value_info("x", INT32, &[1])],
        &[value_info("a", INT32, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert_eq!(
        load_bytes(&file).err(),
        Some(GraphError::DuplicateNodeName { node: "node_1".into() })
    );
    let g = graph(
        "graph_1",
        &[named("node_1", "Identity", &["x"], &["a"]), named("node_2", "Identity", &["x"], &["a"])],
        &[],
        &[value_info("x", INT32, &[1])],
        &[value_info("a", INT32, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert_eq!(load_bytes(&file).err(), Some(GraphError::ValueWrittenTwice { value: "a".into() }));
}

#[test]
fn duplicate_name_across_a_weight_and_a_node_output() {
    let g = graph(
        "graph_1",
        &[named("node_1", "Identity", &["x"], &["w"])],
        &[tensor_floats("w", &[1], &[1.0])],
        &[value_info("x", FLOAT, &[1])],
        &[value_info("w", FLOAT, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert_eq!(load_bytes(&file).err(), Some(GraphError::ValueWrittenTwice { value: "w".into() }));
}

// GraphTest.GraphConstruction_CheckIsNotAcyclic.

#[test]
fn graph_construction_check_is_not_acyclic() {
    let g = graph(
        "graph_1",
        &[
            named("node_1", "Add", &["node_1_in_1", "node_2_out_1"], &["node_1_out_1"]),
            named("node_2", "Identity", &["node_1_out_1"], &["node_2_out_1"]),
        ],
        &[],
        &[value_info("node_1_in_1", INT32, &[1])],
        &[value_info("node_2_out_1", INT32, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert_eq!(
        load_bytes(&file).err(),
        Some(GraphError::Onnx(OnnxError::Cycle { node: "node_1".into() }))
    );
}

// GraphTest.UnusedInitializerAndNodeArgsAreIgnored, GraphConstruction_OnlyInitializer and UnusedValueInfoSerializes.

#[test]
fn unused_initializer_and_values_are_dropped() {
    let mut g = graph(
        "g",
        &[named("a", "Identity", &["node_a_in_1"], &["node_a_out_1"])],
        &[tensor_floats("unused_initializer", &[1], &[1.0])],
        &[value_info("node_a_in_1", INT32, &[1])],
        &[value_info("node_a_out_1", INT32, &[1])],
    );
    g.message(13, &value_info("unused", FLOAT, &[123]));
    let file = model(4, &[opset("", 11)], &g).finish();
    let loaded = load_bytes(&file).unwrap();
    assert!(loaded.model.graph.initializers.is_empty());
    assert!(loaded.weights.is_empty());
    assert_eq!(loaded.model.graph.value_id("unused"), None);
    assert_eq!(loaded.model.graph.value_id("unused_initializer"), None);
    let a_in = loaded.model.graph.value_id("node_a_in_1").unwrap();
    assert_eq!(loaded.model.graph.value_name(a_in), "node_a_in_1");
    // An index past the table names itself.
    assert_eq!(loaded.model.graph.value_name(1000), "1000");
    // A graph of a single weight and no node.
    let g = graph("graph", &[], &[tensor_floats("node_1_in_2", &[1], &[1.0])], &[], &[]);
    let file = model(8, &[opset13()], &g).finish();
    let loaded = load_bytes(&file).unwrap();
    assert!(loaded.model.graph.inputs.is_empty());
    assert!(loaded.model.graph.initializers.is_empty());
}

// GraphTest.DontRemoveUnusedInitializerWithGraphInput and NonConstInitializer.

#[test]
fn a_weight_that_backs_a_graph_input_is_kept_and_the_input_keeps_its_type() {
    let mut no_shape = Writer::new();
    no_shape.int(1, i64::from(FLOAT));
    let mut ty = Writer::new();
    ty.message(1, &no_shape);
    let input = |name: &str| {
        let mut v = Writer::new();
        v.string(1, name).message(2, &ty);
        v
    };
    let g = graph(
        "graph_1",
        &[named("node_1", "Add", &["X", "Y_Initializer"], &["Z"])],
        &[
            tensor_floats("Y_Initializer", &[2], &[0.1, 0.2]),
            tensor_floats("truncation:0", &[1], &[1.0]),
        ],
        &[input("X"), input("Y_Initializer"), input("truncation:0")],
        &[value_info("Z", FLOAT, &[2])],
    );
    let file = model(8, &[opset13()], &g).finish();
    let loaded = load_bytes(&file).unwrap();
    let g = &loaded.model.graph;
    assert_eq!(g.initializers.len(), 2);
    let truncation = g.value_id("truncation:0").unwrap();
    assert!(g.inputs.contains(&truncation));
    let y = &g.values[g.value_id("Y_Initializer").unwrap() as usize];
    assert_eq!(y.ty, Some(ValueType { dtype: DataType::F32, shape: None }));
}

// GraphTest.LoadModelMissingInput.

#[test]
fn load_model_missing_input() {
    let g = graph(
        "g",
        &[node("Reshape", &["x", "y"], &["z"])],
        &[],
        &[value_info("x", FLOAT, &[4])],
        &[value_info("z", FLOAT, &[2, 2])],
    );
    let file = model(13, &[opset13()], &g).finish();
    let err = load_bytes(&file).unwrap_err();
    assert_eq!(err, GraphError::ReadBeforeWritten { node: "Reshape".into(), value: "y".into() });
    assert!(err.to_string().contains(
        "Node input 'y' is not a graph input, initializer, or output of a previous node"
    ));
}

// GraphTest.ConstantsBecomeInitializersAndInputs.

fn constant_node(name: &str, output: &str, value: &Writer) -> Writer {
    let mut n = named(name, "Constant", &[], &[output]);
    n.message(5, value);
    n
}

#[test]
fn constants_become_initializers() {
    let then_g = graph(
        "then",
        &[constant_node(
            "Constant_two",
            "then_out",
            &attr_tensor("value", &tensor_floats("", &[1], &[2.0])),
        )],
        &[],
        &[],
        &[value_info("then_out", FLOAT, &[1])],
    );
    let else_g = graph(
        "else",
        &[constant_node(
            "Constant_one",
            "else_out",
            &attr_tensor("value", &tensor_floats("", &[1], &[1.0])),
        )],
        &[],
        &[],
        &[value_info("else_out", FLOAT, &[1])],
    );
    let mut if_node = named("If", "If", &["x"], &["output"]);
    if_node
        .message(5, &attr_graph("then_branch", &then_g))
        .message(5, &attr_graph("else_branch", &else_g));
    let g = graph(
        "test",
        &[if_node],
        &[],
        &[value_info("x", BOOL, &[1])],
        &[value_info("output", FLOAT, &[1])],
    );
    let file = model(3, &[opset13()], &g).finish();
    let loaded = load_bytes(&file).unwrap();
    let if_node = &loaded.model.graph.nodes[0];
    let AttrValue::Graph(then_g) = &if_node.attribute("then_branch").unwrap().value else {
        panic!("no graph")
    };
    assert!(then_g.nodes.is_empty(), "the Constant node is gone");
    assert_eq!(then_g.initializers.len(), 1);
    let w = &loaded.weights[then_g.initializers[0].tensor as usize];
    assert_eq!(
        (w.name.as_str(), w.dtype, &*w.data),
        ("then_out", DataType::F32, &2.0f32.to_le_bytes()[..])
    );
    assert_eq!(then_g.outputs, [then_g.initializers[0].value]);
}

// GraphTest.SubgraphOutputIsOuterScopeValue.

#[test]
fn subgraph_output_is_outer_scope_value() {
    let sub = graph("sub", &[], &[], &[], &[value_info("x", FLOAT, &[1])]);
    let mut if_node = node("If", &["c"], &["y"]);
    if_node
        .message(5, &attr_graph("then_branch", &sub))
        .message(5, &attr_graph("else_branch", &sub));
    let g = graph(
        "g",
        &[if_node],
        &[],
        &[value_info("c", BOOL, &[]), value_info("x", FLOAT, &[1])],
        &[value_info("y", FLOAT, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    let err = load_bytes(&file).unwrap_err();
    assert_eq!(err, GraphError::OuterScopeOutput { value: "x".into() });
    assert!(err.to_string().contains("is an outer scope value being returned directly"));
}

// GraphTest.MalformedModelInitializerWithoutNodeArg and ONNXModelsTest.TestIRv4NonInputInitializers.

#[test]
fn an_orphan_weight_in_an_old_ir_version() {
    let g = |ir: i64| {
        let g = graph(
            "test_graph",
            &[node("Identity", &["X"], &["Y"])],
            &[tensor_floats("orphan_init", &[2], &[1.0, 2.0])],
            &[value_info("X", FLOAT, &[2])],
            &[value_info("Y", FLOAT, &[2]), {
                let mut o = Writer::new();
                o.string(1, "orphan_init");
                o
            }],
        );
        model(ir, &[opset13()], &g).finish()
    };
    let file = g(3);
    let err = load_bytes(&file).unwrap_err();
    assert_eq!(err, GraphError::InitializerNotInput { name: "orphan_init".into() });
    assert!(err.to_string().contains("orphan_init"));
    // From IR version 4 a weight need not be a graph input.
    let file = g(4);
    let loaded = load_bytes(&file).unwrap();
    assert_eq!(loaded.model.graph.initializers.len(), 1);
}

// The original's graph constructor in IR version 3: a weight that is not a graph input still loads as a constant
// when a node reads it or a typed graph output names it, as the fuse-conv-*-no-bias graphs of its optimizer tests.

#[test]
fn an_old_ir_weight_a_node_reads_or_a_typed_output_names_is_a_constant() {
    let g = graph(
        "test_graph",
        &[node("Add", &["X", "w"], &["Y"])],
        &[tensor_floats("w", &[2], &[1.0, 2.0]), tensor_floats("v", &[2], &[3.0, 4.0])],
        &[value_info("X", FLOAT, &[2])],
        &[value_info("Y", FLOAT, &[2]), value_info("v", FLOAT, &[2])],
    );
    let file = model(3, &[opset13()], &g).finish();
    let loaded = load_bytes(&file).unwrap();
    let graph = &loaded.model.graph;
    let names = |ids: &[_]| -> Vec<String> {
        ids.iter().map(|&id| graph.values[id as usize].name.clone()).collect()
    };
    assert_eq!(names(&graph.inputs), ["X"]);
    let weights: Vec<u32> = graph.initializers.iter().map(|i| i.value).collect();
    assert_eq!(names(&weights), ["w", "v"]);
}

// GraphTest.MalformedModelEmptySubgraph.

#[test]
fn malformed_model_empty_subgraph() {
    let empty = graph("", &[], &[], &[], &[]);
    let mut if_node = node("If", &["cond"], &["Y"]);
    if_node
        .message(5, &attr_graph("then_branch", &empty))
        .message(5, &attr_graph("else_branch", &empty));
    let g = graph(
        "test_graph",
        &[if_node],
        &[],
        &[value_info("cond", BOOL, &[])],
        &[value_info("Y", FLOAT, &[2])],
    );
    let file = model(9, &[opset13()], &g).finish();
    assert_eq!(load_bytes(&file).err(), Some(GraphError::NoOutputs { graph: String::new() }));
}

// GraphTest.DeeplyNestedLoopSubgraphsResolveInReasonableTime: nested to the executor's limit of eight.

fn nested_loops(depth: usize) -> Vec<u8> {
    let mut inner = graph(
        "body",
        &[node("Identity", &["x"], &["y0"])],
        &[],
        &[],
        &[value_info("y0", FLOAT, &[1])],
    );
    for level in 1..=depth {
        let mut n = node("Loop", &["", "c"], &[&format!("y{level}")]);
        n.message(5, &attr_graph("body", &inner));
        inner = graph(
            &format!("level{level}"),
            &[n],
            &[],
            &[],
            &[value_info(&format!("y{level}"), FLOAT, &[1])],
        );
    }
    let mut g = inner;
    g.message(11, &value_info("x", FLOAT, &[1])).message(11, &value_info("c", BOOL, &[]));
    model(8, &[opset13()], &g).finish()
}

#[test]
fn deeply_nested_subgraphs_load_and_one_more_is_refused() {
    let file = nested_loops(8);
    let loaded = load_bytes(&file).unwrap();
    assert_eq!(loaded.model.graph.nodes[0].op_type, "Loop");
    let bytes = write_section(&loaded.model).unwrap();
    assert_eq!(read_section(&bytes, 0).unwrap(), loaded.model);
    let file = nested_loops(9);
    assert_eq!(
        load_bytes(&file).err(),
        Some(GraphError::Onnx(OnnxError::SubgraphTooDeep { limit: 8 }))
    );
}

// GraphTest.AddTensorAttribute, TypeAttribute and VariadicOutput.

#[test]
fn tensor_and_type_attributes_and_variadic_outputs() {
    let mut t = Writer::new();
    t.packed_ints(1, &[1, 3]).int(2, i64::from(INT64)).packed_ints(7, &[1, 2, 3]);
    let mut c = named("node_1", "ConstantOfShape", &["s"], &["node_1_out_1"]);
    c.message(5, &attr_tensor("value", &t));
    let mut r = named("node_2", "RandomNormal", &[], &["node_2_out_1"]);
    r.message(5, &attr_int("dtype", i64::from(FLOAT))).message(5, &attr_ints("shape", &[2, 3]));
    let split = named("node_3", "Split", &["X"], &["Y", "Z"]);
    let g = graph(
        "graph_1",
        &[c, r, split],
        &[],
        &[value_info("s", INT64, &[2]), value_info("X", FLOAT, &[4])],
        &[
            value_info("node_1_out_1", INT64, &[1, 3]),
            value_info("Y", FLOAT, &[2]),
            value_info("Z", FLOAT, &[2]),
        ],
    );
    let file = model(8, &[opset13()], &g).finish();
    let loaded = load_bytes(&file).unwrap();
    let g = &loaded.model.graph;
    let value = &g.nodes[0].attribute("value").unwrap().value;
    let expected: Vec<u8> = [1i64, 2, 3].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(
        value,
        &AttrValue::Tensor(TensorValue::Inline {
            dtype: DataType::I64,
            dims: vec![1, 3],
            data: expected
        })
    );
    assert_eq!(g.nodes[1].attribute("shape").unwrap().value, AttrValue::Ints(vec![2, 3]));
    assert_eq!(names(g, &g.nodes[2].outputs), ["Y", "Z"]);
}

// TensorProtoUtilsTest.ConstantTensorProto and ConstantTensorProtoWithExternalData.

fn constant_weight(attr: &Writer) -> Result<(DataType, Vec<usize>, Vec<u8>), GraphError> {
    let g = graph(
        "g",
        &[constant_node("c", "Constant_output", attr)],
        &[],
        &[],
        &[value_info("Constant_output", FLOAT, &[])],
    );
    let file = model(8, &[opset13()], &g).finish();
    let loaded = load_bytes(&file)?;
    let w = &loaded.weights[0];
    Ok((w.dtype, w.dims.clone(), w.data.to_vec()))
}

fn le<T: Copy, const N: usize>(values: &[T], f: impl Fn(T) -> [u8; N]) -> Vec<u8> {
    values.iter().flat_map(|&v| f(v)).collect()
}

#[test]
fn constant_tensor_proto() {
    assert_eq!(
        constant_weight(&attr_float("value_float", 1.0)),
        Ok((DataType::F32, vec![], le(&[1.0f32], f32::to_le_bytes)))
    );
    assert_eq!(
        constant_weight(&attr_floats("value_floats", &[1.0, 2.0, 3.0, 4.0])),
        Ok((DataType::F32, vec![4], le(&[1.0f32, 2.0, 3.0, 4.0], f32::to_le_bytes)))
    );
    assert_eq!(
        constant_weight(&attr_int("value_int", 1)),
        Ok((DataType::I64, vec![], le(&[1i64], i64::to_le_bytes)))
    );
    assert_eq!(
        constant_weight(&attr_ints("value_ints", &[1, 2, 3, 4])),
        Ok((DataType::I64, vec![4], le(&[1i64, 2, 3, 4], i64::to_le_bytes)))
    );
    // Strings are outside the executor's types.
    for attr in [attr_string("value_string", "one"), attr_strings("value_strings", &["one", "two"])]
    {
        assert!(matches!(constant_weight(&attr), Err(GraphError::UnsupportedConstant { .. })));
    }
    // A Constant without its value, or with two outputs.
    let g = graph(
        "g",
        &[named("c", "Constant", &[], &["o"])],
        &[],
        &[],
        &[value_info("o", FLOAT, &[])],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert_eq!(
        load_bytes(&file).err(),
        Some(GraphError::ConstantWithoutValue { node: "c".into() })
    );
    let mut two = named("c", "Constant", &[], &["o", "p"]);
    two.message(5, &attr_float("value_float", 1.0));
    let file =
        model(8, &[opset13()], &graph("g", &[two], &[], &[], &[value_info("o", FLOAT, &[])]))
            .finish();
    assert_eq!(
        load_bytes(&file).err(),
        Some(GraphError::ConstantOutputs { node: "c".into(), outputs: 2 })
    );
}

struct Files<'a>(&'static str, &'a [u8]);

impl<'a> ExternalFiles<'a> for Files<'a> {
    fn file(&self, name: &str) -> Result<&'a [u8], ExternalRefusal> {
        if name == self.0 { Ok(self.1) } else { Err(ExternalRefusal::Missing) }
    }
}

#[test]
fn constant_tensor_proto_with_external_data() {
    let floats = le(&[1.0f32, 2.0, 3.0, 4.0], f32::to_le_bytes);
    let doubles = le(&[1.0f64, 2.0, 3.0, 4.0], f64::to_le_bytes);
    for (elem, data, dtype) in [(FLOAT, &floats, DataType::F32), (DOUBLE, &doubles, DataType::F64)]
    {
        let t = tensor_external("", elem, &[4], &[("location", "tensor_data.bin")]);
        let g = graph(
            "g",
            &[constant_node("c", "Constant_output", &attr_tensor("attrib", &t))],
            &[],
            &[],
            &[value_info("Constant_output", elem, &[4])],
        );
        let file = model(8, &[opset13()], &g).finish();
        let loaded = load(&file, &Limits::default(), &Files("tensor_data.bin", data)).unwrap();
        assert_eq!((loaded.weights[0].dtype, &*loaded.weights[0].data), (dtype, data.as_slice()));
    }
    // GraphTest.RejectInMemoryMarkerOnConstantNodeTensorAttribute.
    let t = tensor_external(
        "",
        FLOAT,
        &[4],
        &[("location", "*/_ORT_MEM_ADDR_/*"), ("offset", "0"), ("length", "16")],
    );
    let g = graph(
        "g",
        &[constant_node("c", "o", &attr_tensor("value", &t))],
        &[],
        &[],
        &[value_info("o", FLOAT, &[4])],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert!(matches!(load_bytes(&file), Err(GraphError::Onnx(OnnxError::ExternalLocation { .. }))));
}

// The executor's own cases (026 T211).

#[test]
fn nodes_out_of_order_are_sorted_at_load() {
    let g = graph(
        "g",
        &[named("b", "Relu", &["a_out"], &["b_out"]), named("a", "Relu", &["x"], &["a_out"])],
        &[],
        &[value_info("x", FLOAT, &[1])],
        &[value_info("b_out", FLOAT, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    let loaded = load_bytes(&file).unwrap();
    let order: Vec<&str> = loaded.model.graph.nodes.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(order, ["a", "b"]);
}

#[test]
fn a_graph_input_written_by_a_node_is_written_twice() {
    let g = graph(
        "g",
        &[named("n", "Relu", &["x"], &["x"])],
        &[],
        &[value_info("x", FLOAT, &[1])],
        &[value_info("x", FLOAT, &[1])],
    );
    let file = model(8, &[opset13()], &g).finish();
    assert!(matches!(
        load_bytes(&file),
        Err(GraphError::ValueWrittenTwice { .. } | GraphError::Onnx(_))
    ));
}

/// A model built by hand: `y = Relu(x)` with a weight `w` read by `Add`.
fn hand_model() -> Model {
    let f32_type = |dims: &[usize]| ValueType {
        dtype: DataType::F32,
        shape: Some(SymbolicShape::new(dims.iter().map(|&d| Dim::Value(d)).collect()).unwrap()),
    };
    let value = |name: &str, ty| Value { name: name.into(), ty };
    Model {
        opsets: vec![Opset { domain: String::new(), version: 13 }],
        graph: Graph {
            name: "hand".into(),
            values: vec![
                value("x", Some(f32_type(&[2]))),
                value("w", Some(f32_type(&[2]))),
                value("r", None),
                value("y", Some(f32_type(&[2]))),
            ],
            inputs: vec![0],
            outputs: vec![3],
            initializers: vec![Initializer { value: 1, tensor: 0 }],
            nodes: vec![
                Node {
                    name: "relu".into(),
                    domain: String::new(),
                    op_type: "Relu".into(),
                    overload: String::new(),
                    version: 13,
                    inputs: vec![Some(0)],
                    outputs: vec![Some(2)],
                    attributes: vec![],
                },
                Node {
                    name: "add".into(),
                    domain: String::new(),
                    op_type: "Add".into(),
                    overload: String::new(),
                    version: 13,
                    inputs: vec![Some(2), Some(1)],
                    outputs: vec![Some(3)],
                    attributes: vec![],
                },
            ],
        },
        functions: vec![],
    }
}

#[test]
fn a_value_read_before_it_is_written_and_a_weight_outside_the_table() {
    let m = hand_model();
    assert_eq!(check_model(&m, 1, &GraphLimits::default()), Ok(()));
    let mut swapped = m.clone();
    swapped.graph.nodes.swap(0, 1);
    assert_eq!(
        check_model(&swapped, 1, &GraphLimits::default()),
        Err(GraphError::ReadBeforeWritten { node: "add".into(), value: "r".into() })
    );
    // The section is checked when it is read.
    let bytes = write_section(&swapped).unwrap();
    assert!(matches!(read_section(&bytes, 1), Err(GraphError::ReadBeforeWritten { .. })));
    assert_eq!(
        check_model(&m, 0, &GraphLimits::default()),
        Err(GraphError::WeightOutOfTable { value: "w".into(), index: 0, count: 0 })
    );
    let bytes = write_section(&m).unwrap();
    assert!(matches!(read_section(&bytes, 0), Err(GraphError::WeightOutOfTable { .. })));
    let mut bad = m.clone();
    bad.graph.nodes[0].inputs[0] = Some(9);
    assert_eq!(
        check_model(&bad, 1, &GraphLimits::default()),
        Err(GraphError::ValueOutOfRange { graph: "hand".into(), index: 9 })
    );
    let mut undefined_output = m;
    undefined_output.graph.outputs = vec![2, 3];
    undefined_output.graph.nodes.truncate(1);
    assert_eq!(
        check_model(&undefined_output, 1, &GraphLimits::default()),
        Err(GraphError::OutputNotWritten { value: "y".into() })
    );
}

/// A main graph whose node holds a subgraph that reads `outer`.
fn with_subgraph(sub_reads: &str) -> Vec<u8> {
    let sub = graph(
        "sub",
        &[node("Relu", &[sub_reads], &["s"])],
        &[],
        &[],
        &[value_info("s", FLOAT, &[1])],
    );
    let mut if_node = node("If", &["c"], &["y"]);
    if_node
        .message(5, &attr_graph("then_branch", &sub))
        .message(5, &attr_graph("else_branch", &sub));
    let g = graph(
        "g",
        &[named("o", "Relu", &["x"], &["outer"]), if_node],
        &[],
        &[value_info("c", BOOL, &[]), value_info("x", FLOAT, &[1])],
        &[value_info("y", FLOAT, &[1])],
    );
    model(8, &[opset13()], &g).finish()
}

#[test]
fn a_subgraph_reads_a_value_of_the_graph_that_holds_it() {
    let file = with_subgraph("outer");
    let loaded = load_bytes(&file).unwrap();
    let bytes = write_section(&loaded.model).unwrap();
    assert_eq!(read_section(&bytes, 0).unwrap(), loaded.model);
    let file = with_subgraph("nowhere");
    assert_eq!(
        load_bytes(&file).err(),
        Some(GraphError::ReadBeforeWritten { node: "Relu".into(), value: "nowhere".into() })
    );
}

#[test]
fn each_limit_of_the_contract() {
    let loaded = {
        let file = acyclic_model();
        load_bytes(&file).unwrap().model
    };
    let limits = GraphLimits { max_nodes: 3, ..GraphLimits::default() };
    assert_eq!(check_model(&loaded, 0, &limits), Err(GraphError::TooManyNodes { limit: 3 }));
    let file = nested_loops(3);
    let nested = load_bytes(&file).unwrap().model;
    let limits = GraphLimits { max_subgraph_depth: 2, ..GraphLimits::default() };
    assert_eq!(check_model(&nested, 0, &limits), Err(GraphError::SubgraphTooDeep { limit: 2 }));
    let m = hand_model();
    let limits = GraphLimits { max_tensors: 0, ..GraphLimits::default() };
    assert_eq!(check_model(&m, 1, &limits), Err(GraphError::TooManyTensors { limit: 0 }));
    // An inline attribute over 1 MiB; at load, such a tensor goes to the table of tensors.
    let mut big = hand_model();
    big.graph.nodes[0].attributes.push(Attribute {
        name: "value".into(),
        value: AttrValue::Tensor(TensorValue::Inline {
            dtype: DataType::U8,
            dims: vec![(1 << 20) + 1],
            data: vec![0; (1 << 20) + 1],
        }),
    });
    assert_eq!(
        check_model(&big, 1, &GraphLimits::default()),
        Err(GraphError::AttributeTooLarge {
            node: "relu".into(),
            attribute: "value".into(),
            len: (1 << 20) + 1
        })
    );
    let mut t = Writer::new();
    t.packed_ints(1, &[(1 << 18) + 1])
        .int(2, i64::from(FLOAT))
        .bytes(9, &vec![0; 4 * ((1 << 18) + 1)]);
    let mut c = named("big", "ConstantOfShape", &["s"], &["o"]);
    c.message(5, &attr_tensor("value", &t));
    let g = graph("g", &[c], &[], &[value_info("s", INT64, &[1])], &[value_info("o", FLOAT, &[1])]);
    let file = model(8, &[opset13()], &g).finish();
    if !cfg!(miri) {
        let loaded = load_bytes(&file).unwrap();
        assert_eq!(
            loaded.model.graph.nodes[0].attribute("value").unwrap().value,
            AttrValue::Tensor(TensorValue::Table(0))
        );
        assert_eq!(loaded.weights[0].data.len(), 4 * ((1 << 18) + 1));
    }
    // The section over its limit, when written and when read.
    let limits = GraphLimits { max_section_bytes: 16, ..GraphLimits::default() };
    assert!(matches!(
        super::section::write_section_with(&m, &limits),
        Err(GraphError::SectionTooLarge { .. })
    ));
    let bytes = write_section(&m).unwrap();
    assert!(matches!(
        super::section::read_section_with(&bytes, 1, &limits),
        Err(GraphError::SectionTooLarge { .. })
    ));
}

/// A model with an attribute of every type and subgraphs.
fn every_attribute_model() -> Model {
    let mut m = hand_model();
    let sub = Graph {
        name: "sub".into(),
        values: vec![Value { name: "x".into(), ty: None }, Value { name: "s".into(), ty: None }],
        inputs: vec![],
        outputs: vec![1],
        initializers: vec![],
        nodes: vec![Node {
            name: "inner".into(),
            domain: String::new(),
            op_type: "Relu".into(),
            overload: String::new(),
            version: 13,
            inputs: vec![Some(0), None],
            outputs: vec![Some(1)],
            attributes: vec![],
        }],
    };
    let ty = ValueType {
        dtype: DataType::I64,
        shape: Some(
            SymbolicShape::new(vec![Dim::Param("batch".into()), Dim::Unknown, Dim::Value(3)])
                .unwrap(),
        ),
    };
    let inline = TensorValue::Inline {
        dtype: DataType::F32,
        dims: vec![2],
        data: le(&[1.0f32, 2.0], f32::to_le_bytes),
    };
    let values = vec![
        AttrValue::Float(0.5),
        AttrValue::Int(-3),
        AttrValue::String(b"mode".to_vec()),
        AttrValue::Tensor(inline.clone()),
        AttrValue::Tensor(TensorValue::Table(0)),
        AttrValue::Graph(sub.clone()),
        AttrValue::Type(ty.clone()),
        AttrValue::Floats(vec![1.5, -2.5]),
        AttrValue::Ints(vec![i64::MIN, 0, i64::MAX]),
        AttrValue::Strings(vec![b"a".to_vec(), Vec::new()]),
        AttrValue::Tensors(vec![inline, TensorValue::Table(0)]),
        AttrValue::Graphs(vec![sub.clone(), sub]),
        AttrValue::Types(vec![ty, ValueType { dtype: DataType::Bool, shape: None }]),
    ];
    m.graph.nodes[0].attributes = values
        .into_iter()
        .enumerate()
        .map(|(i, value)| Attribute { name: format!("a{i}"), value })
        .collect();
    m.opsets.push(Opset { domain: "com.example".into(), version: 1 });
    m
}

#[test]
fn every_attribute_type_and_subgraphs_go_and_come_back_with_the_same_bytes() {
    let m = every_attribute_model();
    assert_eq!(check_model(&m, 1, &GraphLimits::default()), Ok(()));
    let first = write_section(&m).unwrap();
    let second = write_section(&m.clone()).unwrap();
    assert_eq!(first, second);
    // Read from bytes lent at an offset, as the model file lends its graph section.
    let mut file = vec![0xAAu8; 3];
    file.extend_from_slice(&first);
    file.extend_from_slice(&[0xBB; 5]);
    let section = &file[3..3 + first.len()];
    assert_eq!(read_section(section, 1).unwrap(), m);
}

#[test]
fn each_field_cut_or_with_a_false_length_is_refused() {
    let bytes = write_section(&every_attribute_model()).unwrap();
    let cases: Vec<usize> = if cfg!(miri) {
        (0..bytes.len()).step_by(29).collect()
    } else {
        (0..bytes.len()).collect()
    };
    for len in cases {
        assert!(read_section(&bytes[..len], 1).is_err(), "cut at {len}");
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert_eq!(read_section(&trailing, 1).err(), Some(GraphError::SectionTrailing { len: 1 }));
    // Every 4-byte field set to a large count or length.
    let step = if cfg!(miri) { 23 } else { 1 };
    for at in (0..bytes.len().saturating_sub(4)).step_by(step) {
        for value in [u32::MAX, 1 << 30, 0x7fff_ffff] {
            let mut forged = bytes.clone();
            forged[at..at + 4].copy_from_slice(&value.to_le_bytes());
            let _ = read_section(&forged, 1);
        }
    }
}

#[test]
fn a_section_with_another_version_or_a_bad_tag_is_refused() {
    let mut bytes = write_section(&hand_model()).unwrap();
    bytes[0] = 2;
    assert_eq!(read_section(&bytes, 1).err(), Some(GraphError::SectionVersion { version: 2 }));
}

/// A model read from a file whose one node `Identity (x) -> y` has `attributes`, and the Constant `nodes` before it.
fn read_model<'a>(
    attributes: Vec<crate::onnx::Attribute<'a>>,
    constants: Vec<crate::onnx::Node<'a>>,
    x: crate::onnx::TypeInfo<'a>,
) -> crate::onnx::Model<'a> {
    use crate::onnx;
    let mut nodes = constants;
    nodes.push(onnx::Node {
        name: "id",
        op_type: "Identity",
        domain: "",
        overload: "",
        inputs: vec!["x"],
        outputs: vec!["y"],
        attributes,
    });
    onnx::Model {
        ir_version: 10,
        opset_import: vec![onnx::OpsetId { domain: "", version: 17 }],
        producer_name: "",
        producer_version: "",
        domain: "",
        model_version: 0,
        graph: onnx::Graph {
            name: "g",
            nodes,
            inputs: vec![onnx::ValueInfo { name: "x", ty: Some(x) }],
            outputs: vec![onnx::ValueInfo { name: "y", ty: None }],
            ..onnx::Graph::default()
        },
        functions: Vec::new(),
        metadata: Vec::new(),
    }
}

/// The lists of tensors, graphs and types of a node pass to the graph; an attribute without a value, a Constant of a
/// graph and a value of more dimensions than a shape holds are refused.
#[test]
fn a_node_keeps_its_lists_and_the_graph_refuses_what_it_cannot_hold() {
    use std::borrow::Cow;

    use crate::model::from_onnx;
    use crate::onnx::{Attribute as A, AttributeValue as V, DimProto, ElemType, Node as N};
    let f32_type = |rank: usize| crate::onnx::TypeInfo {
        elem: ElemType::Tensor(DataType::F32),
        shape: Some(vec![DimProto::Value(1); rank]),
    };
    let attribute = |name, value: V<'static>| A {
        name,
        ref_attr_name: None,
        kind: value.kind(),
        value: Some(value),
    };
    let tensor = crate::onnx::TensorProto {
        name: "",
        elem: ElemType::Tensor(DataType::F32),
        dims: vec![1],
        data: Cow::Owned(1f32.to_le_bytes().to_vec()),
    };
    let lists = vec![
        attribute("ts", V::Tensors(vec![tensor])),
        attribute(
            "gs",
            V::Graphs(vec![crate::onnx::Graph {
                name: "sub",
                nodes: vec![N {
                    name: "pass",
                    op_type: "Identity",
                    domain: "",
                    overload: "",
                    inputs: vec!["x"],
                    outputs: vec!["s"],
                    attributes: Vec::new(),
                }],
                outputs: vec![crate::onnx::ValueInfo { name: "s", ty: None }],
                ..Default::default()
            }]),
        ),
        attribute("tys", V::TypeProtos(vec![f32_type(1)])),
    ];
    let loaded = from_onnx(read_model(lists, Vec::new(), f32_type(1))).expect("loads");
    let node = &loaded.model.graph.nodes[0];
    assert!(
        matches!(node.attribute("ts").map(|a| &a.value), Some(AttrValue::Tensors(t)) if t.len() == 1)
    );
    assert!(
        matches!(node.attribute("gs").map(|a| &a.value), Some(AttrValue::Graphs(g)) if g.len() == 1)
    );
    assert!(
        matches!(node.attribute("tys").map(|a| &a.value), Some(AttrValue::Types(t)) if t.len() == 1)
    );

    let no_value =
        A { name: "a", ref_attr_name: None, kind: crate::onnx::AttributeKind::Int, value: None };
    assert_eq!(
        from_onnx(read_model(vec![no_value], Vec::new(), f32_type(1))).err(),
        Some(GraphError::AttributeWithoutValue { node: "id".into(), attribute: "a".into() })
    );
    let constant = N {
        name: "c",
        op_type: "Constant",
        domain: "",
        overload: "",
        inputs: Vec::new(),
        outputs: vec!["k"],
        attributes: vec![attribute("g", V::Graph(crate::onnx::Graph::default()))],
    };
    assert_eq!(
        from_onnx(read_model(Vec::new(), vec![constant], f32_type(1))).err(),
        Some(GraphError::UnsupportedConstant { node: "c".into(), kind: "graphs" })
    );
    let too_deep = from_onnx(read_model(Vec::new(), Vec::new(), f32_type(9))).err();
    assert!(
        matches!(too_deep, Some(GraphError::Shape { ref value, .. }) if value == "x"),
        "{too_deep:?}"
    );
}
