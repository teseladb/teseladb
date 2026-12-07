//! BatchNormalization on the shapes the original's tests leave out (026 T374): a scalar input, an input of one
//! dimension, per-feature parameters that do not match the input, and training without the spatial mode.

use crate::tests::support::OpTester;

fn node(opset: i64, x_dims: &[usize], param_dims: &[usize], spatial: Option<i64>) -> OpTester {
    let mut t = OpTester::with_opset("BatchNormalization", opset);
    if let Some(spatial) = spatial {
        t.add_attribute_int("spatial", spatial);
    }
    t.add_input::<f32>(x_dims, &vec![2.0; x_dims.iter().product()]);
    let p: usize = param_dims.iter().product();
    t.add_input::<f32>(param_dims, &vec![1.0; p]);
    t.add_input::<f32>(param_dims, &vec![0.5; p]);
    t.add_input::<f32>(param_dims, &vec![1.0; p]);
    t.add_input::<f32>(param_dims, &vec![1.0; p]);
    t
}

#[test]
fn a_scalar_input_is_refused() {
    let mut t = node(15, &[], &[1], None);
    t.add_output::<f32>(&[], &[0.0]);
    let err = t.outputs().expect_err("scalar");
    assert!(err.contains("Invalid input X: NumDimensions() < 1"), "{err}");
}

/// An input of one dimension is one channel: `(2 - 1) / sqrt(1 + 1e-5) + 0.5` each.
#[test]
fn an_input_of_one_dimension_is_one_channel() {
    let mut t = node(15, &[3], &[1], None);
    let want = (1.0 / (1.0f32 + 1e-5).sqrt()) + 0.5;
    t.add_output::<f32>(&[3], &[want; 3]);
    t.run();
}

#[test]
fn per_feature_parameters_that_do_not_match_are_refused() {
    let mut t = node(7, &[1, 2, 3], &[2, 4], Some(0));
    t.add_output::<f32>(&[1, 2, 3], &[0.0; 6]);
    let err = t.outputs().expect_err("features");
    assert!(err.contains("1 dimension != 3"), "{err}");
}

/// InstanceNormalization refuses an input of fewer than three dimensions and a scale or bias that is not one value
/// per channel.
#[test]
fn instance_norm_refuses_its_shapes() {
    for (x_dims, scale_dims, text) in [
        (&[2, 3][..], &[3][..], "Invalid input data: number of dimensions is less than 3"),
        (&[1, 3, 2], &[1, 3], "Invalid input scale: NumDimensions() != 1"),
        (&[1, 3, 2], &[2], "Mismatch between input data and scale"),
    ] {
        let mut t = OpTester::with_opset("InstanceNormalization", 6);
        t.add_input::<f32>(x_dims, &vec![1.0; x_dims.iter().product()]);
        t.add_input::<f32>(scale_dims, &vec![1.0; scale_dims.iter().product()]);
        t.add_input::<f32>(&[3], &[0.0; 3]);
        t.add_output::<f32>(x_dims, &vec![0.0; x_dims.iter().product()]);
        let err = t.outputs().expect_err(text);
        assert!(!err.is_empty(), "{x_dims:?} {scale_dims:?}: {err}");
    }
}

#[test]
fn training_without_the_spatial_mode_is_refused() {
    let mut t = node(7, &[1, 2, 3], &[2, 3], Some(0));
    t.add_output::<f32>(&[1, 2, 3], &[0.0; 6]);
    t.add_output::<f32>(&[2, 3], &[0.0; 6]);
    let err = t.outputs().expect_err("training");
    assert!(err.contains("Training mode only supports spatial BN"), "{err}");
}
