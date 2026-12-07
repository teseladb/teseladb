//! The refusals of the poolings' attributes and input shapes the kernels make themselves (026 T374): no kernel shape,
//! a kernel dimension of 0, negative pads, pads as wide as the kernel, and inputs with an empty dimension past N.

use crate::tests::support::OpTester;

/// A MaxPool of one output over `x_dims` with the given integer attributes.
fn max_pool(x_dims: &[usize], attributes: &[(&str, &[i64])]) -> OpTester {
    let mut t = OpTester::with_opset("MaxPool", 12);
    for (name, values) in attributes {
        t.add_attribute_ints(name, values);
    }
    t.add_input::<f32>(x_dims, &vec![1.0; x_dims.iter().product()]);
    t.add_output::<f32>(&[1], &[0.0]);
    t
}

fn fails_in_kernel(mut t: OpTester, message: &str) {
    match t.outputs() {
        Err(e) => assert!(e.contains(message), "{e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

#[test]
fn a_pooling_without_a_kernel_shape_is_refused() {
    fails_in_kernel(max_pool(&[1, 1, 4], &[]), "No kernel shape is set.");
}

#[test]
fn a_kernel_dimension_of_zero_is_refused() {
    fails_in_kernel(max_pool(&[1, 1, 4], &[("kernel_shape", &[0])]), "kernel_shape[dim] > 0");
}

#[test]
fn negative_pads_are_refused() {
    for pads in [&[-1, 0][..], &[0, -1]] {
        fails_in_kernel(
            max_pool(&[1, 1, 4], &[("kernel_shape", &[2]), ("pads", pads)]),
            "Pad values must be non-negative.",
        );
    }
}

#[test]
fn pads_as_wide_as_the_kernel_are_refused() {
    for pads in [&[2, 0][..], &[0, 2]] {
        fails_in_kernel(
            max_pool(&[1, 1, 4], &[("kernel_shape", &[2]), ("pads", pads)]),
            "Pad should be smaller than kernel.",
        );
    }
}

#[test]
fn an_empty_dimension_past_the_batch_is_refused() {
    fails_in_kernel(max_pool(&[1, 0, 4], &[("kernel_shape", &[2])]), "Only N can be zero");
}
