// Origin: d2b1f3093389d9472377434e7d1693460baba5ced5f90d9f92f3d0a7fcc61480
// Origin: 17da705a03e8a28630f1223dac61e87b7716675569da028cb0baaba07148f2e6
// Origin: 1c186c8a8f3e56b13a647f692248d1fef2a0d8e16c44b728c97426098348e8f3
//! Convolution in `f32` (026 T227, FR-081, FR-128), from the original's tests of its two-dimensional convolution: every
//! algorithm the preparation picks (the product straight on the input, the expansion by columns whole or by segments,
//! depthwise with one and with two filters per group) against the original's reference, the expansion by columns
//! followed by one matrix product, with the same bits (`memcmp`), on the original's fill (whole numbers from 21 to 63,
//! so that every sum is exact). Every case runs with every matrix kernel the CPU has; the reference uses the scalar one.
//!
//! The original's lists run whole natively; under Miri a fixed sample of each list runs ([`crate::miri_sample`]),
//! taken from its inputs of at most 5 per axis (2 in the short list) with one padding, dilation and stride per shape,
//! and each case runs with one kernel, in turn, so that each Miri stretch fits its budget.
//! Beyond the original: one and three dimensions, and the shapes and slices the preparation refuses.

use std::cell::Cell;

use super::{Activation, Algorithm, Conv, ConvError};
use crate::gemm::{Gemm, Transpose};
use crate::miri_sample;
use crate::platform::FloatKernel;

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

/// One convolution of the original's `Test`: batch, groups, channels and filters per group, and per spatial axis the
/// input, kernel, padding before and after, dilation and stride.
#[derive(Clone, Debug)]
struct Shape {
    batch: usize,
    groups: usize,
    channels: usize,
    filters: usize,
    input: Vec<usize>,
    kernel: Vec<usize>,
    pad_before: Vec<usize>,
    pad_after: Vec<usize>,
    dilation: Vec<usize>,
    stride: Vec<usize>,
}

impl Shape {
    /// The original's argument order of its two-dimensional `Test`.
    #[allow(clippy::too_many_arguments)]
    fn two(
        [batch, groups, channels, h, w, filters]: [usize; 6],
        [kh, kw]: [usize; 2],
        [p0, p1, p2, p3]: [usize; 4],
        [dh, dw]: [usize; 2],
        [sh, sw]: [usize; 2],
    ) -> Shape {
        Shape {
            batch,
            groups,
            channels,
            filters,
            input: vec![h, w],
            kernel: vec![kh, kw],
            pad_before: vec![p0, p1],
            pad_after: vec![p2, p3],
            dilation: vec![dh, dw],
            stride: vec![sh, sw],
        }
    }

    /// The output size of each axis, or `None` if one is not positive (the original's test then does nothing).
    fn output(&self) -> Option<Vec<usize>> {
        (0..self.input.len())
            .map(|d| {
                let span = self.input[d] + self.pad_before[d] + self.pad_after[d];
                let reach = self.dilation[d] * (self.kernel[d] - 1) + 1;
                (span >= reach).then(|| (span - reach) / self.stride[d] + 1)
            })
            .collect()
    }

    fn padding(&self) -> Vec<usize> {
        self.pad_before.iter().chain(&self.pad_after).copied().collect()
    }

    fn conv<'a>(
        &'a self,
        padding: &'a [usize],
        output: &'a [usize],
        activation: Activation,
        beta: f32,
    ) -> Conv<'a> {
        Conv {
            batch: self.batch,
            groups: self.groups,
            input_channels: self.channels,
            filter_count: self.filters,
            input_shape: &self.input,
            kernel_shape: &self.kernel,
            dilations: &self.dilation,
            padding,
            strides: &self.stride,
            output_shape: output,
            activation,
            beta,
        }
    }
}

/// The original's reference: per batch and group, the expansion by columns of the whole input and one matrix product
/// with the scalar kernel, then the bias and the activation.
fn reference(
    s: &Shape,
    out_dims: &[usize],
    (input, filter, bias): (&[f32], &[f32], &[f32]),
    activation: Activation,
    beta: f32,
    output: &mut [f32],
) {
    let in_size: usize = s.input.iter().product();
    let out_size: usize = out_dims.iter().product();
    let kernel_size: usize = s.kernel.iter().product();
    let k = s.channels * kernel_size;
    let dims = s.input.len();
    let mut columns = vec![0.0f32; out_size * k];
    for b in 0..s.batch {
        for g in 0..s.groups {
            let bg = b * s.groups + g;
            for c in 0..s.channels {
                let plane = &input[(bg * s.channels + c) * in_size..][..in_size];
                for kk in 0..kernel_size {
                    for o in 0..out_size {
                        let (mut ko, mut oo, mut offset, mut inside) = (kk, o, 0usize, true);
                        for d in (0..dims).rev() {
                            let (kd, od) = (ko % s.kernel[d], oo % out_dims[d]);
                            ko /= s.kernel[d];
                            oo /= out_dims[d];
                            let at = (od * s.stride[d] + kd * s.dilation[d]) as i64
                                - s.pad_before[d] as i64;
                            inside &= at >= 0 && (at as usize) < s.input[d];
                            let stride: usize = s.input[d + 1..].iter().product();
                            offset += at.max(0) as usize * stride;
                        }
                        columns[(c * kernel_size + kk) * out_size + o] =
                            if inside { plane[offset] } else { 0.0 };
                    }
                }
            }
            let out = &mut output[bg * s.filters * out_size..][..s.filters * out_size];
            Gemm {
                trans_a: Transpose::No,
                trans_b: Transpose::No,
                m: s.filters,
                n: out_size,
                k,
                alpha: 1.0,
                a: &filter[g * s.filters * k..][..s.filters * k],
                lda: k,
                b: &columns,
                ldb: out_size,
                beta,
            }
            .run(FloatKernel::scalar(), out, out_size)
            .expect("a valid product");
            for (f, row) in out.chunks_exact_mut(out_size).enumerate() {
                let add = bias[g * s.filters + f];
                for v in row {
                    *v += add;
                    if activation == Activation::Relu {
                        *v = v.max(0.0);
                    }
                }
            }
        }
    }
}

/// One case of the original's `Test` (or of its regression with an activation and an initial output) with every
/// kernel: the bits of the reference, or nothing if the output is empty.
fn case_with(s: &Shape, activation: Activation, beta: f32) {
    let Some(out_dims) = s.output() else { return };
    let in_size: usize = s.input.iter().product();
    let out_size: usize = out_dims.iter().product();
    let k = s.channels * s.kernel.iter().product::<usize>();
    let input = original_fill(s.batch * s.groups * s.channels * in_size);
    let filter = original_fill(s.groups * s.filters * k);
    let bias = original_fill(s.groups * s.filters);
    let initial = if beta == 0.0 {
        vec![0.0f32; s.batch * s.groups * s.filters * out_size]
    } else {
        original_fill(s.batch * s.groups * s.filters * out_size)
    };
    let mut want = initial.clone();
    reference(s, &out_dims, (&input, &filter, &bias), activation, beta, &mut want);
    let padding = s.padding();
    for kernel in kernels() {
        let mut got = initial.clone();
        let plan = s.conv(&padding, &out_dims, activation, beta).prepare(kernel).expect("valid");
        plan.run(&input, &filter, Some(&bias), &mut got).expect("a valid convolution");
        let same = got.iter().zip(&want).all(|(x, y)| x.to_bits() == y.to_bits());
        assert!(
            same,
            "{} {:?} {s:?}: first difference at {:?}",
            kernel.name(),
            plan.algorithm(),
            got.iter().zip(&want).position(|(x, y)| x.to_bits() != y.to_bits())
        );
    }
}

/// The kernels a case runs with: every one the CPU has natively; under Miri one of them per case, in turn, so that
/// the sample still reaches each kernel.
fn kernels() -> Vec<FloatKernel> {
    let all = FloatKernel::available();
    if !cfg!(miri) {
        return all;
    }
    thread_local! {
        static NEXT: Cell<usize> = const { Cell::new(0) };
    }
    let next = NEXT.with(|n| n.replace(n.get() + 1));
    vec![all[next % all.len()]]
}

fn case(s: &Shape) {
    case_with(s, Activation::Identity, 0.0);
}

/// One case of a long list ([`miri_sample::walk`]).
fn run(s: Shape) {
    case(&s);
}

/// The bits of the paddings, dilations and strides of the long lists: 0 and 1 on each of the four sides, then 1 and 2
/// on each axis.
const PDS_POINTS: usize = 1 << 8;

/// Paddings 0 and 1 on each of the four sides, dilations and strides 1 and 2 on each axis, in the original's order.
/// Under Miri only the point at `salt` modulo their count: walking the whole table of a long list takes Miri hours
/// even when it runs a few cases, so there each shape takes one padding, dilation and stride, varied by the salt, and
/// the sample is taken from that table.
fn padding_dilation_stride(
    salt: usize,
) -> impl Iterator<Item = ([usize; 4], [usize; 2], [usize; 2])> {
    let at = salt % PDS_POINTS;
    let indices = if cfg!(miri) { at..at + 1 } else { 0..PDS_POINTS };
    // The first padding is the highest bit, as the original's outermost loop.
    indices.map(|i| {
        let bit = |b: usize| (i >> (7 - b)) & 1;
        ([bit(0), bit(1), bit(2), bit(3)], [bit(4) + 1, bit(5) + 1], [bit(6) + 1, bit(7) + 1])
    })
}

const CHANNELS: [usize; 3] = [32, 14, 1];
const SIZES: [usize; 4] = [53, 11, 5, 1];

/// The input sizes of the long lists: all natively, those of at most 5 under Miri.
fn sizes() -> impl Iterator<Item = usize> + Clone {
    SIZES.into_iter().filter(|&s| !cfg!(miri) || s <= 5)
}

#[test]
fn the_short_list_of_the_original_gives_the_reference_bits() {
    let mut cases = Vec::new();
    for i in (0..8).map(|e| 1usize << e) {
        let one = |c, f, k: [usize; 2], p: usize, d: usize, st: usize, g| {
            Shape::two([1, g, c, i, i, f], k, [p; 4], [d; 2], [st; 2])
        };
        cases.push(one(16, 32, [3, 3], 0, 1, 1, 1));
        cases.push(one(16, 32, [3, 3], 0, 1, 2, 1));
        cases.push(one(16, 32, [3, 3], 0, 2, 1, 1));
        cases.push(one(16, 32, [3, 3], 1, 1, 1, 1));
        cases.push(one(16, 32, [1, 1], 0, 1, 1, 1));
        cases.push(one(32, 32, [1, 1], 0, 1, 1, 1));
        cases.push(one(144, 32, [1, 1], 0, 1, 1, 1));
        cases.push(one(16, 32, [i, 1], 0, 1, 1, 1));
        cases.push(one(16, 32, [1, i], 0, 1, 1, 1));
        cases.push(one(1, 1, [3, 3], 0, 1, 1, 16));
        cases.push(one(1, 1, [3, 3], 0, 1, 2, 16));
        cases.push(one(1, 1, [3, 3], 1, 1, 1, 16));
        cases.push(one(1, 1, [3, 3], 1, 1, 2, 16));
    }
    // The grouped 7×7 shapes with two filters per group, and the near misses that take the general path.
    let clip = |g, h, f, k: usize, p: usize, st: usize| {
        Shape::two([1, g, 1, h, h, f], [k, k], [p; 4], [1, 1], [st, st])
    };
    cases.push(clip(64, 64, 2, 7, 3, 2));
    cases.push(clip(128, 32, 2, 7, 3, 2));
    cases.push(clip(256, 16, 2, 7, 3, 2));
    cases.push(clip(64, 64, 3, 7, 3, 2));
    cases.push(clip(64, 64, 2, 5, 2, 2));
    cases.push(clip(64, 64, 2, 7, 3, 1));
    // Under Miri one case in eleven: eleven is prime to the thirteen shapes of each size, so the sample moves over
    // them.
    let cases = cases.into_iter().filter(|s| !cfg!(miri) || s.input[0] <= 2);
    for s in miri_sample::sample(cases, 11) {
        case(&s);
    }
}

#[test]
fn the_grouped_seven_by_seven_shapes_with_an_activation_and_an_initial_output_give_the_reference_bits()
 {
    let shapes = [(64, 64), (128, 32), (256, 16)];
    for (g, h) in miri_sample::sample(shapes, 3) {
        // Under Miri a smaller plane and fewer groups of the same shape.
        let (g, h) = if cfg!(miri) { (4, 8) } else { (g, h) };
        let s = Shape::two([1, g, 1, h, h, 2], [7, 7], [3; 4], [1, 1], [2, 2]);
        case_with(&s, Activation::Relu, 1.0);
    }
}

#[test]
fn the_grouped_seven_by_seven_shapes_take_the_kernel_with_two_filters_per_group_where_the_cpu_has_it()
 {
    for (g, h) in [(64, 64), (128, 32), (256, 16)] {
        let s = Shape::two([1, g, 1, h, h, 2], [7, 7], [3; 4], [1, 1], [2, 2]);
        let out = s.output().expect("a positive output");
        let padding = s.padding();
        for kernel in FloatKernel::available() {
            let plan =
                s.conv(&padding, &out, Activation::Identity, 0.0).prepare(kernel).expect("valid");
            let want = if kernel.name() == "avx512f" {
                Algorithm::DepthwiseMultiplierGreaterThan1
            } else {
                Algorithm::ExpandThenGemmSegmented
            };
            assert_eq!(plan.algorithm(), want, "{} G{g}/H{h}", kernel.name());
        }
    }
}

/// Beyond the original's lists: the 3×3 depthwise shapes with an initial output and an activation, with padding on
/// one side only and on none, on planes from 1 column (whose only column is both edges) to more than one block of
/// four, and padding 2, which leaves the depthwise kernel for the general path.
#[test]
fn the_three_by_three_depthwise_shapes_with_an_initial_output_and_uneven_padding_give_the_reference_bits()
 {
    let paddings =
        [[1, 1, 1, 1], [0, 0, 1, 1], [1, 1, 0, 0], [0, 1, 0, 0], [0, 0, 0, 1], [2, 2, 2, 2]];
    let widths = [1usize, 2, 3, 5, 6, 9, 14];
    let mut cases = Vec::new();
    for pads in paddings {
        for w in widths {
            cases.push(Shape::two([2, 3, 1, 4, w, 1], [3, 3], pads, [1, 1], [1, 1]));
        }
    }
    for s in miri_sample::sample(cases, 7) {
        case_with(&s, Activation::Relu, 1.0);
        case_with(&s, Activation::Identity, 0.0);
        let Some(out) = s.output() else { continue };
        let padding = s.padding();
        let plan = s.conv(&padding, &out, Activation::Identity, 0.0).prepare(FloatKernel::scalar());
        let algorithm = plan.expect("valid").algorithm();
        let depthwise = cfg!(target_arch = "aarch64") && s.pad_before[0] < 2;
        assert_eq!(algorithm == Algorithm::Depthwise, depthwise, "{s:?}");
    }
}

#[test]
fn a_batched_three_dimensional_convolution_takes_a_working_buffer_of_one_tile() {
    let input = [32, 64, 64];
    let conv = Conv {
        batch: 12,
        groups: 1,
        input_channels: 1,
        filter_count: 6,
        input_shape: &input,
        kernel_shape: &[7, 7, 7],
        dilations: &[1, 1, 1],
        padding: &[3; 6],
        strides: &[1, 1, 1],
        output_shape: &input,
        activation: Activation::Identity,
        beta: 0.0,
    };
    let plan = conv.prepare(FloatKernel::scalar()).expect("valid");
    assert_eq!(plan.algorithm(), Algorithm::ExpandThenGemmSegmented);
    assert!(plan.working_buffer_size() < 32 * 64 * 64 * 343, "{}", plan.working_buffer_size());
}

#[test]
fn the_long_list_of_the_original_with_tall_kernels_and_batches_gives_the_reference_bits() {
    // Under Miri a narrower input, one image and two groups, so that each case stays short.
    let w = if cfg!(miri) { 9 } else { 89 };
    let (b, g) = if cfg!(miri) { (1, 2) } else { (4, 18) };
    // Under Miri the batches up to 2 on a plane of 5 by 5, into 16 filters.
    let batches = 1..if cfg!(miri) { 3 } else { 64 };
    let side = if cfg!(miri) { 5 } else { 11 };
    let filters = if cfg!(miri) { 16 } else { 128 };
    let offered = miri_sample::walk(96, |walk| {
        for i in 1..=32 {
            walk.offer(|| Shape::two([b, g, 1, 32, w, 48], [i, w], [0; 4], [1, 1], [1, 1]), run);
            walk.offer(|| Shape::two([b, g, 1, 32, w, 48], [i, w], [1; 4], [1, 1], [1, 1]), run);
            walk.offer(|| Shape::two([b, g, 2, 32, w, 48], [i, w], [0; 4], [1, 1], [1, 1]), run);
        }
        for b in batches.clone() {
            walk.offer(
                || Shape::two([b, 1, 64, side, side, filters], [1, 1], [0; 4], [1, 1], [1, 1]),
                run,
            );
        }
    });
    assert_eq!(offered, 32 * 3 + batches.len());
}

#[test]
fn the_long_list_of_the_original_in_depthwise_gives_the_reference_bits() {
    let offered = miri_sample::walk(2, |walk| {
        for g in CHANNELS {
            for h in sizes() {
                for w in sizes() {
                    for (p, d, st) in padding_dilation_stride(g + h + w) {
                        walk.offer(|| Shape::two([1, g, 1, h, w, 1], [3, 3], p, d, st), run);
                    }
                }
            }
        }
    });
    assert_eq!(offered, 3 * sizes().count().pow(2) * padding_dilation_stride(0).count());
}

/// The general long list, one test per input channel count so that they run side by side.
fn general_long_list(channels: usize) {
    let offered = miri_sample::walk(48, |walk| {
        for h in sizes() {
            for w in sizes() {
                for filters in CHANNELS {
                    for kh in [1, 2, 3, 5] {
                        for kw in [1, 2, 3, 5] {
                            let salt = h + w + filters + 5 * kh + kw;
                            for (p, d, st) in padding_dilation_stride(salt) {
                                let io = [1, 1, channels, h, w, filters];
                                walk.offer(|| Shape::two(io, [kh, kw], p, d, st), run);
                            }
                        }
                    }
                }
            }
        }
    });
    assert_eq!(offered, sizes().count().pow(2) * 3 * 16 * padding_dilation_stride(0).count());
}

#[test]
fn the_long_list_of_the_original_with_32_channels_gives_the_reference_bits() {
    general_long_list(32);
}

#[test]
fn the_long_list_of_the_original_with_14_channels_gives_the_reference_bits() {
    general_long_list(14);
}

#[test]
fn the_long_list_of_the_original_with_1_channel_gives_the_reference_bits() {
    general_long_list(1);
}

#[test]
fn one_and_three_dimensions_give_the_reference_bits() {
    let mut cases = Vec::new();
    for (w, k, p, d, st) in [(9, 3, 1, 1, 1), (16, 1, 0, 1, 1), (11, 4, 2, 2, 3), (7, 7, 0, 1, 1)] {
        cases.push(Shape {
            batch: 2,
            groups: 3,
            channels: 2,
            filters: 4,
            input: vec![w],
            kernel: vec![k],
            pad_before: vec![p],
            pad_after: vec![p / 2],
            dilation: vec![d],
            stride: vec![st],
        });
    }
    for (i, k, p, d, st) in [
        ([4, 5, 6], [3, 3, 3], 1, 1, 1),
        ([5, 4, 7], [2, 3, 1], 0, 2, 2),
        ([3, 3, 3], [1; 3], 0, 1, 1),
    ] {
        cases.push(Shape {
            batch: 2,
            groups: 2,
            channels: 3,
            filters: 5,
            input: i.to_vec(),
            kernel: k.to_vec(),
            pad_before: vec![p; 3],
            pad_after: vec![0, p, p],
            dilation: vec![d; 3],
            stride: vec![st, 1, st],
        });
    }
    for s in miri_sample::sample(cases, 3) {
        case(&s);
        case_with(&s, Activation::Relu, 1.0);
    }
}

#[test]
fn shapes_the_original_refuses_and_short_slices_are_refused() {
    let s = Shape::two([1, 2, 3, 6, 6, 4], [3, 3], [1; 4], [1, 1], [1, 1]);
    let out = s.output().expect("positive");
    let padding = s.padding();
    let base = s.conv(&padding, &out, Activation::Identity, 0.0);
    let kernel = FloatKernel::scalar();
    let refuse = |conv: Conv<'_>| conv.prepare(kernel).err();
    assert_eq!(
        refuse(Conv { input_shape: &[], kernel_shape: &[], ..base }),
        Some(ConvError::Dimensions)
    );
    assert_eq!(refuse(Conv { input_shape: &[1; 4], ..base }), Some(ConvError::Dimensions));
    assert_eq!(refuse(Conv { kernel_shape: &[3], ..base }), Some(ConvError::ShapeMismatch));
    assert_eq!(refuse(Conv { padding: &[1, 1], ..base }), Some(ConvError::ShapeMismatch));
    assert_eq!(refuse(Conv { output_shape: &[6, 5], ..base }), Some(ConvError::ShapeMismatch));
    assert_eq!(refuse(Conv { strides: &[0, 1], ..base }), Some(ConvError::Zero));
    assert_eq!(refuse(Conv { dilations: &[1, 0], ..base }), Some(ConvError::Zero));
    assert_eq!(refuse(Conv { kernel_shape: &[0, 3], ..base }), Some(ConvError::Zero));
    assert_eq!(refuse(Conv { groups: 0, ..base }), Some(ConvError::Zero));
    assert_eq!(refuse(Conv { batch: usize::MAX, ..base }), Some(ConvError::TooLarge));

    let plan = base.prepare(kernel).expect("valid");
    let input = original_fill(2 * 3 * 36);
    let filter = original_fill(2 * 4 * 27);
    let bias = original_fill(8);
    let mut out = vec![0.0f32; 8 * 36];
    assert_eq!(plan.run(&input[1..], &filter, None, &mut out), Err(ConvError::ShortInput));
    assert_eq!(plan.run(&input, &filter[1..], None, &mut out), Err(ConvError::ShortFilter));
    assert_eq!(plan.run(&input, &filter, Some(&bias[1..]), &mut out), Err(ConvError::ShortBias));
    assert_eq!(plan.run(&input, &filter, None, &mut out[1..]), Err(ConvError::ShortOutput));
    assert_eq!(plan.run(&input, &filter, None, &mut out), Ok(()));
}
