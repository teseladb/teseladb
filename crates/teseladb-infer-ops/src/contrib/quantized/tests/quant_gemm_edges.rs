//! QGemm's checks of its quantization parameters run past the schema (026 T374), and its products of no rows or no
//! columns.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// The node over A of `(m, 2)` and B of `(2, n)` with the shapes of A's scale and B's scale and zero point.
fn node(
    m: usize,
    n: usize,
    a_scale: &[usize],
    b_scale: &[usize],
    b_zero_point: &[usize],
) -> OpTester {
    let count = |d: &[usize]| d.iter().product::<usize>();
    let mut t = OpTester::with_domain("QGemm", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<u8>(&[m, 2], &vec![130; m * 2]);
    t.add_input::<f32>(a_scale, &vec![0.1; count(a_scale)]);
    t.add_input::<u8>(&[], &[128]);
    t.add_input::<u8>(&[2, n], &vec![140; 2 * n]);
    t.add_input::<f32>(b_scale, &vec![0.1; count(b_scale)]);
    t.add_input::<u8>(b_zero_point, &vec![128; count(b_zero_point)]);
    t.add_output::<f32>(&[m, n], &vec![0.0; m * n]);
    t
}

fn refusal(mut t: OpTester) -> String {
    t.outputs().expect_err("a refusal")
}

#[test]
fn products_of_no_rows_or_no_columns_give_empty_outputs() {
    for (m, n) in [(0, 3), (2, 0)] {
        let out = node(m, n, &[], &[], &[]).outputs().expect("empty product");
        assert_eq!(out[0].shape().dims(), [m, n]);
    }
}

#[test]
fn the_quantization_parameters_of_other_shapes_are_refused() {
    let err = refusal(node(2, 3, &[2], &[], &[]));
    assert!(err.contains("scale of input a must be a scalar"), "{err}");
    let err = refusal(node(2, 3, &[], &[], &[3, 1]));
    assert!(
        err.contains("zero point of input b must be a scalar or 1D tensor of size 1 or N"),
        "{err}"
    );
    for (scale, zero_point) in [(&[][..], &[1][..]), (&[3], &[1])] {
        let err = refusal(node(2, 3, &[], scale, zero_point));
        assert!(err.contains("should have same shape size"), "{scale:?} {zero_point:?}: {err}");
    }
}
