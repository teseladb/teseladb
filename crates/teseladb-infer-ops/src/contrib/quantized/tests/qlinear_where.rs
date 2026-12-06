// Origin: 730b7faed7c3766ab1fcba3e7f04343cef32190ac4e06507938182d391672c86
//! The original's tests of `test/contrib_ops/qlinear_where_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// The original's `RunQLinearWhere`: the scales and zero points of X and Y are constant inputs, those of Z are not.
#[allow(clippy::too_many_arguments)]
fn run_qlinear_where<T: Element>(
    test: &mut OpTester,
    x: &[T],
    y: &[T],
    z: &[T],
    scales_and_zero_points: (f32, T, f32, T, f32, T),
    x_shape: &[usize],
    y_shape: &[usize],
    z_shape: &[usize],
) {
    let (x_scale, x_zero_point, y_scale, y_zero_point, z_scale, z_zero_point) =
        scales_and_zero_points;
    test.add_input::<T>(x_shape, x);
    test.add_input_initializer::<f32>(&[], &[x_scale], true);
    test.add_input_initializer::<T>(&[], &[x_zero_point], true);
    test.add_input::<T>(y_shape, y);
    test.add_input_initializer::<f32>(&[], &[y_scale], true);
    test.add_input_initializer::<T>(&[], &[y_zero_point], true);
    test.add_input::<f32>(&[], &[z_scale]);
    test.add_input::<T>(&[], &[z_zero_point]);
    test.add_output::<T>(z_shape, z);
    test.run();
}

/// One case of the original for `T`: `uint8_t zp = 135` converted to `T` as C++ does (to -121 for int8).
fn qlinear_where_case<T: Element>(
    of: fn(i64) -> T,
    condition: (&[usize], &[bool]),
    x: (&[i64], &[usize]),
    y: (&[i64], &[usize]),
    z: (&[i64], &[usize]),
) {
    let scale = 0.039_f32;
    let zp = of(135);
    let mut test = OpTester::with_domain("QLinearWhere", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input_initializer::<bool>(condition.0, condition.1, true);
    let values = |v: &[i64]| v.iter().map(|&e| of(e)).collect::<Vec<T>>();
    run_qlinear_where::<T>(
        &mut test,
        &values(x.0),
        &values(y.0),
        &values(z.0),
        (scale, zp, scale, zp, scale, zp),
        x.1,
        y.1,
        z.1,
    );
}

fn as_i8(v: i64) -> i8 {
    v as u8 as i8
}

fn as_u8(v: i64) -> u8 {
    v as u8
}

// QLinearWhereTest.QLinearWhereScalarAll
#[test]
fn qlinear_where_scalar_all() {
    let condition = (&[1][..], &[true][..]);
    let x = (&[1][..], &[1][..]);
    let y = (&[2][..], &[1][..]);
    let z = (&[1][..], &[1][..]);
    qlinear_where_case::<i8>(as_i8, condition, x, y, z);
    qlinear_where_case::<u8>(as_u8, condition, x, y, z);
}

// QLinearWhereTest.QLinearWhereVectorAll
#[test]
fn qlinear_where_vector_all() {
    let condition = (&[4][..], &[true, false, false, true][..]);
    let x = (&[1, 1, 1, 1][..], &[4][..]);
    let y = (&[2, 2, 2, 2][..], &[4][..]);
    let z = (&[1, 2, 2, 1][..], &[4][..]);
    qlinear_where_case::<i8>(as_i8, condition, x, y, z);
    qlinear_where_case::<u8>(as_u8, condition, x, y, z);
}

// QLinearWhereTest.QLinearWhereMatrixAll
#[test]
fn qlinear_where_matrix_all() {
    let condition = (&[2, 2][..], &[true, false, false, true][..]);
    let x = (&[1, 1, 1, 1][..], &[2, 2][..]);
    let y = (&[2, 2, 2, 2][..], &[2, 2][..]);
    let z = (&[1, 2, 2, 1][..], &[2, 2][..]);
    qlinear_where_case::<i8>(as_i8, condition, x, y, z);
    qlinear_where_case::<u8>(as_u8, condition, x, y, z);
}

// QLinearWhereTest.QLinearWhereScalarX_VectorY_MatrixCondition
#[test]
fn qlinear_where_scalar_x_vector_y_matrix_condition() {
    let condition = (&[2, 2][..], &[true, false, false, true][..]);
    let x = (&[1][..], &[1][..]);
    let y = (&[2, 2][..], &[2][..]);
    let z = (&[1, 2, 2, 1][..], &[2, 2][..]);
    qlinear_where_case::<i8>(as_i8, condition, x, y, z);
    qlinear_where_case::<u8>(as_u8, condition, x, y, z);
}

// QLinearWhereTest.QLinearWhereVectorX_VectorY_MatrixCondition
#[test]
fn qlinear_where_vector_x_vector_y_matrix_condition() {
    let condition = (&[2, 2][..], &[true, false, false, true][..]);
    let x = (&[1, 1][..], &[2][..]);
    let y = (&[2, 2][..], &[2][..]);
    let z = (&[1, 2, 2, 1][..], &[2, 2][..]);
    qlinear_where_case::<i8>(as_i8, condition, x, y, z);
    qlinear_where_case::<u8>(as_u8, condition, x, y, z);
}
