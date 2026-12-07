// Origin: f70ab4d38e9b270b2f8d567c20d0904ff74126a08a5f3faf7c0c0560e861e1eb
// Origin: 04f2f1fba5602159a6d701fd225dc56c2bc8b3ea8203dde77666f9d2859dac33
// Origin: b519c209a9db55e8d42c573ff789c411d3d7e83ed73a5457cc05fa2644ec84ba
//! The base of the graph optimizers (026 T281, FR-126): the original's tests of the graph editing helpers and of the
//! rule-based transformer, and the cases of the selectors, the actions and the node units the original's optimizers
//! build on. Every edited graph still passes the check of structure of the load.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use super::OptimizeError;
use super::graph_edit::{Editor, is_scalar, since_version};
use super::node_unit::{NodeGroup, NodeUnit, NodeUnitType, is_qdq_pair_supported};
use super::rule::{
    GraphTransformer, RewriteRule, RuleBasedTransformer, RuleEffect, apply_transformer,
    apply_transformers,
};
use super::selector_action::{
    ArgType, Merge, MergeIntoTargetFixed, NodeLocation, NodeSelector, NodeType, NodesToOptimize,
    RemoveNodes, Replace, ReplaceWithNewFixed, SelectorActionRegistry, SelectorActionTransformer,
    move_all, move_and_append, move_to_slot,
};
use crate::model::check::{GraphLimits, check_model};
use crate::model::{
    AttrValue, Attribute, Graph, Initializer, Model, Node, Value, ValueType, Weight,
};
use crate::tensor::{DataType, Dim, SymbolicShape};

mod selector_moves;

/// Builds a graph by hand, as the original's tests build theirs with `Graph::AddNode`.
#[derive(Default)]
pub(crate) struct Builder {
    pub(crate) graph: Graph,
    pub(crate) weights: Vec<Weight<'static>>,
}

pub(crate) fn ty(dtype: DataType, dims: &[usize]) -> ValueType {
    let dims = dims.iter().map(|&d| Dim::Value(d)).collect();
    ValueType { dtype, shape: Some(SymbolicShape::new(dims).expect("a shape")) }
}

impl Builder {
    pub(crate) fn named(name: &str) -> Builder {
        Builder { graph: Graph { name: name.to_string(), ..Graph::default() }, weights: Vec::new() }
    }

    pub(crate) fn value(&mut self, name: &str) -> u32 {
        if let Some(id) = self.graph.value_id(name) {
            return id;
        }
        self.graph.values.push(Value { name: name.to_string(), ty: None });
        u32::try_from(self.graph.values.len() - 1).expect("an index")
    }

    pub(crate) fn typed(&mut self, name: &str, t: ValueType) -> u32 {
        let id = self.value(name);
        self.graph.values[id as usize].ty = Some(t);
        id
    }

    pub(crate) fn input(&mut self, name: &str, t: ValueType) -> u32 {
        let id = self.typed(name, t);
        self.graph.inputs.push(id);
        id
    }

    pub(crate) fn output(&mut self, name: &str) {
        let id = self.value(name);
        self.graph.outputs.push(id);
    }

    pub(crate) fn weight(
        &mut self,
        name: &str,
        dtype: DataType,
        dims: &[usize],
        data: Vec<u8>,
    ) -> u32 {
        let id = self.typed(name, ty(dtype, dims));
        let tensor = u32::try_from(self.weights.len()).expect("an index");
        self.weights.push(Weight {
            name: name.to_string(),
            dtype,
            dims: dims.to_vec(),
            data: Cow::Owned(data),
        });
        self.graph.initializers.push(Initializer { value: id, tensor });
        id
    }

    pub(crate) fn f32_weight(&mut self, name: &str, dims: &[usize], values: &[f32]) -> u32 {
        let data = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.weight(name, DataType::F32, dims, data)
    }

    pub(crate) fn u8_weight(&mut self, name: &str, value: u8) -> u32 {
        self.weight(name, DataType::U8, &[], vec![value])
    }

    pub(crate) fn node(
        &mut self,
        name: &str,
        op: &str,
        inputs: &[&str],
        outputs: &[&str],
    ) -> usize {
        self.node_in("", 13, name, op, inputs, outputs)
    }

    pub(crate) fn node_in(
        &mut self,
        domain: &str,
        version: i64,
        name: &str,
        op: &str,
        inputs: &[&str],
        outputs: &[&str],
    ) -> usize {
        let inputs = inputs.iter().map(|n| (!n.is_empty()).then(|| self.value(n))).collect();
        let outputs = outputs.iter().map(|n| (!n.is_empty()).then(|| self.value(n))).collect();
        self.graph.nodes.push(Node {
            name: name.to_string(),
            domain: domain.to_string(),
            op_type: op.to_string(),
            overload: String::new(),
            version,
            inputs,
            outputs,
            attributes: Vec::new(),
        });
        self.graph.nodes.len() - 1
    }

    pub(crate) fn attribute(&mut self, node: usize, name: &str, value: AttrValue) {
        self.graph.nodes[node].attributes.push(Attribute { name: name.to_string(), value });
    }
}

fn float1() -> ValueType {
    ty(DataType::F32, &[1])
}

/// The graph passes the check of structure of the load.
fn assert_checks(graph: &Graph, weights: &[Weight<'_>]) {
    let model = Model { opsets: Vec::new(), graph: graph.clone(), functions: Vec::new() };
    check_model(&model, weights.len(), &GraphLimits::default())
        .expect("the graph passes its checks");
}

fn name_of(graph: &Graph, id: Option<u32>) -> &str {
    graph.value(id.expect("a value")).map_or("", |v| v.name.as_str())
}

fn node_named<'g>(graph: &'g Graph, name: &str) -> &'g Node {
    graph.nodes.iter().find(|n| n.name == name).expect("the node")
}

// The subgraph of the original's node removal tests: a local constant added to the outer scope value `outer_scope_0`,
// and, one level up, a Cast of the sum feeding a nested If with two such subgraphs.
fn removal_subgraph(
    new_output_name: &str,
    second_level: bool,
    nested_new_output_name: &str,
) -> Graph {
    let suffix = if second_level { ".top" } else { ".bottom" };
    let constant = if new_output_name.is_empty() {
        format!("constant_in_0{suffix}")
    } else {
        new_output_name.to_string()
    };
    let mut b = Builder::named(&format!("CreateNodeRemovalSubgraph:{constant}"));
    b.f32_weight(&constant, &[1], &[1.0]);
    b.typed("outer_scope_0", float1());
    let add_out = format!("add_out_0{suffix}");
    b.node("add", "Add", &[&constant, "outer_scope_0"], &[&add_out]);
    if second_level {
        let then_branch = removal_subgraph(nested_new_output_name, false, "");
        let else_branch = removal_subgraph("", false, "");
        let cast = b.node("cast", "Cast", &[&add_out], &["cast_add_output_to_bool"]);
        b.attribute(cast, "to", AttrValue::Int(i64::from(DataType::Bool.format_code())));
        let node = b.node("nested_if", "If", &["cast_add_output_to_bool"], &["nested_if_out_0"]);
        b.attribute(node, "then_branch", AttrValue::Graph(then_branch));
        b.attribute(node, "else_branch", AttrValue::Graph(else_branch));
        b.output("nested_if_out_0");
    } else {
        b.output(&add_out);
    }
    // The weight of each subgraph is tensor 0 of the table: these tests read none of them.
    b.graph
}

// Graph input -> id_0 -> node_to_remove -> If, whose subgraphs read the output of node_to_remove from the outer scope.
fn removal_graph(removal_allowed: bool, nested: bool) -> Graph {
    let mut b = Builder::named("NodeRemoval");
    b.input("graph_in_0", float1());
    b.input("graph_in_1", ty(DataType::Bool, &[1]));
    b.node("id_0", "Identity", &["graph_in_0"], &["id_out_0"]);
    b.node("node_to_remove", "Identity", &["id_out_0"], &["outer_scope_0"]);
    let clash = if removal_allowed { "" } else { "id_out_0" };
    let (then_branch, else_branch) = if nested {
        (removal_subgraph("", true, clash), removal_subgraph("", true, ""))
    } else {
        (removal_subgraph(clash, false, ""), removal_subgraph("", false, ""))
    };
    let node = b.node("if", "If", &["graph_in_1"], &["if_out_1"]);
    b.attribute(node, "then_branch", AttrValue::Graph(then_branch));
    b.attribute(node, "else_branch", AttrValue::Graph(else_branch));
    b.output("if_out_1");
    b.graph
}

fn subgraph<'g>(node: &'g Node, attribute: &str) -> &'g Graph {
    match &node.attribute(attribute).expect("the attribute").value {
        AttrValue::Graph(g) => g,
        _ => panic!("not a graph"),
    }
}

fn check_subgraph_update(new_name: &str, sub: &Graph) {
    let add = sub.nodes.iter().find(|n| n.op_type == "Add").expect("the Add node");
    assert_eq!(name_of(sub, add.inputs[1]), new_name);
    if let Some(nested_if) = sub.nodes.iter().find(|n| n.op_type == "If") {
        check_subgraph_update(new_name, subgraph(nested_if, "then_branch"));
        check_subgraph_update(new_name, subgraph(nested_if, "else_branch"));
    }
}

fn update_subgraph_when_removing_node(nested: bool) {
    let graph = removal_graph(true, nested);
    let mut editor = Editor::new(graph);
    assert!(editor.can_remove_node(1));
    editor.remove_node_and_merge(editor.removable_node(1).expect("removable"));
    let graph = editor.into_graph();
    let if_node = node_named(&graph, "if");
    let first_output = name_of(&graph, node_named(&graph, "id_0").outputs[0]).to_string();
    assert_eq!(first_output, "id_out_0");
    check_subgraph_update(&first_output, subgraph(if_node, "then_branch"));
    check_subgraph_update(&first_output, subgraph(if_node, "else_branch"));
    let mut table = Builder::default();
    table.f32_weight("constant", &[1], &[1.0]);
    assert_checks(&graph, &table.weights);
}

#[test]
fn update_subgraph_when_removing_node_single_level() {
    update_subgraph_when_removing_node(false);
}

#[test]
fn update_nested_subgraph_when_removing_node() {
    update_subgraph_when_removing_node(true);
}

#[test]
fn dont_remove_node_if_it_will_break_subgraph() {
    let editor = Editor::new(removal_graph(false, false));
    assert!(!editor.can_remove_node(1));
}

#[test]
fn dont_remove_node_if_it_will_break_nested_subgraph() {
    let editor = Editor::new(removal_graph(false, true));
    assert!(!editor.can_remove_node(1));
}

#[test]
fn multi_edge_removal_nodes() {
    // Id0 ( Id1 Id2 ( Id3 Id4 ) ): removing Id2 leaves Id0 feeding Id1, Id3 and Id4; removing Id0 then feeds them the
    // graph input.
    let mut b = Builder::named("MultiEdgeRemovalGraph");
    b.input("id_0_in", float1());
    b.node("id_0", "Identity", &["id_0_in"], &["id_0_out"]);
    b.node("id_1", "Identity", &["id_0_out"], &["id_1_out"]);
    b.node("id_2", "Identity", &["id_0_out"], &["id_2_out"]);
    b.node("id_3", "Identity", &["id_2_out"], &["id_3_out"]);
    b.node("id_4", "Identity", &["id_2_out"], &["id_4_out"]);
    for out in ["id_1_out", "id_3_out", "id_4_out"] {
        b.output(out);
    }
    let mut editor = Editor::new(b.graph);
    assert_eq!(editor.node_count(), 5);
    assert_eq!(editor.input_edges(0).len(), 0);
    assert_eq!(editor.output_edges(0).len(), 2);
    assert_eq!(editor.input_edges(2).len(), 1);
    assert_eq!(editor.output_edges(2).len(), 2);

    editor.remove_node_and_merge(editor.removable_node(2).expect("removable"));
    assert_eq!(editor.node_count(), 4);
    assert_eq!(editor.output_edges(0).len(), 3);
    for i in [3, 4] {
        let node = editor.node(i).expect("the node");
        assert_eq!(node.inputs.len(), 1);
        assert_eq!(
            editor.value(node.inputs[0].expect("an input")).expect("a value").name,
            "id_0_out"
        );
    }

    editor.remove_node_and_merge(editor.removable_node(0).expect("removable"));
    assert_eq!(editor.node_count(), 3);
    for i in [1, 3, 4] {
        let input = editor.node(i).expect("the node").inputs[0].expect("an input");
        assert_eq!(editor.value(input).expect("a value").name, "id_0_in");
    }
    assert_checks(&editor.into_graph(), &[]);
}

#[test]
fn multi_output_remove_node() {
    let mut b = Builder::named("MultiOutputRemovalGraph");
    b.input("do_0_in", float1());
    b.node("do_0", "Dropout", &["do_0_in"], &["do_0_out", "do_0_out1"]);
    b.node("id_1", "Identity", &["do_0_out"], &["id_1_out"]);
    b.node("id_2", "Identity", &["do_0_out1"], &["id_2_out"]);
    b.output("id_2_out");
    let mut editor = Editor::new(b.graph);
    assert_eq!(editor.output_edges(0).len(), 2);
    assert_eq!(editor.input_edges(1).len(), 1);
    assert_eq!(editor.input_edges(2).len(), 1);

    // Both outputs of do_0 are read downstream.
    assert!(!editor.can_remove_node(0));
    assert!(editor.can_remove_node(1));
    editor.remove_node_and_merge(editor.removable_node(1).expect("removable"));
    assert!(!editor.is_output_used(0, 0));
    assert!(editor.can_remove_node(0));
    editor.remove_node_and_merge(editor.removable_node(0).expect("removable"));
    assert_checks(&editor.into_graph(), &[]);
}

#[test]
fn identity_with_graph_output_is_not_removable() {
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.node("id", "Identity", &["x"], &["y"]);
    b.output("y");
    let editor = Editor::new(b.graph);
    assert!(editor.node_produces_graph_output(0));
    assert!(!editor.can_remove_node(0));
}

#[test]
fn replace_node_with_initializer() {
    // A node whose result is a constant gives way to the weight: its readers read the weight.
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.f32_weight("c", &[1], &[2.0]);
    b.node("shape", "Shape", &["x"], &["s"]);
    b.node("add0", "Add", &["x", "s"], &["a0"]);
    b.node("add1", "Add", &["x", "s"], &["a1"]);
    b.output("a0");
    b.output("a1");
    let weights = b.weights.clone();
    let mut editor = Editor::new(b.graph);
    let c = editor.value_id("c").expect("the weight");
    assert!(editor.can_replace_node_with_initializer(0, "c"));
    assert!(editor.replace_node_with_initializer(0, c));
    let graph = editor.into_graph();
    assert_eq!(graph.nodes.len(), 2);
    for n in &graph.nodes {
        assert_eq!(name_of(&graph, n.inputs[1]), "c");
    }
    assert_checks(&graph, &weights);
}

#[test]
fn constant_initializers_are_weights_not_inputs_and_reach_subgraphs() {
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.input("w_in", float1());
    b.f32_weight("w_in", &[1], &[0.5]);
    b.f32_weight("w", &[1], &[0.5]);
    let editor = Editor::new(b.graph.clone());
    assert_eq!(editor.constant_initializer("w", true), Some(1));
    // A weight that backs a graph input can be overridden at run time.
    assert_eq!(editor.constant_initializer("w_in", true), None);
    assert!(editor.initializer_tensor(editor.value_id("w_in").expect("a value")).is_some());

    let mut sub = Builder::named("sub");
    sub.typed("w", float1());
    let inner = Editor::with_outer_constants(sub.graph, editor.constants_for_subgraphs());
    assert_eq!(inner.constant_initializer("w", true), Some(1));
    assert_eq!(inner.constant_initializer("w", false), None);
}

#[test]
fn add_initializer_takes_a_free_name_and_a_new_tensor() {
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.f32_weight("w", &[1], &[1.0]);
    b.node("add", "Add", &["x", "w"], &["y"]);
    b.output("y");
    let mut weights = b.weights.clone();
    let mut editor = Editor::new(b.graph);
    let v = editor.add_initializer(
        &mut weights,
        "w",
        DataType::F32,
        vec![1],
        3f32.to_le_bytes().to_vec(),
    );
    assert_ne!(editor.value(v).expect("a value").name, "w");
    assert_eq!(weights.len(), 2);
    editor.replace_node_input(0, 1, v);
    let graph = editor.into_graph();
    // The weight nothing reads any more leaves the graph.
    assert_eq!(graph.initializers.len(), 1);
    assert_eq!(graph.initializers[0].tensor, 1);
    assert_checks(&graph, &weights);
}

#[test]
fn finalize_node_fusion_moves_the_outputs_of_the_second_node() {
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.f32_weight("b", &[1], &[1.0]);
    b.node("mm", "MatMul", &["x", "x"], &["m"]);
    b.node("add", "Add", &["m", "b"], &["y"]);
    b.node("relu", "Relu", &["y"], &["z"]);
    b.output("z");
    let weights = b.weights.clone();
    let mut editor = Editor::new(b.graph);
    let bias = editor.value_id("b").expect("the bias");
    editor.node_mut(0).expect("the node").inputs.push(Some(bias));
    editor.node_mut(0).expect("the node").op_type = "Gemm".to_string();
    editor.finalize_node_fusion(0, 1);
    let graph = editor.into_graph();
    assert_eq!(graph.nodes.len(), 2);
    assert_eq!(name_of(&graph, graph.nodes[0].outputs[0]), "y");
    assert_eq!(name_of(&graph, graph.nodes[1].inputs[0]), "y");
    assert_checks(&graph, &weights);
}

#[test]
fn producer_consumers_and_input_node() {
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.node("a", "Relu", &["x"], &["r"]);
    b.node("b", "Neg", &["r"], &["n"]);
    b.node("c", "Add", &["r", "n"], &["y"]);
    b.output("y");
    let editor = Editor::new(b.graph);
    let r = editor.value_id("r").expect("a value");
    assert_eq!(editor.producer(r), Some((0, 0)));
    assert_eq!(editor.consumers(r), vec![1, 2]);
    assert_eq!(editor.input_node(2, 1), Some(1));
    assert_eq!(editor.input_node(0, 0), None);
    assert_eq!(editor.topological_order(), vec![0, 1, 2]);
}

#[test]
fn added_node_goes_after_what_it_reads() {
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.node("a", "Relu", &["x"], &["r"]);
    b.node("b", "Neg", &["r2"], &["y"]);
    b.output("y");
    let mut editor = Editor::new(b.graph);
    // Node b reads r2 before anything writes it; the new node writes it and goes before b once sorted.
    let r = editor.value_id("r").expect("a value");
    let r2 = editor.value_id("r2").expect("a value");
    let node = editor.node(0).expect("a node").clone();
    let added = editor.add_node(Node {
        name: editor.generate_node_name("a"),
        inputs: vec![Some(r)],
        outputs: vec![Some(r2)],
        ..node
    });
    assert_eq!(editor.topological_order(), vec![0, added, 1]);
    assert_checks(&editor.into_graph(), &[]);
}

#[test]
fn scalars() {
    let mut b = Builder::named("g");
    b.typed("s0", ty(DataType::F32, &[]));
    b.typed("s1", ty(DataType::F32, &[1]));
    b.typed("v2", ty(DataType::F32, &[2]));
    b.value("unknown");
    let g = b.graph;
    let is = |n: &str| is_scalar(g.value(g.value_id(n).expect("a value")).expect("a value"));
    assert!(is("s0"));
    assert!(is("s1"));
    assert!(!is("v2"));
    assert!(!is("unknown"));
}

/// The original's dummy rewrite rule: it records that it ran and changes nothing.
struct DummyRewriteRule {
    name: &'static str,
    targets: &'static [&'static str],
    invoked: Rc<Cell<usize>>,
}

impl DummyRewriteRule {
    fn new(name: &'static str, targets: &'static [&'static str]) -> DummyRewriteRule {
        DummyRewriteRule { name, targets, invoked: Rc::new(Cell::new(0)) }
    }
}

impl RewriteRule for DummyRewriteRule {
    fn name(&self) -> &str {
        self.name
    }

    fn target_op_types(&self) -> &[&str] {
        self.targets
    }

    fn satisfy_condition(&self, _: &Editor, _: &[Weight<'_>], _: usize, _: &Node) -> bool {
        true
    }

    fn apply(
        &self,
        _: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        _: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        self.invoked.set(self.invoked.get() + 1);
        Ok(RuleEffect::None)
    }
}

/// Removes every Identity node it can, as the original's identity elimination does in its simplest case.
struct RemoveIdentity;

impl RewriteRule for RemoveIdentity {
    fn name(&self) -> &str {
        "RemoveIdentity"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Identity"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize, _: &Node) -> bool {
        graph.can_remove_node(node)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        Ok(match graph.removable_node(node) {
            Some(removable) => {
                graph.remove_node_and_merge(removable);
                RuleEffect::RemovedCurrentNode
            }
            None => RuleEffect::None,
        })
    }
}

/// Removes every Identity it can but says it changed the rest of the graph, so the rules after it still run.
struct RemoveIdentityQuietly;

impl RewriteRule for RemoveIdentityQuietly {
    fn name(&self) -> &str {
        "RemoveIdentityQuietly"
    }

    fn target_op_types(&self) -> &[&str] {
        &["Identity"]
    }

    fn satisfy_condition(&self, graph: &Editor, _: &[Weight<'_>], node: usize, _: &Node) -> bool {
        graph.can_remove_node(node)
    }

    fn apply(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        node: usize,
    ) -> Result<RuleEffect, OptimizeError> {
        if let Some(removable) = graph.removable_node(node) {
            graph.remove_node_and_merge(removable);
        }
        Ok(RuleEffect::ModifiedRestOfGraph)
    }
}

#[test]
fn editor_finds_nodes_with_their_indices() {
    let editor = Editor::new(identity_chain().graph);
    let index_of = |op: &str| {
        editor.node_indices().into_iter().find(|&i| editor.node(i).is_some_and(|n| n.op_type == op))
    };
    let (abs, neg) = (index_of("Abs").expect("abs"), index_of("Neg").expect("neg"));
    let version = since_version(editor.node(abs).expect("abs")).expect("resolves");
    assert!(editor.op_node(abs, "Abs", &[version], "").is_some());
    assert!(editor.op_node(abs, "Abs", &[], "").is_none());
    assert!(editor.op_node(abs, "Neg", &[version], "").is_none());
    assert!(editor.op_node(usize::MAX, "Abs", &[version], "").is_none());
    let (reader, node) = editor.single_reader(abs).expect("one reader");
    assert_eq!(node.op_type, "Identity");
    assert_eq!(editor.input_node_ref(reader, 0).map(|(i, _)| i), Some(abs));
    assert!(editor.single_reader(neg).is_none());
    assert!(editor.input_node_ref(abs, 0).is_none());
    assert_eq!(editor.found_node(abs, "t").ok().map(|n| n.op_type.as_str()), Some("Abs"));
    let gone = editor.found_node(usize::MAX, "t").expect_err("no such node");
    assert!(gone.to_string().contains("gone"), "{gone}");
}

/// A node removed, or an index no node had, is no node to the Editor: its edits leave the graph as it was and its
/// questions answer no.
#[test]
fn editor_takes_a_removed_node_as_none() {
    let mut editor = Editor::new(identity_chain().graph);
    let ids: Vec<usize> = editor.indexed_nodes().map(|(i, _)| i).collect();
    let (abs, id0, neg) = (ids[0], ids[1], ids[3]);
    assert!(editor.remove_node(id0));
    let before = editor.indexed_nodes().count();
    for gone in [id0, usize::MAX] {
        assert!(editor.input_edges(gone).is_empty());
        assert!(!editor.can_remove_node(gone));
        assert_eq!(editor.removable_node(gone), None);
        assert!(!editor.can_replace_node_with_initializer(gone, "w"));
        editor.replace_node_input(gone, 0, 0);
        editor.finalize_node_fusion(gone, gone);
        editor.finalize_fusion(&[gone], gone);
        editor.edit_node(gone, |_| panic!("no node to edit"));
    }
    let mut edited = false;
    editor.edit_node(abs, |_| edited = true);
    assert!(edited);
    assert_eq!(editor.indexed_nodes().count(), before);
    assert!(editor.node(abs).is_some() && editor.node(neg).is_some());
}

#[test]
fn rule_after_one_that_removed_the_node_does_not_run() {
    let b = identity_chain();
    let later = DummyRewriteRule::new("Later", &["Identity"]);
    let later_count = Rc::clone(&later.invoked);
    let mut editor = Editor::new(b.graph);
    let mut weights = b.weights;
    let mut transformer = RuleBasedTransformer::new("t");
    transformer.register(Box::new(RemoveIdentityQuietly));
    transformer.register(Box::new(later));
    assert!(transformer.apply_impl(&mut editor, &mut weights, 0).expect("applies"));
    assert_eq!(later_count.get(), 0);
    let graph = editor.into_graph();
    let ops: Vec<&str> = graph.nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(ops, ["Abs", "Neg"]);
}

fn identity_chain() -> Builder {
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.node("abs", "Abs", &["x"], &["a"]);
    b.node("id0", "Identity", &["a"], &["i0"]);
    b.node("id1", "Identity", &["i0"], &["i1"]);
    b.node("neg", "Neg", &["i1"], &["y"]);
    b.output("y");
    b
}

#[test]
fn rule_based_transformer_runs_its_rules() {
    // The original registers a dummy rule and checks that the transformer ran it.
    let mut b = identity_chain();
    let mut transformer = RuleBasedTransformer::new("CPUTopDownTransformer");
    transformer.register(Box::new(DummyRewriteRule::new("DummyRule1", &[])));
    assert_eq!(transformer.rules_count(), 1);
    let modified = apply_transformer(&transformer, &mut b.graph, &mut b.weights).expect("applies");
    assert!(!modified);
    assert_eq!(b.graph.nodes.len(), 4);
}

#[test]
fn rule_for_an_operator_runs_only_on_its_nodes() {
    let b = identity_chain();
    let rule = DummyRewriteRule::new("OnNeg", &["Neg"]);
    let any = DummyRewriteRule::new("OnAny", &[]);
    let (rule_count, any_count) = (Rc::clone(&rule.invoked), Rc::clone(&any.invoked));
    let mut editor = Editor::new(b.graph);
    let mut weights = b.weights;
    let mut transformer = RuleBasedTransformer::new("t");
    transformer.register(Box::new(rule));
    transformer.register(Box::new(any));
    transformer.apply_impl(&mut editor, &mut weights, 0).expect("applies");
    assert_eq!(rule_count.get(), 1);
    assert_eq!(any_count.get(), 4);
}

#[test]
fn removed_node_stops_the_rules_and_the_graph_is_resolved() {
    let mut b = identity_chain();
    let mut transformer = RuleBasedTransformer::new("t");
    transformer.register(Box::new(RemoveIdentity));
    let modified = apply_transformer(&transformer, &mut b.graph, &mut b.weights).expect("applies");
    assert!(modified);
    let ops: Vec<&str> = b.graph.nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert_eq!(ops, ["Abs", "Neg"]);
    assert_eq!(name_of(&b.graph, b.graph.nodes[1].inputs[0]), "a");
    // The values nothing uses leave the graph.
    assert!(b.graph.value_id("i0").is_none());
    assert_checks(&b.graph, &b.weights);
}

#[test]
fn rule_based_transformer_recurses_into_subgraphs() {
    let mut sub = Builder::named("body");
    sub.typed("outer", float1());
    sub.node("id_in", "Identity", &["outer"], &["t"]);
    sub.node("neg_in", "Neg", &["t"], &["body_out"]);
    sub.output("body_out");
    let mut b = Builder::named("g");
    b.input("x", float1());
    b.input("cond", ty(DataType::Bool, &[1]));
    b.node("abs", "Abs", &["x"], &["outer"]);
    let node = b.node("if", "If", &["cond"], &["y"]);
    b.attribute(node, "then_branch", AttrValue::Graph(sub.graph.clone()));
    b.attribute(node, "else_branch", AttrValue::Graph(sub.graph));
    b.output("y");
    let mut transformer = RuleBasedTransformer::new("t");
    transformer.register(Box::new(RemoveIdentity));
    assert!(apply_transformer(&transformer, &mut b.graph, &mut b.weights).expect("applies"));
    let if_node = node_named(&b.graph, "if");
    for branch in ["then_branch", "else_branch"] {
        let g = subgraph(if_node, branch);
        assert_eq!(g.nodes.len(), 1);
        assert_eq!(name_of(g, g.nodes[0].inputs[0]), "outer");
    }
    assert_checks(&b.graph, &b.weights);
}

/// Turns the node named `neg` into a LeakyRelu without attributes, when `change` is on.
struct NegToLeakyRelu {
    change: bool,
}

impl GraphTransformer for NegToLeakyRelu {
    fn name(&self) -> &str {
        "NegToLeakyRelu"
    }

    fn apply_impl(
        &self,
        graph: &mut Editor,
        _: &mut Vec<Weight<'_>>,
        _: usize,
    ) -> Result<bool, OptimizeError> {
        if !self.change {
            return Ok(false);
        }
        let neg = graph
            .node_indices()
            .into_iter()
            .find(|&n| graph.node(n).is_some_and(|node| node.name == "neg"));
        let Some(node) = neg.and_then(|n| graph.node_mut(n)) else { return Ok(false) };
        node.op_type = "LeakyRelu".to_string();
        Ok(true)
    }
}

/// The graph a transformer changed is resolved again: a node it leaves without an attribute its schema gives a
/// default gets that default, as the original's `Graph::Resolve` after a transformer that modified the graph. A
/// transformer that changes nothing leaves the graph as it was.
#[test]
fn a_changed_graph_gets_the_schema_defaults_of_its_nodes() {
    let mut b = identity_chain();
    let modified =
        apply_transformer(&NegToLeakyRelu { change: false }, &mut b.graph, &mut b.weights)
            .expect("applies");
    assert!(!modified);
    assert!(b.graph.nodes.iter().all(|n| n.attributes.is_empty()));
    let modified =
        apply_transformer(&NegToLeakyRelu { change: true }, &mut b.graph, &mut b.weights)
            .expect("applies");
    assert!(modified);
    let leaky = node_named(&b.graph, "neg");
    assert_eq!(leaky.op_type, "LeakyRelu");
    assert_eq!(leaky.attribute("alpha").map(|a| &a.value), Some(&AttrValue::Float(0.01)));
    assert_checks(&b.graph, &b.weights);
}

#[test]
fn transformers_run_in_steps_until_nothing_changes() {
    // The original's manager runs its transformers up to its number of steps, stopping at the first pass that changes
    // nothing.
    let mut b = identity_chain();
    let mut transformer = RuleBasedTransformer::new("t");
    transformer.register(Box::new(RemoveIdentity));
    let dummy = RuleBasedTransformer::new("empty");
    let all: [&dyn GraphTransformer; 2] = [&transformer, &dummy];
    assert!(apply_transformers(&all, &mut b.graph, &mut b.weights, 5).expect("applies"));
    assert_eq!(b.graph.nodes.len(), 2);
    assert!(!apply_transformers(&all, &mut b.graph, &mut b.weights, 5).expect("applies"));
}

// DQ -> Relu -> Q, with a scale and zero point the same on both sides.
fn qdq_relu(q_zero_point: u8, extra_consumer: bool) -> Builder {
    let mut b = Builder::named("qdq");
    b.input("x", ty(DataType::U8, &[4]));
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zp", 128);
    b.u8_weight("q_zp", q_zero_point);
    b.node("dq", "DequantizeLinear", &["x", "scale", "zp"], &["dq_out"]);
    b.node("relu", "Relu", &["dq_out"], &["relu_out"]);
    b.node("q", "QuantizeLinear", &["relu_out", "scale", "q_zp"], &["y"]);
    b.output("y");
    if extra_consumer {
        b.node("other", "Neg", &["dq_out"], &["z"]);
        b.output("z");
    }
    b
}

#[test]
fn qdq_pair_with_the_same_scale_and_zero_point_is_supported() {
    let b = qdq_relu(128, false);
    let editor = Editor::new(b.graph);
    assert!(is_qdq_pair_supported(&editor, &b.weights, 2, 0, true));
    let b = qdq_relu(127, false);
    let editor = Editor::new(b.graph);
    assert!(!is_qdq_pair_supported(&editor, &b.weights, 2, 0, true));
}

#[test]
fn qdq_pair_with_a_scale_from_an_input_is_not_supported() {
    let mut b = qdq_relu(128, false);
    let scale = b.graph.value_id("scale").expect("a value");
    b.graph.inputs.push(scale);
    let editor = Editor::new(b.graph);
    assert!(!is_qdq_pair_supported(&editor, &b.weights, 2, 0, true));
}

#[test]
fn node_unit_of_a_single_node() {
    let b = qdq_relu(128, false);
    let editor = Editor::new(b.graph);
    let unit = NodeUnit::single(&editor, 1);
    assert_eq!(unit.unit_type(), NodeUnitType::SingleNode);
    assert_eq!(unit.inputs().len(), 1);
    assert!(unit.inputs()[0].quant_param.is_none());
    assert_eq!(unit.all_nodes(), vec![1]);
    assert_eq!(unit.input_edge_count(), 1);
}

#[test]
fn node_unit_of_a_qdq_group() {
    let b = qdq_relu(128, false);
    let editor = Editor::new(b.graph);
    let group = NodeGroup { dq_nodes: vec![0], q_nodes: vec![2], target: 1, redundant_clip: None };
    let unit = NodeUnit::group(&editor, &group).expect("a group");
    assert_eq!(unit.unit_type(), NodeUnitType::QdqGroup);
    let input = &unit.inputs()[0];
    assert_eq!(editor.value(input.value.expect("a value")).expect("a value").name, "x");
    let quant = input.quant_param.as_ref().expect("quantized");
    assert_eq!(editor.value(quant.scale).expect("a value").name, "scale");
    assert_eq!(
        quant.zero_point.map(|z| editor.value(z).expect("a value").name.clone()),
        Some("zp".into())
    );
    let output = &unit.outputs()[0];
    assert_eq!(editor.value(output.value.expect("a value")).expect("a value").name, "y");
    assert_eq!(unit.all_nodes(), vec![0, 1, 2]);
    // The input of the DQ node comes from the graph: no edge.
    assert_eq!(unit.input_edge_count(), 0);
}

#[test]
fn node_group_refuses_a_dq_read_by_another_node() {
    let b = qdq_relu(128, true);
    let editor = Editor::new(b.graph);
    let group = NodeGroup { dq_nodes: vec![0], q_nodes: vec![2], target: 1, redundant_clip: None };
    assert!(NodeUnit::group(&editor, &group).is_err());
}

#[test]
fn node_group_refuses_a_quantized_output_that_is_a_graph_output() {
    let mut b = qdq_relu(128, false);
    b.output("relu_out");
    let editor = Editor::new(b.graph);
    let group = NodeGroup { dq_nodes: vec![0], q_nodes: vec![2], target: 1, redundant_clip: None };
    assert!(NodeUnit::group(&editor, &group).is_err());
}

/// The name of a value of a unit and of its scale.
type IoName = (String, Option<String>);

/// The value names of the inputs or outputs of a unit and of their scales.
fn unit_io_names(editor: &Editor, io: &[super::node_unit::NodeUnitIoDef]) -> Vec<IoName> {
    let name = |v: u32| editor.value(v).expect("a value").name.clone();
    io.iter()
        .map(|d| {
            (d.value.map(name).unwrap_or_default(), d.quant_param.as_ref().map(|q| name(q.scale)))
        })
        .collect()
}

fn io(value: &str, scale: Option<&str>) -> IoName {
    (value.to_string(), scale.map(str::to_string))
}

/// A unit of a QLinear operator alone carries the scales of its inputs and output: one input for a unary operator,
/// two and the plain bias for a binary one, one per group of three for the variadic one.
#[test]
fn node_unit_of_a_single_qlinear_node() {
    let cases: [(&str, &[&str], Vec<IoName>); 4] = [
        ("QLinearSigmoid", &["x", "xs", "xz", "ys", "yz"], vec![io("x", Some("xs"))]),
        (
            "QLinearConv",
            &["x", "xs", "xz", "w", "ws", "wz", "ys", "yz", "b"],
            vec![io("x", Some("xs")), io("w", Some("ws")), io("b", None)],
        ),
        (
            "QLinearMatMul",
            &["x", "xs", "xz", "w", "ws", "wz", "ys", "yz"],
            vec![io("x", Some("xs")), io("w", Some("ws"))],
        ),
        (
            "QLinearConcat",
            &["ys", "yz", "x", "xs", "xz", "w", "ws", "wz"],
            vec![io("x", Some("xs")), io("w", Some("ws"))],
        ),
    ];
    for (op, inputs, expected) in cases {
        let mut b = Builder::named("qlinear");
        b.node("n", op, inputs, &["y"]);
        b.output("y");
        let editor = Editor::new(b.graph);
        let unit = NodeUnit::single(&editor, 0);
        assert_eq!(unit_io_names(&editor, unit.inputs()), expected, "{op}");
        assert_eq!(unit_io_names(&editor, unit.outputs()), vec![io("y", Some("ys"))], "{op}");
    }
}

/// A Q node of a scale of the given shape and value, with or without its scale input.
fn q_with_scale(dims: &[usize], scale: f32, with_scale: bool) -> (Editor, Vec<Weight<'static>>) {
    let mut b = Builder::named("q");
    b.input("x", ty(DataType::F32, &[4]));
    let values = vec![scale; dims.iter().product()];
    b.f32_weight("scale", dims, &values);
    let inputs: &[&str] = if with_scale { &["x", "scale"] } else { &["x"] };
    b.node("q", "QuantizeLinear", inputs, &["y"]);
    b.output("y");
    (Editor::new(b.graph), b.weights)
}

#[test]
fn only_a_positive_constant_scalar_scale_is_one() {
    use super::node_unit::is_q_or_dq_scale_positive_constant_scalar as positive;
    let (g, w) = q_with_scale(&[], 0.5, true);
    assert!(positive(&g, &w, 0));
    for (dims, scale, with_scale) in
        [(&[][..], -0.5, true), (&[2][..], 0.5, true), (&[][..], 0.5, false)]
    {
        let (g, w) = q_with_scale(dims, scale, with_scale);
        assert!(!positive(&g, &w, 0), "{dims:?} {scale} {with_scale}");
    }
}

/// DQ -> Relu -> Clip -> Q, with the edits `edit` makes to the builder before the graph is made.
fn qdq_relu_clip(edit: impl Fn(&mut Builder)) -> Editor {
    let mut b = Builder::named("qdq_clip");
    b.input("x", ty(DataType::U8, &[4]));
    b.f32_weight("scale", &[], &[0.5]);
    b.u8_weight("zp", 128);
    b.node("dq", "DequantizeLinear", &["x", "scale", "zp"], &["dq_out"]);
    b.node("relu", "Relu", &["dq_out"], &["relu_out"]);
    b.node("clip", "Clip", &["relu_out"], &["clip_out"]);
    b.node("q", "QuantizeLinear", &["clip_out", "scale", "zp"], &["y"]);
    b.output("y");
    edit(&mut b);
    Editor::new(b.graph)
}

/// A group with a redundant Clip needs the target read by the Clip alone, the Clip read by the one Q node alone and
/// neither a graph output.
#[test]
fn node_group_with_a_redundant_clip() {
    let group = |q_nodes: Vec<usize>, clip: usize| NodeGroup {
        dq_nodes: vec![0],
        q_nodes,
        target: 1,
        redundant_clip: Some(clip),
    };
    let editor = qdq_relu_clip(|_| {});
    let unit = NodeUnit::group(&editor, &group(vec![3], 2)).expect("a group");
    assert_eq!(unit_io_names(&editor, unit.outputs()), vec![io("y", Some("scale"))]);
    assert!(NodeUnit::group(&editor, &group(vec![], 2)).is_err(), "no Q node");
    assert!(
        NodeUnit::group(&editor, &group(vec![3], 3)).is_err(),
        "the target is not read by the Clip"
    );
    let refused = [
        qdq_relu_clip(|b| {
            b.node("other", "Neg", &["relu_out"], &["z"]);
            b.output("z");
        }),
        qdq_relu_clip(|b| b.output("clip_out")),
        qdq_relu_clip(|b| {
            b.node("other", "Neg", &["clip_out"], &["z"]);
            b.output("z");
        }),
    ];
    for (k, editor) in refused.iter().enumerate() {
        assert!(NodeUnit::group(editor, &group(vec![3], 2)).is_err(), "case {k}");
    }
}

#[test]
fn node_group_of_a_dq_read_by_another_node_or_an_output_read_by_two_q_nodes() {
    let b = qdq_relu(128, false);
    let editor = Editor::new(b.graph);
    let group = NodeGroup { dq_nodes: vec![0], q_nodes: vec![], target: 2, redundant_clip: None };
    assert!(NodeUnit::group(&editor, &group).is_err());
    // A group without the DQ node keeps the plain input that the DQ node writes.
    let group = NodeGroup { dq_nodes: vec![], q_nodes: vec![2], target: 1, redundant_clip: None };
    let unit = NodeUnit::group(&editor, &group).expect("a group");
    assert_eq!(unit_io_names(&editor, unit.inputs()), vec![io("dq_out", None)]);
    let mut b = qdq_relu(128, false);
    b.node("q2", "QuantizeLinear", &["relu_out", "scale", "q_zp"], &["y2"]);
    b.output("y2");
    let editor = Editor::new(b.graph);
    let group =
        NodeGroup { dq_nodes: vec![0], q_nodes: vec![2, 3], target: 1, redundant_clip: None };
    assert!(NodeUnit::group(&editor, &group).is_ok());
}

/// Selects DQ -> Relu -> Q around a Relu.
struct DqReluQ;

impl NodeSelector for DqReluQ {
    fn select(&self, graph: &Editor, _: &[Weight<'_>], node: usize) -> Option<NodesToOptimize> {
        let dq = graph.input_node(node, 0)?;
        let consumers = graph.output_edges(node);
        let q = consumers.first()?.dst;
        (graph.node(dq)?.op_type == "DequantizeLinear"
            && graph.node(q)?.op_type == "QuantizeLinear")
            .then(|| NodesToOptimize::new(&[Some(dq)], node, &[Some(q)], None, None))
    }
}

fn input_location(index: usize) -> NodeLocation {
    NodeLocation { kind: NodeType::Input, index }
}

fn output_location(index: usize) -> NodeLocation {
    NodeLocation { kind: NodeType::Output, index }
}

#[test]
fn replace_with_new_takes_the_values_of_the_selected_nodes() {
    let mut b = qdq_relu(128, false);
    let moves = vec![
        move_all(input_location(0), ArgType::Input, false),
        move_and_append(output_location(0), ArgType::Input, 1, ArgType::Input, false, false),
        move_and_append(output_location(0), ArgType::Input, 2, ArgType::Input, false, false),
        move_all(output_location(0), ArgType::Output, false),
    ];
    let action = Replace(ReplaceWithNewFixed::new(
        teseladb_names::ONNX_DOMAIN_CONTRIB,
        "QLinearRelu",
        moves,
    ));
    let mut registry = SelectorActionRegistry::default();
    registry.register("relu", &[("Relu", "", &[])], Box::new(DqReluQ), Box::new(action));
    assert!(registry.look_up("relu").is_some());
    assert_eq!(registry.look_up_by_op_type_and_domain("Relu", "").len(), 1);
    let transformer = SelectorActionTransformer::new("QDQRelu", registry);
    assert!(apply_transformer(&transformer, &mut b.graph, &mut b.weights).expect("applies"));
    let g = &b.graph;
    assert_eq!(g.nodes.len(), 1);
    let n = &g.nodes[0];
    assert_eq!(n.op_type, "QLinearRelu");
    assert_eq!(n.name, "relu");
    let inputs: Vec<&str> = n.inputs.iter().map(|&i| name_of(g, i)).collect();
    assert_eq!(inputs, ["x", "scale", "zp", "scale", "q_zp"]);
    assert_eq!(name_of(g, n.outputs[0]), "y");
    assert_checks(g, &b.weights);
}

#[test]
fn merge_into_target_keeps_the_target_and_a_node_read_outside() {
    // The DQ node is also read by another node: the merge keeps it, and removes the Q node.
    let b = qdq_relu(128, true);
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let selected = NodesToOptimize::new(&[Some(0)], 1, &[Some(2)], None, None);
    let action = Merge(MergeIntoTargetFixed::new(vec![move_to_slot(
        output_location(0),
        ArgType::Output,
        0,
        ArgType::Output,
        0,
    )]));
    super::selector_action::Action::run(&action, &mut editor, &mut weights, &selected)
        .expect("runs");
    assert!(editor.node(0).is_some());
    assert!(editor.node(1).is_some());
    assert!(editor.node(2).is_none());
    let y = editor.value_id("y").expect("a value");
    assert_eq!(editor.producer(y), Some((1, 0)));
    assert_checks(&editor.into_graph(), &weights);
}

#[test]
fn remove_nodes_keeps_a_node_with_readers_outside_the_selection() {
    let b = qdq_relu(128, true);
    let mut weights = b.weights;
    let mut editor = Editor::new(b.graph);
    let selected = NodesToOptimize::new(&[Some(0)], 1, &[], None, None);
    let action = RemoveNodes { preserve_target: false };
    super::selector_action::Action::run(&action, &mut editor, &mut weights, &selected)
        .expect("runs");
    // The Relu has readers outside the selection too (the Q node), so both stay.
    assert!(editor.node(0).is_some());
    assert!(editor.node(1).is_some());
}

#[test]
fn nodes_to_optimize_with_a_variadic_input() {
    // Three inputs of a variadic last input of two definitions: Inputs(1) gives the last two.
    let selected = NodesToOptimize::new(&[Some(0), Some(1), None], 5, &[Some(6)], Some(2), None);
    assert_eq!(selected.num_inputs, 2);
    assert!(selected.has_variadic_input());
    assert_eq!(selected.num_variadic_inputs(), 2);
    assert_eq!(selected.inputs(&[1]), vec![Some(1), None]);
    assert_eq!(selected.target(), 5);
    assert_eq!(selected.output(0), Some(6));
    assert_eq!(selected.all_nodes(), vec![0, 1, 5, 6]);
}

/// A set of nodes goes into a fusion only when no node outside it, and no graph output, reads a value it writes other
/// than those the fused node takes over (026 T374: the fusions removed values another node read).
#[test]
fn a_fusion_takes_only_nodes_whose_values_stay_inside() {
    let mut b = Builder::named("g");
    b.input("a", float1());
    b.node("first", "Relu", &["a"], &["b"]);
    b.node("second", "Relu", &["b"], &["c"]);
    b.node("reader", "Identity", &["b"], &["d"]);
    b.output("c");
    b.output("d");
    let editor = Editor::new(b.graph);
    let c = editor.value_id("c");
    // `b` is read by `reader`, outside the set.
    assert!(!editor.reads_stay_inside(&[0, 1], &[c]));
    assert!(!editor.can_finalize_fusion(&[0, 1]));
    // With its reader in the set, only `c` and `d` leave it, and the fused node takes them over.
    let d = editor.value_id("d");
    assert!(editor.reads_stay_inside(&[0, 1, 2], &[c, d]));
    // A graph output the fused node does not take over keeps the nodes apart.
    assert!(!editor.reads_stay_inside(&[0, 1, 2], &[c]));
    assert!(editor.can_finalize_fusion(&[0, 2]) == editor.reads_stay_inside(&[0, 2], &[d]));
}
