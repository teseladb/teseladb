//! The routines of QLinearConv (026 T260): each test builds a convolution that meets the original's conditions for one
//! routine (`TryConvSymPrepack`, `PrePack` and the tests of `Compute` in `qlinearconv.cc`), checks the routine the run
//! took, and checks its values against a direct quantized convolution: the 32-bit sum of
//! `(x - x_zero_point) · (w - w_zero_point)` plus the bias, scaled by `x_scale · w_scale / y_scale`, rounded to the
//! nearest even integer and moved by the output's zero point. The symmetric convolution requantizes inside its
//! kernels, so its values may differ from that rounding by one.

use teseladb_infer_math::conv::sym::ConvSym;
use teseladb_infer_math::qgemm::QuantKernel;
use teseladb_infer_math::qgemm::symm::symm_pack_b_size;

use crate::quantization::qlinearconv::{ConvPath, LAST_PATH, LAST_SYMMETRIC_DIRECT};
use crate::tests::support::OpTester;

const X_SCALE: f32 = 0.05;
const Y_SCALE: f32 = 0.2;
const X_ZERO_POINT: u8 = 7;
const Y_ZERO_POINT: u8 = 100;

/// A 2-D convolution with strides and dilations of 1 and the same padding on every side.
struct Conv {
    x_dims: [usize; 4],
    w_dims: [usize; 4],
    group: usize,
    pad: usize,
    x: Vec<u8>,
    /// The filters as values; stored as `i8` when `w_signed`, else as `u8`.
    w: Vec<i32>,
    w_signed: bool,
    w_zero_point: i32,
    bias: Option<Vec<i32>>,
}

impl Conv {
    fn new(
        x_dims: [usize; 4],
        w_dims: [usize; 4],
        group: usize,
        w_signed: bool,
        w_zero_point: i32,
    ) -> Conv {
        let x_len: usize = x_dims.iter().product();
        let w_len: usize = w_dims.iter().product();
        let x = (0..x_len).map(|i| ((i * 37 + 11) % 251) as u8).collect();
        let w = (0..w_len)
            .map(|i| {
                let v = ((i * 53 + 5) % 23) as i32;
                if w_signed { v - 11 } else { v + 120 }
            })
            .collect();
        let m = w_dims[0];
        let bias = Some((0..m).map(|i| (i as i32 * 97) % 301 - 150).collect());
        Conv { x_dims, w_dims, group, pad: 1, x, w, w_signed, w_zero_point, bias }
    }

    fn y_dims(&self) -> [usize; 4] {
        let out = |i: usize, k: usize| i + 2 * self.pad - k + 1;
        [
            self.x_dims[0],
            self.w_dims[0],
            out(self.x_dims[2], self.w_dims[2]),
            out(self.x_dims[3], self.w_dims[3]),
        ]
    }

    fn w_scales(&self) -> Vec<f32> {
        (0..self.w_dims[0]).map(|i| 0.01 + 0.002 * i as f32).collect()
    }

    /// Runs the node, with every input but `x` a constant of the graph when `constant`; its output and the routine.
    fn run(&self, constant: bool) -> (Vec<u8>, ConvPath) {
        let (out, path, _) = self.run_on(constant, 1);
        (out, path)
    }

    /// [`Conv::run`] on `threads` threads, with the tasks the run split into.
    fn run_on(&self, constant: bool, threads: usize) -> (Vec<u8>, ConvPath, usize) {
        let m = self.w_dims[0];
        let mut test = OpTester::with_opset("QLinearConv", 10);
        test.set_threads(threads);
        test.add_attribute_int("group", self.group as i64);
        test.add_attribute_ints("pads", &[self.pad as i64; 4]);
        test.add_input::<u8>(&self.x_dims, &self.x);
        test.add_input_initializer::<f32>(&[], &[X_SCALE], constant);
        test.add_input_initializer::<u8>(&[], &[X_ZERO_POINT], constant);
        if self.w_signed {
            let w: Vec<i8> = self.w.iter().map(|&v| v as i8).collect();
            test.add_input_initializer::<i8>(&self.w_dims, &w, constant);
            test.add_input_initializer::<f32>(&[m], &self.w_scales(), constant);
            test.add_input_initializer::<i8>(&[], &[self.w_zero_point as i8], constant);
        } else {
            let w: Vec<u8> = self.w.iter().map(|&v| v as u8).collect();
            test.add_input_initializer::<u8>(&self.w_dims, &w, constant);
            test.add_input_initializer::<f32>(&[m], &self.w_scales(), constant);
            test.add_input_initializer::<u8>(&[], &[self.w_zero_point as u8], constant);
        }
        test.add_input_initializer::<f32>(&[], &[Y_SCALE], constant);
        test.add_input_initializer::<u8>(&[], &[Y_ZERO_POINT], constant);
        if let Some(bias) = &self.bias {
            test.add_input_initializer::<i32>(&[m], bias, constant);
        }
        let y_dims = self.y_dims();
        test.add_output::<u8>(&y_dims, &vec![0; y_dims.iter().product()]);
        LAST_PATH.with(|p| p.set(None));
        let outputs = test.outputs().expect("QLinearConv runs");
        let path = LAST_PATH.with(|p| p.get()).expect("a routine ran");
        (outputs[0].to_vec::<u8>().expect("u8 output"), path, test.tasks_run())
    }

    /// The direct quantized convolution.
    fn reference(&self) -> Vec<u8> {
        let [n, c, h, w] = self.x_dims;
        let [m, cg, kh, kw] = self.w_dims;
        let [_, _, oh, ow] = self.y_dims();
        let gout = m / self.group;
        let scales = self.w_scales();
        let mut y = Vec::with_capacity(n * m * oh * ow);
        for image in 0..n {
            for oc in 0..m {
                let g = oc / gout;
                for (oy, ox) in (0..oh).flat_map(|oy| (0..ow).map(move |ox| (oy, ox))) {
                    let mut sum = self.bias.as_ref().map_or(0, |b| b[oc]);
                    for (ic, ky, kx) in (0..cg).flat_map(|ic| {
                        (0..kh).flat_map(move |ky| (0..kw).map(move |kx| (ic, ky, kx)))
                    }) {
                        let (iy, ix) = (
                            (oy + ky) as isize - self.pad as isize,
                            (ox + kx) as isize - self.pad as isize,
                        );
                        if iy < 0 || ix < 0 || iy >= h as isize || ix >= w as isize {
                            continue;
                        }
                        let channel = g * cg + ic;
                        let xv = i32::from(
                            self.x[((image * c + channel) * h + iy as usize) * w + ix as usize],
                        );
                        let wv = self.w[((oc * cg + ic) * kh + ky) * kw + kx];
                        sum += (xv - i32::from(X_ZERO_POINT)) * (wv - self.w_zero_point);
                    }
                    let scale = X_SCALE * scales[oc] / Y_SCALE;
                    let v = (sum as f32 * scale).round_ties_even() as i32 + i32::from(Y_ZERO_POINT);
                    y.push(v.clamp(0, 255) as u8);
                }
            }
        }
        y
    }

    /// The routine the original's conditions give for the constant run, when the symmetric convolution of this CPU
    /// packs the filters, and `otherwise` when it does not.
    fn symmetric_or(&self, symmetric: ConvPath, otherwise: ConvPath) -> ConvPath {
        let [m, cg, kh, kw] = self.w_dims;
        let packs = ConvSym::new(QuantKernel::detect(), false)
            .map_or(0, |s| s.pack_size(self.group, cg, m / self.group, kh * kw));
        if packs != 0 { symmetric } else { otherwise }
    }
}

fn assert_close(got: &[u8], want: &[u8], tolerance: i32, label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: length");
    for (i, (&g, &w)) in got.iter().zip(want).enumerate() {
        assert!(
            (i32::from(g) - i32::from(w)).abs() <= tolerance,
            "{label}: value {i}: {g} and {w}"
        );
    }
}

#[test]
fn the_general_product_takes_grouped_filters_of_u8() {
    let conv = Conv::new([1, 4, 4, 4], [6, 2, 3, 3], 2, false, 130);
    let want = conv.reference();
    for constant in [true, false] {
        let (got, path) = conv.run(constant);
        assert_eq!(path, ConvPath::Gemm, "constant: {constant}");
        assert_close(&got, &want, 0, "gemm");
    }
}

#[test]
fn the_depthwise_convolution_takes_one_channel_per_group() {
    // u8 filters never take the symmetric convolution: the depthwise one, constant or not.
    let conv = Conv::new([2, 5, 4, 3], [5, 1, 3, 3], 5, false, 125);
    let want = conv.reference();
    for constant in [true, false] {
        let (got, path) = conv.run(constant);
        assert_eq!(path, ConvPath::Depthwise, "constant: {constant}");
        assert_close(&got, &want, 0, "depthwise");
    }
}

#[test]
fn the_symmetric_convolution_takes_constant_symmetric_filters() {
    let conv = Conv::new([1, 64, 4, 4], [16, 64, 3, 3], 1, true, 0);
    let want = conv.reference();
    let (got, path) = conv.run(true);
    assert_eq!(path, conv.symmetric_or(ConvPath::Symmetric, ConvPath::Gemm));
    assert_close(&got, &want, 1, "symmetric");
    // Not constant, the same filters take the general product.
    let (got, path) = conv.run(false);
    assert_eq!(path, ConvPath::Gemm);
    assert_close(&got, &want, 0, "gemm");
}

#[test]
fn a_pointwise_symmetric_convolution_reads_its_input_directly() {
    // A 1 × 1 kernel with strides of 1 and no padding: the symmetric convolution reads the channels-last input as it
    // is, with no indirection buffer.
    // On aarch64 the symmetric convolution does not pack a 1 × 1 kernel (the original's `MlasConvSymPackWSize`), so
    // this route runs on x86_64 only: there any CPU with a symmetric convolution for unsigned inputs (AVX2 and up, as
    // the emulator of `scripts/test-x86_64.sh` has) must take it.
    let mut conv = Conv::new([1, 64, 4, 4], [16, 64, 1, 1], 1, true, 0);
    conv.pad = 0;
    LAST_SYMMETRIC_DIRECT.with(|d| d.set(None));
    let (got, path) = conv.run(true);
    assert_eq!(path, conv.symmetric_or(ConvPath::Symmetric, ConvPath::Gemm));
    if cfg!(target_arch = "x86_64") && ConvSym::new(QuantKernel::detect(), false).is_some() {
        assert_eq!(path, ConvPath::Symmetric, "the pointwise symmetric route on x86_64");
    }
    let direct = LAST_SYMMETRIC_DIRECT.with(std::cell::Cell::get);
    assert_eq!(direct, (path == ConvPath::Symmetric).then_some(true));
    assert_close(&got, &conv.reference(), 1, "pointwise symmetric");
}

#[test]
fn a_symmetric_convolution_with_padding_reads_its_input_through_the_indirection() {
    let conv = Conv::new([1, 64, 4, 4], [16, 64, 3, 3], 1, true, 0);
    LAST_SYMMETRIC_DIRECT.with(|d| d.set(None));
    let (_, path) = conv.run(true);
    let direct = LAST_SYMMETRIC_DIRECT.with(std::cell::Cell::get);
    assert_eq!(direct, (path == ConvPath::Symmetric).then_some(false));
}

#[test]
fn the_symmetric_depthwise_convolution_takes_constant_symmetric_depthwise_filters() {
    let conv = Conv::new([1, 16, 4, 4], [16, 1, 3, 3], 16, true, 0);
    let want = conv.reference();
    let (got, path) = conv.run(true);
    assert_eq!(path, conv.symmetric_or(ConvPath::SymmetricDepthwise, ConvPath::Depthwise));
    assert_close(&got, &want, 1, "symmetric depthwise");
    let (got, path) = conv.run(false);
    assert_eq!(path, ConvPath::Depthwise);
    assert_close(&got, &want, 0, "depthwise");
}

#[test]
fn a_filter_zero_point_that_is_not_zero_keeps_the_filters_out_of_the_symmetric_convolution() {
    let conv = Conv::new([1, 64, 4, 4], [16, 64, 3, 3], 1, true, 3);
    let (got, path) = conv.run(true);
    assert_eq!(path, ConvPath::Gemm);
    assert_close(&got, &conv.reference(), 0, "gemm");
}

#[test]
fn a_bias_given_at_run_time_keeps_the_filters_out_of_the_symmetric_convolution() {
    // The bias is not a constant: TryConvSymPrepack refuses the filters (runtime_bias) and they take the product.
    let conv = Conv::new([1, 64, 4, 4], [16, 64, 3, 3], 1, true, 0);
    let (got, path) = run_with_runtime_bias(&conv);
    assert_eq!(path, ConvPath::Gemm);
    assert_close(&got, &conv.reference(), 0, "gemm");
}

const I8_X_ZERO_POINT: i8 = -3;
const I8_Y_ZERO_POINT: i8 = 5;

/// A 2-D convolution of `i8` activations and filters, with strides of 1 and the same padding on every side.
struct I8Conv {
    x_dims: [usize; 4],
    w_dims: [usize; 4],
    group: usize,
    pad: usize,
    x: Vec<i8>,
    w: Vec<i8>,
    bias: Vec<i32>,
}

impl I8Conv {
    fn new(x_dims: [usize; 4], w_dims: [usize; 4], group: usize, pad: usize) -> I8Conv {
        let x_len: usize = x_dims.iter().product();
        let w_len: usize = w_dims.iter().product();
        I8Conv {
            x_dims,
            w_dims,
            group,
            pad,
            x: (0..x_len).map(|i| ((i * 37 + 11) % 251) as u8 as i8).collect(),
            w: (0..w_len).map(|i| ((i * 53 + 5) % 23) as i8 - 11).collect(),
            bias: (0..w_dims[0]).map(|i| (i as i32 * 97) % 301 - 150).collect(),
        }
    }

    fn y_dims(&self) -> [usize; 4] {
        let out = |i: usize, k: usize| i + 2 * self.pad - k + 1;
        let [n, _, h, w] = self.x_dims;
        [n, self.w_dims[0], out(h, self.w_dims[2]), out(w, self.w_dims[3])]
    }

    fn w_scales(&self) -> Vec<f32> {
        (0..self.w_dims[0]).map(|i| 0.01 + 0.002 * i as f32).collect()
    }

    /// Runs the node on `threads` threads, with the zero points, scales and filters constant when `constant` and the
    /// bias constant when `constant_bias`: its output, the routine and the tasks the run split into.
    fn run(
        &self,
        constant: bool,
        constant_bias: bool,
        threads: usize,
    ) -> (Vec<i8>, ConvPath, usize) {
        let m = self.w_dims[0];
        let mut test = OpTester::with_opset("QLinearConv", 10);
        test.set_threads(threads);
        test.add_attribute_int("group", self.group as i64);
        test.add_attribute_ints("pads", &[self.pad as i64; 4]);
        test.add_input::<i8>(&self.x_dims, &self.x);
        test.add_input_initializer::<f32>(&[], &[X_SCALE], constant);
        test.add_input_initializer::<i8>(&[], &[I8_X_ZERO_POINT], constant);
        test.add_input_initializer::<i8>(&self.w_dims, &self.w, constant);
        test.add_input_initializer::<f32>(&[m], &self.w_scales(), constant);
        test.add_input_initializer::<i8>(&[], &[0], constant);
        test.add_input_initializer::<f32>(&[], &[Y_SCALE], constant);
        test.add_input_initializer::<i8>(&[], &[I8_Y_ZERO_POINT], constant);
        test.add_input_initializer::<i32>(&[m], &self.bias, constant_bias);
        let y_dims = self.y_dims();
        test.add_output::<i8>(&y_dims, &vec![0; y_dims.iter().product()]);
        LAST_PATH.with(|p| p.set(None));
        let outputs = test.outputs().expect("QLinearConv runs");
        let path = LAST_PATH.with(|p| p.get()).expect("a routine ran");
        (outputs[0].to_vec::<i8>().expect("i8 output"), path, test.tasks_run())
    }

    /// The direct quantized convolution.
    fn reference(&self) -> Vec<i8> {
        let [n, c, h, w] = self.x_dims;
        let [m, cg, kh, kw] = self.w_dims;
        let [_, _, oh, ow] = self.y_dims();
        let gout = m / self.group;
        let scales = self.w_scales();
        let mut y = Vec::with_capacity(n * m * oh * ow);
        for image in 0..n {
            for (oc, (&bias, &w_scale)) in self.bias.iter().zip(&scales).enumerate() {
                let g = oc / gout;
                for (oy, ox) in (0..oh).flat_map(|oy| (0..ow).map(move |ox| (oy, ox))) {
                    let mut sum = bias;
                    for (ic, ky, kx) in (0..cg).flat_map(|ic| {
                        (0..kh).flat_map(move |ky| (0..kw).map(move |kx| (ic, ky, kx)))
                    }) {
                        let (iy, ix) = (
                            (oy + ky) as isize - self.pad as isize,
                            (ox + kx) as isize - self.pad as isize,
                        );
                        if iy < 0 || ix < 0 || iy >= h as isize || ix >= w as isize {
                            continue;
                        }
                        let channel = g * cg + ic;
                        let xv = i32::from(
                            self.x[((image * c + channel) * h + iy as usize) * w + ix as usize],
                        );
                        let wv = i32::from(self.w[((oc * cg + ic) * kh + ky) * kw + kx]);
                        sum += (xv - i32::from(I8_X_ZERO_POINT)) * wv;
                    }
                    let scale = X_SCALE * w_scale / Y_SCALE;
                    let v =
                        (sum as f32 * scale).round_ties_even() as i32 + i32::from(I8_Y_ZERO_POINT);
                    y.push(v.clamp(-128, 127) as i8);
                }
            }
        }
        y
    }

    /// The routine of the constant run: the symmetric convolution when it packs the filters (and the bias is
    /// constant), else the symmetric product when this CPU has it for `i8`, else the general product.
    fn expected_path(&self, constant_bias: bool) -> ConvPath {
        let [m, cg, kh, kw] = self.w_dims;
        let kernel = QuantKernel::detect();
        let packs = ConvSym::new(kernel, true)
            .map_or(0, |s| s.pack_size(self.group, cg, m / self.group, kh * kw));
        if packs != 0 && constant_bias {
            return ConvPath::Symmetric;
        }
        if symm_pack_b_size(kernel, m / self.group, cg * kh * kw, true) != 0 {
            ConvPath::SymmetricGemm
        } else {
            ConvPath::Gemm
        }
    }
}

fn assert_close_i8(got: &[i8], want: &[i8], tolerance: i32, label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: length");
    for (i, (&g, &w)) in got.iter().zip(want).enumerate() {
        assert!(
            (i32::from(g) - i32::from(w)).abs() <= tolerance,
            "{label}: value {i}: {g} and {w}"
        );
    }
}

#[test]
fn the_symmetric_product_takes_constant_symmetric_filters_the_symmetric_convolution_does_not_pack()
{
    // Pointwise, and 3×3 over fewer than 64 input channels: the aarch64 symmetric convolution packs neither.
    for (conv, label) in [
        (I8Conv::new([2, 8, 4, 5], [6, 8, 1, 1], 1, 0), "pointwise"),
        (I8Conv::new([1, 8, 4, 4], [12, 4, 3, 3], 2, 1), "grouped 3x3"),
    ] {
        let want = conv.reference();
        let (got, path, _) = conv.run(true, true, 1);
        let expected = conv.expected_path(true);
        assert_eq!(path, expected, "{label}");
        if cfg!(all(target_arch = "aarch64", not(miri))) {
            assert_eq!(path, ConvPath::SymmetricGemm, "{label}: the aarch64 route");
        }
        assert_close_i8(&got, &want, i32::from(expected == ConvPath::Symmetric), label);
        let (got, path, _) = conv.run(false, false, 1);
        assert_eq!(path, ConvPath::Gemm, "{label}: not constant");
        assert_close_i8(&got, &want, 0, label);
    }
}

#[test]
fn a_bias_given_at_run_time_sends_symmetric_filters_to_the_symmetric_product() {
    // The symmetric convolution would pack these filters, but the bias is not a constant.
    let conv = I8Conv::new([1, 64, 4, 4], [16, 64, 3, 3], 1, 1);
    let (got, path, _) = conv.run(true, false, 1);
    assert_eq!(path, conv.expected_path(false));
    assert_ne!(path, ConvPath::Symmetric);
    assert_close_i8(&got, &conv.reference(), 0, "runtime bias");
}

/// The threads of the split runs; under Miri one count, to keep its run short.
const THREAD_COUNTS: &[usize] = if cfg!(miri) { &[3] } else { &[2, 3, 8, 64] };

#[test]
fn a_run_split_over_threads_gives_the_values_of_one_thread() {
    // Shapes whose images split into several slices of pixels: the general product, the depthwise convolution.
    for (conv, path) in [
        (Conv::new([2, 4, 40, 40], [6, 2, 3, 3], 2, false, 130), ConvPath::Gemm),
        (Conv::new([1, 8, 30, 30], [8, 1, 3, 3], 8, false, 125), ConvPath::Depthwise),
    ] {
        let (one, got_path, tasks) = conv.run_on(true, 1);
        assert_eq!(got_path, path);
        assert_eq!(tasks, 0, "{path:?}: one thread runs on the calling thread");
        let (_, _, tasks) = conv.run_on(true, 2);
        assert!(tasks > conv.x_dims[0], "{path:?}: {tasks} tasks");
        assert_close(&one, &conv.reference(), 0, "one thread");
        for &threads in THREAD_COUNTS {
            let (got, _, _) = conv.run_on(true, threads);
            assert_eq!(got, one, "{path:?}, {threads} threads");
        }
    }
    // The symmetric convolution (or the products where it packs nothing) and the symmetric product. 64 pixels: the
    // general product of an `i8` input on x86_64 takes 16 per task, the stride of its portable kernel.
    for conv in [
        I8Conv::new([1, 64, 8, 8], [16, 64, 3, 3], 1, 1),
        I8Conv::new([2, 8, 60, 60], [6, 8, 1, 1], 1, 0),
    ] {
        let (one, path, tasks) = conv.run(true, true, 1);
        assert_eq!(tasks, 0, "{path:?}: one thread runs on the calling thread");
        let (_, _, tasks) = conv.run(true, true, 2);
        assert!(tasks > conv.x_dims[0], "{path:?}: {tasks} tasks");
        for &threads in THREAD_COUNTS {
            let (got, _, _) = conv.run(true, true, threads);
            assert_eq!(got, one, "{path:?}, {threads} threads");
        }
    }
}

/// Runs `conv` with every input but `x` and the bias constant.
fn run_with_runtime_bias(conv: &Conv) -> (Vec<u8>, ConvPath) {
    let m = conv.w_dims[0];
    let mut test = OpTester::with_opset("QLinearConv", 10);
    test.add_attribute_int("group", conv.group as i64);
    test.add_attribute_ints("pads", &[conv.pad as i64; 4]);
    test.add_input::<u8>(&conv.x_dims, &conv.x);
    test.add_input_initializer::<f32>(&[], &[X_SCALE], true);
    test.add_input_initializer::<u8>(&[], &[X_ZERO_POINT], true);
    let w: Vec<i8> = conv.w.iter().map(|&v| v as i8).collect();
    test.add_input_initializer::<i8>(&conv.w_dims, &w, true);
    test.add_input_initializer::<f32>(&[m], &conv.w_scales(), true);
    test.add_input_initializer::<i8>(&[], &[conv.w_zero_point as i8], true);
    test.add_input_initializer::<f32>(&[], &[Y_SCALE], true);
    test.add_input_initializer::<u8>(&[], &[Y_ZERO_POINT], true);
    test.add_input::<i32>(&[m], conv.bias.as_deref().expect("a bias"));
    let y_dims = conv.y_dims();
    test.add_output::<u8>(&y_dims, &vec![0; y_dims.iter().product()]);
    LAST_PATH.with(|p| p.set(None));
    let outputs = test.outputs().expect("QLinearConv runs");
    let path = LAST_PATH.with(|p| p.get()).expect("a routine ran");
    (outputs[0].to_vec::<u8>().expect("u8 output"), path)
}
