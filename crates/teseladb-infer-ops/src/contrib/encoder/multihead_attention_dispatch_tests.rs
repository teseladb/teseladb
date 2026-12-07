//! The choice of attention of MultiHeadAttention on the CPU (026 T262, T374): the refusals of packed inputs and of a
//! query whose hidden size the heads do not divide, the attention by blocks with a scale against the plain one, the
//! nodes the attention by blocks declines (a causal node, a past length or a cache of beams alone, one present, the
//! scores) against the plain attention of the same node, the shared buffers the beams decline against the plain
//! attention of the shared buffer, and heads of size zero.

use std::sync::OnceLock;

use teseladb_infer::exec::{KernelError, KernelInfo, KernelRegistry, OpKernel};
use teseladb_infer::tensor::Tensor;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::multihead_attention::{Options, create_with, register_with};
use crate::tests::support::{OpTester, uniform};

const N: usize = 2;
const H: usize = 8;
const D: usize = N * H;

fn create_plain(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with(
        info,
        Options { disable_flash: true, disable_decoder_attention: true, ..Options::detect() },
    )
}

fn plain_registry() -> &'static KernelRegistry {
    static REGISTRY: OnceLock<KernelRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = KernelRegistry::new();
        register_with(&mut registry, create_plain).expect("registry of the test");
        registry
    })
}

fn tester(plain: bool) -> OpTester {
    let mut t = OpTester::with_domain("MultiHeadAttention", 1, ONNX_DOMAIN_CONTRIB);
    if plain {
        t.set_registry(plain_registry());
    }
    t.set_l2_cache_size(4096);
    t
}

/// What a self attention of `(2, 3, D)` adds.
#[derive(Clone, Copy, Debug, Default)]
struct Node {
    scale: Option<f32>,
    unidirectional: bool,
    past_length_alone: bool,
    beams_alone: bool,
    present_value: bool,
    scores: bool,
}

const B: usize = 2;
const S: usize = 3;

fn outputs(plain: bool, x: Node) -> Vec<Tensor<'static>> {
    let mut t = tester(plain);
    t.add_attribute_int("num_heads", N as i64);
    if let Some(scale) = x.scale {
        t.add_attribute_float("scale", scale);
    }
    if x.unidirectional {
        t.add_attribute_int("unidirectional", 1);
    }
    for seed in 1..=3 {
        t.add_input::<f32>(&[B, S, D], &uniform(seed, B * S * D, -1.0, 1.0));
    }
    for _ in 0..3 {
        t.add_optional_input_edge::<f32>(); // bias, key padding mask, attention bias
    }
    t.add_optional_input_edge::<f32>(); // past key
    t.add_optional_input_edge::<f32>(); // past value
    if x.past_length_alone || x.beams_alone {
        t.add_input::<i32>(&[1], &[0]);
    } else {
        t.add_optional_input_edge::<i32>();
    }
    if x.beams_alone {
        t.add_input::<i32>(&[B, 1, S], &[0; B * S]);
    } else {
        t.add_optional_input_edge::<i32>();
    }
    t.add_output::<f32>(&[1], &[0.0]);
    t.add_optional_output_edge::<f32>();
    if x.present_value || x.scores {
        t.add_output::<f32>(&[1], &[0.0]);
    } else {
        t.add_optional_output_edge::<f32>();
    }
    if x.scores {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t.outputs().unwrap_or_else(|e| panic!("{x:?} plain={plain}: {e}"))
}

fn assert_close(got: &[f32], want: &[f32], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        assert!((g - w).abs() <= 1e-5, "{what} element {i}: {g} vs {w}");
    }
}

#[test]
fn every_node_gives_the_output_of_the_plain_attention() {
    let nodes = [
        Node { scale: Some(0.5), ..Node::default() },
        Node { unidirectional: true, ..Node::default() },
        Node { past_length_alone: true, ..Node::default() },
        Node { beams_alone: true, ..Node::default() },
        Node { present_value: true, ..Node::default() },
        Node { scores: true, ..Node::default() },
    ];
    let reference = outputs(true, Node::default());
    for x in nodes {
        let (got, plain) = (outputs(false, x), outputs(true, x));
        let what = format!("{x:?}");
        assert_close(got[0].as_slice().unwrap(), plain[0].as_slice().unwrap(), &what);
        if !x.unidirectional && x.scale.is_none() {
            assert_close(got[0].as_slice().unwrap(), reference[0].as_slice().unwrap(), &what);
        }
    }
    // A causal node: the first query reads the first key only, so its output is that value.
    let causal = outputs(false, Node { unidirectional: true, ..Node::default() });
    let value = uniform(3, B * S * D, -1.0, 1.0);
    assert_close(&causal[0].as_slice::<f32>().unwrap()[..D], &value[..D], "causal first row");
}

/// A query `(1, 1, d)` with a key and value of `key_dims`.
fn refused(d: usize, key_dims: &[usize], message: &str) {
    let mut t = tester(false);
    t.add_attribute_int("num_heads", N as i64);
    t.add_input::<f32>(&[1, 1, d], &vec![0.5; d]);
    let len = key_dims.iter().product();
    t.add_input::<f32>(key_dims, &vec![0.5; len]);
    if key_dims.len() == 5 {
        t.add_optional_input_edge::<f32>();
    } else {
        t.add_input::<f32>(key_dims, &vec![0.5; len]);
    }
    t.add_output::<f32>(&[1], &[0.0]);
    t.run_expect_failure(message);
}

#[test]
fn refuses_packed_inputs_and_a_hidden_size_the_heads_do_not_divide() {
    refused(D, &[1, 1, N, 2, H], "Packed KV not implemented for CPU");
    refused(5, &[1, 1, 5], "MultiHeadAttention: an input of 5 values does not hold (1, 1, 2, 2)");
    let mut t = tester(false);
    t.add_attribute_int("num_heads", N as i64);
    t.add_input::<f32>(&[1, 1, N, 3, H], &[0.5; 3 * D]);
    t.add_output::<f32>(&[1], &[0.0]);
    t.run_expect_failure("Packed QKV of shape (B, L, N, 3, H) not implemented for CPU");
}

/// A decode or prompt of `s` tokens over a shared buffer of 4 positions holding `past`, with a cache of beams when
/// `beams` is set, heads of size `h`.
fn shared(plain: bool, s: usize, past: i32, beams: bool, h: usize) -> Vec<Tensor<'static>> {
    let (d, m) = (N * h, 4);
    let mut t = tester(plain);
    t.add_attribute_int("num_heads", N as i64);
    for seed in 1..=3 {
        t.add_input::<f32>(&[1, s, d], &uniform(seed, s * d, -1.0, 1.0));
    }
    for _ in 0..3 {
        t.add_optional_input_edge::<f32>();
    }
    t.add_input::<f32>(&[1, N, m, h], &uniform(4, N * m * h, -1.0, 1.0));
    t.add_input::<f32>(&[1, N, m, h], &uniform(5, N * m * h, -1.0, 1.0));
    t.add_input::<i32>(&[1], &[past]);
    if beams {
        t.add_input::<i32>(&[1, 1, m], &[0; 4]);
    } else {
        t.add_optional_input_edge::<i32>();
    }
    for _ in 0..3 {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t.outputs().unwrap_or_else(|e| panic!("s {s} past {past} beams {beams} h {h}: {e}"))
}

#[test]
fn shared_buffers_the_beams_decline_take_the_plain_attention() {
    // No past yet, or a prompt of two tokens: the beams decline and the cache of beams changes nothing.
    for (s, past) in [(1, 0), (2, 1)] {
        let (with, without) = (shared(false, s, past, true, H), shared(true, s, past, false, H));
        for (i, (w, o)) in with.iter().zip(&without).enumerate() {
            assert_eq!(w.as_slice::<f32>().unwrap(), o.as_slice::<f32>().unwrap(), "s {s} {i}");
        }
    }
}

#[test]
fn heads_of_size_zero_give_empty_outputs() {
    let out = shared(false, 1, 1, false, 0);
    assert_eq!(out[0].shape().dims(), [1, 1, 0]);
    assert_eq!(out[1].shape().dims(), [1, N, 4, 0]);
    // With a bias of no values.
    let mut t = tester(false);
    t.add_attribute_int("num_heads", N as i64);
    for _ in 0..3 {
        t.add_input::<f32>(&[1, 2, 0], &[]);
    }
    t.add_input::<f32>(&[0], &[]);
    t.add_output::<f32>(&[1, 2, 0], &[]);
    t.run();
}
