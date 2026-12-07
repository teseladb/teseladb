//! QuantizeLinear and DequantizeLinear on the edges the kernels check themselves (026 T374): an axis outside the
//! input, per-axis scales and zero points of another size, and inputs whose slices along the axis are empty.

use crate::tests::support::OpTester;

fn quantize(
    x_dims: &[usize],
    scale_dims: &[usize],
    zero_point_dims: Option<&[usize]>,
    axis: i64,
) -> OpTester {
    let mut t = OpTester::with_opset("QuantizeLinear", 13);
    t.add_attribute_int("axis", axis);
    let x: Vec<f32> = (0..x_dims.iter().product::<usize>()).map(|i| i as f32 * 0.5).collect();
    t.add_input::<f32>(x_dims, &x);
    t.add_input::<f32>(scale_dims, &vec![0.5; scale_dims.iter().product()]);
    if let Some(dims) = zero_point_dims {
        t.add_input::<u8>(dims, &vec![1; dims.iter().product()]);
    }
    t.add_output::<u8>(x_dims, &vec![0; x_dims.iter().product()]);
    t
}

fn dequantize(
    x_dims: &[usize],
    scale_dims: &[usize],
    zero_point_dims: Option<&[usize]>,
    axis: i64,
) -> OpTester {
    let mut t = OpTester::with_opset("DequantizeLinear", 13);
    t.add_attribute_int("axis", axis);
    let x: Vec<u8> = (0..x_dims.iter().product::<usize>()).map(|i| i as u8).collect();
    t.add_input::<u8>(x_dims, &x);
    t.add_input::<f32>(scale_dims, &vec![0.5; scale_dims.iter().product()]);
    if let Some(dims) = zero_point_dims {
        t.add_input::<u8>(dims, &vec![1; dims.iter().product()]);
    }
    t.add_output::<f32>(x_dims, &vec![0.0; x_dims.iter().product()]);
    t
}

fn refusal(mut t: OpTester) -> String {
    t.outputs().expect_err("a refusal")
}

#[test]
fn an_axis_outside_the_input_is_refused() {
    for axis in [2, -3] {
        let err = refusal(quantize(&[2, 3], &[3], None, axis));
        assert!(err.contains(&format!("axis {axis} is not in valid range [-2,1]")), "{err}");
        let err = refusal(dequantize(&[2, 3], &[3], None, axis));
        assert!(err.contains("is not in valid range"), "{err}");
    }
}

#[test]
fn per_axis_scales_and_zero_points_of_another_size_are_refused() {
    for scale in [&[2][..], &[1, 3]] {
        let err = refusal(quantize(&[2, 3], scale, None, 1));
        assert!(err.contains("scale must be 1D tensor with size 3"), "{scale:?}: {err}");
    }
    for zero_point in [&[2][..], &[1, 3]] {
        let err = refusal(dequantize(&[2, 3], &[3], Some(zero_point), 1));
        assert!(
            err.contains("x_zero_point must be null or 1D tensor with size 3"),
            "{zero_point:?}: {err}"
        );
    }
}

/// Slices of no values after the axis: the outputs are empty, per axis and per tensor.
#[test]
fn empty_slices_after_the_axis_give_empty_outputs() {
    quantize(&[2, 3, 0], &[3], Some(&[3]), 1).run();
    dequantize(&[2, 3, 0], &[3], Some(&[3]), 1).run();
}
