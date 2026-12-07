//! QLinearAveragePool's refusals run past the schema (026 T374): scales and zero points of more than one value, an
//! input of fewer than three dimensions and a window of more than three.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// The node over `x_dims` with a window of `kernel`, and the shapes of the scales and zero points in input order.
fn node(x_dims: &[usize], kernel: &[i64], params: [&[usize]; 4]) -> OpTester {
    let count = |d: &[usize]| d.iter().product::<usize>();
    let mut t = OpTester::with_domain("QLinearAveragePool", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_ints("kernel_shape", kernel);
    t.add_input::<u8>(x_dims, &vec![10; count(x_dims)]);
    t.add_input::<f32>(params[0], &vec![0.1; count(params[0])]);
    t.add_input::<u8>(params[1], &vec![0; count(params[1])]);
    t.add_input::<f32>(params[2], &vec![0.1; count(params[2])]);
    t.add_input::<u8>(params[3], &vec![0; count(params[3])]);
    t.add_output::<u8>(&[1], &[0]);
    t
}

const SCALAR: &[usize] = &[];
const PAIR: &[usize] = &[2];

#[test]
fn parameters_of_two_values_are_refused() {
    for (at, what) in [(0, "x_scale"), (1, "x_zero_point"), (2, "y_scale"), (3, "y_zero_point")] {
        let mut params = [SCALAR; 4];
        params[at] = PAIR;
        let err = node(&[1, 1, 4], &[2], params).outputs().expect_err(what);
        assert!(err.contains(what), "{what}: {err}");
    }
}

#[test]
fn inputs_of_two_dimensions_and_windows_of_four_are_refused() {
    let err = node(&[1, 4], &[2], [SCALAR; 4]).outputs().expect_err("rank 2");
    assert!(err.contains("Input dimension cannot be less than 3."), "{err}");
    let err =
        node(&[1, 1, 2, 2, 2, 2], &[1, 1, 1, 1], [SCALAR; 4]).outputs().expect_err("window of 4");
    assert!(err.contains("QLinear Pooling unsupported pooling size!"), "{err}");
}
