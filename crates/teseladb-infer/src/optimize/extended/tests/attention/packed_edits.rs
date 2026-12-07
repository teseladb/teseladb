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
