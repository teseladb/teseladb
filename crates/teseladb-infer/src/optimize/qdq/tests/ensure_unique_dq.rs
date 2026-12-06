// Origin: c891fc166580edfd484ef5eae70716b1a3f5cfa0ec9e0ffdb8f797bf16cd7bf4
//! The original's tests of `EnsureUniqueDQForNodeUnit`.

use super::{
    CONTRIB, Options, QdqBuilder, STANDARD, count, count_in, graph_file, level1, load_graph,
    load_graph_without_unused_opsets, run,
};
use crate::model::{AttrValue, Graph, Node, Value};
use crate::optimize::node_unit::DQ_OP_NAME;
use crate::optimize::qdq::EnsureUniqueDqForNodeUnit;
use crate::optimize::tests::ty;
use crate::tensor::DataType;

#[derive(Clone, Copy)]
struct GraphConfig {
    num_explicit_consumer_nodes: usize,
    num_inputs_per_explicit_consumer_node: usize,
    has_graph_output: bool,
    has_subgraph_consumer: bool,
}

/// A branch of the If node: an Identity of the DQ output, read from the graph around it.
fn if_branch(dq_output: &str, condition: bool, opset: i64) -> Graph {
    let output = if condition { "output_then" } else { "output_else" };
    let values = vec![
        Value { name: dq_output.to_string(), ty: None },
        Value { name: output.to_string(), ty: Some(ty(DataType::F32, &[1, 2, 4])) },
    ];
    Graph {
        name: output.to_string(),
        values,
        outputs: vec![1],
        nodes: vec![Node {
            name: "identity".to_string(),
            domain: String::new(),
            op_type: "Identity".to_string(),
            overload: String::new(),
            version: opset,
            inputs: vec![Some(0)],
            outputs: vec![Some(1)],
            attributes: Vec::new(),
        }],
        ..Graph::default()
    }
}

/// A DQ node whose output Concat nodes read, as the original's `GetGraphBuilder`.
fn graph(config: GraphConfig, dtype: DataType, contrib: bool, opset: i64) -> QdqBuilder {
    let mut t = QdqBuilder::new(opset, contrib);
    let dq_input = t.input(dtype, &[1, 2, 4]);
    let dq_output = if config.has_graph_output { t.output() } else { t.intermediate() };
    t.dq(&dq_input, 0.5, Some((dtype, 0.0)), &dq_output);
    for _ in 0..config.num_explicit_consumer_nodes {
        let out = t.output();
        let inputs = vec![dq_output.as_str(); config.num_inputs_per_explicit_consumer_node];
        let concat = t.node("Concat", &inputs, &[&out]);
        t.attribute(concat, "axis", AttrValue::Int(-1));
    }
    if config.has_subgraph_consumer {
        let cond = t.input(DataType::Bool, &[1]);
        let out = t.output();
        let node = t.node("If", &[&cond], &[&out]);
        t.attribute(node, "then_branch", AttrValue::Graph(if_branch(&dq_output, true, opset)));
        t.attribute(node, "else_branch", AttrValue::Graph(if_branch(&dq_output, false, opset)));
    }
    t
}

fn run_test(config: GraphConfig, expected_dq_count: usize) {
    for (contrib, sixteen) in [(false, false), (false, true), (true, false), (true, true)] {
        let opset = if sixteen { 21 } else { 12 };
        let dtype = if sixteen { DataType::U16 } else { DataType::U8 };
        let domain = if contrib { CONTRIB } else { STANDARD };

        // The transformer alone.
        let (mut g, mut w) = graph(config, dtype, contrib, opset).build();
        run(&[&EnsureUniqueDqForNodeUnit], &mut g, &mut w);
        assert_eq!(
            count_in(&g, domain, DQ_OP_NAME),
            expected_dq_count,
            "alone, {contrib} {sixteen}"
        );

        // With the transformers of level 1.
        let (mut g, mut w) = graph(config, dtype, contrib, opset).build();
        level1(&mut g, &mut w, Options::default(), &[]);
        assert_eq!(
            count_in(&g, domain, DQ_OP_NAME),
            expected_dq_count,
            "level 1, {contrib} {sixteen}"
        );
    }
}

const fn config(
    consumers: usize,
    inputs: usize,
    has_graph_output: bool,
    has_subgraph_consumer: bool,
) -> GraphConfig {
    GraphConfig {
        num_explicit_consumer_nodes: consumers,
        num_inputs_per_explicit_consumer_node: inputs,
        has_graph_output,
        has_subgraph_consumer,
    }
}

#[test]
fn dq_shared_among_nodes() {
    // One for each consumer node, the first one the original.
    run_test(config(3, 1, false, false), 3);
}

#[test]
fn dq_shared_among_nodes_with_graph_output() {
    // The original kept, and one for each consumer node.
    run_test(config(3, 1, true, false), 4);
}

#[test]
fn dq_shared_among_nodes_with_subgraph_consumer() {
    run_test(config(3, 1, false, true), 4);
}

#[test]
fn dq_shared_among_nodes_with_subgraph_consumer_and_graph_output() {
    run_test(config(3, 1, true, true), 4);
}

#[test]
fn dq_shared_among_node_inputs() {
    // One for each input of each consumer node, the first one the original.
    run_test(config(2, 5, false, false), 10);
}

#[test]
fn dq_shared_among_node_inputs_with_graph_output() {
    run_test(config(2, 5, true, false), 11);
}

#[test]
fn dq_shared_among_node_inputs_with_subgraph_consumer() {
    run_test(config(2, 5, false, true), 11);
}

#[test]
fn dq_shared_among_node_inputs_with_subgraph_consumer_and_graph_output() {
    run_test(config(2, 5, true, true), 11);
}

/// The DQ nodes of a graph file before and after the unique DQ nodes the session ensures and its level 1.
/// The first file imports opsets of domains out of the port that no node uses.
fn dq_nodes_before_and_after(bytes: &'static [u8], unused_opsets: bool) -> (usize, Graph) {
    let (mut g, mut w) =
        if unused_opsets { load_graph_without_unused_opsets(bytes) } else { load_graph(bytes) };
    let before = count(&g, DQ_OP_NAME);
    run(&[&EnsureUniqueDqForNodeUnit], &mut g, &mut w);
    level1(&mut g, &mut w, Options::default(), &[]);
    (before, g)
}

#[test]
fn qdq_with_multi_consumer_dq_nodes() {
    let (before, g) =
        dq_nodes_before_and_after(graph_file!("qdq_with_multi_consumer_dq_nodes"), true);
    // Three DQ nodes have two consumers (an earlier Conv and a later Add), and the last one also gives a graph
    // output: three new DQ nodes for the consumers inside and one for the graph output.
    assert_eq!(before + 4, count(&g, DQ_OP_NAME));
}

#[test]
fn qdq_with_multi_consumer_dq_nodes_preserving_attributes() {
    let (before, g) =
        dq_nodes_before_and_after(graph_file!("qdq_with_multi_consumer_q_dq_axis"), false);
    assert_eq!(before + 8, count(&g, DQ_OP_NAME));
    // These four DQ nodes and their copies keep their axis 0.
    let prefixes = [
        "Convolution28_Output_0/fusedmuladd_B/DequantizeLinear",
        "Parameter5/DequantizeLinear",
        "Convolution110_Output_0/fusedmuladd_B/DequantizeLinear",
        "Parameter87/DequantizeLinear",
    ];
    let mut checked = 0;
    for node in g.nodes.iter().filter(|n| n.op_type == DQ_OP_NAME) {
        if prefixes.iter().any(|p| node.name.starts_with(p)) {
            let axis = node.attribute("axis").expect("the DQ node keeps its axis");
            assert_eq!(axis.as_int(), Some(0), "{}", node.name);
            checked += 1;
        }
    }
    assert!(checked >= prefixes.len(), "{checked} DQ nodes of those names");
}
