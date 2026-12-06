// Origin: 72ab60f9694c49c22eb686d7c826e211a1689109e0dba383c59ecffd9a330b0e
//! The original's cases that read a graph of its test data (`test/testdata`): regressions of its issue tracker, the
//! repairs of the quantization units with a dequantization per axis, and the weights two operators share. The original
//! loads each graph in a session; where it calls the transpose optimization itself, so does the case. It also runs the
//! graph before and after and compares the results; that comparison is the optimization pipeline's (T296), which has
//! the operator kernels. Here the case checks what the original checks of the optimized graph, the graph still passes
//! the check of structure of the load and its types infer again, and where the whole graph is constant, the values the
//! optimized graph computes are the original graph's.
//!
//! The graph of `ConstantFoldTransposeAndSqueezeOutputCorrectness` imports opsets of the original's own domains that
//! no node uses; it is built here as the file describes it.

use std::collections::BTreeSet;

use super::super::api::Api;
use super::super::core::{CostCheckFn, CostCheckResult, Ctx};
use super::super::optimize::optimize_impl;
use super::super::util::{channel_first_to_last_perm, channel_last_to_first_perm};
use super::{STEPS, TransposeOptimizer, count};
use crate::model::check::{GraphLimits, check_model};
use crate::model::{AttrValue, Graph, Model, Node, Opset, Weight, from_onnx};
use crate::onnx::{self, Limits, NoExternalFiles};
use crate::optimize::graph_edit::Editor;
use crate::optimize::rule::{GraphTransformer, apply_transformers};
use crate::optimize::tests::{Builder, ty};
use crate::shape::infer_model;
use crate::tensor::DataType;

macro_rules! graph_file {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/optimize/transpose/testdata/",
            $name,
            ".onnx"
        ))
    };
}

/// A loaded graph with its weights and the opsets of its model.
struct Loaded {
    graph: Graph,
    weights: Vec<Weight<'static>>,
    opsets: Vec<Opset>,
}

impl Loaded {
    /// The standard opset of the model.
    fn opset(&self) -> i64 {
        self.opsets.iter().find(|o| o.domain.is_empty()).map_or(0, |o| o.version)
    }

    /// The graph passes the check of structure of the load and its types infer again.
    fn check(&self) {
        let model =
            Model { opsets: self.opsets.clone(), graph: self.graph.clone(), functions: Vec::new() };
        check_model(&model, self.weights.len(), &GraphLimits::default())
            .expect("the graph passes its checks");
        infer_model(&model, &self.weights).expect("the types infer again");
    }

    /// The original's `Optimize` called on the graph by the case, with its default cost check or `cost_check`.
    /// Whether the graph changed.
    fn optimize_once(&mut self, cost_check: Option<CostCheckFn>) -> bool {
        let opset = self.opset();
        let mut editor = Editor::new(std::mem::take(&mut self.graph));
        let modified = {
            let api = Api::new(&mut editor, &mut self.weights, opset);
            let mut ctx = Ctx { api, opset, cost_check, cpu: false };
            optimize_impl(&mut ctx)
        };
        self.graph = editor.into_graph();
        self.reinfer();
        modified
    }

    /// The optimizers of level 1 the session runs when it is initialized, as far as they concern the case: the
    /// transpose optimizer, run by the transformer manager until the graph stops changing.
    fn initialize(&mut self) {
        let optimizer = TransposeOptimizer::basic();
        let transformers: [&dyn GraphTransformer; 1] = [&optimizer];
        apply_transformers(&transformers, &mut self.graph, &mut self.weights, STEPS)
            .expect("the optimizer applies");
        self.reinfer();
    }

    fn reinfer(&mut self) {
        let model = Model {
            opsets: self.opsets.clone(),
            graph: std::mem::take(&mut self.graph),
            functions: Vec::new(),
        };
        self.graph = infer_model(&model, &self.weights).expect("the types are inferred").graph;
    }
}

/// A graph of the original's test data, loaded and with its types inferred, as the original's `Model::Load`.
fn load(bytes: &'static [u8]) -> Loaded {
    let model =
        onnx::read_model(bytes, &Limits::default(), &NoExternalFiles).expect("the model reads");
    let loaded = from_onnx(model).expect("the model loads");
    let model = infer_model(&loaded.model, &loaded.weights).expect("the types are inferred");
    Loaded { opsets: loaded.model.opsets, graph: model.graph, weights: loaded.weights }
}

/// The node of a name.
fn named<'g>(graph: &'g Graph, name: &str) -> &'g Node {
    graph.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("a node {name}"))
}

/// The only node of an operator.
fn only<'g>(graph: &'g Graph, op: &str) -> &'g Node {
    let mut nodes = graph.nodes.iter().filter(|n| n.op_type == op);
    let node = nodes.next().unwrap_or_else(|| panic!("a node {op}"));
    assert!(nodes.next().is_none(), "one node {op}");
    node
}

/// The node that writes the first input of `node`, as the original's `InputNodesBegin`.
fn input_node<'g>(graph: &'g Graph, node: &Node) -> &'g Node {
    let value = node.inputs[0].expect("an input");
    graph.nodes.iter().find(|n| n.outputs.contains(&Some(value))).expect("a producer")
}

/// The first node that reads the first output of `node`, as the original's `OutputNodesBegin`.
fn output_node<'g>(graph: &'g Graph, node: &Node) -> &'g Node {
    let value = node.outputs[0].expect("an output");
    graph.nodes.iter().find(|n| n.inputs.contains(&Some(value))).expect("a consumer")
}

/// The original's `GetQOrDQAxis`: the `axis` of a quantization node, 1 when it has none.
fn q_or_dq_axis(node: &Node) -> i64 {
    node.attribute("axis").map_or(1, |a| match a.value {
        AttrValue::Int(axis) => axis,
        _ => panic!("an axis of integer type"),
    })
}

/// The original's `RegressionTest_GitHubIssue9671`: the optimizations of the transposes complete in level 1.
#[test]
fn regression_issue_9671() {
    let mut g = load(graph_file!("gh_issue_9671"));
    g.initialize();
    g.check();
}

/// The original's `RegressionTest_GitHubIssue10305`: the optimizer keeps the node that writes an implicit input of a
/// subgraph.
#[test]
fn regression_issue_10305() {
    let mut g = load(graph_file!("ort_github_issue_10305"));
    g.initialize();
    g.check();
}

/// A tensor the case computes: its dimensions and its elements, those of 8 bits without sign held as numbers.
type Computed = (Vec<usize>, Vec<f32>);

/// The values of the graph's single output when every input is a weight, computed node by node in the order of the
/// graph: DequantizeLinear and QuantizeLinear per tensor or per axis of 8 bits without sign, and Transpose, the
/// operators the graphs of issue 12151 have before and after the optimizer.
fn constant_output(g: &Loaded) -> Vec<f32> {
    let mut computed: Vec<Option<Computed>> = vec![None; g.graph.values.len()];
    for init in &g.graph.initializers {
        let w = &g.weights[init.tensor as usize];
        let values = match w.dtype {
            DataType::F32 => {
                w.data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
            }
            DataType::U8 => w.data.iter().map(|&q| f32::from(q)).collect(),
            other => panic!("a weight of a type the case does not compute: {other:?}"),
        };
        computed[init.value as usize] = Some((w.dims.clone(), values));
    }
    for node in &g.graph.nodes {
        let input = |i: usize| -> &Computed {
            computed[node.inputs[i].expect("an input") as usize].as_ref().expect("a computed input")
        };
        let result = match node.op_type.as_str() {
            "DequantizeLinear" | "QuantizeLinear" => {
                let (dims, x) = input(0);
                let (_, scales) = input(1);
                let (_, zero_points) = input(2);
                let per_axis = scales.len() > 1;
                let rank = i64::try_from(dims.len()).expect("a rank");
                let axis = q_or_dq_axis(node);
                let axis =
                    usize::try_from(if axis < 0 { axis + rank } else { axis }).expect("an axis");
                let inner: usize = if per_axis { dims[axis + 1..].iter().product() } else { 1 };
                let channel = |i: usize| if per_axis { (i / inner) % dims[axis] } else { 0 };
                let dequantize = node.op_type == "DequantizeLinear";
                let values = x
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let c = channel(i);
                        if dequantize {
                            (v - zero_points[c]) * scales[c]
                        } else {
                            ((v / scales[c]).round_ties_even() + zero_points[c]).clamp(0.0, 255.0)
                        }
                    })
                    .collect();
                (dims.clone(), values)
            }
            "Transpose" => {
                let (dims, values) = input(0);
                let perm: Vec<usize> = node
                    .attribute("perm")
                    .and_then(|a| a.as_ints())
                    .expect("a perm")
                    .iter()
                    .map(|&p| usize::try_from(p).expect("an axis"))
                    .collect();
                transpose(dims, values, &perm)
            }
            other => panic!("an operator the case does not compute: {other}"),
        };
        computed[node.outputs[0].expect("an output") as usize] = Some(result);
    }
    computed[g.graph.outputs[0] as usize].clone().expect("the output is computed").1
}

fn transpose(dims: &[usize], values: &[f32], perm: &[usize]) -> (Vec<usize>, Vec<f32>) {
    let out_dims: Vec<usize> = perm.iter().map(|&p| dims[p]).collect();
    let strides: Vec<usize> =
        (0..dims.len()).map(|i| dims[i + 1..].iter().product::<usize>()).collect();
    let mut out = Vec::with_capacity(values.len());
    for i in 0..values.len() {
        let mut rest = i;
        let mut src = 0;
        for (k, &p) in perm.iter().enumerate() {
            let below: usize = out_dims[k + 1..].iter().product();
            src += (rest / below) * strides[p];
            rest %= below;
        }
        out.push(values[src]);
    }
    (out_dims, out)
}

/// The original's `RegressionTest_GitHubIssue12151` and its variant of a negative axis: the transpose moved above a
/// DequantizeLinear per axis gets the axis the permutation gives it, so the graph computes the same values.
fn issue_12151(bytes: &'static [u8]) {
    let mut g = load(bytes);
    let before = constant_output(&g);
    g.initialize();
    g.check();
    assert_eq!(constant_output(&g), before);
}

#[test]
fn regression_issue_12151() {
    issue_12151(graph_file!("ort_github_issue_12151"));
}

#[test]
fn regression_issue_12151_negative_dq_axis() {
    issue_12151(graph_file!("ort_github_issue_12151_neg_dq_axis"));
}

/// The original's custom cost check of `ConstantFoldTransposeAndSqueezeOutputCorrectness`: it pushes every transpose
/// from channels last to first or back.
fn push_channel_transposes(
    _: &Api<'_, '_, '_>,
    _: usize,
    perm: &[i64],
    _: &BTreeSet<u32>,
) -> CostCheckResult {
    if perm == channel_first_to_last_perm(perm.len())
        || perm == channel_last_to_first_perm(perm.len())
    {
        CostCheckResult::PushTranspose
    } else {
        CostCheckResult::FallThrough
    }
}

fn q_node(b: &mut Builder, name: &str, inputs: &[&str], output: &str) {
    let n = b.node_in("", 19, name, "QuantizeLinear", inputs, &[output]);
    b.attribute(n, "saturate", AttrValue::Int(1));
    b.attribute(n, "axis", AttrValue::Int(1));
}

fn dq_node(b: &mut Builder, name: &str, inputs: &[&str], output: &str) {
    let n = b.node_in("", 19, name, "DequantizeLinear", inputs, &[output]);
    b.attribute(n, "axis", AttrValue::Int(1));
}

/// The graph of the original's `layout_transform_const_folding.qdq.onnx`: a weight per channel shared by two Mul
/// nodes, one of them after a transpose to channels first and before a Conv.
fn const_folding_graph() -> Loaded {
    let mut b = Builder::named("graph");
    let f = |dims: &[usize]| ty(DataType::F32, dims);
    b.input("input0", f(&[1, 3, 3, 3]));
    b.input("input1", f(&[1, 3, 3, 3]));
    b.output("output0");
    b.output("output1");
    b.u8_weight("input0_zero_point", 0);
    b.weight(
        "conv_weight_quantized",
        DataType::U8,
        &[1, 3, 2, 2],
        vec![139, 0, 104, 109, 161, 173, 202, 141, 106, 255, 149, 152],
    );
    b.f32_weight("const_1_weight_scale", &[], &[0.003_921_569]);
    b.u8_weight("const_1_weight_zero_point", 0);
    b.weight("const_1_weight_quantized", DataType::U8, &[3], vec![255, 255, 255]);
    b.u8_weight("mul0_out_zero_point", 0);
    b.f32_weight("mul0_out_scale", &[], &[0.003_920_418]);
    b.u8_weight("input1_zero_point", 0);
    b.f32_weight("input1_scale", &[], &[0.003_881_006]);
    b.u8_weight("output1_zero_point", 0);
    b.u8_weight("conv_weight_zero_point", 194);
    b.u8_weight("output0_zero_point", 255);
    b.f32_weight("output0_scale", &[], &[0.027_359_987]);
    b.f32_weight("conv_weight_scale", &[], &[0.014_759_201]);
    let shared = ["const_1_weight_quantized", "const_1_weight_scale", "const_1_weight_zero_point"];
    dq_node(&mut b, "const_1_weight_DequantizeLinear/duplicated", &shared, "c1_dup");
    q_node(
        &mut b,
        "input0_QuantizeLinear",
        &["input0", "mul0_out_scale", "input0_zero_point"],
        "i0_q",
    );
    dq_node(
        &mut b,
        "input0_DequantizeLinear",
        &["i0_q", "mul0_out_scale", "input0_zero_point"],
        "i0_dq",
    );
    let t = b.node_in("", 19, "transpose_node", "Transpose", &["i0_dq"], &["transpose_out"]);
    b.attribute(t, "perm", AttrValue::Ints(vec![0, 3, 1, 2]));
    q_node(
        &mut b,
        "transpose_out_QuantizeLinear",
        &["transpose_out", "mul0_out_scale", "input0_zero_point"],
        "t_q",
    );
    dq_node(
        &mut b,
        "transpose_out_DequantizeLinear",
        &["t_q", "mul0_out_scale", "input0_zero_point"],
        "t_dq",
    );
    b.node_in("", 19, "mul0_node", "Mul", &["t_dq", "c1_dup"], &["mul0_out"]);
    q_node(
        &mut b,
        "mul0_out_QuantizeLinear",
        &["mul0_out", "mul0_out_scale", "mul0_out_zero_point"],
        "m_q",
    );
    dq_node(
        &mut b,
        "mul0_out_DequantizeLinear",
        &["m_q", "mul0_out_scale", "mul0_out_zero_point"],
        "m_dq",
    );
    let conv_w = ["conv_weight_quantized", "conv_weight_scale", "conv_weight_zero_point"];
    dq_node(&mut b, "conv_weight_DequantizeLinear", &conv_w, "w_dq");
    let conv = b.node_in("", 19, "conv_node", "Conv", &["m_dq", "w_dq"], &["o0_in"]);
    b.attribute(conv, "group", AttrValue::Int(1));
    b.attribute(conv, "auto_pad", AttrValue::String(b"NOTSET".to_vec()));
    q_node(
        &mut b,
        "output0_QuantizeLinear",
        &["o0_in", "output0_scale", "output0_zero_point"],
        "o0_q",
    );
    dq_node(
        &mut b,
        "output0_DequantizeLinear",
        &["o0_q", "output0_scale", "output0_zero_point"],
        "output0",
    );
    q_node(
        &mut b,
        "input1_QuantizeLinear",
        &["input1", "input1_scale", "input1_zero_point"],
        "i1_q",
    );
    dq_node(
        &mut b,
        "input1_DequantizeLinear",
        &["i1_q", "input1_scale", "input1_zero_point"],
        "i1_dq",
    );
    dq_node(&mut b, "const_1_weight_DequantizeLinear", &shared, "c1");
    b.node_in("", 19, "mul1_node", "Mul", &["i1_dq", "c1"], &["o1_in"]);
    q_node(
        &mut b,
        "output1_QuantizeLinear",
        &["o1_in", "input1_scale", "output1_zero_point"],
        "o1_q",
    );
    dq_node(
        &mut b,
        "output1_DequantizeLinear",
        &["o1_q", "input1_scale", "output1_zero_point"],
        "output1",
    );
    let opsets = vec![Opset { domain: String::new(), version: 19 }];
    let model = Model { opsets: opsets.clone(), graph: b.graph, functions: Vec::new() };
    let graph = infer_model(&model, &b.weights).expect("the types are inferred").graph;
    Loaded { graph, weights: b.weights, opsets }
}

/// The original's `ConstantFoldTransposeAndSqueezeOutputCorrectness`: the weight shared by two Mul nodes is unsqueezed
/// and transposed in place for one, and the Transpose and Squeeze put before the other are folded.
#[test]
fn constant_fold_transpose_and_squeeze_output_correctness() {
    let mut g = const_folding_graph();
    assert!(g.optimize_once(Some(push_channel_transposes)));
    g.check();
    assert_eq!(count(&g.graph, "Squeeze"), 0, "the Squeeze nodes are folded");
    assert_eq!(count(&g.graph, "Transpose"), 1, "only the transpose that was there stays");
}

/// The original's `FixQDQNodeUnitWithPerAxisDQUnsqueezeTranspose`: DQ (axis 0) -> Unsqueeze -> Transpose becomes
/// DQ (axis 0) -> Unsqueeze -> Q (axis 3) -> DQ (axis 3) -> Transpose -> Q (axis 1) -> DQ (axis 1).
#[test]
fn fix_qdq_node_unit_with_per_axis_dq_unsqueeze_transpose() {
    let mut g = load(graph_file!("transpose_optimizer_qdq_fixup_unsqueeze_per_axis_dq"));
    assert!(g.optimize_once(None));
    g.check();
    assert_eq!(count(&g.graph, "Unsqueeze"), 1, "an Unsqueeze added to the weight of the Mul");
    assert_eq!(count(&g.graph, "Transpose"), 1, "the transposes of input and output cancel");
    let unsqueeze = only(&g.graph, "Unsqueeze");
    assert_eq!(q_or_dq_axis(input_node(&g.graph, unsqueeze)), 0);
    assert_eq!(q_or_dq_axis(output_node(&g.graph, unsqueeze)), 3);
    let transpose = only(&g.graph, "Transpose");
    assert_eq!(q_or_dq_axis(output_node(&g.graph, transpose)), 1);
}

/// The original's `RemoveEmptyDQQAtGraphOutput`: Op -> DQ -> Q -> graph output becomes Op -> graph output.
#[test]
fn remove_empty_dq_q_at_graph_output() {
    let mut g = load(graph_file!("transpose_optimizer_empty_dq_q_at_graph_output"));
    assert!(g.optimize_once(None));
    g.check();
    assert_eq!(count(&g.graph, "Transpose"), 0, "the transposes of input and output cancel");
    let mul = only(&g.graph, "Mul");
    let last_q = output_node(&g.graph, mul);
    assert_eq!(last_q.op_type, "QuantizeLinear");
    assert_eq!(last_q.outputs[0], Some(g.graph.outputs[0]), "the Q writes the graph's output");
}

/// The original's `InPlaceUnsqueezeTransposePerAxisDQ`: the weight of a DequantizeLinear per axis is unsqueezed and
/// transposed in place.
#[test]
fn in_place_unsqueeze_transpose_per_axis_dq() {
    let mut g = load(graph_file!("transpose_optimizer_in_place_transpose_unsqueeze_per_axis_dq"));
    assert!(g.optimize_once(None));
    g.check();
    assert_eq!(count(&g.graph, "Unsqueeze"), 0, "the weight is unsqueezed in place");
    assert_eq!(count(&g.graph, "Transpose"), 0, "the weight is transposed in place");
}

/// The original's `CancelTransposeBeforePerAxisDQ`: input1 -> Transpose -> DQ (axis -1) -> Mul becomes
/// input1 -> DQ (axis 1) -> Mul.
#[test]
fn cancel_transpose_before_per_axis_dq() {
    let mut g = load(graph_file!("transpose_optimizer_cancel_transpose_per_axis_dq"));
    assert!(g.optimize_once(None));
    g.check();
    assert_eq!(count(&g.graph, "Transpose"), 0, "every transpose cancels");
    assert_eq!(q_or_dq_axis(named(&g.graph, "dq_mul_input_1")), 1);
}

/// The original's `CancelSqueezeBeforePerAxisDQ`: input1 -> Squeeze -> DQ (axis 0) -> Mul becomes
/// input1 -> DQ (axis 3) -> Mul.
#[test]
fn cancel_squeeze_before_per_axis_dq() {
    let mut g = load(graph_file!("transpose_optimizer_cancel_squeeze_per_axis_dq"));
    assert!(g.optimize_once(None));
    g.check();
    assert_eq!(count(&g.graph, "Squeeze"), 0, "the Squeeze cancels with the Unsqueeze");
    assert_eq!(count(&g.graph, "Unsqueeze"), 0, "no Unsqueeze is added");
    assert_eq!(q_or_dq_axis(named(&g.graph, "dq_mul_input_1")), 3);
}

/// The original's `CheckSharedInitializerHandling`.
fn shared_initializer_handling(bytes: &'static [u8], broadcast: bool) {
    let mut g = load(bytes);
    assert!(g.optimize_once(None));
    g.check();
    assert_eq!(count(&g.graph, "Transpose"), 0, "the transposes are pushed through or cancel");
    if broadcast {
        assert_eq!(count(&g.graph, "Unsqueeze"), 0, "the Unsqueeze nodes cancel");
    }
}

/// The original's `SharedInitializerHandling`: a weight read by three DQ nodes and one read by two Add nodes are
/// changed in place for the first reader, and the transpose added for the others cancels.
#[test]
fn shared_initializer_handling_in_place() {
    shared_initializer_handling(graph_file!("transpose_optimizer_shared_initializers"), false);
}

/// The original's `SharedInitializerHandlingBroadcast`: the same with weights that broadcast.
#[test]
fn shared_initializer_handling_broadcast() {
    shared_initializer_handling(
        graph_file!("transpose_optimizer_shared_initializers_broadcast"),
        true,
    );
}

/// The original's `SharedInitializerHandlingBroadcast2`: the estimate looks past DQ -> Squeeze to the transpose of a
/// shared weight.
#[test]
fn shared_initializer_handling_broadcast_2() {
    let mut g = load(graph_file!("transpose_optimizer_shared_initializers_broadcast2"));
    assert!(g.optimize_once(None));
    g.check();
    assert_eq!(count(&g.graph, "Transpose"), 3, "the two X inputs and cond_in_1 are transposed");
    assert_eq!(count(&g.graph, "Unsqueeze"), 2, "the two X inputs are unsqueezed");
}
