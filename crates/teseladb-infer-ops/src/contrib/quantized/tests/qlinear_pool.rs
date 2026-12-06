// Origin: be3bf8bcb54467bbdd41eaf3f8805e851e4aebedc73f27871c4ed6725fa6cae8
//! The original's tests of `test/contrib_ops/qlinear_pool_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::{QParams, QuantType, dequantize, quantize_test_value, quantize_test_vector};
use crate::tests::support::{OpTester, RandomValueGenerator};

/// The original's `DimIterator`: the positions of `dims` in row-major order.
struct DimIterator {
    dims: Vec<usize>,
    pos: Vec<usize>,
    size: usize,
    index: usize,
}

impl DimIterator {
    fn new(dims: &[usize]) -> DimIterator {
        DimIterator {
            dims: dims.to_vec(),
            pos: vec![0; dims.len()],
            size: dims.iter().product(),
            index: 0,
        }
    }

    fn has_next(&self) -> bool {
        self.index < self.size
    }

    /// The index of the current position, then the iterator moves to the next one.
    fn next(&mut self) -> usize {
        for i in (0..self.dims.len()).rev() {
            self.pos[i] += 1;
            if self.pos[i] < self.dims[i] {
                break;
            }
            self.pos[i] = 0;
        }
        self.index += 1;
        self.index - 1
    }
}

/// The original's `CalculateAvgPoolNchw`: the expected quantized average of each window, summed in floats from the
/// dequantized elements; only the leading pads move the windows.
#[allow(clippy::too_many_arguments)]
fn calculate_avg_pool_nchw<T: QuantType>(
    x: &[T],
    x_dims: &[usize],
    x_params: QParams<T>,
    y_dims: &[usize],
    y_params: QParams<T>,
    kernel_shape: &[usize],
    strides: &[usize],
    pads: &[usize],
    count_include_pad: bool,
) -> Vec<T> {
    let (batch, channel) = (y_dims[0], y_dims[1]);
    let y_img_dims = &y_dims[2..];
    let x_img_dims = &x_dims[2..];
    let mut x_img_strides = vec![1usize; x_img_dims.len()];
    for i in (0..x_img_dims.len() - 1).rev() {
        x_img_strides[i] = x_img_strides[i + 1] * x_img_dims[i + 1];
    }
    let y_step: usize = y_img_dims.iter().product();
    let x_step: usize = x_img_dims.iter().product();
    let mut y = vec![T::default(); batch * channel * y_step];
    for bc in 0..batch * channel {
        let xbc = &x[bc * x_step..];
        let mut yit = DimIterator::new(y_img_dims);
        while yit.has_next() {
            let kernel_topleft: Vec<i64> =
                (0..y_img_dims.len()).map(|i| (yit.pos[i] * strides[i]) as i64).collect();
            let mut y_value_sum = 0.0f32;
            let mut count = 0i32;
            let mut kit = DimIterator::new(kernel_shape);
            while kit.has_next() {
                let mut kernel_offset = 0i64;
                for i in 0..kernel_shape.len() {
                    if kernel_offset < 0 {
                        break;
                    }
                    let x_real_dim = kernel_topleft[i] + kit.pos[i] as i64 - pads[i] as i64;
                    if x_real_dim >= 0 && x_real_dim < x_img_dims[i] as i64 {
                        kernel_offset += x_real_dim * x_img_strides[i] as i64;
                    } else {
                        kernel_offset = -1;
                    }
                }
                if kernel_offset >= 0 {
                    y_value_sum += dequantize(xbc[kernel_offset as usize], x_params);
                    count += 1;
                } else if count_include_pad {
                    count += 1;
                }
                kit.next();
            }
            let y_offset = yit.next();
            y[bc * y_step + y_offset] = quantize_test_value(y_value_sum / count as f32, y_params);
        }
    }
    y
}

/// The original's seed comes from the clock (`RandomValueGenerator random{}`); a fixed one makes a failure repeat.
const CLOCK_SEED: u32 = 0;

/// The zero points of the original: X's `(lowest + max - 5) / 2`, Y's `(lowest + max + 10) / 2`.
fn pool_zero_points<T: QuantType>() -> (T, T) {
    let (lowest, max) = (T::MIN_I32, T::MAX_I32);
    (T::clamp_from_i32((lowest + max - 5) / 2), T::clamp_from_i32((lowest + max + 10) / 2))
}

/// Runs the test and checks each element of Y within one of the expected, as the original's `q8checker`.
fn run_within_one<T: QuantType>(test: &mut OpTester, y_dims: &[usize], expected: &[T]) {
    let outputs = test.outputs().unwrap_or_else(|e| panic!("QLinearAveragePool: {e}"));
    assert_eq!(outputs[0].shape().dims(), y_dims, "the shape of Y");
    let got = outputs[0].as_slice::<T>().expect("Y of the element type");
    assert_eq!(got.len(), expected.len());
    for (i, (&have, &want)) in got.iter().zip(expected).enumerate() {
        let diff = (have.to_i32() - want.to_i32()).abs();
        assert!(diff <= 1, "i:{i} expected:{} got:{}", want.to_i32(), have.to_i32());
    }
}

/// The original's `RunQLinearAveragePoolNchw`.
fn run_qlinear_average_pool_nchw<T: QuantType>(
    x_dims: &[usize],
    y_dims: &[usize],
    kernel_shape: &[usize],
    strides: &[usize],
    pads: &[usize],
    count_include_pad: i64,
) {
    let run_test = |only_x_not_initializer: bool, x_y_same_zero_point: bool| {
        let x_scale = 1.0f32 / 255.0;
        let (x_zero_point, y_zero_point_not_same) = pool_zero_points::<T>();
        let x_params = QParams { scale: x_scale, zero_point: x_zero_point };
        let mut random = RandomValueGenerator::new(CLOCK_SEED);
        let x_data_fp32 = random.uniform(x_dims.iter().product(), -0.5, 0.5);
        let x_data = quantize_test_vector(&x_data_fp32, x_params);
        let y_scale = 1.0f32 / 255.0;
        let y_zero_point = if x_y_same_zero_point { x_zero_point } else { y_zero_point_not_same };
        let y_params = QParams { scale: y_scale, zero_point: y_zero_point };
        let y_data = calculate_avg_pool_nchw(
            &x_data,
            x_dims,
            x_params,
            y_dims,
            y_params,
            kernel_shape,
            strides,
            pads,
            count_include_pad != 0,
        );
        let mut test = OpTester::with_domain("QLinearAveragePool", 1, ONNX_DOMAIN_CONTRIB);
        add_pool_attributes(&mut test, kernel_shape, strides, pads, count_include_pad);
        test.add_input::<T>(x_dims, &x_data);
        test.add_input_initializer::<f32>(&[], &[x_scale], only_x_not_initializer);
        test.add_input_initializer::<T>(&[], &[x_zero_point], only_x_not_initializer);
        test.add_input_initializer::<f32>(&[], &[y_scale], only_x_not_initializer);
        test.add_input_initializer::<T>(&[], &[y_zero_point], only_x_not_initializer);
        test.add_output::<T>(y_dims, &y_data);
        run_within_one(&mut test, y_dims, &y_data);
    };
    run_test(false, false);
    run_test(true, false);
    run_test(true, true);
}

fn add_pool_attributes(
    test: &mut OpTester,
    kernel_shape: &[usize],
    strides: &[usize],
    pads: &[usize],
    count_include_pad: i64,
) {
    let ints = |v: &[usize]| v.iter().map(|&d| d as i64).collect::<Vec<i64>>();
    test.add_attribute_string("auto_pad", "");
    test.add_attribute_ints("strides", &ints(strides));
    test.add_attribute_ints("pads", &ints(pads));
    test.add_attribute_ints("kernel_shape", &ints(kernel_shape));
    test.add_attribute_int("count_include_pad", count_include_pad);
}

/// The original's `dims_to_nhwc`.
fn dims_to_nhwc(nchw: &[usize]) -> Vec<usize> {
    let mut nhwc = nchw.to_vec();
    nhwc.remove(1);
    nhwc.push(nchw[1]);
    nhwc
}

/// The original's `transpose_to_nhwc`.
fn transpose_to_nhwc<T: Copy>(nchw_data: &[T], nchw_dims: &[usize]) -> Vec<T> {
    let (batch_count, channels) = (nchw_dims[0], nchw_dims[1]);
    let image_size: usize = nchw_dims[2..].iter().product();
    let mut nhwc = Vec::with_capacity(nchw_data.len());
    for b in 0..batch_count {
        let image = &nchw_data[b * channels * image_size..];
        for img_index in 0..image_size {
            for c in 0..channels {
                nhwc.push(image[c * image_size + img_index]);
            }
        }
    }
    nhwc
}

/// The original's `RunQLinearAveragePoolNhwc`.
fn run_qlinear_average_pool_nhwc<T: QuantType>(
    x_dims: &[usize],
    y_dims: &[usize],
    kernel_shape: &[usize],
    strides: &[usize],
    pads: &[usize],
    count_include_pad: i64,
) {
    let x_scale = 1.0f32 / 255.0;
    let (x_zero_point, y_zero_point) = pool_zero_points::<T>();
    let x_params = QParams { scale: x_scale, zero_point: x_zero_point };
    let mut random = RandomValueGenerator::new(CLOCK_SEED);
    let x_data_fp32 = random.uniform(x_dims.iter().product(), -0.5, 0.5);
    let x_data = quantize_test_vector(&x_data_fp32, x_params);
    let y_scale = 1.0f32 / 255.0;
    let y_params = QParams { scale: y_scale, zero_point: y_zero_point };
    let y_data = calculate_avg_pool_nchw(
        &x_data,
        x_dims,
        x_params,
        y_dims,
        y_params,
        kernel_shape,
        strides,
        pads,
        count_include_pad != 0,
    );
    let y_data_nhwc = transpose_to_nhwc(&y_data, y_dims);
    let x_data_nhwc = transpose_to_nhwc(&x_data, x_dims);
    let mut test = OpTester::with_domain("QLinearAveragePool", 1, ONNX_DOMAIN_CONTRIB);
    add_pool_attributes(&mut test, kernel_shape, strides, pads, count_include_pad);
    test.add_attribute_int("channels_last", 1);
    test.add_input::<T>(&dims_to_nhwc(x_dims), &x_data_nhwc);
    test.add_input::<f32>(&[], &[x_scale]);
    test.add_input::<T>(&[], &[x_zero_point]);
    test.add_input::<f32>(&[], &[y_scale]);
    test.add_input::<T>(&[], &[y_zero_point]);
    let y_dims_nhwc = dims_to_nhwc(y_dims);
    test.add_output::<T>(&y_dims_nhwc, &y_data_nhwc);
    run_within_one(&mut test, &y_dims_nhwc, &y_data_nhwc);
}

// QLinearPoolTest.AveragePool1D_ExcludePadPixel
#[test]
fn average_pool_1d_exclude_pad_pixel() {
    run_qlinear_average_pool_nchw::<u8>(&[1, 1, 5], &[1, 1, 6], &[3], &[1], &[1, 2], 0);
}

// QLinearPoolTest.AveragePool1D_IncludePadPixel
#[test]
fn average_pool_1d_include_pad_pixel() {
    run_qlinear_average_pool_nchw::<u8>(&[1, 1, 5], &[1, 1, 6], &[3], &[1], &[1, 2], 1);
}

// QLinearPoolTest.AveragePool2D_ExcludePadPixel
#[test]
fn average_pool_2d_exclude_pad_pixel() {
    run_qlinear_average_pool_nchw::<u8>(
        &[1, 1, 5, 7],
        &[1, 1, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        0,
    );
}

// QLinearPoolTest.AveragePool2D_IncludePadPixel
#[test]
fn average_pool_2d_include_pad_pixel() {
    run_qlinear_average_pool_nchw::<u8>(
        &[1, 1, 5, 7],
        &[1, 1, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_MultiChannel
#[test]
fn average_pool_2d_multi_channel() {
    run_qlinear_average_pool_nchw::<u8>(
        &[1, 3, 5, 7],
        &[1, 3, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool3D_ExcludePadPixel
#[test]
fn average_pool_3d_exclude_pad_pixel() {
    run_qlinear_average_pool_nchw::<u8>(
        &[1, 1, 5, 7, 9],
        &[1, 1, 6, 4, 3],
        &[3, 4, 5],
        &[1, 2, 3],
        &[1, 3, 2, 2, 1, 2],
        0,
    );
}

// QLinearPoolTest.AveragePool3D_IncludePadPixel
#[test]
fn average_pool_3d_include_pad_pixel() {
    run_qlinear_average_pool_nchw::<u8>(
        &[1, 1, 5, 7, 9],
        &[1, 1, 6, 4, 3],
        &[3, 4, 5],
        &[1, 2, 3],
        &[1, 3, 2, 2, 1, 2],
        1,
    );
}

// QLinearPoolTest.AveragePool1D_ExcludePadPixel_nhwc
#[test]
fn average_pool_1d_exclude_pad_pixel_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(&[1, 1, 5], &[1, 1, 6], &[3], &[1], &[1, 2], 0);
}

// QLinearPoolTest.AveragePool1D_IncludePadPixel_nhwc
#[test]
fn average_pool_1d_include_pad_pixel_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(&[1, 1, 5], &[1, 1, 6], &[3], &[1], &[1, 2], 1);
}

// QLinearPoolTest.AveragePool2D_ExcludePadPixel_nhwc
#[test]
fn average_pool_2d_exclude_pad_pixel_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(
        &[1, 1, 5, 7],
        &[1, 1, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        0,
    );
}

// QLinearPoolTest.AveragePool2D_IncludePadPixel_nhwc
#[test]
fn average_pool_2d_include_pad_pixel_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(
        &[1, 1, 5, 7],
        &[1, 1, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_MultiChannel_nhwc
#[test]
fn average_pool_2d_multi_channel_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(
        &[1, 3, 5, 7],
        &[1, 3, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool3D_ExcludePadPixel_nhwc
#[test]
fn average_pool_3d_exclude_pad_pixel_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(
        &[1, 1, 5, 7, 9],
        &[1, 1, 6, 4, 3],
        &[3, 4, 5],
        &[1, 2, 3],
        &[1, 3, 2, 2, 1, 2],
        0,
    );
}

// QLinearPoolTest.AveragePool3D_IncludePadPixel_nhwc
#[test]
fn average_pool_3d_include_pad_pixel_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(
        &[1, 1, 5, 7, 9],
        &[1, 1, 6, 4, 3],
        &[3, 4, 5],
        &[1, 2, 3],
        &[1, 3, 2, 2, 1, 2],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_BigImage
#[test]
fn average_pool_2d_big_image() {
    run_qlinear_average_pool_nchw::<u8>(
        &[1, 1, 32, 64],
        &[1, 1, 32, 64],
        &[3, 3],
        &[1, 1],
        &[1, 1, 1, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_BigImage_nhwc
#[test]
fn average_pool_2d_big_image_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(
        &[1, 1, 32, 64],
        &[1, 1, 32, 64],
        &[3, 3],
        &[1, 1],
        &[1, 1, 1, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_Global
#[test]
fn average_pool_2d_global() {
    run_qlinear_average_pool_nchw::<u8>(
        &[1, 2, 32, 16],
        &[1, 2, 1, 1],
        &[32, 16],
        &[1, 1],
        &[0, 0, 0, 0],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_Global_nhwc
#[test]
fn average_pool_2d_global_nhwc() {
    run_qlinear_average_pool_nhwc::<u8>(
        &[1, 2, 32, 16],
        &[1, 2, 1, 1],
        &[32, 16],
        &[1, 1],
        &[0, 0, 0, 0],
        1,
    );
}

// QLinearPoolTest.AveragePool1D_ExcludePadPixel_S8
#[test]
fn average_pool_1d_exclude_pad_pixel_s8() {
    run_qlinear_average_pool_nchw::<i8>(&[1, 1, 5], &[1, 1, 6], &[3], &[1], &[1, 2], 0);
}

// QLinearPoolTest.AveragePool1D_IncludePadPixel_S8
#[test]
fn average_pool_1d_include_pad_pixel_s8() {
    run_qlinear_average_pool_nchw::<i8>(&[1, 1, 5], &[1, 1, 6], &[3], &[1], &[1, 2], 1);
}

// QLinearPoolTest.AveragePool2D_ExcludePadPixel_S8
#[test]
fn average_pool_2d_exclude_pad_pixel_s8() {
    run_qlinear_average_pool_nchw::<i8>(
        &[1, 1, 5, 7],
        &[1, 1, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        0,
    );
}

// QLinearPoolTest.AveragePool2D_IncludePadPixel_S8
#[test]
fn average_pool_2d_include_pad_pixel_s8() {
    run_qlinear_average_pool_nchw::<i8>(
        &[1, 1, 5, 7],
        &[1, 1, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_MultiChannel_S8
#[test]
fn average_pool_2d_multi_channel_s8() {
    run_qlinear_average_pool_nchw::<i8>(
        &[1, 3, 5, 7],
        &[1, 3, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool3D_ExcludePadPixel_S8
#[test]
fn average_pool_3d_exclude_pad_pixel_s8() {
    run_qlinear_average_pool_nchw::<i8>(
        &[1, 1, 5, 7, 9],
        &[1, 1, 6, 4, 3],
        &[3, 4, 5],
        &[1, 2, 3],
        &[1, 3, 2, 2, 1, 2],
        0,
    );
}

// QLinearPoolTest.AveragePool3D_IncludePadPixel_S8
#[test]
fn average_pool_3d_include_pad_pixel_s8() {
    run_qlinear_average_pool_nchw::<i8>(
        &[1, 1, 5, 7, 9],
        &[1, 1, 6, 4, 3],
        &[3, 4, 5],
        &[1, 2, 3],
        &[1, 3, 2, 2, 1, 2],
        1,
    );
}

// QLinearPoolTest.AveragePool1D_ExcludePadPixel_nhwc_S8
#[test]
fn average_pool_1d_exclude_pad_pixel_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(&[1, 1, 5], &[1, 1, 6], &[3], &[1], &[1, 2], 0);
}

// QLinearPoolTest.AveragePool1D_IncludePadPixel_nhwc_S8
#[test]
fn average_pool_1d_include_pad_pixel_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(&[1, 1, 5], &[1, 1, 6], &[3], &[1], &[1, 2], 1);
}

// QLinearPoolTest.AveragePool2D_ExcludePadPixel_nhwc_S8
#[test]
fn average_pool_2d_exclude_pad_pixel_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(
        &[1, 1, 5, 7],
        &[1, 1, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        0,
    );
}

// QLinearPoolTest.AveragePool2D_IncludePadPixel_nhwc_S8
#[test]
fn average_pool_2d_include_pad_pixel_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(
        &[1, 1, 5, 7],
        &[1, 1, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_MultiChannel_nhwc_S8
#[test]
fn average_pool_2d_multi_channel_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(
        &[1, 3, 5, 7],
        &[1, 3, 6, 4],
        &[3, 4],
        &[1, 2],
        &[1, 3, 2, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool3D_ExcludePadPixel_nhwc_S8
#[test]
fn average_pool_3d_exclude_pad_pixel_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(
        &[1, 1, 5, 7, 9],
        &[1, 1, 6, 4, 3],
        &[3, 4, 5],
        &[1, 2, 3],
        &[1, 3, 2, 2, 1, 2],
        0,
    );
}

// QLinearPoolTest.AveragePool3D_IncludePadPixel_nhwc_S8
#[test]
fn average_pool_3d_include_pad_pixel_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(
        &[1, 1, 5, 7, 9],
        &[1, 1, 6, 4, 3],
        &[3, 4, 5],
        &[1, 2, 3],
        &[1, 3, 2, 2, 1, 2],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_BigImage_S8
#[test]
fn average_pool_2d_big_image_s8() {
    run_qlinear_average_pool_nchw::<i8>(
        &[1, 1, 32, 64],
        &[1, 1, 32, 64],
        &[3, 3],
        &[1, 1],
        &[1, 1, 1, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_BigImage_nhwc_S8
#[test]
fn average_pool_2d_big_image_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(
        &[1, 1, 32, 64],
        &[1, 1, 32, 64],
        &[3, 3],
        &[1, 1],
        &[1, 1, 1, 1],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_Global_S8
#[test]
fn average_pool_2d_global_s8() {
    run_qlinear_average_pool_nchw::<i8>(
        &[1, 2, 32, 16],
        &[1, 2, 1, 1],
        &[32, 16],
        &[1, 1],
        &[0, 0, 0, 0],
        1,
    );
}

// QLinearPoolTest.AveragePool2D_Global_nhwc_S8
#[test]
fn average_pool_2d_global_nhwc_s8() {
    run_qlinear_average_pool_nhwc::<i8>(
        &[1, 2, 32, 16],
        &[1, 2, 1, 1],
        &[32, 16],
        &[1, 1],
        &[0, 0, 0, 0],
        1,
    );
}
