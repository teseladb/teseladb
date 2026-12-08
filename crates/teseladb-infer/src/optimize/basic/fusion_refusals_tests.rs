//! The Conv and MatMul fusions a built graph does not take (026 FR-126, T374): weights of another type, size or rank
//! than the node they would fold into, a normalization whose epsilon is not a float, inputs that are not weights, and
//! the readers of a normalization that make an attention pattern or not.

use super::fusion::{
    ConvAddFusion, ConvBNFusion, ConvMulFusion, FuseReluClip, GemmSumFusion, MatMulAddFusion,
    MatmulBNFusion,
};
use crate::model::{AttrValue, Graph, Weight};
use crate::optimize::rule::{
    GraphTransformer, RewriteRule, RuleBasedTransformer, apply_transformers,
};
use crate::optimize::tests::{Builder, ty};
use crate::tensor::DataType;

/// The steps of the transformer manager.
const STEPS: usize = 5;

/// A weight of ones of `dtype` and `dims`.
fn ones(b: &mut Builder, name: &str, dtype: DataType, dims: &[usize]) {
    let n: usize = dims.iter().product();
    let data = match dtype {
        DataType::F32 => (0..n).flat_map(|_| 1f32.to_le_bytes()).collect(),
        DataType::F64 => (0..n).flat_map(|_| 1f64.to_le_bytes()).collect(),
        _ => vec![0; n * 4],
    };
    b.weight(name, dtype, dims, data);
}

fn count(g: &Graph, op: &str) -> usize {
    g.nodes.iter().filter(|n| n.op_type == op).count()
}

fn run_rule(rule: Box<dyn RewriteRule>, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    let mut t = RuleBasedTransformer::new("refusals");
    t.register(rule);
    apply_transformers(&[&t], graph, weights, STEPS).expect("the rule applies");
}

fn run_transformer(t: &dyn GraphTransformer, graph: &mut Graph, weights: &mut Vec<Weight<'_>>) {
    apply_transformers(&[t], graph, weights, STEPS).expect("the transformer applies");
}

/// A weight's type and dimensions.
type Spec<'a> = (DataType, &'a [usize]);

/// `Conv(x, w[, bias]) -> op(c, k...)`; whether the rule folded `op` into the Conv.
fn conv_then(
    rule: Box<dyn RewriteRule>,
    op: &str,
    w: Spec<'_>,
    bias: Option<Spec<'_>>,
    next: &[Spec<'_>],
    epsilon: Option<AttrValue>,
) -> bool {
    let mut b = Builder::named("conv");
    b.input("x", ty(DataType::F32, &[1, 1, 4, 4]));
    ones(&mut b, "w", w.0, w.1);
    let mut conv_inputs = vec!["x", "w"];
    if let Some((dtype, dims)) = bias {
        ones(&mut b, "bias", dtype, dims);
        conv_inputs.push("bias");
    }
    b.node_in("", 11, "conv", "Conv", &conv_inputs, &["c"]);
    let names: Vec<String> = (0..next.len()).map(|k| format!("k{k}")).collect();
    for (name, (dtype, dims)) in names.iter().zip(next) {
        ones(&mut b, name, *dtype, dims);
    }
    let mut inputs = vec!["c"];
    inputs.extend(names.iter().map(String::as_str));
    let version = if op == "BatchNormalization" { 15 } else { 14 };
    let node = b.node_in("", version, op, op, &inputs, &["y"]);
    if let Some(eps) = epsilon {
        b.attribute(node, "epsilon", eps);
    }
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    run_rule(rule, &mut g, &mut w);
    count(&g, op) == 0
}

const F32: DataType = DataType::F32;
const F64: DataType = DataType::F64;
const I32: DataType = DataType::I32;
const W4: &[usize] = &[2, 1, 1, 1];
const CH: &[usize] = &[1, 2, 1, 1];

fn conv_add(w: Spec<'_>, bias: Option<Spec<'_>>, k: Spec<'_>) -> bool {
    conv_then(Box::new(ConvAddFusion), "Add", w, bias, &[k], None)
}

fn conv_mul(w: Spec<'_>, bias: Option<Spec<'_>>, k: Spec<'_>) -> bool {
    conv_then(Box::new(ConvMulFusion), "Mul", w, bias, &[k], None)
}

#[test]
fn conv_add_of_weights_that_do_not_fit_stays() {
    assert!(conv_add((F32, W4), None, (F32, CH)));
    assert!(conv_add((F32, W4), Some((F32, &[2])), (F32, CH)));
    assert!(!conv_add((F32, W4), None, (F64, CH)), "another type");
    assert!(!conv_add((F32, &[2, 1]), None, (F32, &[2])), "a weight of two dimensions");
    assert!(!conv_add((F32, W4), None, (F32, &[2, 1])), "no channel axis");
    assert!(!conv_add((I32, W4), None, (I32, CH)), "integers");
    assert!(!conv_add((F32, W4), Some((F64, &[2])), (F32, CH)), "a bias of another type");
    assert!(!conv_add((F32, W4), Some((F32, &[2, 1])), (F32, CH)), "a bias of two dimensions");
    assert!(!conv_add((F32, W4), Some((F32, &[3])), (F32, CH)), "a bias of other channels");
}

#[test]
fn conv_mul_of_weights_that_do_not_fit_stays() {
    assert!(conv_mul((F32, W4), Some((F32, &[2])), (F32, CH)));
    assert!(!conv_mul((F32, W4), None, (F64, CH)), "another type");
    assert!(!conv_mul((I32, W4), None, (I32, CH)), "integers");
    assert!(!conv_mul((F32, W4), Some((F64, &[2])), (F32, CH)), "a bias of another type");
    assert!(!conv_mul((F32, W4), Some((F32, &[2, 1])), (F32, CH)), "a bias of two dimensions");
    assert!(!conv_mul((F32, W4), Some((F32, &[3])), (F32, CH)), "a bias of other channels");
}

fn conv_bn(w: Spec<'_>, bias: Option<Spec<'_>>, bn: [Spec<'_>; 4], eps: Option<AttrValue>) -> bool {
    conv_then(Box::new(ConvBNFusion), "BatchNormalization", w, bias, &bn, eps)
}

#[test]
fn conv_bn_of_weights_that_do_not_fit_stays() {
    let bn: [Spec<'_>; 4] = [(F32, &[2]); 4];
    assert!(conv_bn((F32, W4), Some((F32, &[2])), bn, Some(AttrValue::Float(1e-3))));
    assert!(!conv_bn((F32, W4), None, bn, Some(AttrValue::Int(1))), "an epsilon of integer");
    let uneven = [(F32, &[2][..]), (F32, &[3]), (F32, &[2]), (F32, &[2])];
    assert!(!conv_bn((F32, W4), None, uneven, None), "weights of two sizes");
    assert!(!conv_bn((I32, W4), None, bn, None), "a Conv weight of integers");
    assert!(!conv_bn((F64, W4), None, bn, None), "a Conv weight of another type");
    assert!(!conv_bn((F32, &[3, 1, 1, 1]), None, bn, None), "other channels");
    assert!(!conv_bn((F32, W4), Some((F32, &[3])), bn, None), "a bias of other channels");
    assert!(!conv_bn((F32, W4), Some((F64, &[2])), bn, None), "a bias of another type");
}

/// `MatMul(a, B) -> BatchNormalization`, `a` of `[3, 2]`; `b_input` makes B a graph input, `mean_input` the mean.
struct MatmulBn<'a> {
    domain: &'a str,
    b: Spec<'a>,
    bn: [Spec<'a>; 4],
    b_input: bool,
    mean_input: bool,
    eps: Option<AttrValue>,
}

impl MatmulBn<'_> {
    fn fuses(self) -> bool {
        let mut b = Builder::named("matmul_bn");
        b.input("a", ty(F32, &[3, 2]));
        if self.b_input {
            b.input("B", ty(self.b.0, self.b.1));
        } else {
            ones(&mut b, "B", self.b.0, self.b.1);
        }
        for (k, (dtype, dims)) in self.bn.iter().enumerate() {
            let name = format!("bn{k}");
            if k == 2 && self.mean_input {
                b.input(&name, ty(*dtype, dims));
            } else {
                ones(&mut b, &name, *dtype, dims);
            }
        }
        b.node_in(self.domain, 13, "matmul", "MatMul", &["a", "B"], &["m"]);
        let bn = b.node_in(
            "",
            15,
            "bn",
            "BatchNormalization",
            &["m", "bn0", "bn1", "bn2", "bn3"],
            &["y"],
        );
        if let Some(eps) = self.eps {
            b.attribute(bn, "epsilon", eps);
        }
        b.output("y");
        let (mut g, mut w) = (b.graph, b.weights);
        run_rule(Box::new(MatmulBNFusion), &mut g, &mut w);
        count(&g, "Gemm") == 1
    }
}

fn matmul_bn<'a>(b: Spec<'a>, bn: [Spec<'a>; 4]) -> MatmulBn<'a> {
    MatmulBn { domain: "", b, bn, b_input: false, mean_input: false, eps: None }
}

#[test]
fn matmul_bn_of_inputs_that_do_not_fit_stays() {
    let bn: [Spec<'_>; 4] = [(F32, &[4]); 4];
    assert!(matmul_bn((F32, &[2, 4]), bn).fuses());
    assert!(!MatmulBn { domain: "custom.domain", ..matmul_bn((F32, &[2, 4]), bn) }.fuses());
    assert!(!MatmulBn { b_input: true, ..matmul_bn((F32, &[2, 4]), bn) }.fuses(), "B not a weight");
    assert!(
        !MatmulBn { mean_input: true, ..matmul_bn((F32, &[2, 4]), bn) }.fuses(),
        "a mean input"
    );
    let eps = Some(AttrValue::Int(1));
    assert!(!MatmulBn { eps, ..matmul_bn((F32, &[2, 4]), bn) }.fuses(), "an epsilon of integer");
    let uneven = [(F32, &[4][..]), (F32, &[4]), (F32, &[4]), (F64, &[4])];
    assert!(!matmul_bn((F32, &[2, 4]), uneven).fuses(), "weights of two types");
    assert!(!matmul_bn((I32, &[2, 4]), bn).fuses(), "a B of integers");
    assert!(!matmul_bn((F32, &[1, 2, 4]), bn).fuses(), "a B of three dimensions");
    assert!(!matmul_bn((F32, &[2, 5]), bn).fuses(), "a B of other columns");
    assert!(!matmul_bn((F64, &[2, 4]), bn).fuses(), "a B of another type");
}

/// `MatMul(a, B) -> m`, `Add(m, bias)`, with the given types; whether MatMulAddFusion made a Gemm.
fn matmul_add(a: Spec<'_>, m: Spec<'_>, b: Spec<'_>, bias: Spec<'_>) -> bool {
    let mut g = Builder::named("matmul_add");
    g.input("a", ty(a.0, a.1));
    ones(&mut g, "B", b.0, b.1);
    ones(&mut g, "bias", bias.0, bias.1);
    g.node("matmul", "MatMul", &["a", "B"], &["m"]);
    g.typed("m", ty(m.0, m.1));
    g.node("add", "Add", &["m", "bias"], &["y"]);
    g.output("y");
    let (mut graph, mut w) = (g.graph, g.weights);
    run_transformer(&MatMulAddFusion { preserve_attention_pattern: false }, &mut graph, &mut w);
    count(&graph, "Gemm") == 1
}

#[test]
fn matmul_add_of_types_and_biases_that_do_not_fit_stays() {
    let (a, b) = ((F32, &[3, 4][..]), (F32, &[4, 5][..]));
    let m = (F32, &[3, 5][..]);
    assert!(matmul_add(a, m, b, (F32, &[5])));
    assert!(matmul_add(a, m, b, (F32, &[1, 5])), "a bias of one row");
    assert!(matmul_add(a, m, b, (F32, &[3, 1])), "a bias of one column");
    assert!(!matmul_add((F64, &[3, 4]), (F64, &[3, 5]), (F64, &[4, 5]), (F64, &[5])), "doubles");
    assert!(!matmul_add(a, (F64, &[3, 5]), b, (F32, &[5])), "an Add of another type");
    assert!(!matmul_add(a, m, (F32, &[1, 4, 5]), (F32, &[5])), "a B of three dimensions");
    let a3 = (F32, &[2, 3, 4][..]);
    assert!(!matmul_add(a3, (F32, &[2, 3, 5]), b, (F32, &[1, 5])), "a bias of two dimensions");
    assert!(matmul_add(a3, (F32, &[2, 3, 5]), b, (F32, &[5])));
    assert!(!matmul_add((F32, &[]), (F32, &[5]), b, (F32, &[5])), "a first input of rank 0");
}

/// A LayerNormalization read by three MatMul and Add pairs and by `Add(other, ln)` or `Add(ln, other)`, `other` the
/// output of an Add (or a graph input), and by a Relu when `extra`: the number of Gemm nodes made.
fn attention(ln_second: bool, other_from_add: bool, extra: bool) -> usize {
    let mut b = Builder::named("attention");
    b.input("x", ty(F32, &[2, 3, 4]));
    ones(&mut b, "scale", F32, &[4]);
    ones(&mut b, "shift", F32, &[4]);
    b.node_in("", 17, "ln", "LayerNormalization", &["x", "scale", "shift"], &["ln"]);
    b.typed("ln", ty(F32, &[2, 3, 4]));
    for k in 0..3 {
        let (w, bias, m, y) = (format!("w{k}"), format!("b{k}"), format!("m{k}"), format!("y{k}"));
        ones(&mut b, &w, F32, &[4, 4]);
        ones(&mut b, &bias, F32, &[4]);
        b.node(&format!("matmul{k}"), "MatMul", &["ln", &w], &[&m]);
        b.typed(&m, ty(F32, &[2, 3, 4]));
        b.node(&format!("add{k}"), "Add", &[&m, &bias], &[&y]);
        b.output(&y);
    }
    if other_from_add {
        b.node("pre", "Add", &["x", "x"], &["other"]);
    } else {
        b.input("other", ty(F32, &[2, 3, 4]));
    }
    let inputs = if ln_second { ["other", "ln"] } else { ["ln", "other"] };
    b.node("residual", "Add", &inputs, &["r"]);
    b.output("r");
    if extra {
        b.node("relu", "Relu", &["ln"], &["z"]);
        b.output("z");
    }
    let (mut g, mut w) = (b.graph, b.weights);
    run_transformer(&MatMulAddFusion::default(), &mut g, &mut w);
    count(&g, "Gemm")
}

#[test]
fn attention_patterns_keep_their_matmul_and_add_pairs() {
    assert_eq!(attention(false, true, false), 0, "an attention pattern");
    assert_eq!(attention(true, true, false), 0, "the normalization second");
    assert_eq!(attention(false, false, false), 3, "a residual of a graph input");
    assert_eq!(attention(false, true, true), 3, "another reader");
}

/// `Sum(c, Gemm(a, b))` (or `Sum(Gemm(a, b), c)` with `gemm_first`), with the Gemm's output of `out` dimensions and
/// `c` of `bias` dimensions (or of no type); whether the Sum went into the Gemm.
fn gemm_sum(out: &[usize], bias: Option<&[usize]>, gemm_first: bool) -> bool {
    let mut b = Builder::named("gemm_sum");
    b.input("a", ty(F32, &[2, 3]));
    b.input("b", ty(F32, &[3, 4]));
    match bias {
        Some(dims) => b.input("c", ty(F32, dims)),
        None => {
            let id = b.value("c");
            b.graph.inputs.push(id);
            id
        }
    };
    b.typed("g", ty(F32, out));
    b.node_in("", 13, "gemm", "Gemm", &["a", "b"], &["g"]);
    let inputs = if gemm_first { ["g", "c"] } else { ["c", "g"] };
    b.node_in("", 13, "sum", "Sum", &inputs, &["y"]);
    b.output("y");
    let (mut g, mut w) = (b.graph, b.weights);
    run_rule(Box::new(GemmSumFusion), &mut g, &mut w);
    count(&g, "Sum") == 0
}

#[test]
fn gemm_sum_takes_a_bias_that_broadcasts_to_its_output() {
    assert!(gemm_sum(&[2, 4], Some(&[2, 1]), false));
    assert!(gemm_sum(&[2, 4], Some(&[1, 4]), true));
    assert!(!gemm_sum(&[2, 4], Some(&[3, 4]), true));
    assert!(!gemm_sum(&[2, 4, 1], Some(&[4]), true));
    assert!(!gemm_sum(&[2, 4], None, true));
}

/// A Relu of two graph inputs before a Clip: the original's `RemoveNode` keeps a node of several inputs and no input
/// edge, so the Relu stays; one of one graph input goes.
#[test]
fn relu_clip_keeps_a_relu_it_cannot_merge() {
    for inputs in [&["x"][..], &["x", "x2"]] {
        let mut b = Builder::named("relu_clip");
        b.input("x", ty(F32, &[2]));
        b.input("x2", ty(F32, &[2]));
        b.typed("r", ty(F32, &[2]));
        b.node("relu", "Relu", inputs, &["r"]);
        b.node("clip", "Clip", &["r"], &["y"]);
        b.output("y");
        let (mut g, mut w) = (b.graph, b.weights);
        run_rule(Box::new(FuseReluClip), &mut g, &mut w);
        assert_eq!(count(&g, "Relu"), inputs.len() - 1, "{inputs:?}");
    }
}
