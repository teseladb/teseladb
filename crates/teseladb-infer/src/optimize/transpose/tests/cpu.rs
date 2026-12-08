//! The extended handlers (026 FR-126, T374): the run on the CPU's nodes, with its MaxPool and Resize, and the quantized
//! operators of the original's own domain, whose transposes cancel through them.

use super::*;
use crate::tensor::DataType;

/// Optimizes the graph with the transformer of the CPU's run and checks it as [`check`] does, every one-change copy
/// of it too.
fn check_cpu(b: TestBuilder, check: impl Fn(&Graph)) {
    b.check_feeds();
    let opset = b.opset;
    let mut weights: Vec<Weight<'static>> = b.b.weights;
    let mut graph = inferred(b.b.graph, &weights, opset);
    let (graph0, weights0) = (graph.clone(), weights.clone());
    let optimizer = TransposeOptimizer::for_cpu();
    apply_transformers(&[&optimizer], &mut graph, &mut weights, STEPS)
        .expect("the optimizer applies");
    check_graph(&graph, &weights, opset);
    check(&graph);
    crate::optimize::mutation_tests::sweep_mutations(&graph0, &weights0, &|g, w| {
        let _refused = apply_transformers(&[&optimizer], g, w, STEPS);
    });
}

/// `x` of `dtype` and channel last shape `(1, 4, 4, 3)`, a transpose to channel first, the node `op` built by `node`
/// on it, and a transpose back to channel last: the graph output.
fn around(
    opset: i64,
    dtype: DataType,
    perm: [i64; 4],
    node: impl Fn(&mut TestBuilder, u32, u32) -> usize,
) -> (TestBuilder, usize) {
    let mut b = TestBuilder::new(opset);
    let x = b.input(dtype, Some(&[1, 4, 4, 3]));
    b.feed_range(x, &[1, 4, 4, 3], 0.0, 255.0);
    let t1_out = b.intermediate();
    let node_out = b.intermediate();
    let out = b.output();
    let t1 = b.node("Transpose", &[x], &[t1_out]);
    b.ints(t1, "perm", &perm);
    let n = node(&mut b, t1_out, node_out);
    let back: Vec<i64> =
        (0..4).map(|i| perm.iter().position(|&p| p == i).map_or(0, |p| p as i64)).collect();
    let t2 = b.node("Transpose", &[node_out], &[out]);
    b.ints(t2, "perm", &back);
    (b, n)
}

fn max_pool(b: &mut TestBuilder, x: u32, out: u32) -> usize {
    let n = b.node("MaxPool", &[x], &[out]);
    b.ints(n, "kernel_shape", &[2, 2]);
    b.int(n, "storage_order", 0);
    n
}

/// A MaxPool of 8-bit integers between transposes to and from channel first stays a MaxPool on the CPU's run, as it
/// does on the first: the original makes it the channel last `NhwcMaxPool` of its CPU, which this executor has no
/// schema or kernel for, so the optimized graph could not load.
#[test]
fn max_pool_of_bytes_stays_a_max_pool_on_the_cpu() {
    for dtype in [DataType::U8, DataType::I8, DataType::F32] {
        let (b, _) = around(13, dtype, [0, 3, 1, 2], max_pool);
        check_cpu(b, |g| {
            assert_eq!(count(g, "NhwcMaxPool"), 0);
            assert_eq!(count(g, "MaxPool"), 1);
        });
    }
    let (b, _) = around(13, DataType::U8, [0, 3, 1, 2], max_pool);
    check(b, |g| assert_eq!(count(g, "MaxPool"), 1));
}

/// The scale and zero point of a quantized operator.
fn q_params(b: &mut TestBuilder) -> (u32, u32) {
    (b.init_f32(&[], &[0.5]), b.init_u8(&[], &[128]))
}

/// The transposes of both tensors of QLinearAdd and QLinearMul, and the one after them, cancel.
#[test]
fn q_linear_binary_operators_take_the_transposes() {
    for op in ["QLinearAdd", "QLinearMul"] {
        let mut b = TestBuilder::new(13);
        let a = b.input(DataType::U8, Some(&[1, 4, 4, 3]));
        b.feed_range(a, &[1, 4, 4, 3], 0.0, 255.0);
        let c = b.input(DataType::U8, Some(&[1, 4, 4, 3]));
        b.feed_range(c, &[1, 4, 4, 3], 0.0, 255.0);
        let (s, z) = q_params(&mut b);
        let (ta, tc, sum, out) = (b.intermediate(), b.intermediate(), b.intermediate(), b.output());
        let t1 = b.node("Transpose", &[a], &[ta]);
        b.ints(t1, "perm", &[0, 3, 1, 2]);
        let t2 = b.node("Transpose", &[c], &[tc]);
        b.ints(t2, "perm", &[0, 3, 1, 2]);
        b.node_in(CONTRIB, op, &[ta, s, z, tc, s, z, s, z], &[sum]);
        let t3 = b.node("Transpose", &[sum], &[out]);
        b.ints(t3, "perm", &[0, 2, 3, 1]);
        check(b, |g| assert_eq!(transpose_cost(g), 0));
    }
}

/// The transposes of the tensors of QLinearConcat, every third input from the third, cancel with the one after it.
#[test]
fn q_linear_concat_takes_the_transposes() {
    let mut b = TestBuilder::new(13);
    let a = b.input(DataType::U8, Some(&[1, 4, 4, 3]));
    b.feed_range(a, &[1, 4, 4, 3], 0.0, 255.0);
    let c = b.input(DataType::U8, Some(&[1, 4, 4, 3]));
    b.feed_range(c, &[1, 4, 4, 3], 0.0, 255.0);
    let (s, z) = q_params(&mut b);
    let (ta, tc, cat, out) = (b.intermediate(), b.intermediate(), b.intermediate(), b.output());
    let t1 = b.node("Transpose", &[a], &[ta]);
    b.ints(t1, "perm", &[0, 3, 1, 2]);
    let t2 = b.node("Transpose", &[c], &[tc]);
    b.ints(t2, "perm", &[0, 3, 1, 2]);
    let concat = b.node_in(CONTRIB, "QLinearConcat", &[s, z, ta, s, z, tc, s, z], &[cat]);
    b.int(concat, "axis", 1);
    let t3 = b.node("Transpose", &[cat], &[out]);
    b.ints(t3, "perm", &[0, 2, 3, 1]);
    check(b, |g| {
        assert_eq!(transpose_cost(g), 0);
        let concat = g.nodes.iter().find(|n| n.op_type == "QLinearConcat").expect("the concat");
        assert_eq!(concat.attribute("axis").and_then(|a| a.as_int()), Some(3));
    });
}

fn q_pool(op: &'static str, channels_last: i64) -> impl Fn(&mut TestBuilder, u32, u32) -> usize {
    move |b, x, out| {
        let (s, z) = q_params(b);
        let n = b.node_in(CONTRIB, op, &[x, s, z, s, z], &[out]);
        if op == "QLinearAveragePool" {
            b.ints(n, "kernel_shape", &[2, 2]);
        }
        b.int(n, "channels_last", channels_last);
        n
    }
}

/// A quantized pooling switches between its channel first and channel last forms for the transposes between them.
#[test]
fn q_linear_pools_switch_their_layout() {
    for op in ["QLinearAveragePool", "QLinearGlobalAveragePool"] {
        for (perm, channels_last) in [([0, 3, 1, 2], 0), ([0, 2, 3, 1], 1)] {
            let (b, _) = around(13, DataType::U8, perm, q_pool(op, channels_last));
            check(b, |g| {
                assert_eq!(transpose_cost(g), 0);
                let pool = g.nodes.iter().find(|n| n.op_type == op).expect("the pool");
                assert_eq!(
                    pool.attribute("channels_last").and_then(|a| a.as_int()),
                    Some(1 - channels_last)
                );
            });
        }
        // A transpose that is neither stays, and so does the layout.
        let (b, _) = around(13, DataType::U8, [0, 1, 3, 2], q_pool(op, 0));
        check(b, |g| {
            assert!(transpose_cost(g) > 0);
            let pool = g.nodes.iter().find(|n| n.op_type == op).expect("the pool");
            assert_eq!(pool.attribute("channels_last").and_then(|a| a.as_int()), Some(0));
        });
    }
}

/// QLinearLeakyRelu and QLinearSigmoid take a transpose through them as their standard forms do.
#[test]
fn q_linear_unary_operators_take_the_transposes() {
    for op in ["QLinearLeakyRelu", "QLinearSigmoid"] {
        let (b, _) = around(13, DataType::U8, [0, 3, 1, 2], |b, x, out| {
            let (s, z) = q_params(b);
            b.node_in(CONTRIB, op, &[x, s, z, s, z], &[out])
        });
        check(b, |g| assert_eq!(transpose_cost(g), 0));
    }
}

/// The QuantizeLinear and DequantizeLinear of the original's own domain move their axis with the transpose.
#[test]
fn contrib_quantize_and_dequantize_take_the_transposes() {
    let (b, _) = around(13, DataType::U8, [0, 3, 1, 2], |b, x, out| {
        let s = b.init_f32(&[4], &[0.5, 0.25, 0.125, 0.5]);
        let z = b.init_u8(&[4], &[0, 1, 2, 3]);
        let f = b.intermediate();
        let dq = b.node_in(CONTRIB, "DequantizeLinear", &[x, s, z], &[f]);
        b.int(dq, "axis", 2);
        let q = b.node_in(CONTRIB, "QuantizeLinear", &[f, s, z], &[out]);
        b.int(q, "axis", 2);
        q
    });
    check(b, |g| {
        assert_eq!(transpose_cost(g), 0);
        for n in &g.nodes {
            assert_eq!(n.attribute("axis").and_then(|a| a.as_int()), Some(1), "{}", n.op_type);
        }
    });
}
