// Origin: 78502c3bf3707d5bed7054aed3c38fa2382821d04ebbde41d18a2af2e1f1dc37
//! The original's cases of `GemmActivationFusion`, `ConvActivationFusion` and `ConvAddActivationFusion` (026 T289,
//! FR-126, FR-128), for its CPU, the executor's device. `fusion/conv_add.onnx` names the original's own domain in its
//! opsets: it is built here with its nodes. The original's check that the fused node keeps an empty device is about
//! its assignment of devices, which this executor does not have: the case keeps its count of nodes.

use super::*;
use crate::optimize::extended::{
    ConvActivationFusion, ConvAddActivationFusion, GemmActivationFusion,
};

fn run(bytes: &'static [u8], transformer: &dyn GraphTransformer) -> Graph {
    let (mut g, mut w) = load_graph(bytes);
    run_levels(&mut g, &mut w, &[&[transformer]]);
    g
}

#[test]
fn gemm_relu_three_input() {
    let g = run(graph_file!("matmul_add_fusion/3Input/gemm_relu"), &GemmActivationFusion);
    assert_eq!(count(&g, "Relu"), 0);
}

#[test]
fn gemm_leaky_relu_fusion() {
    let g =
        run(graph_file!("gemm_activation_fusion/gemm_activation_fusion"), &GemmActivationFusion);
    assert_eq!(count(&g, "LeakyRelu"), 0);
    assert_eq!(count(&g, "Gemm"), 0);
    assert_eq!(count(&g, &contrib("FusedGemm")), 1);
}

#[test]
fn fuse_cuda_conv_add_relu_identity() {
    // On the CPU the activation fusion leaves a Conv read by an Add as it is.
    let g = run(graph_file!("fusion/conv_add_relu_identity"), &ConvActivationFusion::default());
    for op in ["Add", "Relu", "Identity"] {
        assert_eq!(count(&g, op), 1, "{op}");
    }
}

/// The original's `fusion/conv_add.onnx`: a `Conv` of `X` `[1, 1, 3, 3]` by `W` `[2, 1, 2, 2]` with bias `B` `[2]`,
/// and the `Add` of `A` `[1, 2, 2, 2]`.
fn conv_add() -> (Graph, Vec<Weight<'static>>) {
    const OPSET: i64 = 14;
    let mut b = Builder::named("conv_add");
    b.input("X", ty(DataType::F32, &[1, 1, 3, 3]));
    b.input("W", ty(DataType::F32, &[2, 1, 2, 2]));
    b.input("B", ty(DataType::F32, &[2]));
    b.input("A", ty(DataType::F32, &[1, 2, 2, 2]));
    b.node_in("", OPSET, "", "Conv", &["X", "W", "B"], &["C"]);
    b.node_in("", OPSET, "", "Add", &["C", "A"], &["Y"]);
    b.output("Y");
    infer(b, OPSET)
}

#[test]
fn fuse_cuda_conv_add() {
    let (mut g, mut w) = conv_add();
    assert_eq!(count(&g, "Add"), 1);
    run_levels(&mut g, &mut w, &[&[&ConvActivationFusion::default()]]);
    assert_eq!(count(&g, "Add"), 1);
}

#[test]
fn fuse_cpu_conv_add_relu() {
    let g = run(graph_file!("fusion/conv_add_relu"), &ConvAddActivationFusion::default());
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Relu"), 0);
}

#[test]
fn fuse_cpu_conv_add_relu_identity() {
    let g = run(graph_file!("fusion/conv_add_relu_identity"), &ConvAddActivationFusion::default());
    assert_eq!(count(&g, "Add"), 0);
    assert_eq!(count(&g, "Relu"), 1);
    assert_eq!(count(&g, "Identity"), 1);
}

#[test]
fn fuse_cpu_conv_add() {
    let (mut g, mut w) = conv_add();
    run_levels(&mut g, &mut w, &[&[&ConvAddActivationFusion::default()]]);
    assert_eq!(count(&g, "Add"), 0);
}

#[test]
fn fuse_conv_activation() {
    let cases: [(&[u8], &str); 7] = [
        (graph_file!("fusion/conv_relu"), "Relu"),
        (graph_file!("fusion/conv_relu_opset12"), "Relu"),
        (graph_file!("fusion/conv_clip"), "Clip"),
        (graph_file!("fusion/conv_sigmoid"), "Sigmoid"),
        (graph_file!("fusion/conv_tanh"), "Tanh"),
        (graph_file!("fusion/conv_leakyrelu"), "LeakyRelu"),
        (graph_file!("fusion/conv_hardsigmoid"), "HardSigmoid"),
    ];
    for (bytes, op) in cases {
        let (mut g, mut w) = load_graph(bytes);
        assert!(count(&g, op) >= 1, "{op}");
        run_levels(&mut g, &mut w, &[&[&ConvActivationFusion::default()]]);
        assert_eq!(count(&g, op), 0, "{op}");
    }
}

/// A `Conv` of `X` by `W` (with bias `B` of two channels when `bias`), and the `Add` of `A` of `a_dims`; the
/// convolution's input of `dims` and element type `dtype`; `edit` changes the graph after its types are inferred.
struct ConvAddCase {
    x: Vec<usize>,
    a: Vec<usize>,
    dtype: DataType,
    bias: bool,
    /// Whether the `Add` reads a `Relu` of `A` as its first input.
    relu_first: bool,
}

impl ConvAddCase {
    fn new() -> ConvAddCase {
        ConvAddCase {
            x: vec![1, 1, 3, 3],
            a: vec![1, 2, 2, 2],
            dtype: DataType::F32,
            bias: true,
            relu_first: false,
        }
    }

    /// The count of `Add` nodes after the fusion.
    fn adds_after(&self, edit: impl FnOnce(&mut Graph)) -> usize {
        const OPSET: i64 = 14;
        let kernel: Vec<usize> = [2, 1].into_iter().chain(self.x[2..].iter().map(|_| 2)).collect();
        let mut b = Builder::named("conv_add_case");
        b.input("X", ty(self.dtype, &self.x));
        b.input("W", ty(self.dtype, &kernel));
        b.input("B", ty(self.dtype, &[2]));
        b.input("A", ty(self.dtype, &self.a));
        let conv_inputs: &[&str] = if self.bias { &["X", "W", "B"] } else { &["X", "W"] };
        b.node_in("", OPSET, "conv", "Conv", conv_inputs, &["C"]);
        if self.relu_first {
            b.node_in("", OPSET, "relu", "Relu", &["A"], &["R"]);
            b.node_in("", OPSET, "add", "Add", &["R", "C"], &["Y"]);
        } else {
            b.node_in("", OPSET, "add", "Add", &["C", "A"], &["Y"]);
        }
        b.output("Y");
        let (mut g, mut w) = infer(b, OPSET);
        edit(&mut g);
        run_levels(&mut g, &mut w, &[&[&ConvAddActivationFusion::default()]]);
        count(&g, "Add")
    }
}

#[test]
fn conv_add_activation_fusion_needs_two_inputs_of_four_dimensions() {
    let mut one_d = ConvAddCase::new();
    one_d.x = vec![1, 1, 3];
    one_d.a = vec![1, 2, 2];
    assert_eq!(one_d.adds_after(|_| {}), 1);
    let mut broadcast = ConvAddCase::new();
    broadcast.a = vec![2, 1, 1];
    assert_eq!(broadcast.adds_after(|_| {}), 1);
    let unknown = ConvAddCase::new();
    let unknown_dim = |g: &mut Graph| {
        let id = g.value_id("C").expect("the convolution's output");
        let dims = vec![Dim::Value(1), Dim::Value(2), Dim::Value(2), Dim::Unknown];
        let shape = SymbolicShape::new(dims).ok();
        g.values[id as usize].ty = Some(ValueType { dtype: DataType::F32, shape });
    };
    assert_eq!(unknown.adds_after(unknown_dim), 1);
}

#[test]
fn conv_add_activation_fusion_needs_a_conv_with_bias_of_single_precision() {
    let mut no_bias = ConvAddCase::new();
    no_bias.bias = false;
    assert_eq!(no_bias.adds_after(|_| {}), 1);
    let mut double = ConvAddCase::new();
    double.dtype = DataType::F64;
    assert_eq!(double.adds_after(|_| {}), 1);
    let mut relu_first = ConvAddCase::new();
    relu_first.relu_first = true;
    assert_eq!(relu_first.adds_after(|_| {}), 0);
}

/// Changes the graph's `Conv` with `change`.
fn edit_conv(g: &mut Graph, change: impl FnOnce(&mut crate::model::Node)) {
    change(g.nodes.iter_mut().find(|n| n.op_type == "Conv").expect("the Conv"));
}

/// A `Conv` with a stray `channels_last` attribute fuses into the `FusedConv` the executor runs: the original's
/// `NhwcFusedConv` has no kernel here.
#[test]
fn conv_add_activation_fusion_writes_a_fused_conv_whatever_channels_last_says() {
    for channels_last in [0, 1] {
        let (mut g, mut w) = conv_add();
        edit_conv(&mut g, |n| {
            n.attributes.push(crate::model::Attribute {
                name: "channels_last".to_string(),
                value: AttrValue::Int(channels_last),
            });
        });
        run_levels(&mut g, &mut w, &[&[&ConvAddActivationFusion::default()]]);
        assert_eq!(count(&g, "Add"), 0, "{channels_last}");
        assert_eq!(count(&g, &contrib("FusedConv")), 1, "{channels_last}");
        assert_eq!(count(&g, &contrib("NhwcFusedConv")), 0, "{channels_last}");
    }
}

#[test]
fn conv_add_activation_fusion_refuses_a_conv_with_an_activation() {
    let (mut g, mut w) = conv_add();
    edit_conv(&mut g, |n| {
        n.attributes.push(crate::model::Attribute {
            name: "activation".to_string(),
            value: AttrValue::String(b"Relu".to_vec()),
        });
    });
    run_levels(&mut g, &mut w, &[&[&ConvAddActivationFusion::default()]]);
    assert_eq!(count(&g, "Add"), 1);
}

/// The floats of an attribute of a node.
fn floats(node: &crate::model::Node, name: &str) -> Vec<f32> {
    match node.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Floats(v)) => v.clone(),
        other => panic!("{name} of {}: {other:?}", node.name),
    }
}

#[test]
fn fuse_conv_clip11_activation() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/conv_clip11"));
    assert_eq!(count(&g, "Clip"), 3);
    run_levels(&mut g, &mut w, &[&[&ConvActivationFusion::default()]]);
    assert_eq!(count(&g, "Clip"), 1);
    for node in &g.nodes {
        if node.op_type == "Conv" {
            // The 'min' input of its Clip is a graph input, which may change.
            assert_eq!(node.name, "Conv1");
        }
        if node.op_type == "FusedConv" {
            let params = floats(node, "activation_params");
            match node.name.as_str() {
                "Conv0" => assert_eq!(params, [-1.0, 10.0]),
                "Conv2" => assert_eq!(params, [f32::MIN, f32::MAX]),
                other => panic!("unexpected fused node {other}"),
            }
        }
    }
}

#[test]
fn fuse_conv_activation_pre_ep_assignment_leaves_ep_empty() {
    let g = run(graph_file!("fusion/conv_relu"), &ConvActivationFusion::default());
    assert_eq!(g.nodes.len(), 1);
    assert_eq!(g.nodes[0].op_type, "FusedConv");
}

#[test]
fn fuse_conv_activation_preserving_attributes() {
    let (mut g, mut w) = load_graph(graph_file!("fusion/conv_with_padding_relu"));
    assert_eq!(count(&g, "Relu"), 1);
    run_levels(&mut g, &mut w, &[&[&ConvActivationFusion::default()]]);
    assert_eq!(count(&g, "Relu"), 0);
    assert_eq!(g.nodes.len(), 1);
    let fused = &g.nodes[0];
    assert_eq!(fused.op_type, "FusedConv");
    let ints = |name: &str| match fused.attribute(name).map(|a| &a.value) {
        Some(AttrValue::Ints(v)) => v.clone(),
        other => panic!("{name}: {other:?}"),
    };
    assert_eq!(ints("pads"), [1, 1, 1, 1]);
    assert_eq!(ints("kernel_shape"), [3, 3]);
}
