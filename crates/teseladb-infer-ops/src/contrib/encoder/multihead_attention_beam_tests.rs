//! The attention of the beams of MultiHeadAttention (the original's decoder masked attention, 026 T262, T374)
//! against the plain attention of the same node: a decode of one token over a past that shares the present
//! buffer, each beam reading its own past through `cache_indirection`, gives the same output, present caches and
//! scores on both, with and without a key padding mask, an attention bias and a scale.

use std::sync::OnceLock;

use teseladb_infer::exec::{KernelError, KernelInfo, KernelRegistry, OpKernel};
use teseladb_infer::tensor::Tensor;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::multihead_attention::{Options, create_with, register_with};
use crate::tests::support::{OpTester, uniform};

/// Batch 2 of 2 beams each (4 rows), 2 heads of 4, a shared buffer of 6 positions holding a past of 3.
const ROWS: usize = 4;
const BEAMS: usize = 2;
const N: usize = 2;
const H: usize = 4;
const M: usize = 6;
const PAST: usize = 3;

fn create_plain(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with(info, Options { disable_decoder_attention: true, ..Options::detect() })
}

fn plain_registry() -> &'static KernelRegistry {
    static REGISTRY: OnceLock<KernelRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = KernelRegistry::new();
        register_with(&mut registry, create_plain).expect("registry of the test");
        registry
    })
}

/// What a node adds to the decode.
#[derive(Clone, Copy, Debug)]
struct Extras {
    mask: bool,
    bias: bool,
    scale: Option<f32>,
    scores: bool,
}

/// A bias broadcast over the rows: the attention of the beams reads a bias by sequence, not by beam (its
/// `beam_batch_index`), where the plain attention reads it by row.
fn broadcast_bias() -> (Vec<usize>, Vec<f32>) {
    (vec![1, N, 1, PAST + 1], uniform(4, N * (PAST + 1), -0.5, 0.5))
}

fn outputs(plain: bool, x: Extras) -> Vec<Tensor<'static>> {
    outputs_with_bias(plain, x, x.bias.then(broadcast_bias))
}

fn outputs_with_bias(
    plain: bool,
    x: Extras,
    bias: Option<(Vec<usize>, Vec<f32>)>,
) -> Vec<Tensor<'static>> {
    let d = N * H;
    let mut t = OpTester::with_domain("MultiHeadAttention", 1, ONNX_DOMAIN_CONTRIB);
    if plain {
        t.set_registry(plain_registry());
    }
    t.add_attribute_int("num_heads", N as i64);
    t.add_attribute_int("past_present_share_buffer", 1);
    if let Some(scale) = x.scale {
        t.add_attribute_float("scale", scale);
    }
    t.add_input::<f32>(&[ROWS, 1, d], &uniform(1, ROWS * d, -1.0, 1.0));
    t.add_input::<f32>(&[ROWS, 1, d], &uniform(2, ROWS * d, -1.0, 1.0));
    t.add_input::<f32>(&[ROWS, 1, d], &uniform(3, ROWS * d, -1.0, 1.0));
    t.add_optional_input_edge::<f32>(); // bias
    if x.mask {
        // The last row leaves its first past position out.
        let mut mask = vec![1i32; ROWS * (PAST + 1)];
        mask[(ROWS - 1) * (PAST + 1)] = 0;
        t.add_input::<i32>(&[ROWS, PAST + 1], &mask);
    } else {
        t.add_optional_input_edge::<i32>();
    }
    if let Some((shape, data)) = &bias {
        t.add_input::<f32>(shape, data);
    } else {
        t.add_optional_input_edge::<f32>();
    }
    let past = ROWS * N * M * H;
    t.add_input::<f32>(&[ROWS, N, M, H], &uniform(5, past, -1.0, 1.0));
    t.add_input::<f32>(&[ROWS, N, M, H], &uniform(6, past, -1.0, 1.0));
    t.add_input::<i32>(&[1], &[PAST as i32]);
    // Each beam reads its own past.
    let cache: Vec<i32> = (0..ROWS * M).map(|i| ((i / M) % BEAMS) as i32).collect();
    t.add_input::<i32>(&[ROWS / BEAMS, BEAMS, M], &cache);
    for _ in 0..3 {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    if x.scores {
        t.add_output::<f32>(&[1], &[0.0]);
    } else {
        t.add_optional_output_edge::<f32>();
    }
    t.outputs().unwrap_or_else(|e| panic!("{x:?} plain={plain}: {e}"))
}

fn slices(outputs: &[Tensor<'static>]) -> Vec<Vec<f32>> {
    outputs.iter().map(|o| o.as_slice::<f32>().unwrap().to_vec()).collect()
}

fn assert_close(got: &[Vec<f32>], want: &[Vec<f32>], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert_eq!(g.len(), w.len(), "{what} output {i}");
        for (j, (g, w)) in g.iter().zip(w).enumerate() {
            assert!((g - w).abs() <= 1e-5, "{what} output {i} element {j}: {g} vs {w}");
        }
    }
}

/// A bias of one row per sequence and beam `(B·W, N, 1, T)`: as the original's `ComputeAttentionProbsWithBeams`
/// (`attn_bias_base_offset` from `beam_batch_index * num_heads_`), the beams of row `r` read the bias of row
/// `r / W`, so the output is the plain attention's with each row's bias replaced by that row's; the plain attention
/// with the bias as given differs.
#[test]
fn the_beams_read_a_per_row_bias_at_the_row_of_their_sequence() {
    let x = Extras { mask: false, bias: true, scale: None, scores: true };
    let per_head = N * (PAST + 1);
    let bias = uniform(7, ROWS * per_head, -2.0, 2.0);
    let shape = vec![ROWS, N, 1, PAST + 1];
    let read: Vec<f32> = (0..ROWS * per_head)
        .map(|i| bias[(i / per_head / BEAMS) * per_head + i % per_head])
        .collect();

    let beams = slices(&outputs_with_bias(false, x, Some((shape.clone(), bias.clone()))));
    let plain_as_read = slices(&outputs_with_bias(true, x, Some((shape.clone(), read))));
    let plain_as_given = slices(&outputs_with_bias(true, x, Some((shape, bias))));

    assert_close(&beams, &plain_as_read, "beams vs plain with the bias of each sequence");
    let differs = beams[0].iter().zip(&plain_as_given[0]).any(|(g, w)| (g - w).abs() > 1e-3);
    assert!(differs, "the bias of row 1 and 3 is not the bias of row 0 and 2");
}

#[test]
fn the_beams_attend_as_the_plain_attention_with_their_own_past() {
    let all = [
        Extras { mask: false, bias: false, scale: None, scores: false },
        Extras { mask: true, bias: false, scale: Some(0.25), scores: false },
        Extras { mask: false, bias: true, scale: None, scores: true },
        Extras { mask: true, bias: true, scale: Some(0.5), scores: true },
    ];
    for x in all {
        let (beams, plain) = (outputs(false, x), outputs(true, x));
        for (b, p) in beams.iter().zip(&plain) {
            assert_eq!(b.shape(), p.shape(), "{x:?}");
        }
        assert_close(&slices(&beams), &slices(&plain), &format!("{x:?}"));
    }
}
