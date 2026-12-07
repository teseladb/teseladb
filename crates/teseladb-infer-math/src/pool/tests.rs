// Origin: cb82b1972809f0874a6a8087a81dd817ab9695c6190c22d7af67fdfea00df1dc
// Origin: 4b1b393f821502912bfcd2e9b08c9696af383f73c733f14e535114e30e1414f6
// Origin: ebb85882f45b5cbabdc55cfc6b3280e21d6ae47c3529192950e5653b848f3c0c
// Origin: c92b1d717978ac6c478114d694b933ba75caeb10f7f1fd097a0ef7137767a079
// Origin: d39aa3d3f3795f7e83f869a722c1ce229622dc874f1e14805c57043af9e4fea2
// Origin: ce571768bc411a2cd1446db94fb03471d7510e62e26c72a4acdc50b90582fdf7
//! Pooling (026 T227, FR-081, FR-128), from the original's tests of its 2D and 3D pooling: maximum, average with
//! and without the padding counted, and global, each against the plain loop of the original's reference with the
//! same bits (`memcmp`), on the original's fill (whole numbers from 21 to 63, so that every sum is exact).
//!
//! The original's lists run whole natively: the short ones, and the long ones with every input size of their list and
//! every kernel size, stride and padding below the kernel size (656 292 shapes in two dimensions, 35 937 216 in three).
//! Under Miri a fixed sample of the cases runs ([`crate::miri_sample`]), the long lists taken from their small planes
//! and volumes with one stride and one padding per input and kernel size. Beyond the original: one dimension with every padding, the shapes the original's driver refuses, and
//! slices shorter than the shapes.

use super::{Pool, PoolError, PoolKind};
use crate::miri_sample;

const KINDS: [PoolKind; 3] =
    [PoolKind::Maximum, PoolKind::AverageExcludePad, PoolKind::AverageIncludePad];

/// The original's fill: whole numbers from 21 to 63, in steps of 7 modulo 43.
fn original_fill(len: usize) -> Vec<f32> {
    let mut value = 11.0f32;
    (0..len)
        .map(|_| {
            let out = value + 21.0;
            value += 7.0;
            if value >= 43.0 {
                value -= 43.0;
            }
            out
        })
        .collect()
}

/// One pooling shape: batch, channels, and per spatial axis the input, kernel, padding before and after, stride.
#[derive(Clone, Debug)]
struct Shape {
    batch: usize,
    channels: usize,
    input: Vec<usize>,
    kernel: Vec<usize>,
    pad_before: Vec<usize>,
    pad_after: Vec<usize>,
    stride: Vec<usize>,
}

impl Shape {
    /// The output size of each axis, or `None` if one is not positive (the original's test then does nothing).
    fn output(&self) -> Option<Vec<usize>> {
        (0..self.input.len())
            .map(|d| {
                let span = self.input[d] + self.pad_before[d] + self.pad_after[d];
                (span >= self.kernel[d]).then(|| (span - self.kernel[d]) / self.stride[d] + 1)
            })
            .collect()
    }
}

/// The original's reference: for each output, the plain loop over the window inside the input, divided by the window
/// with or without the padding.
fn reference(kind: PoolKind, s: &Shape, out_dims: &[usize], input: &[f32]) -> Vec<f32> {
    // The axes as 3 (depth, height, width), those a shape lacks of size 1 in front.
    let lead = 3 - s.input.len();
    let axis = |v: &[usize], d: usize, none: usize| if d < lead { none } else { v[d - lead] };
    let (inp, outp): ([usize; 3], [usize; 3]) = (
        std::array::from_fn(|d| axis(&s.input, d, 1)),
        std::array::from_fn(|d| axis(out_dims, d, 1)),
    );
    let window = |d: usize, p: usize| {
        let start = (p * axis(&s.stride, d, 1)) as i64 - axis(&s.pad_before, d, 0) as i64;
        let end = start + axis(&s.kernel, d, 1) as i64;
        (start.max(0) as usize, end.min(inp[d] as i64) as usize)
    };
    let kernel_size = s.kernel.iter().product::<usize>() as f32;
    let in_size = inp.iter().product::<usize>();
    let mut out = Vec::with_capacity(s.batch * s.channels * outp.iter().product::<usize>());
    for c in 0..s.batch * s.channels {
        let plane = &input[c * in_size..(c + 1) * in_size];
        for pd in 0..outp[0] {
            let (d0, d1) = window(0, pd);
            for ph in 0..outp[1] {
                let (h0, h1) = window(1, ph);
                for pw in 0..outp[2] {
                    let (w0, w1) = window(2, pw);
                    let mut acc = if kind == PoolKind::Maximum { f32::MIN } else { 0.0 };
                    let mut count = 0usize;
                    for d in d0..d1 {
                        for h in h0..h1 {
                            for w in w0..w1 {
                                let v = plane[(d * inp[1] + h) * inp[2] + w];
                                acc = if kind == PoolKind::Maximum { acc.max(v) } else { acc + v };
                                count += 1;
                            }
                        }
                    }
                    out.push(match kind {
                        PoolKind::Maximum => acc,
                        PoolKind::AverageExcludePad => acc / count as f32,
                        PoolKind::AverageIncludePad => acc / kernel_size,
                    });
                }
            }
        }
    }
    out
}

/// One case of the original's `Test` for every kind: the bits of the reference, or nothing if the output is empty.
fn case(s: &Shape) {
    let Some(out_dims) = s.output() else { return };
    let mut input_shape = vec![s.batch, s.channels];
    input_shape.extend(&s.input);
    let mut output_shape = vec![s.batch, s.channels];
    output_shape.extend(&out_dims);
    let padding: Vec<usize> = s.pad_before.iter().chain(&s.pad_after).copied().collect();
    let input = original_fill(input_shape.iter().product());
    for kind in KINDS {
        let want = reference(kind, s, &out_dims, &input);
        let mut got = vec![-1.0f32; want.len()];
        let pool = Pool {
            kind,
            input_shape: &input_shape,
            kernel_shape: Some(&s.kernel),
            padding: Some(&padding),
            strides: Some(&s.stride),
            output_shape: &output_shape,
        };
        pool.run(&input, &mut got).expect("a valid pooling");
        let same = got.iter().zip(&want).all(|(x, y)| x.to_bits() == y.to_bits());
        assert!(
            same,
            "{kind:?} {s:?}: first difference at {:?}",
            got.iter().zip(&want).position(|(x, y)| x.to_bits() != y.to_bits())
        );
    }
}

fn shape2(
    [batch, channels, h, w]: [usize; 4],
    [kh, kw]: [usize; 2],
    [p0, p1, p2, p3]: [usize; 4],
    [sh, sw]: [usize; 2],
) -> Shape {
    Shape {
        batch,
        channels,
        input: vec![h, w],
        kernel: vec![kh, kw],
        pad_before: vec![p0, p1],
        pad_after: vec![p2, p3],
        stride: vec![sh, sw],
    }
}

fn shape3(io: [usize; 5], k: [usize; 3], p: [usize; 6], st: [usize; 3]) -> Shape {
    Shape {
        batch: io[0],
        channels: io[1],
        input: io[2..].to_vec(),
        kernel: k.to_vec(),
        pad_before: p[..3].to_vec(),
        pad_after: p[3..].to_vec(),
        stride: st.to_vec(),
    }
}

/// Every point of the grid `0..bounds[0]` × … × `0..bounds[N - 1]`, the last axis fastest (the order of the original's
/// nested loops).
fn grid<const N: usize>(bounds: [usize; N]) -> impl Iterator<Item = [usize; N]> {
    let total: usize = bounds.iter().product();
    (0..total).map(move |index| grid_point(bounds, index))
}

/// Point `index` of [`grid`].
fn grid_point<const N: usize>(bounds: [usize; N], mut index: usize) -> [usize; N] {
    let mut point = [0; N];
    for d in (0..N).rev() {
        point[d] = index % bounds[d];
        index /= bounds[d];
    }
    point
}

/// Natively every point of [`grid`]; under Miri only the one at `salt` modulo their count. Walking the whole table of
/// a long list (millions of strides and paddings) takes Miri hours even when it runs a few cases, so there each input
/// and kernel size takes one stride and one padding, varied by the salt, and the sample is taken from that table.
fn grid_or_one<const N: usize>(
    bounds: [usize; N],
    salt: usize,
) -> impl Iterator<Item = [usize; N]> {
    let total: usize = bounds.iter().product();
    let indices = if cfg!(miri) { salt % total..salt % total + 1 } else { 0..total };
    indices.map(move |index| grid_point(bounds, index))
}

/// The strides 1 to 3 of every axis, in the order of the original's loops ([`grid_or_one`] under Miri).
fn strides<const N: usize>(salt: usize) -> impl Iterator<Item = [usize; N]> {
    grid_or_one([3; N], salt).map(|s| s.map(|x| x + 1))
}

/// One case of a long list ([`miri_sample::walk`]).
fn run(s: Shape) {
    case(&s);
}

/// Under Miri, one case of every this many of the long lists runs.
const LONG_2D_MIRI_STRIDE: usize = 19;
const LONG_3D_MIRI_STRIDE: usize = 137;

#[test]
fn the_short_list_of_the_original_in_two_dimensions_gives_the_reference_bits() {
    let mut cases = Vec::new();
    for i in (0..8).map(|e| 1usize << e) {
        cases.push(shape2([1, 16, i, i], [3, 3], [0; 4], [1, 1]));
        cases.push(shape2([1, 16, i, i], [3, 3], [0; 4], [2, 2]));
        cases.push(shape2([1, 16, i, i], [3, 3], [1; 4], [1, 1]));
        cases.push(shape2([1, 16, i, i], [1, 1], [0; 4], [1, 1]));
        cases.push(shape2([1, 16, i, i], [i, 1], [0; 4], [1, 1]));
        cases.push(shape2([1, 16, i, i], [1, i], [0; 4], [1, 1]));
    }
    // Under Miri one case in five of those of planes up to 8: five is prime to the six shapes of each size.
    let cases = cases.into_iter().filter(|s| !cfg!(miri) || s.input[0] <= 8);
    for s in miri_sample::sample(cases, 5) {
        case(&s);
    }
}

#[test]
fn the_short_list_of_the_original_in_three_dimensions_gives_the_reference_bits() {
    let mut cases = Vec::new();
    for i in (0..6).map(|e| 1usize << e) {
        cases.push(shape3([1, 16, i, i, i], [3, 3, 3], [0; 6], [1, 1, 1]));
        cases.push(shape3([1, 16, i, i, i], [3, 3, 3], [0; 6], [2, 2, 2]));
        cases.push(shape3([1, 16, i, i, i], [3, 3, 3], [1; 6], [1, 1, 1]));
        cases.push(shape3([1, 16, i, i, i], [1, 1, 1], [0; 6], [1, 1, 1]));
        cases.push(shape3([1, 16, i, i, i], [1, i, 1], [0; 6], [1, 1, 1]));
        cases.push(shape3([1, 16, i, i, i], [1, 1, i], [0; 6], [1, 1, 1]));
    }
    let cases = cases.into_iter().filter(|s| !cfg!(miri) || s.input[0] <= 2);
    for s in miri_sample::sample(cases, 3) {
        case(&s);
    }
}

#[test]
fn the_long_list_of_the_original_in_two_dimensions_gives_the_reference_bits() {
    // Under Miri the widths up to 64.
    let widths = (1..2058).filter(|&i| !cfg!(miri) || i <= 64);
    for i in miri_sample::sample(widths, 31) {
        case(&shape2([1, 1, 4, i], [2, 4], [0, 2, 0, 1], [1, 1]));
    }
    const SIZES: [usize; 8] = [53, 17, 11, 5, 4, 3, 2, 1];
    let offered = miri_sample::walk(LONG_2D_MIRI_STRIDE, |walk| {
        for h in SIZES {
            // Under Miri only the small planes.
            for w in SIZES.into_iter().filter(|w| !cfg!(miri) || h * w <= 16) {
                walk.offer(|| shape2([1, 1, h, w], [h, w], [0; 4], [1, 1]), run);
                walk.offer(|| shape2([1, 1, h, w], [h, 1], [0; 4], [1, 1]), run);
                walk.offer(|| shape2([1, 1, h, w], [1, w], [0; 4], [1, 1]), run);
                for kh in (1..=5).take_while(|&k| k <= h) {
                    for kw in (1..=5).take_while(|&k| k <= w) {
                        for st in strides(h + kh + kw) {
                            for p in grid_or_one([kh, kw, kh, kw], w + 5 * kh + kw) {
                                walk.offer(|| shape2([5, 3, h, w], [kh, kw], p, st), run);
                            }
                        }
                    }
                }
            }
        }
    });
    // Under Miri the table is the reduced one (see [`grid_or_one`]).
    assert!(cfg!(miri) || offered == LONG_2D_CASES, "{offered}");
}

/// The cases of the original's long lists (in two dimensions after its single-row sweep).
const LONG_2D_CASES: usize = 656_292;
const LONG_3D_CASES: usize = 35_937_216;

#[test]
fn the_long_list_of_the_original_in_three_dimensions_gives_the_reference_bits() {
    const SIZES: [usize; 6] = [11, 5, 4, 3, 2, 1];
    let offered = miri_sample::walk(LONG_3D_MIRI_STRIDE, |walk| {
        for d in SIZES {
            for h in SIZES {
                // Under Miri only the small volumes.
                for w in SIZES.into_iter().filter(|w| !cfg!(miri) || d * h * w <= 100) {
                    walk.offer(|| shape3([1, 1, d, h, w], [d, h, w], [0; 6], [1, 1, 1]), run);
                    for kd in (1..=4).take_while(|&k| k <= d) {
                        for kh in (1..=4).take_while(|&k| k <= h) {
                            for kw in (1..=4).take_while(|&k| k <= w) {
                                let salt = d + h + w + kd + kh + kw;
                                for st in strides(salt) {
                                    let pads = [kd, kh, kw, kd, kh, kw];
                                    for p in grid_or_one(pads, salt * 7 + kd * kh * kw) {
                                        let kernel = [kd, kh, kw];
                                        walk.offer(|| shape3([1, 1, d, h, w], kernel, p, st), run);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });
    assert!(cfg!(miri) || offered == LONG_3D_CASES, "{offered}");
}

#[test]
fn one_dimension_gives_the_reference_bits() {
    let offered = miri_sample::walk(27, |walk| {
        for w in [1, 3, 4, 7, 16, 33] {
            for k in (1..=4).filter(|&k| k <= w) {
                for stride in 1..=3 {
                    for [before, after] in grid([k, k]) {
                        let shape = || Shape {
                            batch: 2,
                            channels: 3,
                            input: vec![w],
                            kernel: vec![k],
                            pad_before: vec![before],
                            pad_after: vec![after],
                            stride: vec![stride],
                        };
                        walk.offer(shape, run);
                    }
                }
            }
        }
    });
    // Per stride, the kernel sizes' squares: 1 for width 1, 1 + 4 + 9 for width 3, and 30 for the four widths of 4 up.
    assert_eq!(offered, 3 * (1 + 14 + 4 * 30));
}

#[test]
fn global_pooling_without_a_kernel_takes_the_whole_plane() {
    for dims in [vec![7], vec![5, 9], vec![3, 4, 5]] {
        let size: usize = dims.iter().product();
        let mut input_shape = vec![2, 3];
        input_shape.extend(&dims);
        let mut output_shape = vec![2, 3];
        output_shape.extend(dims.iter().map(|_| 1));
        let input = original_fill(6 * size);
        for kind in KINDS {
            let mut got = vec![0.0f32; 6];
            let pool = Pool {
                kind,
                input_shape: &input_shape,
                kernel_shape: None,
                padding: None,
                strides: None,
                output_shape: &output_shape,
            };
            pool.run(&input, &mut got).expect("a valid pooling");
            for (c, g) in got.iter().enumerate() {
                let plane = &input[c * size..(c + 1) * size];
                let want = match kind {
                    PoolKind::Maximum => plane.iter().copied().fold(f32::MIN, f32::max),
                    _ => plane.iter().sum::<f32>() / size as f32,
                };
                assert_eq!(g.to_bits(), want.to_bits(), "{kind:?} {dims:?} channel {c}");
            }
        }
    }
}

#[test]
fn shapes_the_original_refuses_and_short_slices_are_refused() {
    let input = original_fill(64);
    let mut out = vec![0.0f32; 64];
    let run = |input_shape: &[usize],
               kernel: &[usize],
               strides: &[usize],
               output_shape: &[usize],
               len: usize| {
        let mut out = vec![0.0f32; len];
        Pool {
            kind: PoolKind::Maximum,
            input_shape,
            kernel_shape: Some(kernel),
            padding: None,
            strides: Some(strides),
            output_shape,
        }
        .run(&input, &mut out)
    };
    assert_eq!(run(&[1, 1, 1, 1, 1, 1], &[1; 4], &[1; 4], &[1; 6], 1), Err(PoolError::Dimensions));
    assert_eq!(run(&[1, 1], &[], &[], &[1, 1], 1), Err(PoolError::Dimensions));
    assert_eq!(run(&[1, 1, 8], &[2, 2], &[1], &[1, 1, 7], 7), Err(PoolError::ShapeMismatch));
    assert_eq!(run(&[1, 1, 8], &[2], &[0], &[1, 1, 7], 7), Err(PoolError::ZeroStride));
    assert_eq!(run(&[1, 1, 8], &[0], &[1], &[1, 1, 9], 9), Err(PoolError::ZeroKernel));
    assert_eq!(run(&[1, 1, 65], &[2], &[1], &[1, 1, 64], 64), Err(PoolError::ShortInput));
    assert_eq!(run(&[1, 1, 8], &[2], &[1], &[1, 1, 7], 6), Err(PoolError::ShortOutput));
    assert_eq!(run(&[1, 1, 8], &[2], &[1], &[1, 1, 8], 8), Err(PoolError::ShapeMismatch));
    let ok = Pool {
        kind: PoolKind::AverageIncludePad,
        input_shape: &[1, 1, 8],
        kernel_shape: Some(&[2]),
        padding: Some(&[1, 2]),
        strides: Some(&[3]),
        output_shape: &[1, 1, 4],
    };
    assert_eq!(ok.run(&input, &mut out), Ok(()));
    let bad_padding = Pool { padding: Some(&[1]), ..ok };
    assert_eq!(bad_padding.run(&input, &mut out), Err(PoolError::ShapeMismatch));
}

/// The original's `MlasPool` hands its channels to `TryBatchParallelFor` with 0 batches (`pooling.cpp:1284-1286`):
/// one batch per thread, no more than the channels; the output is the one of the calling thread.
#[test]
fn channels_are_shared_one_batch_per_thread() {
    use crate::parallel::testing::Counting;
    for (channels, threads, tasks) in [(10, 4, 4), (3, 8, 3), (1, 8, 0), (10, 1, 0)] {
        let input: Vec<f32> = (0..channels * 64).map(|i| (i % 13) as f32).collect();
        let output_shape = [1, channels, 4, 4];
        let pool = Pool {
            kind: PoolKind::Maximum,
            input_shape: &[1, channels, 8, 8],
            kernel_shape: Some(&[2, 2]),
            padding: Some(&[0, 0, 0, 0]),
            strides: Some(&[2, 2]),
            output_shape: &output_shape,
        };
        let mut whole = vec![0.0; channels * 16];
        pool.run(&input, &mut whole).unwrap();
        let parallel = Counting::new(threads);
        let mut split = vec![0.0; channels * 16];
        pool.run_threaded(&parallel, &input, &mut split).unwrap();
        assert_eq!(whole, split);
        assert_eq!(parallel.tasks.get(), tasks);
    }
}

#[test]
fn every_refusal_of_the_pooling_describes_itself() {
    let messages = [
        PoolError::Dimensions,
        PoolError::ShapeMismatch,
        PoolError::ZeroStride,
        PoolError::ZeroKernel,
        PoolError::ShortInput,
        PoolError::ShortOutput,
        PoolError::TooLarge,
    ]
    .map(|e| e.to_string());
    assert_eq!(
        messages,
        [
            "pooling takes 1, 2 or 3 spatial dimensions",
            "the shapes, padding or strides of the pooling do not agree",
            "a stride of the pooling is 0",
            "the kernel of the pooling is 0 on some axis",
            "the input ends before its shape",
            "the output ends before its shape",
            "the shape of the pooling does not fit in memory",
        ]
    );
}
