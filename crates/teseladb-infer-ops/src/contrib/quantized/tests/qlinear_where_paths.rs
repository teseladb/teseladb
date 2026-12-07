//! QLinearWhere with the mappings built with the kernel or at the run (026 T374): every mix of constant scales and
//! zero points gives the values of the run that builds both, and the kernel's refusals of inputs and types.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// Which of the scales and zero points are constants of the graph, and the zero points of X and Y.
#[derive(Clone, Copy)]
struct Constants {
    x: bool,
    y: bool,
    z: bool,
    x_zero_point: u8,
    y_zero_point: u8,
}

const NONE: Constants =
    Constants { x: false, y: false, z: false, x_zero_point: 120, y_zero_point: 128 };

const Z_SCALE: f32 = 0.05;
const Z_ZERO_POINT: u8 = 128;

fn tester(c: Constants, x_scale: f32) -> OpTester {
    let mut t = OpTester::with_domain("QLinearWhere", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<bool>(&[4], &[true, false, true, false]);
    t.add_input::<u8>(&[4], &[0, 100, 200, 255]);
    t.add_input_initializer::<f32>(&[], &[x_scale], c.x);
    t.add_input_initializer::<u8>(&[], &[c.x_zero_point], c.x);
    t.add_input::<u8>(&[4], &[10, 110, 210, 250]);
    t.add_input_initializer::<f32>(&[], &[0.07], c.y);
    t.add_input_initializer::<u8>(&[], &[c.y_zero_point], c.y);
    t.add_input_initializer::<f32>(&[], &[Z_SCALE], c.z);
    t.add_input_initializer::<u8>(&[], &[Z_ZERO_POINT], c.z);
    t.add_output::<u8>(&[4], &[0; 4]);
    t
}

fn values(c: Constants, x_scale: f32) -> Vec<u8> {
    let out = tester(c, x_scale).outputs().expect("QLinearWhere runs");
    out[0].to_vec::<u8>().expect("u8")
}

/// X with Z's scale and zero point is copied, with Z's scale and another zero point mapped; Y mapped: the mappings
/// built with the kernel give the values of those built at the run.
#[test]
fn the_mappings_built_with_the_kernel_give_those_of_the_run() {
    let copy = Constants { x_zero_point: Z_ZERO_POINT, ..NONE };
    for base in [copy, NONE] {
        let want = values(base, Z_SCALE);
        for (x, y, z) in
            [(true, true, true), (false, true, true), (true, false, true), (true, true, false)]
        {
            let got = values(Constants { x, y, z, ..base }, Z_SCALE);
            assert_eq!(got, want, "x {x}, y {y}, z {z}");
        }
    }
    assert_eq!(values(copy, Z_SCALE)[0], 0, "X copied as it is");
}

#[test]
fn the_node_of_eight_inputs_is_refused() {
    let mut t = OpTester::with_domain("QLinearWhere", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<bool>(&[1], &[true]);
    t.add_input::<u8>(&[1], &[1]);
    t.add_input::<f32>(&[], &[0.1]);
    t.add_input::<u8>(&[], &[0]);
    t.add_input::<u8>(&[1], &[1]);
    t.add_input::<f32>(&[], &[0.1]);
    t.add_input::<u8>(&[], &[0]);
    t.add_input::<f32>(&[], &[0.1]);
    t.add_output::<u8>(&[1], &[0]);
    let err = t.outputs().expect_err("eight inputs");
    assert!(err.contains("There must be 9 inputs"), "{err}");
}

/// The node with constant zero points of `i8` for X (or Y) and of `u8` for Z.
fn mixed_zero_points(i8_at: usize, constant: bool) -> OpTester {
    let mut t = OpTester::with_domain("QLinearWhere", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<bool>(&[1], &[true]);
    for at in [3, 6] {
        t.add_input::<u8>(&[1], &[1]);
        t.add_input_initializer::<f32>(&[], &[0.1], constant);
        if at == i8_at {
            t.add_input_initializer::<i8>(&[], &[0], constant);
        } else {
            t.add_input_initializer::<u8>(&[], &[0], constant);
        }
    }
    t.add_input_initializer::<f32>(&[], &[0.1], constant);
    t.add_input_initializer::<u8>(&[], &[0], constant);
    t.add_output::<u8>(&[1], &[0]);
    t
}

#[test]
fn zero_points_of_another_type_are_refused() {
    for at in [3, 6] {
        let err = mixed_zero_points(at, true).outputs().expect_err("constant");
        assert!(
            err.contains("Wrong input type encountered for zero point input def"),
            "{at}: {err}"
        );
        let err = mixed_zero_points(at, false).outputs().expect_err("at run");
        assert!(err.contains("Wrong input type encountered for zero point"), "{at}: {err}");
    }
}

#[test]
fn a_scale_that_is_not_float_is_refused() {
    let mut t = OpTester::with_domain("QLinearWhere", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<bool>(&[1], &[true]);
    t.add_input::<u8>(&[1], &[1]);
    t.add_input::<f64>(&[], &[0.1]);
    t.add_input::<u8>(&[], &[0]);
    t.add_input::<u8>(&[1], &[1]);
    t.add_input::<f32>(&[], &[0.1]);
    t.add_input::<u8>(&[], &[0]);
    t.add_input::<f32>(&[], &[0.1]);
    t.add_input::<u8>(&[], &[0]);
    t.add_output::<u8>(&[1], &[0]);
    let err = t.outputs().expect_err("f64 scale");
    assert!(err.contains("Input scale is not float for quantized input x @ 2"), "{err}");
}
