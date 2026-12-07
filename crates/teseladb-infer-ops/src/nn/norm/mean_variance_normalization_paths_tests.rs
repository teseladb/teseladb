//! MeanVarianceNormalization on the attributes the original's tests leave out (026 T374): negative and out-of-range
//! axes, the mean alone, across the channels, no valid axis, and an empty input.

use crate::tests::support::OpTester;

fn mvn(
    opset: i64,
    dims: &[usize],
    x: &[f32],
    attributes: &[(&str, i64)],
    axes: Option<&[i64]>,
) -> Result<Vec<f32>, String> {
    let mut t = OpTester::with_opset("MeanVarianceNormalization", opset);
    for &(name, value) in attributes {
        t.add_attribute_int(name, value);
    }
    if let Some(axes) = axes {
        t.add_attribute_ints("axes", axes);
    }
    t.add_input::<f32>(dims, x);
    t.add_output::<f32>(dims, &vec![0.0; x.len()]);
    Ok(t.outputs()?[0].as_slice::<f32>().expect("floats").to_vec())
}

const X: [f32; 4] = [1.0, 2.0, 3.0, 4.0];

#[test]
fn negative_and_out_of_range_axes() {
    let last = mvn(13, &[1, 4], &X, &[], Some(&[1])).expect("axis 1");
    assert_eq!(mvn(13, &[1, 4], &X, &[], Some(&[-1, 5, -5])).expect("axis -1"), last);
}

/// The attributes of the kernel the original registers before opset 9 (`normalize_variance`, `across_channels`),
/// on the node of opset 8 whose schema the executor loads as the first one it knows.
#[test]
fn the_mean_alone_and_across_the_channels() {
    let centred = mvn(8, &[1, 1, 1, 4], &X, &[("normalize_variance", 0)], None).expect("mean");
    assert_eq!(centred, [-1.5, -0.5, 0.5, 1.5]);
    let across =
        mvn(8, &[1, 1, 1, 4], &X, &[("normalize_variance", 0), ("across_channels", 1)], None)
            .expect("across");
    assert_eq!(across, centred);
}

#[test]
fn no_valid_axis_is_refused_and_an_empty_input_runs() {
    let err = mvn(13, &[1, 4], &X, &[], Some(&[7])).expect_err("no axis");
    assert!(err.contains("No valid axes are specified"), "{err}");
    assert_eq!(mvn(13, &[0, 4], &[], &[], Some(&[1])).expect("empty"), Vec::<f32>::new());
}
