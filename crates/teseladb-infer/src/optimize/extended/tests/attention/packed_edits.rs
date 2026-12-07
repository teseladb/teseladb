//! Edits of one value of the built packed attention, past what the one-change copies of the mutation sweep reach:
//! heads or a head size that are not positive or too large, and a projection whose shapes do not chain. Each leaves
//! the graph unfused (026 T374).

use super::*;

type Case = (Graph, Vec<Weight<'static>>);

fn packed() -> Case {
    let b = build_packed_attention(Projection::MatMulAdd, DEFAULT_SHAPE, false, false);
    infer(at_opset(b, 14), 14)
}

/// Whether the attention fusion, run once, fuses the graph.
fn fuses((mut g, mut w): Case) -> bool {
    apply_transformers(&[&AttentionFusion], &mut g, &mut w, STEPS).expect("the fusion applies");
    count(&g, &contrib("MultiHeadAttention")) > 0
}

fn weight_index(g: &Graph, name: &str) -> usize {
    let value = g.value_id(name).expect("the value");
    let init = g.initializers.iter().find(|i| i.value == value).expect("a weight");
    init.tensor as usize
}

#[test]
fn heads_that_are_not_positive_or_too_large_are_refused() {
    assert!(fuses(packed()));
    let huge = 1i64 << 31;
    for dims in [[1, 64, 3, -16, 32], [1, 64, 3, 16, 0], [1, 64, 3, huge, huge]] {
        let (g, mut w) = packed();
        let k = weight_index(&g, "qkv_reshape_shape");
        w[k].data = dims.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>().into();
        assert!(!fuses((g, w)), "{dims:?}");
    }
}

#[test]
fn a_projection_whose_shapes_do_not_chain_is_refused() {
    let h = DEFAULT_SHAPE.hidden_size;
    for (name, dims) in [
        ("proj_bias", vec![h + 1]),
        ("proj_weight", vec![h + 1, h]),
        ("reshape2_out", vec![TOKENS * h]),
    ] {
        let (mut g, w) = packed();
        let v = g.value_id(name).expect("the value");
        g.values[v as usize].ty = Some(ty(DataType::F32, &dims));
        assert!(!fuses((g, w)), "{name} {dims:?}");
    }
}

/// A `Split` of the packed q, k and v of a fourth output is refused; a packed projection of no known shape still
/// fuses, its attention's output of no shape either.
#[test]
fn a_split_of_four_outputs_is_refused_and_an_unshaped_projection_fuses() {
    let (mut g, w) = packed();
    let split = g.nodes.iter_mut().find(|n| n.op_type == "Split").expect("the Split");
    split.outputs.push(None);
    assert!(!fuses((g, w)));
    let (mut g, w) = packed();
    let qkv = g.nodes.iter().find(|n| n.op_type == "MatMul").and_then(|n| n.outputs[0]);
    let qkv = qkv.expect("the packed projection's output");
    if let Some(t) = g.values[qkv as usize].ty.as_mut() {
        t.shape = None;
    }
    assert!(fuses((g, w)));
}

/// The projection rewritten as a `Gemm` of two dimensions needs an input of tokens, a weight of two known sizes whose
/// first is the input's last, and a bias of its second; each change leaves the graph unfused.
#[test]
fn a_projection_the_normalized_gemm_cannot_take_is_refused() {
    let h = DEFAULT_SHAPE.hidden_size;
    for projection in [Projection::MatMulAdd, Projection::Gemm] {
        let build = || {
            let b = build_packed_attention(projection, DEFAULT_SHAPE, false, false);
            infer(at_opset(b, 14), 14)
        };
        assert!(fuses(build()));
        let input_dims: &[usize] =
            if projection == Projection::Gemm { &[TOKENS, h + 1] } else { &[1, TOKENS, h + 1] };
        let empty: &[usize] =
            if projection == Projection::Gemm { &[0, h] } else { &[0, TOKENS, h] };
        for (name, dims) in [
            ("reshape2_out", Some(input_dims)),
            ("reshape2_out", Some(empty)),
            ("proj_weight", None),
            ("proj_bias", Some(&[h + 1][..])),
        ] {
            let (mut g, w) = build();
            let v = g.value_id(name).expect("the value");
            g.values[v as usize].ty = dims.map(|d| ty(DataType::F32, d));
            assert!(!fuses((g, w)), "{name} {dims:?}");
        }
    }
}
