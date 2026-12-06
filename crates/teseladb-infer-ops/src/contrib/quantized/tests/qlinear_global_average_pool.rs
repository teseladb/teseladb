// Origin: afacfc4f12202d51b334ec908227577e1423d9b39b328db975c65468653883cc
//! The original's tests of `test/contrib_ops/qlinear_global_average_pool_test.cc`, translated (026 FR-117, FR-128):
//! each test keeps its name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::QuantType;
use crate::tests::support::{OpTester, RandomValueGenerator};

/// The original's `CalculateGlobalAvgPool`: the sum of each channel in integers, less the zero point of X for each
/// element, scaled to Y and rounded to nearest even.
#[allow(clippy::too_many_arguments)]
fn calculate_global_avg_pool<T: QuantType>(
    x: &[T],
    batch: usize,
    hw: usize,
    channel: usize,
    channels_last: bool,
    x_zero_point: i32,
    x_scale: f32,
    y_zero_point: i32,
    y_scale: f32,
) -> Vec<T> {
    let bias = -x_zero_point * hw as i32;
    let stride_image = if channels_last { channel } else { 1 };
    let stride_channel = if channels_last { 1 } else { hw };
    let mut y = Vec::with_capacity(batch * channel);
    for b in 0..batch {
        let bx = &x[b * hw * channel..];
        for c in 0..channel {
            let sum: i32 =
                (0..hw).map(|i| bx[c * stride_channel + i * stride_image].to_i32()).sum::<i32>()
                    + bias;
            let r = (x_scale * sum as f32 / hw as f32 / y_scale).round_ties_even() as i32
                + y_zero_point;
            y.push(T::clamp_from_i32(r));
        }
    }
    y
}

/// The original's `RunQLinearGlobalAveragePool`, its seed left to the clock (a fixed one here, so that a failure
/// repeats): X drawn by `Uniform<int32_t>(lowest, max)`, which draws from `lowest` to `max - 1`.
#[allow(clippy::too_many_arguments)]
fn run_qlinear_global_average_pool<T: QuantType>(
    channels_last: bool,
    batch: usize,
    channel: usize,
    h: usize,
    w: usize,
    x_zero_point: T,
    x_scale: f32,
    y_zero_point: T,
    y_scale: f32,
) {
    const CLOCK_SEED: u32 = 0;
    let x_dims = if channels_last { [batch, h, w, channel] } else { [batch, channel, h, w] };
    let y_dims = if channels_last { [batch, 1, 1, channel] } else { [batch, channel, 1, 1] };
    let candidates: Vec<T> = (T::MIN_I32..T::MAX_I32).map(T::clamp_from_i32).collect();
    let x_data =
        RandomValueGenerator::new(CLOCK_SEED).discrete(batch * channel * h * w, &candidates);
    let y_data = calculate_global_avg_pool(
        &x_data,
        batch,
        h * w,
        channel,
        channels_last,
        x_zero_point.to_i32(),
        x_scale,
        y_zero_point.to_i32(),
        y_scale,
    );
    let mut test = OpTester::with_domain("QLinearGlobalAveragePool", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("channels_last", i64::from(channels_last));
    test.add_input::<T>(&x_dims, &x_data);
    test.add_input::<f32>(&[], &[x_scale]);
    test.add_input::<T>(&[], &[x_zero_point]);
    test.add_input::<f32>(&[], &[y_scale]);
    test.add_input::<T>(&[], &[y_zero_point]);
    test.add_output::<T>(&y_dims, &y_data);
    let outputs = test.outputs().unwrap_or_else(|e| panic!("QLinearGlobalAveragePool: {e}"));
    assert_eq!(outputs[0].shape().dims(), y_dims, "the shape of Y");
    let got = outputs[0].as_slice::<T>().expect("Y of the element type");
    for (i, (&have, &want)) in got.iter().zip(&y_data).enumerate() {
        let diff = (have.to_i32() - want.to_i32()).abs();
        assert!(diff <= 1, "i:{i} expected:{} got:{}", want.to_i32(), have.to_i32());
    }
}

// QLinearGlobalAveragePool.Nhwc_1x1x32x32
#[test]
fn nhwc_1x1x32x32() {
    run_qlinear_global_average_pool::<u8>(true, 1, 1, 32, 32, 128, 1.0, 64, 2.0);
}

// QLinearGlobalAveragePool.Nchw_1x32x32x1
#[test]
fn nchw_1x32x32x1() {
    run_qlinear_global_average_pool::<u8>(false, 1, 1, 32, 32, 128, 1.0, 64, 2.0);
}

// QLinearGlobalAveragePool.Nhwc_1x256x8x8
#[test]
fn nhwc_1x256x8x8() {
    run_qlinear_global_average_pool::<u8>(true, 1, 256, 8, 8, 128, 1.0, 64, 3.0);
}

// QLinearGlobalAveragePool.Nchw_1x8x8x256
#[test]
fn nchw_1x8x8x256() {
    run_qlinear_global_average_pool::<u8>(false, 1, 256, 8, 8, 128, 1.0, 64, 3.0);
}

// QLinearGlobalAveragePool.Nhwc_1x255x7x7
#[test]
fn nhwc_1x255x7x7() {
    run_qlinear_global_average_pool::<u8>(true, 1, 255, 7, 7, 128, 7.0, 128, 21.0);
}

// QLinearGlobalAveragePool.Nchw_1x7x7x255
#[test]
fn nchw_1x7x7x255() {
    run_qlinear_global_average_pool::<u8>(false, 1, 255, 7, 7, 128, 7.0, 128, 21.0);
}

// QLinearGlobalAveragePool.Nhwc_1x255x8x8
#[test]
fn nhwc_1x255x8x8() {
    run_qlinear_global_average_pool::<u8>(true, 1, 255, 8, 8, 128, 1.0, 128, 2.0);
}

// QLinearGlobalAveragePool.Nchw_1x8x8x255
#[test]
fn nchw_1x8x8x255() {
    run_qlinear_global_average_pool::<u8>(false, 1, 255, 8, 8, 128, 1.0, 128, 2.0);
}

// QLinearGlobalAveragePool.Nhwc_1x256x7x7
#[test]
fn nhwc_1x256x7x7() {
    run_qlinear_global_average_pool::<u8>(true, 1, 256, 7, 7, 128, 7.0, 128, 21.0);
}

// QLinearGlobalAveragePool.Nchw_1x7x7x256
#[test]
fn nchw_1x7x7x256() {
    run_qlinear_global_average_pool::<u8>(false, 1, 256, 7, 7, 128, 7.0, 128, 21.0);
}

// QLinearGlobalAveragePool.Nhwc_3x256x8x8
#[test]
fn nhwc_3x256x8x8() {
    run_qlinear_global_average_pool::<u8>(true, 3, 256, 8, 8, 128, 1.0, 64, 3.0);
}

// QLinearGlobalAveragePool.Nchw_3x8x8x256
#[test]
fn nchw_3x8x8x256() {
    run_qlinear_global_average_pool::<u8>(false, 3, 256, 8, 8, 128, 1.0, 64, 3.0);
}

// QLinearGlobalAveragePool.Nhwc_3x255x7x7
#[test]
fn nhwc_3x255x7x7() {
    run_qlinear_global_average_pool::<u8>(true, 3, 255, 7, 7, 128, 7.0, 128, 21.0);
}

// QLinearGlobalAveragePool.Nchw_3x7x7x255
#[test]
fn nchw_3x7x7x255() {
    run_qlinear_global_average_pool::<u8>(false, 3, 255, 7, 7, 128, 7.0, 128, 21.0);
}

// QLinearGlobalAveragePool.Nhwc_3x255x8x8
#[test]
fn nhwc_3x255x8x8() {
    run_qlinear_global_average_pool::<u8>(true, 3, 255, 8, 8, 128, 1.0, 128, 2.0);
}

// QLinearGlobalAveragePool.Nchw_3x8x8x255
#[test]
fn nchw_3x8x8x255() {
    run_qlinear_global_average_pool::<u8>(false, 3, 255, 8, 8, 128, 1.0, 128, 2.0);
}

// QLinearGlobalAveragePool.Nhwc_3x256x7x7
#[test]
fn nhwc_3x256x7x7() {
    run_qlinear_global_average_pool::<u8>(true, 3, 256, 7, 7, 128, 7.0, 128, 21.0);
}

// QLinearGlobalAveragePool.Nchw_3x7x7x256
#[test]
fn nchw_3x7x7x256() {
    run_qlinear_global_average_pool::<u8>(false, 3, 256, 7, 7, 128, 7.0, 128, 21.0);
}

// QLinearGlobalAveragePool.Nhwc_1x1x32x32_S8
#[test]
fn nhwc_1x1x32x32_s8() {
    run_qlinear_global_average_pool::<i8>(true, 1, 1, 32, 32, 1, 1.0, -64, 2.0);
}

// QLinearGlobalAveragePool.Nchw_1x32x32x1_S8
#[test]
fn nchw_1x32x32x1_s8() {
    run_qlinear_global_average_pool::<i8>(false, 1, 1, 32, 32, 1, 1.0, 64, 2.0);
}

// QLinearGlobalAveragePool.Nhwc_1x256x8x8_S8
#[test]
fn nhwc_1x256x8x8_s8() {
    run_qlinear_global_average_pool::<i8>(true, 1, 256, 8, 8, -1, 1.0, -64, 3.0);
}

// QLinearGlobalAveragePool.Nchw_1x8x8x256_S8
#[test]
fn nchw_1x8x8x256_s8() {
    run_qlinear_global_average_pool::<i8>(false, 1, 256, 8, 8, -1, 1.0, 64, 3.0);
}

// QLinearGlobalAveragePool.Nhwc_1x255x7x7_S8
#[test]
fn nhwc_1x255x7x7_s8() {
    run_qlinear_global_average_pool::<i8>(true, 1, 255, 7, 7, 64, 7.0, 1, 21.0);
}

// QLinearGlobalAveragePool.Nchw_1x7x7x255_S8
#[test]
fn nchw_1x7x7x255_s8() {
    run_qlinear_global_average_pool::<i8>(false, 1, 255, 7, 7, 64, 7.0, -1, 21.0);
}

// QLinearGlobalAveragePool.Nhwc_1x255x8x8_S8
#[test]
fn nhwc_1x255x8x8_s8() {
    run_qlinear_global_average_pool::<i8>(true, 1, 255, 8, 8, -64, 1.0, 1, 2.0);
}

// QLinearGlobalAveragePool.Nchw_1x8x8x255_S8
#[test]
fn nchw_1x8x8x255_s8() {
    run_qlinear_global_average_pool::<i8>(false, 1, 255, 8, 8, -64, 1.0, -1, 2.0);
}

// QLinearGlobalAveragePool.Nhwc_1x256x7x7_S8
#[test]
fn nhwc_1x256x7x7_s8() {
    run_qlinear_global_average_pool::<i8>(true, 1, 256, 7, 7, -64, 7.0, 64, 21.0);
}

// QLinearGlobalAveragePool.Nchw_1x7x7x256_S8
#[test]
fn nchw_1x7x7x256_s8() {
    run_qlinear_global_average_pool::<i8>(false, 1, 256, 7, 7, 64, 7.0, -64, 21.0);
}

// QLinearGlobalAveragePool.Nhwc_3x256x8x8_S8
#[test]
fn nhwc_3x256x8x8_s8() {
    run_qlinear_global_average_pool::<i8>(true, 3, 256, 8, 8, 1, 1.0, 64, 3.0);
}

// QLinearGlobalAveragePool.Nchw_3x8x8x256_S8
#[test]
fn nchw_3x8x8x256_s8() {
    run_qlinear_global_average_pool::<i8>(false, 3, 256, 8, 8, 1, 1.0, 64, 3.0);
}

// QLinearGlobalAveragePool.Nhwc_3x255x7x7_S8
#[test]
fn nhwc_3x255x7x7_s8() {
    run_qlinear_global_average_pool::<i8>(true, 3, 255, 7, 7, 1, 7.0, -1, 21.0);
}

// QLinearGlobalAveragePool.Nchw_3x7x7x255_S8
#[test]
fn nchw_3x7x7x255_s8() {
    run_qlinear_global_average_pool::<i8>(false, 3, 255, 7, 7, 1, 7.0, -1, 21.0);
}

// QLinearGlobalAveragePool.Nhwc_3x255x8x8_S8
#[test]
fn nhwc_3x255x8x8_s8() {
    run_qlinear_global_average_pool::<i8>(true, 3, 255, 8, 8, 1, 1.0, -1, 2.0);
}

// QLinearGlobalAveragePool.Nchw_3x8x8x255_S8
#[test]
fn nchw_3x8x8x255_s8() {
    run_qlinear_global_average_pool::<i8>(false, 3, 255, 8, 8, -1, 1.0, 1, 2.0);
}

// QLinearGlobalAveragePool.Nhwc_3x256x7x7_S8
#[test]
fn nhwc_3x256x7x7_s8() {
    run_qlinear_global_average_pool::<i8>(true, 3, 256, 7, 7, -1, 7.0, 1, 21.0);
}

// QLinearGlobalAveragePool.Nchw_3x7x7x256_S8
#[test]
fn nchw_3x7x7x256_s8() {
    run_qlinear_global_average_pool::<i8>(false, 3, 256, 7, 7, -1, 7.0, 1, 21.0);
}
