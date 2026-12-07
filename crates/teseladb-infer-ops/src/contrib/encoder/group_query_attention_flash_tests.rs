//! The two attentions of GroupQueryAttention on the CPU (026 T261, T262): the plain one of `ApplyAttention` and the
//! one by blocks of `ApplyAttentionFlash`, which the original's `Compute` takes for float unless its variable
//! `ORT_GQA_DISABLE_FLASH_ATTENTION` is set or the node asks for a feature the blocks lack. Here the variable is the
//! kernel's [`Options::disable_flash`], which a registry of the tests sets.
//!
//! [`on_both_paths`] runs a test of the original's once per [`Path`]: with the attention by blocks off, as registered
//! (the second-level cache of the machine), with a second-level cache of [`SMALL_L2_CACHE_BYTES`] so that the blocks
//! split the keys of every case, and with that cache and [`MANY_THREADS`] threads so that a decode splits its keys into
//! chunks (the original's flash decoding). The tests of this file check the original's condition of the path, and
//! that both attentions give the same outputs on nodes of every kind the operator takes.

use std::cell::Cell;
use std::sync::OnceLock;

use teseladb_infer::exec::{KernelError, KernelInfo, KernelRegistry, OpKernel};
use teseladb_infer::tensor::Tensor;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::group_query_attention::{FlashCondition, Options, create_with, register_with};
use crate::tests::support::{OpTester, uniform};

const GROUP_QUERY_ATTENTION: &str = "GroupQueryAttention";
const CONTRIB_VERSION: i64 = 1;
/// The second-level cache of the runs with small blocks: blocks of 2 keys for a head size of 8 and of 1 key from 16 up.
const SMALL_L2_CACHE_BYTES: usize = 512;
/// The threads of the runs that split a decode's keys: more than the heads of any test.
const MANY_THREADS: usize = 64;
/// How far the outputs of the two attentions may land from each other, absolute and relative.
const TOLERANCE: f32 = 1e-5;

/// How a test runs the kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Path {
    /// The attention by blocks off (the original with `ORT_GQA_DISABLE_FLASH_ATTENTION=1`).
    Standard,
    /// The kernel as the executor registers it.
    Registered,
    /// The kernel as registered, the run given a second-level cache of [`SMALL_L2_CACHE_BYTES`].
    SmallBlocks,
    /// As [`Path::SmallBlocks`], the job given [`MANY_THREADS`] threads.
    SplitDecode,
}

const PATHS: [Path; 4] = [Path::Standard, Path::Registered, Path::SmallBlocks, Path::SplitDecode];

thread_local! {
    /// The path of the test running on this thread.
    static PATH: Cell<Path> = const { Cell::new(Path::Registered) };
}

/// The kernel with the attention by blocks turned off, as the original's `ORT_GQA_DISABLE_FLASH_ATTENTION=1`.
fn create_standard(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
    create_with(info, Options { disable_flash: true, ..Options::detect() })
}

fn standard_registry() -> &'static KernelRegistry {
    static REGISTRY: OnceLock<KernelRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = KernelRegistry::new();
        register_with(&mut registry, create_standard).expect("registry of the test");
        registry
    })
}

/// A tester of the operator set for `path`.
pub(super) fn tester_for(path: Path) -> OpTester {
    let mut tester =
        OpTester::with_domain(GROUP_QUERY_ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    match path {
        Path::Standard => tester.set_registry(standard_registry()),
        Path::Registered => &mut tester,
        Path::SmallBlocks => tester.set_l2_cache_size(SMALL_L2_CACHE_BYTES),
        Path::SplitDecode => {
            tester.set_l2_cache_size(SMALL_L2_CACHE_BYTES).set_threads(MANY_THREADS)
        }
    };
    tester
}

/// A tester of the operator on the path of the test running on this thread.
pub(super) fn tester_on_path() -> OpTester {
    tester_for(PATH.with(Cell::get))
}

/// Runs `test` once on each [`Path`].
pub(super) fn on_both_paths(test: impl Fn()) {
    for path in PATHS {
        PATH.with(|p| p.set(path));
        test();
    }
    PATH.with(|p| p.set(Path::Registered));
}

const FLASH: FlashCondition = FlashCondition {
    disable_flash: false,
    total_sequence_length: 2,
    softcap: 0.0,
    use_smooth_softmax: false,
    has_head_sink: false,
    has_output_qk: false,
    has_present: true,
};

#[test]
fn flash_is_taken_under_the_original_condition() {
    assert!(FLASH.holds());
    assert!(FlashCondition { total_sequence_length: 4096, ..FLASH }.holds());
    let refused = [
        FlashCondition { disable_flash: true, ..FLASH },
        FlashCondition { total_sequence_length: 1, ..FLASH },
        FlashCondition { total_sequence_length: 0, ..FLASH },
        FlashCondition { softcap: 2.0, ..FLASH },
        FlashCondition { use_smooth_softmax: true, ..FLASH },
        FlashCondition { has_head_sink: true, ..FLASH },
        FlashCondition { has_output_qk: true, ..FLASH },
        FlashCondition { has_present: false, ..FLASH },
    ];
    for condition in refused {
        assert!(!condition.holds(), "{condition:?}");
    }
}

/// A node of the comparisons.
#[derive(Clone, Debug)]
struct Node {
    b: usize,
    s: usize,
    n: usize,
    kv_n: usize,
    h: usize,
    /// The sequence of the past buffers, none without a past.
    past: Option<usize>,
    /// The new keys and values, `L`: `S`, or 0 for a shared cache.
    kv_len: usize,
    seqlens_k: Vec<i32>,
    total: i32,
    packed: bool,
    window: Option<i64>,
    /// The first two dimensions of the attention bias.
    bias: Option<(usize, usize)>,
    rotary: bool,
    softcap: Option<f32>,
    /// The node's `scale`, its default (one over the root of the head size) when absent.
    scale: Option<f32>,
}

const BASE: Node = Node {
    b: 1,
    s: 1,
    n: 2,
    kv_n: 1,
    h: 8,
    past: None,
    kv_len: 1,
    seqlens_k: Vec::new(),
    total: 1,
    packed: false,
    window: None,
    bias: None,
    rotary: false,
    softcap: None,
    scale: None,
};

/// The outputs of `node` (output, present key, present value) on `path`.
fn outputs(node: &Node, path: Path) -> Vec<Tensor<'static>> {
    let Node { b, s, n, kv_n, h, .. } = *node;
    let total = usize::try_from(node.total).expect("total of the test");
    let mut seed = (b * 1000 + s * 100 + n * 10 + h) as u64;
    let mut draw = |len: usize| {
        seed += 1;
        uniform(seed, len, -1.0, 1.0)
    };
    let mut t = tester_for(path);
    t.add_attribute_int("num_heads", n as i64);
    t.add_attribute_int("kv_num_heads", kv_n as i64);
    if let Some(w) = node.window {
        t.add_attribute_int("local_window_size", w);
    }
    if let Some(cap) = node.softcap {
        t.add_attribute_float("softcap", cap);
    }
    if let Some(scale) = node.scale {
        t.add_attribute_float("scale", scale);
    }
    if node.rotary {
        t.add_attribute_int("do_rotary", 1);
    }
    if node.packed {
        let d = (n + 2 * kv_n) * h;
        t.add_input::<f32>(&[b, s, d], &draw(b * s * d));
        t.add_optional_input_edge::<f32>();
        t.add_optional_input_edge::<f32>();
    } else {
        t.add_input::<f32>(&[b, s, n * h], &draw(b * s * n * h));
        let kv = b * node.kv_len * kv_n * h;
        t.add_input::<f32>(&[b, node.kv_len, kv_n * h], &draw(kv));
        t.add_input::<f32>(&[b, node.kv_len, kv_n * h], &draw(kv));
    }
    match node.past {
        Some(p) => {
            t.add_input::<f32>(&[b, kv_n, p, h], &draw(b * kv_n * p * h));
            t.add_input::<f32>(&[b, kv_n, p, h], &draw(b * kv_n * p * h));
        }
        None => {
            t.add_optional_input_edge::<f32>();
            t.add_optional_input_edge::<f32>();
        }
    }
    t.add_input::<i32>(&[b], &node.seqlens_k);
    t.add_input::<i32>(&[1], &[node.total]);
    if node.rotary {
        let max = total + 4;
        let angles: Vec<f32> = (0..max * h / 2).map(|i| i as f32 * 0.01).collect();
        let cos: Vec<f32> = angles.iter().map(|a| a.cos()).collect();
        let sin: Vec<f32> = angles.iter().map(|a| a.sin()).collect();
        t.add_input::<f32>(&[max, h / 2], &cos);
        t.add_input::<f32>(&[max, h / 2], &sin);
    } else {
        t.add_optional_input_edge::<f32>();
        t.add_optional_input_edge::<f32>();
    }
    t.add_optional_input_edge::<i64>(); // position_ids
    match node.bias {
        Some((b0, b1)) => {
            t.add_input::<f32>(&[b0, b1, s, total], &draw(b0 * b1 * s * total));
        }
        None => {
            t.add_optional_input_edge::<f32>();
        }
    }
    t.add_optional_input_edge::<f32>(); // head_sink
    for _ in 0..3 {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t.outputs().unwrap_or_else(|e| panic!("{node:?} on {path:?}: {e}"))
}

/// The outputs of `node` on every path match those of the plain attention.
fn same_on_every_path(node: &Node) {
    let standard = outputs(node, Path::Standard);
    for path in [Path::Registered, Path::SmallBlocks, Path::SplitDecode] {
        let flash = outputs(node, path);
        assert_eq!(flash.len(), standard.len(), "{node:?} {path:?}");
        for (i, (got, want)) in flash.iter().zip(&standard).enumerate() {
            assert_eq!(got.shape(), want.shape(), "{node:?} {path:?} output {i}");
            let (got, want) = (got.as_slice::<f32>().unwrap(), want.as_slice::<f32>().unwrap());
            for (j, (&g, &w)) in got.iter().zip(want).enumerate() {
                let diff = (g - w).abs();
                assert!(
                    diff <= TOLERANCE || diff <= w.abs() * TOLERANCE,
                    "{node:?} {path:?} output {i} element {j}: {g} vs {w}"
                );
            }
        }
    }
}

#[test]
fn prompts_match_on_both_paths() {
    // A first prompt; one right-padded by batch (ragged lengths); a prompt over a past.
    same_on_every_path(&Node {
        b: 2,
        s: 5,
        n: 4,
        kv_n: 2,
        h: 16,
        kv_len: 5,
        seqlens_k: vec![4, 4],
        total: 5,
        ..BASE
    });
    same_on_every_path(&Node { b: 2, s: 6, kv_len: 6, seqlens_k: vec![3, 5], total: 6, ..BASE });
    same_on_every_path(&Node {
        s: 3,
        n: 4,
        h: 16,
        past: Some(6),
        kv_len: 3,
        seqlens_k: vec![8],
        total: 9,
        ..BASE
    });
}

#[test]
fn decodes_match_on_both_paths() {
    // A decode over a past; ragged lengths; a shared cache; rotary with a bias of one batch and head.
    same_on_every_path(&Node {
        b: 2,
        n: 4,
        kv_n: 2,
        h: 16,
        past: Some(8),
        seqlens_k: vec![8, 8],
        total: 9,
        ..BASE
    });
    same_on_every_path(&Node { b: 2, past: Some(8), seqlens_k: vec![5, 8], total: 9, ..BASE });
    same_on_every_path(&Node {
        b: 2,
        kv_n: 2,
        past: Some(7),
        kv_len: 0,
        seqlens_k: vec![6, 6],
        total: 7,
        ..BASE
    });
    same_on_every_path(&Node {
        h: 16,
        past: Some(5),
        seqlens_k: vec![5],
        total: 6,
        bias: Some((1, 1)),
        rotary: true,
        ..BASE
    });
}

#[test]
fn packed_windowed_biased_and_softcapped_nodes_match_on_both_paths() {
    // The packed query with a window and a bias by batch and head; a window in a decode; a softcap, which keeps the
    // plain attention on every path.
    same_on_every_path(&Node {
        b: 2,
        s: 5,
        kv_len: 5,
        seqlens_k: vec![4, 4],
        total: 5,
        packed: true,
        window: Some(2),
        bias: Some((2, 2)),
        ..BASE
    });
    same_on_every_path(&Node {
        b: 2,
        n: 4,
        past: Some(9),
        seqlens_k: vec![9, 9],
        total: 10,
        window: Some(3),
        bias: Some((2, 1)),
        ..BASE
    });
    same_on_every_path(&Node {
        s: 4,
        kv_len: 4,
        seqlens_k: vec![3],
        total: 4,
        softcap: Some(2.0),
        ..BASE
    });
}

#[test]
fn ragged_batches_with_a_bias_or_a_past_and_a_given_scale_match_on_both_paths() {
    // Ragged batches run one by one on the attention by blocks, each reading its rows of a bias by batch, by batch and
    // head, or broadcast, and a first prompt over a past copies none of it.
    let ragged = Node { b: 2, s: 6, kv_len: 6, seqlens_k: vec![3, 5], total: 6, ..BASE };
    for bias in [(2, 2), (2, 1), (1, 1), (1, 2)] {
        same_on_every_path(&Node { bias: Some(bias), ..ragged.clone() });
    }
    same_on_every_path(&Node {
        b: 2,
        s: 4,
        past: Some(4),
        kv_len: 4,
        seqlens_k: vec![2, 3],
        total: 4,
        ..BASE
    });
    // A scale other than the default, in a decode and in a prompt.
    same_on_every_path(&Node {
        b: 2,
        n: 4,
        kv_n: 2,
        past: Some(8),
        seqlens_k: vec![8, 8],
        total: 9,
        scale: Some(0.5),
        ..BASE
    });
    same_on_every_path(&Node { scale: Some(0.25), ..ragged });
}

#[test]
fn the_default_scale_is_one_over_the_root_of_the_head_size_on_every_path() {
    let node = Node { b: 2, s: 5, kv_len: 5, seqlens_k: vec![4, 2], total: 5, h: 16, ..BASE };
    let given = Node { scale: Some(0.25), ..node.clone() };
    for path in PATHS {
        let (default, explicit) = (outputs(&node, path), outputs(&given, path));
        for (d, e) in default.iter().zip(&explicit) {
            assert_eq!(d.as_slice::<f32>().unwrap(), e.as_slice::<f32>().unwrap(), "{path:?}");
        }
    }
}

#[test]
fn a_head_size_of_zero_gives_empty_outputs_on_both_paths() {
    let node = Node { b: 2, s: 2, h: 0, kv_len: 2, seqlens_k: vec![1, 1], total: 2, ..BASE };
    same_on_every_path(&node);
    let out = outputs(&node, Path::Standard);
    assert_eq!(out[0].shape().dims(), [2, 2, 0]);
    assert_eq!(out[1].shape().dims(), [2, 1, 2, 0]);
}
