// Origin: 5c9631d0b05208677dbc0c95e38f6a57d7d080d41407c55161d6d24c114557ff
//! The quantization helpers of the original's `core/util/qmath.h` (026 T260, FR-117) that QuantizeLinear and
//! DynamicQuantizeLinear call: `RoundHalfToEven`, `GetQuantizationParameter`, `ParQuantizeLinearStd` and the
//! `BlockedQuantizeLinear` of float into the integer types of 8 and 16 bits (its `output_type_group` 0).
//!
//! The original's thread pool is the job's [`Parallel`] (D-237): each helper hands its blocks to `TryParallelFor`
//! with the original's cost of a block (`qmath.h:72-73,128-135,464-471,518-521`), which groups consecutive blocks into
//! the tasks [`blocks`] gives, each owning its stretch of the output. A task computes where its first block starts from
//! the block's index, as the original's lambda does at the start of each range. The 16-bit float, 8-bit float, 4-bit and 2-bit paths stay out
//! with the operators' types, and so do `GetQuantizationParameter`'s `ReduceRange` and `Symmetric`, which the
//! original keeps for its tests.

use std::ops::Range;

use teseladb_infer::exec::Parallel;
use teseladb_infer::exec::parallel::{
    TensorOpCost, blocks, degree_of_parallelism, try_simple_parallel_for,
};
use teseladb_infer_math::func::min_max;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::quant::{QuantByte, QuantError, QuantInt, quantize_linear};

/// The original's `MAX_DEGREE_OF_PAR_FOR_MINMAX`: the most blocks the minimum and maximum are split into.
const MAX_DEGREE_OF_PAR_FOR_MINMAX: usize = 32;
/// The granularity of the blocks of the minimum and maximum (`granularity` of `GetQuantizationParameter`).
const MIN_MAX_GRANULARITY: usize = 128;
/// The block of `ParQuantizeLinearStd`.
const PAR_QUANTIZE_BLOCK_SIZE: usize = 128;
/// The `thread_block_size` that `quantize_linear.cc` passes to `BlockedQuantizeLinear::opNotLastAxis`.
pub(crate) const THREAD_BLOCK_SIZE: usize = 128;

/// The original's `TryParallelFor` over the blocks `items`, block `i` of `cost` handed to `f` with its index: the
/// blocks of each range [`blocks`] gives run in order in one task, the ranges at once on the job's threads, a single
/// range on the calling thread.
fn try_parallel_for_items<C: Send, E: Send>(
    parallel: &dyn Parallel,
    items: Vec<C>,
    cost: &TensorOpCost,
    f: &(dyn Fn(usize, C) -> Result<(), E> + Sync),
) -> Result<(), E> {
    let ranges = blocks(items.len(), cost, degree_of_parallelism(parallel));
    let mut items = items.into_iter().enumerate();
    let groups: Vec<Vec<(usize, C)>> =
        ranges.iter().map(|r| items.by_ref().take(r.len()).collect()).collect();
    try_simple_parallel_for(parallel, groups, &|_, group| {
        group.into_iter().try_for_each(|(i, item)| f(i, item))
    })
}

/// The original's `RoundHalfToEven`: `input - remainderf(input, 1)`, the input itself when it is not finite.
/// `remainderf(x, 1)` is `x - n` with `n` the integer nearest to `x`, the even one on a tie.
pub(crate) fn round_half_to_even(input: f32) -> f32 {
    if !input.is_finite() {
        return input;
    }
    input - (input - input.round_ties_even())
}

/// `std::min(a, b)`: `b` when it is lower than `a`, else `a` (a NaN in `a` stays).
fn std_min(a: f32, b: f32) -> f32 {
    if b < a { b } else { a }
}

/// `std::max(a, b)`: `b` when `a` is lower than it, else `a` (a NaN in `a` stays).
fn std_max(a: f32, b: f32) -> f32 {
    if a < b { b } else { a }
}

/// The original's `TryParallelFor` over `units` blocks of `cost`, `unit_len` elements of `out` each (the last one
/// shorter): `f` gets the blocks of each range [`blocks`] gives and their stretch of `out`, the ranges at once on the
/// job's threads, a single range on the calling thread.
fn try_parallel_for_blocks<T: Send, E: Send>(
    parallel: &dyn Parallel,
    out: &mut [T],
    unit_len: usize,
    cost: &TensorOpCost,
    f: &(dyn Fn(Range<usize>, &mut [T]) -> Result<(), E> + Sync),
) -> Result<(), E> {
    let unit_len = unit_len.max(1);
    let ranges = blocks(out.len().div_ceil(unit_len), cost, degree_of_parallelism(parallel));
    let mut rest = out;
    let mut items = Vec::with_capacity(ranges.len());
    for range in ranges {
        let take = (range.len() * unit_len).min(rest.len());
        let (chunk, tail) = std::mem::take(&mut rest).split_at_mut(take);
        rest = tail;
        items.push((range, chunk));
    }
    try_simple_parallel_for(parallel, items, &|_, (range, chunk)| f(range, chunk))
}

/// The original's `GetQuantizationParameter<QType>` (with `ReduceRange` and `Symmetric` false): the scale and zero
/// point that map the range of `data`, widened to hold zero, onto the range of `Q`. The minimum and maximum are taken
/// in blocks over the job's threads when it has more than one and `data` has more than 128 values.
pub(crate) fn get_quantization_parameter<Q: QuantByte>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    data: &[f32],
) -> (f32, Q) {
    let num_of_elements = data.len();
    let block_size =
        if parallel.degree_of_parallelism() > 1 && num_of_elements > MIN_MAX_GRANULARITY {
            num_of_elements.div_ceil(MAX_DEGREE_OF_PAR_FOR_MINMAX).div_ceil(MIN_MAX_GRANULARITY)
                * MIN_MAX_GRANULARITY
        } else {
            num_of_elements
        };
    // `qmath.h:72-78`: the blocks go to `TryParallelFor` with a cost of `block_size` floats read, 2 bytes written and
    // `block_size` cycles; each range finds the minimum and maximum of all its values in one call, into the slot of
    // its first block (the slots of the other blocks keep their start, which leaves the result as it is).
    let num_blocks = num_of_elements.div_ceil(block_size.max(1)).max(1);
    let cost = TensorOpCost {
        bytes_loaded: block_size as f64 * 4.0,
        bytes_stored: 2.0,
        compute_cycles: block_size as f64,
    };
    let ranges = blocks(num_blocks, &cost, degree_of_parallelism(parallel));
    let mut aggregate = vec![(f32::MAX, f32::MIN); ranges.len()];
    let items: Vec<_> = ranges.into_iter().zip(aggregate.iter_mut()).collect();
    let run: Result<(), std::convert::Infallible> =
        try_simple_parallel_for(parallel, items, &|_, (range, slot)| {
            let end = (range.end * block_size).min(num_of_elements);
            *slot = min_max(kernel, &data[range.start * block_size..end]);
            Ok(())
        });
    let Ok(()) = run;

    let (mut min, mut max) = aggregate[0];
    for &(block_min, block_max) in &aggregate[1..] {
        min = std_min(min, block_min);
        max = std_max(max, block_max);
    }
    // Ensure the input range includes zero.
    min = std_min(min, 0.0);
    max = std_max(max, 0.0);

    let (qmin, qmax) = (Q::MIN, Q::MAX);
    let scale = if max == min { 1.0 } else { (max - min) / (qmax - qmin) as f32 };
    let initial_zero_point = qmin as f32 - min / scale;
    let zero_point =
        round_half_to_even(std_max(qmin as f32, std_min(qmax as f32, initial_zero_point)));
    (scale, Q::from_i32(zero_point as i32))
}

/// The original's `ParQuantizeLinearStd` of float: `MlasQuantizeLinear` (`quantize_linear` of `teseladb-infer-math`)
/// over blocks of 128 values on the job's threads.
///
/// # Errors
///
/// Those of [`quantize_linear`], when `input` and `output` differ in length.
pub(crate) fn par_quantize_linear_std<T: QuantInt>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    input: &[f32],
    output: &mut [T],
    scale: f32,
    zero_point: T,
) -> Result<(), QuantError> {
    if input.len() != output.len() {
        return quantize_linear(kernel, input, output, scale, zero_point);
    }
    // `qmath.h:128-135`: blocks of 128 floats read, 128 bytes written and 256 cycles.
    let block = PAR_QUANTIZE_BLOCK_SIZE as f64;
    let cost = TensorOpCost {
        bytes_loaded: block * 4.0,
        bytes_stored: block,
        compute_cycles: block * 2.0,
    };
    try_parallel_for_blocks(parallel, output, PAR_QUANTIZE_BLOCK_SIZE, &cost, &|range, y| {
        let start = range.start * PAR_QUANTIZE_BLOCK_SIZE;
        quantize_linear(kernel, &input[start..start + y.len()], y, scale, zero_point)
    })
}

/// The sizes of a blocked quantization: `k` values on the axis, `n` after it, and the `quant_block_size` along
/// it. The original's `M`, the slices before the axis, is the output's length over `k · n`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Blocked {
    pub(crate) k: usize,
    pub(crate) n: usize,
    pub(crate) quant_block_size: usize,
}

/// One value of `opNotLastAxis`: `clamp(int32(nearbyint(x / sc)) + zp, low, high)`. The original's conversion of a
/// float outside the 32-bit range (or not a number) has no defined value in C++; here it is that of the AArch64
/// conversion, saturated, and a NaN gives 0. The sum then wraps as the machine's addition does.
fn quantize_not_last_axis_value(x: f32, sc: f32, zp: i32, low: i32, high: i32) -> i32 {
    ((x / sc).round_ties_even() as i32).wrapping_add(zp).clamp(low, high)
}

/// The original's `BlockedQuantizeLinear<float, TOut, 0>::opNotLastAxis`: the quantize axis is not the last one, so
/// within a block the scale's index moves with the output's. The work is cut into blocks of `thread_block_size`
/// values of each row of `n`.
pub(crate) fn blocked_quantize_not_last_axis<T: QuantInt>(
    parallel: &dyn Parallel,
    input: &[f32],
    scale: &[f32],
    zero_point: Option<&[T]>,
    output: &mut [T],
    sizes: Blocked,
    thread_block_size: usize,
) {
    let Blocked { k: k_dim, n: n_dim, quant_block_size } = sizes;
    if n_dim == 0 || k_dim == 0 {
        return;
    }
    let (low, high) = (T::MIN, T::MAX);
    let num_thread_block_n = n_dim.div_ceil(thread_block_size);
    let kn = k_dim * n_dim;
    let num_quant_block_kn = k_dim.div_ceil(quant_block_size) * n_dim;
    let num_thread_block_kn = k_dim * num_thread_block_n;

    let block = |begin: usize, out: &mut [T]| {
        let (m, k) =
            (begin / num_thread_block_kn, begin % num_thread_block_kn / num_thread_block_n);
        let n = begin % num_thread_block_n * thread_block_size;
        let output_idx = m * kn + k * n_dim + n;
        let quant_param_idx = m * num_quant_block_kn + k / quant_block_size * n_dim + n;
        for (i, o) in out.iter_mut().enumerate() {
            let zp = zero_point.map_or(0, |z| z[quant_param_idx + i].to_i32());
            let sc = scale[quant_param_idx + i];
            *o =
                T::from_i32(quantize_not_last_axis_value(input[output_idx + i], sc, zp, low, high));
        }
    };
    let items: Vec<&mut [T]> =
        output.chunks_mut(n_dim).flat_map(|row| row.chunks_mut(thread_block_size)).collect();
    // `qmath.h:464-471`: a block of `thread_block_size` reads two floats and writes one `T` per value, 2 cycles each.
    let tbs = thread_block_size as f64;
    let cost = TensorOpCost {
        bytes_loaded: tbs * 8.0,
        bytes_stored: tbs * size_of::<T>() as f64,
        compute_cycles: tbs * 2.0,
    };
    let run: Result<(), std::convert::Infallible> =
        try_parallel_for_items(parallel, items, &cost, &|begin, out| {
            block(begin, out);
            Ok(())
        });
    let Ok(()) = run;
}

/// The original's `BlockedQuantizeLinear<float, TOut, 0>::opLastAxis`: the quantize axis is the last one and each
/// quantization block, the last of a row shorter when `quant_block_size` does not divide `k`, is one
/// `MlasQuantizeLinear` with its own scale and zero point.
///
/// # Errors
///
/// Those of [`quantize_linear`].
pub(crate) fn blocked_quantize_last_axis<T: QuantInt>(
    parallel: &dyn Parallel,
    kernel: FloatKernel,
    input: &[f32],
    scale: &[f32],
    zero_point: Option<&[T]>,
    output: &mut [T],
    sizes: Blocked,
) -> Result<(), QuantError> {
    let Blocked { k: k_dim, n: _, quant_block_size } = sizes;
    if k_dim == 0 {
        return Ok(());
    }
    let block = |begin: usize, x: &[f32], y: &mut [T]| {
        let zp = zero_point.map_or(T::from_i32(0), |z| z[begin]);
        quantize_linear(kernel, x, y, scale[begin], zp)
    };
    let items: Vec<(&[f32], &mut [T])> = input
        .chunks(k_dim)
        .zip(output.chunks_mut(k_dim))
        .flat_map(|(x, y)| x.chunks(quant_block_size).zip(y.chunks_mut(quant_block_size)))
        .collect();
    // `qmath.h:518-521`: a quantization block reads its floats and writes its `T`s, 2 cycles a value.
    let qbs = quant_block_size as f64;
    let cost = TensorOpCost {
        bytes_loaded: qbs * 4.0,
        bytes_stored: qbs * size_of::<T>() as f64,
        compute_cycles: qbs * 2.0,
    };
    try_parallel_for_items(parallel, items, &cost, &|begin, (x, y)| block(begin, x, y))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_infer::exec::{Parallel, Sequential};
    use teseladb_infer_math::platform::FloatKernel;

    use super::*;

    /// A job that says it has four threads and runs its tasks in turn, so the split paths run.
    struct FourThreads;

    impl Parallel for FourThreads {
        fn degree_of_parallelism(&self) -> usize {
            4
        }

        fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
            for task in tasks {
                task();
            }
        }
    }

    fn kernel() -> FloatKernel {
        FloatKernel::detect()
    }

    #[test]
    fn round_half_to_even_takes_the_even_integer_on_a_tie() {
        let cases = [
            (0.5, 0.0),
            (1.5, 2.0),
            (2.5, 2.0),
            (-1.5, -2.0),
            (-2.5, -2.0),
            (2.4, 2.0),
            (-2.6, -3.0),
        ];
        for (input, expected) in cases {
            assert_eq!(round_half_to_even(input), expected, "{input}");
        }
        // `x - remainderf(x, 1)` of -0.5 is +0, not the -0 of a plain rounding.
        assert!(round_half_to_even(-0.5).is_sign_positive());
        assert_eq!(round_half_to_even(f32::INFINITY), f32::INFINITY);
        assert!(round_half_to_even(f32::NAN).is_nan());
    }

    #[test]
    fn quantization_parameter_of_a_zero_range_is_scale_one() {
        for data in [&[][..], &[0.0, 0.0, 0.0][..]] {
            assert_eq!(get_quantization_parameter::<u8>(&Sequential, kernel(), data), (1.0, 0));
            assert_eq!(get_quantization_parameter::<i8>(&Sequential, kernel(), data), (1.0, -128));
        }
    }

    #[test]
    fn quantization_parameter_widens_the_range_to_zero_and_rounds_the_zero_point_to_even() {
        // Only positive values: the minimum becomes 0.
        assert_eq!(
            get_quantization_parameter::<u8>(&Sequential, kernel(), &[1.0, 2.0, 3.0]),
            (3.0 / 255.0, 0)
        );
        // Only negative values: the maximum becomes 0 and the zero point is the top of the range.
        assert_eq!(
            get_quantization_parameter::<u8>(&Sequential, kernel(), &[-2.0, -1.0]),
            (2.0 / 255.0, 255)
        );
        // A scale of 1 and an initial zero point of 127.5: the even 128.
        assert_eq!(
            get_quantization_parameter::<u8>(&Sequential, kernel(), &[-127.5, 127.5]),
            (1.0, 128)
        );
        // In int8 the same range starts at -128: -128 + 127.5 = -0.5, which goes to the even 0.
        assert_eq!(
            get_quantization_parameter::<i8>(&Sequential, kernel(), &[-127.5, 127.5]),
            (1.0, 0)
        );
    }

    #[test]
    fn quantization_parameter_in_blocks_matches_one_pass() {
        // 300 values with four threads: blocks of 128 (ceil(300 / 32) rounded up to the granularity), three of them.
        let data: Vec<f32> = (0..300).map(|i| (i as f32 * 0.37).sin() * 5.0 - 1.0).collect();
        let mut extreme = data.clone();
        extreme[290] = 9.0;
        extreme[5] = -7.0;
        for d in [&data, &extreme] {
            assert_eq!(
                get_quantization_parameter::<u8>(&FourThreads, kernel(), d),
                get_quantization_parameter::<u8>(&Sequential, kernel(), d)
            );
        }
        let (scale, zp) = get_quantization_parameter::<u8>(&FourThreads, kernel(), &extreme);
        assert_eq!(scale, 16.0 / 255.0);
        assert_eq!(zp, 112);
    }

    /// A job of four threads that counts the tasks it runs.
    struct Counting(std::cell::Cell<usize>);

    impl Parallel for Counting {
        fn degree_of_parallelism(&self) -> usize {
            4
        }

        fn run(&self, tasks: &mut [&mut (dyn FnMut() + Send)]) {
            self.0.set(self.0.get() + tasks.len());
            for task in tasks {
                task();
            }
        }
    }

    /// The tasks `run` hands to a job of four threads.
    fn tasks_of(run: impl FnOnce(&dyn Parallel)) -> usize {
        let job = Counting(std::cell::Cell::new(0));
        run(&job);
        job.0.into_inner()
    }

    /// `qmath.h:72-73,128-135,518-521`: `TryParallelFor` with the original's cost of a block. Four threads:
    /// - the minimum and maximum of 1,000,000 floats, 32 blocks of 31,360 that cost 52,920 cycles each, ranges of 2
    ///   blocks: 16 tasks; 300 floats are one range on the calling thread;
    /// - `ParQuantizeLinearStd` of 1,000,000 floats, 7,813 blocks of 128 at 366 cycles, ranges of 489: 16 tasks;
    /// - the blocked quantization along the last axis of 64 × 4,096 in blocks of 128, 2,048 blocks at 366 cycles,
    ///   ranges of 128: 16 tasks.
    #[test]
    fn quantize_helpers_split_as_the_original_try_parallel_for() {
        let x: Vec<f32> = (0..1_000_000).map(|i| ((i % 1000) as f32 - 400.0) * 0.25).collect();
        let k = kernel();
        let whole = get_quantization_parameter::<u8>(&Sequential, k, &x);
        let mut split = (0.0, 0);
        assert_eq!(tasks_of(|p| split = get_quantization_parameter::<u8>(p, k, &x)), 16);
        assert_eq!(split, whole);
        let mut small = (0.0, 0);
        assert_eq!(tasks_of(|p| small = get_quantization_parameter::<u8>(p, k, &x[..300])), 0);
        assert_eq!(small, get_quantization_parameter::<u8>(&Sequential, k, &x[..300]));
        let (mut a, mut b) = (vec![0u8; x.len()], vec![0u8; x.len()]);
        par_quantize_linear_std(&Sequential, k, &x, &mut a, 0.5, 100).unwrap();
        let tasks = tasks_of(|p| par_quantize_linear_std(p, k, &x, &mut b, 0.5, 100).unwrap());
        assert_eq!((tasks, a == b), (16, true));
        let x = &x[..64 * 4096];
        let scales: Vec<f32> = (0..64 * 32).map(|i| 0.1 + (i % 5) as f32 * 0.05).collect();
        let sizes = Blocked { k: 4096, n: 1, quant_block_size: 128 };
        let (mut a, mut b) = (vec![0u8; x.len()], vec![0u8; x.len()]);
        blocked_quantize_last_axis(&Sequential, k, x, &scales, None, &mut a, sizes).unwrap();
        let tasks = tasks_of(|p| {
            blocked_quantize_last_axis(p, k, x, &scales, None, &mut b, sizes).unwrap();
        });
        assert_eq!((tasks, a == b), (16, true));
    }

    #[test]
    fn par_quantize_linear_std_rounds_ties_to_even_and_saturates() {
        let mut y = [0i8; 5];
        par_quantize_linear_std(
            &Sequential,
            kernel(),
            &[0.5, 1.5, 2.5, -0.5, -1.5],
            &mut y,
            1.0,
            0,
        )
        .unwrap();
        assert_eq!(y, [0, 2, 2, 0, -2]);
        let mut y = [0u8; 3];
        par_quantize_linear_std(&Sequential, kernel(), &[300.0, -5.0, 250.0], &mut y, 1.0, 10)
            .unwrap();
        assert_eq!(y, [255, 5, 255]);
        let mut y = [0i16; 2];
        par_quantize_linear_std(&Sequential, kernel(), &[40000.0, -40000.0], &mut y, 1.0, 0)
            .unwrap();
        assert_eq!(y, [i16::MAX, i16::MIN]);
        let mut y = [0u16; 2];
        par_quantize_linear_std(&Sequential, kernel(), &[70000.0, -1.0], &mut y, 1.0, 0).unwrap();
        assert_eq!(y, [u16::MAX, 0]);
    }

    #[test]
    fn par_quantize_linear_std_in_blocks_matches_one_pass() {
        let x: Vec<f32> = (0..300).map(|i| i as f32 * 0.5 - 70.0).collect();
        let (mut a, mut b) = (vec![0u8; 300], vec![0u8; 300]);
        par_quantize_linear_std(&FourThreads, kernel(), &x, &mut a, 0.5, 128).unwrap();
        par_quantize_linear_std(&Sequential, kernel(), &x, &mut b, 0.5, 128).unwrap();
        assert_eq!(a, b);
        assert_eq!(&a[..3], &[0, 0, 0]);
        assert_eq!(a[299], 255);
    }

    /// x of shape [1, 3, 2] quantized along axis 1 in blocks of 2: the second block of the axis holds one row.
    fn not_last_axis(parallel: &dyn Parallel, thread_block_size: usize) -> Vec<u8> {
        let x = [0.5, 2.5, -3.0, 300.0, 3.0, 1.5];
        let scale = [1.0, 0.5, 2.0, 1.0];
        let zero_point = [0u8, 1, 10, 0];
        let mut y = vec![0u8; 6];
        let sizes = Blocked { k: 3, n: 2, quant_block_size: 2 };
        blocked_quantize_not_last_axis(
            parallel,
            &x,
            &scale,
            Some(&zero_point),
            &mut y,
            sizes,
            thread_block_size,
        );
        y
    }

    #[test]
    fn blocked_not_last_axis_rounds_ties_to_even_and_takes_the_short_last_block() {
        // Row 0: 0.5 / 1 -> 0, 2.5 / 0.5 + 1 -> 6. Row 1 (same block): -3 / 1 -> 0 (saturated),
        // 300 / 0.5 + 1 -> 255. Row 2 (the last block, one row): 3 / 2 + 10 -> 12 (2 + 10), 1.5 / 1 -> 2.
        let expected = vec![0, 6, 0, 255, 12, 2];
        assert_eq!(not_last_axis(&Sequential, THREAD_BLOCK_SIZE), expected);
        assert_eq!(not_last_axis(&FourThreads, THREAD_BLOCK_SIZE), expected);
        assert_eq!(not_last_axis(&FourThreads, 1), expected);
    }

    #[test]
    fn blocked_not_last_axis_converts_before_it_saturates() {
        // The original converts x / sc to a 32-bit integer and only then adds the zero point and clamps. A value
        // past the 32-bit range saturates in the conversion and the zero point carries the sum past the other end:
        // 3e9 with a zero point of 10 is 0 in u8, and -3e9 with a zero point of -10 is 127 in i8.
        let sizes = Blocked { k: 1, n: 1, quant_block_size: 1 };
        let mut y = [0u8; 1];
        blocked_quantize_not_last_axis(
            &Sequential,
            &[3e9],
            &[1.0],
            Some(&[10u8][..]),
            &mut y,
            sizes,
            128,
        );
        assert_eq!(y, [0]);
        let mut y = [0i8; 1];
        blocked_quantize_not_last_axis(
            &Sequential,
            &[-3e9],
            &[1.0],
            Some(&[-10i8][..]),
            &mut y,
            sizes,
            128,
        );
        assert_eq!(y, [127]);
        // Within the range the clamp is the type's: 1e9 is 32767 in i16.
        let mut y = [0i16; 1];
        blocked_quantize_not_last_axis(&Sequential, &[1e9], &[1.0], None, &mut y, sizes, 128);
        assert_eq!(y, [i16::MAX]);
    }

    #[test]
    fn blocked_last_axis_quantizes_each_block_with_its_parameters() {
        // x of shape [2, 5] in blocks of 2 along the last axis: blocks of 2, 2 and 1 values per row.
        let x = [0.5, 1.5, 2.5, 3.5, 9.0, -0.5, -1.5, 100.0, -100.0, 4.5];
        let scale = [1.0, 1.0, 3.0, 1.0, 0.5, 1.0];
        let zero_point = [0i8, 1, 0, 0, 0, -1];
        let sizes = Blocked { k: 5, n: 1, quant_block_size: 2 };
        let expected = [0, 2, 3, 5, 3, 0, -2, 127, -128, 3];
        for parallel in [&Sequential as &dyn Parallel, &FourThreads] {
            let mut y = [0i8; 10];
            blocked_quantize_last_axis(
                parallel,
                kernel(),
                &x,
                &scale,
                Some(&zero_point),
                &mut y,
                sizes,
            )
            .unwrap();
            assert_eq!(y, expected);
        }
    }
}
