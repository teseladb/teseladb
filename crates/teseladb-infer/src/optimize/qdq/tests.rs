// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
// Origin: c891fc166580edfd484ef5eae70716b1a3f5cfa0ec9e0ffdb8f797bf16cd7bf4
//! The original's tests of the quantization optimizers (026 T293, FR-126, FR-128), with the graphs its tests build.
//!
//! The original builds each graph with its test builder, runs it once without and once with the optimizers and
//! compares the results; the comparison is the optimization pipeline's (T296), which has the kernels. Here each case
//! checks the graph the optimizers leave: how many nodes of each operator, and the values the original checks. Where
//! the original runs a level of its pipeline, [`level1`] and [`level2`] run the optimizers of that level that check or
//! rewrite quantization nodes, in the original's order.

mod conv_pool;
mod double_qdq;
mod drop;
mod ensure_unique_dq;
mod final_cleanup;
mod fused_weights;
mod groups;
mod level2_matmul;
mod level2_rules;
mod malformed;
mod matmul_fusion;
mod propagation;
mod qlinear;
mod qlinear_ops;
mod quant_fusion;
mod s8_to_u8;
mod selector_checks;
mod selector_kinds;
mod selector_params;
mod selectors;
mod weight_bias;
mod where_dummy_dq;

use super::{
    ClipQuantFusion, DoubleQdqPairsRemover, EnsureUniqueDqForNodeUnit, QdqFinalCleanup,
    QdqPropagationTransformer, ReluQuantFusion, WeightBiasQuantization, WhereDummyDq,
};
use crate::model::check::{GraphLimits, check_model};
use crate::model::{AttrValue, Graph, Model, Opset, Weight};
use crate::optimize::node_unit::{DQ_OP_NAME, Q_OP_NAME};
use crate::optimize::rule::{GraphTransformer, RuleBasedTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::shape::infer_model;
use crate::tensor::DataType;

/// The steps of the original's transformer manager.
const STEPS: usize = 5;
const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
const STANDARD: &str = teseladb_names::ONNX_DOMAIN_DEFAULT;

/// The little-endian bytes of `value` as an element of `dtype`.
pub(super) fn element_bytes(dtype: DataType, value: f64) -> Vec<u8> {
    // The values of the tests fit their types: the casts take them as they are.
    match dtype {
        DataType::Bool => vec![u8::from(value != 0.0)],
        DataType::I8 => (value as i8).to_le_bytes().to_vec(),
        DataType::U8 => (value as u8).to_le_bytes().to_vec(),
        DataType::I16 => (value as i16).to_le_bytes().to_vec(),
        DataType::U16 => (value as u16).to_le_bytes().to_vec(),
        DataType::I32 => (value as i32).to_le_bytes().to_vec(),
        DataType::U32 => (value as u32).to_le_bytes().to_vec(),
        DataType::I64 => (value as i64).to_le_bytes().to_vec(),
        DataType::U64 => (value as u64).to_le_bytes().to_vec(),
        DataType::F32 => (value as f32).to_le_bytes().to_vec(),
        DataType::F64 => value.to_le_bytes().to_vec(),
    }
}

/// A graph built as the original's test builder builds one: inputs, intermediate values, outputs, weights and nodes,
/// with Q and DQ nodes of the standard domain or of the contrib one.
pub(super) struct QdqBuilder {
    pub(super) b: Builder,
    pub(super) opset: i64,
    pub(super) contrib: bool,
    next: usize,
}

impl QdqBuilder {
    pub(super) fn new(opset: i64, contrib: bool) -> QdqBuilder {
        QdqBuilder { b: Builder::named("qdq"), opset, contrib, next: 0 }
    }

    fn fresh(&mut self, base: &str) -> String {
        self.next += 1;
        format!("{base}_{}", self.next)
    }

    /// A graph input.
    pub(super) fn input(&mut self, dtype: DataType, dims: &[usize]) -> String {
        let name = self.fresh("input");
        self.b.input(&name, ty(dtype, dims));
        name
    }

    /// A value between two nodes.
    pub(super) fn intermediate(&mut self) -> String {
        let name = self.fresh("node");
        self.b.value(&name);
        name
    }

    /// A graph output.
    pub(super) fn output(&mut self) -> String {
        let name = self.fresh("output");
        self.b.output(&name);
        name
    }

    /// A weight of `dims` and `values`.
    pub(super) fn initializer(
        &mut self,
        dtype: DataType,
        dims: &[usize],
        values: &[f64],
    ) -> String {
        let name = self.fresh("constant");
        let data = values.iter().flat_map(|&v| element_bytes(dtype, v)).collect();
        self.b.weight(&name, dtype, dims, data);
        name
    }

    /// A weight of one element and no dimension.
    pub(super) fn scalar(&mut self, dtype: DataType, value: f64) -> String {
        self.initializer(dtype, &[], &[value])
    }

    /// A node of the standard domain.
    pub(super) fn node(&mut self, op: &str, inputs: &[&str], outputs: &[&str]) -> usize {
        let name = self.fresh(op);
        self.b.node_in("", self.opset, &name, op, inputs, outputs)
    }

    /// A node of `domain`.
    pub(super) fn node_in(
        &mut self,
        domain: &str,
        op: &str,
        inputs: &[&str],
        outputs: &[&str],
    ) -> usize {
        let name = self.fresh(op);
        let version = if domain.is_empty() { self.opset } else { 1 };
        self.b.node_in(domain, version, &name, op, inputs, outputs)
    }

    pub(super) fn attribute(&mut self, node: usize, name: &str, value: AttrValue) {
        self.b.attribute(node, name, value);
    }

    fn qdq_domain(&self) -> &'static str {
        if self.contrib { CONTRIB } else { "" }
    }

    /// A Q node of a scalar scale and, when given, a scalar zero point of its type.
    pub(super) fn q(
        &mut self,
        input: &str,
        scale: f32,
        zero_point: Option<(DataType, f64)>,
        output: &str,
    ) -> usize {
        self.q_or_dq(Q_OP_NAME, input, scale, zero_point, output)
    }

    /// A DQ node of a scalar scale and, when given, a scalar zero point of its type.
    pub(super) fn dq(
        &mut self,
        input: &str,
        scale: f32,
        zero_point: Option<(DataType, f64)>,
        output: &str,
    ) -> usize {
        self.q_or_dq(DQ_OP_NAME, input, scale, zero_point, output)
    }

    fn q_or_dq(
        &mut self,
        op: &str,
        input: &str,
        scale: f32,
        zero_point: Option<(DataType, f64)>,
        output: &str,
    ) -> usize {
        let scale = self.scalar(DataType::F32, f64::from(scale));
        let zp = zero_point.map(|(dtype, value)| self.scalar(dtype, value));
        let mut inputs = vec![input, scale.as_str()];
        if let Some(zp) = &zp {
            inputs.push(zp);
        }
        let domain = self.qdq_domain();
        self.node_in(domain, op, &inputs, &[output])
    }

    /// A Q node and a DQ node after it, as the original's `AddQDQNodePair`; the output of the DQ node.
    pub(super) fn qdq_pair(&mut self, input: &str, scale: f32, zp: (DataType, f64)) -> String {
        let q = self.intermediate();
        self.q(input, scale, Some(zp), &q);
        let dq = self.intermediate();
        self.dq(&q, scale, Some(zp), &dq);
        dq
    }

    /// The graph with its types inferred, and its weights.
    pub(super) fn build(self) -> (Graph, Vec<Weight<'static>>) {
        let model = Model {
            opsets: vec![
                Opset { domain: String::new(), version: self.opset },
                Opset { domain: CONTRIB.to_string(), version: 1 },
            ],
            graph: self.b.graph,
            functions: Vec::new(),
        };
        let model = infer_model(&model, &self.b.weights).expect("the types are inferred");
        (model.graph, self.b.weights)
    }
}

/// The bytes of a graph file of `qdq/testdata`.
macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/optimize/qdq/testdata/",
            $name,
            ".onnx"
        ))
    };
}
pub(super) use graph_file;

/// A graph file of the original loaded with its types inferred, and its weights.
pub(super) fn load_graph(bytes: &'static [u8]) -> (Graph, Vec<Weight<'static>>) {
    let loaded =
        crate::model::load(bytes, &crate::onnx::Limits::default(), &crate::onnx::NoExternalFiles)
            .expect("the model loads");
    let model = infer_model(&loaded.model, &loaded.weights).expect("the types are inferred");
    (model.graph, loaded.weights)
}

/// A graph file whose opsets import domains out of the port (FR-090) that no node of the file uses: the load refuses
/// the file and the case runs on the file without those opsets. The checks of the load still refuse a node of one.
pub(super) fn load_graph_without_unused_opsets(
    bytes: &'static [u8],
) -> (Graph, Vec<Weight<'static>>) {
    let limits = crate::onnx::Limits::default();
    let refused = crate::model::load(bytes, &limits, &crate::onnx::NoExternalFiles);
    assert!(refused.is_err(), "the load refuses the opsets out of the port");
    let mut model = crate::onnx::proto::parse_model(bytes, &limits, &crate::onnx::NoExternalFiles)
        .expect("the file parses");
    model.opset_import.retain(|o| {
        let domain = crate::onnx::normalize_domain(o.domain);
        domain == STANDARD || teseladb_names::ONNX_DOMAINS.contains(&domain)
    });
    crate::onnx::check_model(&model).expect("the file without those opsets passes its checks");
    let loaded = crate::model::from_onnx(model).expect("the model loads");
    let model = infer_model(&loaded.model, &loaded.weights).expect("the types are inferred");
    (model.graph, loaded.weights)
}

/// The order the original's graph viewer gives the nodes: a walk back from the nodes no node reads, the last of them
/// first, the inputs of a node by index (`graph_viewer.cc`, `Graph::ReverseDFSFrom`).
pub(super) fn viewer_order(g: &Graph) -> Vec<usize> {
    let editor = crate::optimize::graph_edit::Editor::new(g.clone());
    let count = g.nodes.len();
    let inputs: Vec<std::collections::BTreeSet<usize>> =
        (0..count).map(|n| editor.input_edges(n).iter().map(|e| e.src).collect()).collect();
    let mut has_consumer = vec![false; count];
    for &p in inputs.iter().flatten() {
        has_consumer[p] = true;
    }
    let mut stack: Vec<(usize, bool)> =
        (0..count).filter(|&n| !has_consumer[n]).map(|n| (n, false)).collect();
    let mut visited = vec![false; count];
    let mut order = Vec::with_capacity(count);
    while let Some((n, leave)) = stack.pop() {
        if leave {
            order.push(n);
            continue;
        }
        if visited[n] {
            continue;
        }
        visited[n] = true;
        stack.push((n, true));
        stack.extend(inputs[n].iter().filter(|&&p| !visited[p]).map(|&p| (p, false)));
    }
    order
}

/// The graph with its nodes in the order the original writes them to a model file, the order of its graph viewer: its
/// tester writes the graph it builds to a file and its session loads that file.
pub(super) fn as_written(mut g: Graph) -> Graph {
    let order = viewer_order(&g);
    let mut nodes: Vec<Option<crate::model::Node>> = g.nodes.drain(..).map(Some).collect();
    g.nodes = order.into_iter().filter_map(|i| nodes[i].take()).collect();
    g
}

/// The operators of the graph in the order of the original's graph viewer, those of a domain other than the standard
/// one with the domain in front, as the original's `GetNodeOpTypesInTopologicalOrder` with domains.
pub(super) fn op_types_in_order(g: &Graph) -> Vec<String> {
    viewer_order(g)
        .into_iter()
        .map(|i| {
            let n = &g.nodes[i];
            let domain = crate::onnx::normalize_domain(&n.domain);
            if domain.is_empty() { n.op_type.clone() } else { format!("{domain}.{}", n.op_type) }
        })
        .collect()
}

/// How many nodes of an operator of a domain the graph has, those of its subgraphs included.
pub(super) fn count_in(graph: &Graph, domain: &str, op: &str) -> usize {
    let domain = crate::onnx::normalize_domain(domain);
    graph
        .nodes
        .iter()
        .map(|n| {
            usize::from(n.op_type == op && crate::onnx::normalize_domain(&n.domain) == domain)
                + n.subgraphs().map(|g| count_in(g, domain, op)).sum::<usize>()
        })
        .sum()
}

/// How many nodes of a standard operator the graph has.
pub(super) fn count(graph: &Graph, op: &str) -> usize {
    count_in(graph, STANDARD, op)
}

/// How many Q nodes of the domain of the case the graph has, as the original's `GetQDQOpKeys`.
pub(super) fn q_count(graph: &Graph, contrib: bool) -> usize {
    count_in(graph, if contrib { CONTRIB } else { STANDARD }, Q_OP_NAME)
}

/// How many DQ nodes of the domain of the case the graph has.
pub(super) fn dq_count(graph: &Graph, contrib: bool) -> usize {
    count_in(graph, if contrib { CONTRIB } else { STANDARD }, DQ_OP_NAME)
}

/// The graph passes the check of structure of the load.
pub(super) fn assert_checks(graph: &Graph, weights: &[Weight<'_>]) {
    let model = Model { opsets: Vec::new(), graph: graph.clone(), functions: Vec::new() };
    check_model(&model, weights.len(), &GraphLimits::default())
        .expect("the graph passes its checks");
}

/// Runs transformers in the original manager's steps and checks the graph; whether one changed it.
pub(super) fn run(
    transformers: &[&dyn GraphTransformer],
    graph: &mut Graph,
    weights: &mut Vec<Weight<'_>>,
) -> bool {
    let modified =
        apply_transformers(transformers, graph, weights, STEPS).expect("the transformers apply");
    assert_checks(graph, weights);
    modified
}

/// The options of the original's session the tests set.
#[derive(Clone, Copy, Default)]
pub(super) struct Options {
    /// `session.disable_quant_qdq`: no optimizer of quantization at level 1, nor the selectors and actions of level 2.
    pub(super) disable_quant_qdq: bool,
    /// The original's `QDQIsInt8Allowed` of the build (true on ARM): without it level 2 turns signed 8-bit pairs into
    /// unsigned ones before the selectors and actions.
    pub(super) int8_allowed: bool,
    /// `session.x64quantprecision` of the original's x86 build: level 2 also turns the `i8` weights of lone DQ nodes
    /// into `u8` ones.
    pub(super) avx2_precision_mode: bool,
}

/// The optimizers of quantization of the original's level 1, after the unique DQ nodes the session ensures before
/// the levels, in its order; then `extra`, as the original's tester registers a transformer at the level it checks.
/// Every one-change copy of the graph runs them first and must still pass the graph's checks (FR-126, T374).
pub(super) fn level1(
    graph: &mut Graph,
    weights: &mut Vec<Weight<'_>>,
    options: Options,
    extra: &[&dyn GraphTransformer],
) {
    crate::optimize::mutation_tests::sweep_mutations(graph, weights, &|g, w| {
        level1_once(g, w, options, extra);
    });
    level1_once(graph, weights, options, extra);
}

/// One run of [`level1`] over the graph.
fn level1_once(
    graph: &mut Graph,
    weights: &mut Vec<Weight<'_>>,
    options: Options,
    extra: &[&dyn GraphTransformer],
) {
    let unique = EnsureUniqueDqForNodeUnit;
    let double = DoubleQdqPairsRemover;
    let where_dummy = WhereDummyDq;
    let propagation = QdqPropagationTransformer;
    let weight_bias = WeightBiasQuantization;
    if !options.disable_quant_qdq {
        run(&[&unique], graph, weights);
    }
    let mut transformers: Vec<&dyn GraphTransformer> = vec![&double];
    if !options.disable_quant_qdq {
        transformers.extend([
            &propagation as &dyn GraphTransformer,
            &weight_bias,
            &unique,
            &where_dummy,
        ]);
    }
    run(&transformers, graph, weights);
    if !extra.is_empty() {
        run(extra, graph, weights);
    }
}

/// A built graph after [`level1`] with `QDQSelectorActionTransformer` registered, as the original's tester runs it
/// when given that transformer; `int8` is the value of the original's `QDQIsInt8Allowed`.
pub(super) fn with_selector_actions(t: QdqBuilder, int8: bool) -> Graph {
    let (mut g, mut w) = t.build();
    let transformer = super::QdqSelectorActionTransformer::new(int8);
    level1(&mut g, &mut w, Options::default(), &[&transformer]);
    g
}

/// The level 1 of [`level1`] and the optimizers of quantization of the original's level 2 that these cases reach, in
/// its order: the rules that fuse a Clip or a Relu into the Q after it, the turn of signed 8-bit pairs into unsigned
/// ones and the selectors and actions, the fusions of the integer matrix products and the final cleanup of DQ and Q
/// pairs.
/// Every one-change copy of the graph runs them first and must still pass the graph's checks (FR-126, T374).
pub(super) fn level2(graph: &mut Graph, weights: &mut Vec<Weight<'_>>, options: Options) {
    crate::optimize::mutation_tests::sweep_mutations(graph, weights, &|g, w| {
        level2_once(g, w, options);
    });
    level2_once(graph, weights, options);
}

/// One run of [`level2`] over the graph.
fn level2_once(graph: &mut Graph, weights: &mut Vec<Weight<'_>>, options: Options) {
    level1_once(graph, weights, options, &[]);
    let mut rules = RuleBasedTransformer::new("Level2_RuleBasedTransformer");
    rules.register(Box::new(ClipQuantFusion));
    rules.register(Box::new(ReluQuantFusion));
    let s8_to_u8 = super::QdqS8ToU8Transformer { weights_to_u8: options.avx2_precision_mode };
    let selector_actions = super::QdqSelectorActionTransformer::new(options.int8_allowed);
    let cleanup = QdqFinalCleanup { enable_q_dq_cleanup: false };
    let integer_to_float = super::MatMulIntegerToFloatFusion;
    let dynamic = super::DynamicQuantizeMatMulFusion;
    let mut transformers: Vec<&dyn GraphTransformer> = vec![&rules];
    if !options.disable_quant_qdq {
        if !options.int8_allowed {
            transformers.push(&s8_to_u8);
        }
        transformers.push(&selector_actions);
    }
    transformers.extend([&integer_to_float as &dyn GraphTransformer, &dynamic, &cleanup]);
    run(&transformers, graph, weights);
}
