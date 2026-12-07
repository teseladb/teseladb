//! The helpers of the attention of the CPU kernels called directly (026 T374): the chunks of a step on one thread
//! and over several, an error of a chunk on both, the steps of nothing, and the refusals of the attention of the
//! beams for a cache or a past that does not hold its positions.

use std::cell::Cell;

use teseladb_infer::exec::parallel::TensorOpCost;
use teseladb_infer::exec::{KernelError, Parallel};
use teseladb_infer_math::platform::FloatKernel;

use super::attention_base::AttentionBase;
use super::attention_cpu_base::{
    BeamInputs, BeamOutputs, ChunkSplit, apply_attention_with_beams, for_each_chunk,
    for_each_chunk_split, math_error, softmax_threaded_in_place,
};

/// A job of `threads` threads whose tasks run in turn on the calling thread, counted.
struct Threads {
    threads: usize,
    tasks: Cell<usize>,
}

impl Parallel for Threads {
    fn degree_of_parallelism(&self) -> usize {
        self.threads
    }

    fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
        self.tasks.set(self.tasks.get() + tasks.len());
        for task in tasks {
            task();
        }
    }
}

fn job(threads: usize) -> Threads {
    Threads { threads, tasks: Cell::new(0) }
}

/// Each chunk gets its index, refused at `fail`.
fn mark(fail: usize) -> impl Fn(usize, &mut [f32]) -> Result<(), KernelError> + Sync {
    move |i, chunk| {
        if i == fail {
            return Err(KernelError::Invalid(format!("chunk {i}")));
        }
        chunk.fill(i as f32);
        Ok(())
    }
}

#[test]
fn the_chunks_take_their_index_on_one_thread_and_over_several() {
    // 7 chunks of 2 over 3 threads: tasks of 3, 3 and 1 chunks.
    for (threads, tasks) in [(1, 0), (3, 3), (8, 7)] {
        let job = job(threads);
        let mut data = vec![-1.0f32; 14];
        for_each_chunk(&job, &mut data, 2, &mark(usize::MAX)).unwrap();
        let expected: Vec<f32> = (0..14).map(|i| (i / 2) as f32).collect();
        assert_eq!(data, expected, "{threads} threads");
        assert_eq!(job.tasks.get(), tasks, "{threads} threads");
    }
    // One chunk stays on the calling thread.
    let job = job(3);
    let mut one = vec![-1.0f32; 2];
    for_each_chunk(&job, &mut one, 2, &mark(usize::MAX)).unwrap();
    assert_eq!((one, job.tasks.get()), (vec![0.0, 0.0], 0));
}

#[test]
fn an_error_of_a_chunk_is_the_error_of_the_step() {
    for threads in [1, 3] {
        let mut data = vec![0.0f32; 14];
        let e = for_each_chunk(&job(threads), &mut data, 2, &mark(5)).unwrap_err();
        assert_eq!(e.to_string(), KernelError::Invalid("chunk 5".into()).to_string());
    }
}

#[test]
fn a_step_of_nothing_runs_no_chunk() {
    let never = |_: usize, _: &mut [f32]| -> Result<(), KernelError> { panic!("a chunk ran") };
    let never_split = |_: usize, _: &mut [f32], _: Option<&mut [f32]>| -> Result<(), KernelError> {
        panic!("a chunk ran")
    };
    let cost = ChunkSplit::Cost(TensorOpCost {
        bytes_loaded: 1.0,
        bytes_stored: 1.0,
        compute_cycles: 1.0,
    });
    let mut data = vec![1.0f32; 4];
    for (width, len) in [(0, 4), (2, 0)] {
        for_each_chunk(&job(4), &mut data[..len], width, &never).unwrap();
        for_each_chunk_split(&job(4), (&mut data[..len], None), width, &cost, &never_split)
            .unwrap();
        softmax_threaded_in_place(&job(4), FloatKernel::scalar(), &mut data[..len], width).unwrap();
    }
    assert_eq!(data, [1.0; 4]);
}

/// An error of the math library becomes a refusal of the kernel with its message.
#[test]
fn an_error_of_the_math_library_is_a_refusal_with_its_message() {
    match math_error("a region ends past its output") {
        KernelError::Invalid(message) => assert_eq!(message, "a region ends past its output"),
        other => panic!("{other:?}"),
    }
}

/// One batch of 2 beams, one head of 2, a buffer of 3 positions with a past of 1.
const BEAMS: usize = 2;
const H: usize = 2;
const M: usize = 3;

fn base() -> AttentionBase {
    AttentionBase {
        num_heads: 1,
        is_unidirectional: false,
        qkv_hidden_sizes: Vec::new(),
        require_same_hidden_size: false,
        past_present_share_buffer: true,
        do_rotary: false,
        mask_filter_value: -10_000.0,
        scale: 0.0,
    }
}

/// The attention of the beams with `past` positions, a cache `cache`, a buffer of `m` positions, the past given or
/// not, and a present of `present` elements.
fn beams(
    (past, m, beam_width): (usize, usize, usize),
    cache: &[i32],
    with_past: bool,
    present: usize,
) -> Result<(), KernelError> {
    let qkv = vec![0.5f32; BEAMS * H];
    let past_kv = [0.25f32; BEAMS * M * H];
    let a = BeamInputs {
        q: &qkv,
        k: &qkv,
        v: &qkv,
        mask_index: None,
        past_key: with_past.then_some(&past_kv[..]),
        past_value: with_past.then_some(&past_kv[..]),
        attention_bias: None,
        broadcast_attn_bias_dim_0: false,
        broadcast_attn_bias_dim_1: false,
        cache_indirection: cache,
        batch_size: BEAMS,
        past_sequence_length: past,
        max_sequence_length: m,
        head_size: H,
        v_head_size: H,
        beam_width,
    };
    let (mut output, mut present_key, mut present_value) =
        (vec![0.0f32; BEAMS * H], vec![0.0f32; present], vec![0.0f32; present]);
    let o = BeamOutputs {
        output: &mut output,
        present_key: &mut present_key,
        present_value: &mut present_value,
        output_qk: None,
    };
    apply_attention_with_beams(&base(), FloatKernel::scalar(), &job(1), &a, o)
}

fn refusal(result: Result<(), KernelError>) -> String {
    result.unwrap_err().to_string()
}

#[test]
fn the_beams_run_over_a_past_that_holds_their_positions() {
    beams((1, M, BEAMS), &[0; BEAMS * M], true, BEAMS * M * H).unwrap();
    // No past: the cache is not read and no past is needed.
    beams((0, M, BEAMS), &[], false, BEAMS * M * H).unwrap();
}

#[test]
fn the_beams_refuse_a_cache_or_a_past_that_does_not_hold_their_positions() {
    let positions = "the past and present of the beams do not hold their positions";
    let full = BEAMS * M * H;
    let cases = [
        (refusal(beams((1, M, BEAMS), &[0; 2], true, full)), "is shorter than its positions"),
        (refusal(beams((1, M, BEAMS), &[0; BEAMS * M], false, full)), "a past that is not given"),
        (refusal(beams((1, M, 0), &[0; BEAMS * M], true, full)), positions),
        (refusal(beams((3, M, BEAMS), &[0; BEAMS * M], true, full)), positions),
        (refusal(beams((1, M, BEAMS), &[0; BEAMS * M], true, full - 1)), positions),
        (refusal(beams((1, M + 1, BEAMS), &[0; BEAMS * (M + 1)], true, full + 4)), positions),
    ];
    for (got, expected) in cases {
        assert!(got.contains(expected), "expected {expected:?}, got {got}");
    }
}
