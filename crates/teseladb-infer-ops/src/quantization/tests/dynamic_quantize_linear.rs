// Origin: 20b15cf0785f53a00ced14c6a33baa33eaf39f1aec7338f8eb97ec41ea0da925
//! The original's tests of `test/providers/cpu/tensor/dynamic_quantize_linear_test.cc`, translated (026 FR-117,
//! FR-128): each test keeps its name, opset, data
//! and expected values.

use crate::tests::support::{OpTester, dims};

// QuantizeLinearOpTest.DynamicQuantizeLinear
#[test]
fn dynamic_quantize_linear() {
    let mut test = OpTester::with_opset("DynamicQuantizeLinear", 11);
    let dims_values: Vec<i64> = vec![6];
    test.add_input::<f32>(&dims(&dims_values), &[0.0, 2.0, -3.0, -2.5, 1.34, 0.5]);
    test.add_output::<u8>(&dims(&dims_values), &[153, 255, 0, 26, 221, 179]);
    test.add_output::<f32>(&[], &[0.019607844]);
    test.add_output::<u8>(&[], &[153]);
    test.run();
}

// QuantizeLinearOpTest.DynamicQuantizeLinear_Min_Adjusted
#[test]
fn dynamic_quantize_linear_min_adjusted() {
    let mut test = OpTester::with_opset("DynamicQuantizeLinear", 11);
    let dims_values: Vec<i64> = vec![3, 4];
    test.add_input::<f32>(
        &dims(&dims_values),
        &[1.0, 2.1, 1.3, 2.5, 3.34, 4.0, 1.5, 2.6, 3.9, 4.0, 3.0, 2.345],
    );
    test.add_output::<u8>(
        &dims(&dims_values),
        &[64, 134, 83, 159, 213, 255, 96, 166, 249, 255, 191, 149],
    );
    test.add_output::<f32>(&[], &[0.01568628]);
    test.add_output::<u8>(&[], &[0]);
    test.run();
}

// QuantizeLinearOpTest.DynamicQuantizeLinear_Max_Adjusted
#[test]
fn dynamic_quantize_linear_max_adjusted() {
    let mut test = OpTester::with_opset("DynamicQuantizeLinear", 11);
    let dims_values: Vec<i64> = vec![6];
    test.add_input::<f32>(&dims(&dims_values), &[-1.0, -2.1, -1.3, -2.5, -3.34, -4.0]);
    test.add_output::<u8>(&dims(&dims_values), &[191, 121, 172, 96, 42, 0]);
    test.add_output::<f32>(&[], &[0.01568628]);
    test.add_output::<u8>(&[], &[255]);
    test.run();
}
