// Origin: b6f1519c77f2d5c50424c540d4c74e56e04051b5c84298ec89947cf5f4bc85b0
// Origin: 3e2a51065e2f7ac05b34d73b65fadae21ba6e88f92219c302dda18f3e919a095
// Origin: 02d1d5af0db54e008f34a95404d6e33813786f7fcfc0757fe7d6af3719bb1705
//! The tests of the original for the operators of two and of several inputs with broadcasting (026 T239, FR-117,
//! FR-128), translated from its element-wise tests on the CPU (`test/providers/cpu/math`), its Where tests and its
//! PRelu tests: the cases of the types of contracts/graph-runtime.md; those of 16-bit floats, of strings and of other
//! providers stay out with their kernels. After them, one test runs every kernel of `import/runtime-ops.tsv` of the
//! family, each version range at its first and last opset and each element type.

use teseladb_infer::tensor::{DataType, Element};

use crate::tests::miri_sample;
use crate::tests::support::{LATEST_OPSET, ORIGINAL_DEFAULT_OPSET, OpTester, RandomValueGenerator};

/// An input or an output of a test: its shape and its elements.
type Operand<'a, T> = (&'a [usize], &'a [T]);

/// Runs `op` at `opset` on inputs `a` and `b` and checks output `c`.
fn run2<A: Element, B: Element, C: Element>(
    op: &'static str,
    opset: i64,
    a: Operand<'_, A>,
    b: Operand<'_, B>,
    c: Operand<'_, C>,
) {
    let mut test = OpTester::with_opset(op, opset);
    test.add_input::<A>(a.0, a.1);
    test.add_input::<B>(b.0, b.1);
    test.add_output::<C>(c.0, c.1);
    test.run();
}

/// Runs `op` at `opset` on inputs `a` and `b` and expects a failure whose reason holds `reason`.
fn fail2<A: Element, B: Element, C: Element>(
    op: &'static str,
    opset: i64,
    a: Operand<'_, A>,
    b: Operand<'_, B>,
    c: Operand<'_, C>,
    reason: &str,
) {
    let mut test = OpTester::with_opset(op, opset);
    test.add_input::<A>(a.0, a.1);
    test.add_input::<B>(b.0, b.1);
    test.add_output::<C>(c.0, c.1);
    test.run_expect_failure(reason);
}

/// Runs `op` at `opset` on every input of `inputs` and checks output `out`.
fn run_n<T: Element>(op: &'static str, opset: i64, inputs: &[Operand<'_, T>], out: Operand<'_, T>) {
    let mut test = OpTester::with_opset(op, opset);
    for (dims, values) in inputs {
        test.add_input::<T>(dims, values);
    }
    test.add_output::<T>(out.0, out.1);
    test.run();
}

const L: i64 = LATEST_OPSET;
/// The opset of the original's tests that name none.
const D: i64 = ORIGINAL_DEFAULT_OPSET;
/// The opset of the original's tests at version 6 of Sum, Mean, Min and Max: the executor loads opsets from 7, and
/// version 6 of those operators is in force up to 7.
const V6: i64 = 7;

// DimWithZeroHandling: broadcasting with a dimension of size 0.

#[test]
fn dim_with_zero_handling() {
    let none: &[i64] = &[];
    run2::<i64, i64, i64>("Add", D, (&[3, 1], &[1, 2, 3]), (&[3, 0], none), (&[3, 0], none));
    run2::<i64, i64, i64>(
        "Add",
        D,
        (&[2, 1, 2], &[1, 2, 3, 4]),
        (&[0, 2], none),
        (&[2, 0, 2], none),
    );
    run2::<i64, i64, i64>("Add", D, (&[0, 2, 2], none), (&[1, 2], &[1, 2]), (&[0, 2, 2], none));
    run2::<i64, i64, i64>("Add", D, (&[], &[1]), (&[0], none), (&[0], none));
    run2::<i64, i64, i64>("Mod", 10, (&[2, 2, 0], none), (&[2, 1], &[1, 2]), (&[2, 2, 0], none));
}

// Add.

#[test]
fn add_integers() {
    run2::<i8, i8, i8>("Add", 14, (&[3], &[1, -2, 3]), (&[3], &[4, 5, 6]), (&[3], &[5, 3, 9]));
    run2::<i16, i16, i16>("Add", 14, (&[3], &[1, -2, 3]), (&[3], &[4, 5, 6]), (&[3], &[5, 3, 9]));
    run2::<i32, i32, i32>("Add", D, (&[3], &[1, 2, 3]), (&[3], &[4, 5, 6]), (&[3], &[5, 7, 9]));
    run2::<i64, i64, i64>("Add", D, (&[3], &[1, 2, 3]), (&[3], &[4, 5, 6]), (&[3], &[5, 7, 9]));
    run2::<u8, u8, u8>("Add", 14, (&[3], &[1, 2, 3]), (&[3], &[4, 5, 6]), (&[3], &[5, 7, 9]));
    run2::<u16, u16, u16>("Add", 14, (&[3], &[1, 2, 3]), (&[3], &[4, 5, 6]), (&[3], &[5, 7, 9]));
    run2::<u32, u32, u32>("Add", D, (&[3], &[1, 2, 3]), (&[3], &[4, 5, 6]), (&[3], &[5, 7, 9]));
    run2::<u64, u64, u64>("Add", D, (&[3], &[1, 2, 3]), (&[3], &[4, 5, 6]), (&[3], &[5, 7, 9]));
}

const LHS: [f64; 9] = [1.0, 2.0, -1.0, 0.0, 1.5, -100.0, -5.4, 9.3, -10000.0];
const RHS: [f64; 9] = [-1.0, 4.4, 432.3, 0.0, 3.5, 64.0, -5.4, 9.3, 10000.0];

fn f32s(values: &[f64]) -> Vec<f32> {
    values.iter().map(|&v| v as f32).collect()
}

/// Runs `op` on `LHS` and `RHS` of shape 3x3 in float and in double, against `out`.
fn run_float_and_double(op: &'static str, lhs: &[f64], rhs: &[f64], out: &[f64]) {
    let d: &[usize] = &[3, 3];
    run2::<f32, f32, f32>(op, D, (d, &f32s(lhs)), (d, &f32s(rhs)), (d, &f32s(out)));
    run2::<f64, f64, f64>(op, D, (d, lhs), (d, rhs), (d, out));
}

#[test]
fn add_float_and_double() {
    let out = [0.0, 6.4, 431.3, 0.0, 5.0, -36.0, -10.8, 18.6, 0.0];
    run_float_and_double("Add", &LHS, &RHS, &out);
}

#[test]
fn add_broadcast_axis() {
    run2::<f32, f32, f32>(
        "Add",
        D,
        (&[3, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]),
        (&[3, 1], &[3.0, 2.0, 1.0]),
        (&[3, 3], &[4.0, 5.0, 6.0, 6.0, 7.0, 8.0, 8.0, 9.0, 10.0]),
    );
}

#[test]
fn add_broadcast_multidirectional() {
    let out = [4.0, 5.0, 6.0, 3.0, 4.0, 5.0, 2.0, 3.0, 4.0];
    run2::<f32, f32, f32>(
        "Add",
        D,
        (&[3, 1], &[3.0, 2.0, 1.0]),
        (&[3], &[1.0, 2.0, 3.0]),
        (&[3, 3], &out),
    );
    run2::<f32, f32, f32>(
        "Add",
        D,
        (&[3], &[1.0, 2.0, 3.0]),
        (&[3, 1], &[3.0, 2.0, 1.0]),
        (&[3, 3], &out),
    );
}

#[test]
fn add_broadcast_scalars_and_ones() {
    run2::<f32, f32, f32>("Add", D, (&[], &[10.0]), (&[], &[2.0]), (&[], &[12.0]));
    run2::<f32, f32, f32>("Add", D, (&[], &[10.0]), (&[1], &[2.0]), (&[1], &[12.0]));
    run2::<f32, f32, f32>("Add", D, (&[1], &[10.0]), (&[], &[2.0]), (&[1], &[12.0]));
    run2::<f32, f32, f32>("Add", D, (&[1], &[10.0]), (&[1], &[2.0]), (&[1], &[12.0]));
}

#[test]
fn add_broadcast_3x2_3x1() {
    run2::<f32, f32, f32>(
        "Add",
        D,
        (&[3, 2], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
        (&[3, 1], &[1.0, 2.0, 3.0]),
        (&[3, 2], &[2.0, 3.0, 5.0, 6.0, 8.0, 9.0]),
    );
}

#[test]
fn add_broadcast_2x2x2_1x2x2() {
    run2::<f32, f32, f32>(
        "Add",
        D,
        (&[2, 2, 2], &[101.0, 102.0, 103.0, 104.0, 201.0, 202.0, 203.0, 204.0]),
        (&[1, 2, 2], &[10.0, 20.0, 30.0, 40.0]),
        (&[2, 2, 2], &[111.0, 122.0, 133.0, 144.0, 211.0, 222.0, 233.0, 244.0]),
    );
}

/// The output of `Add_Broadcast_2x1x4_1x3x1` and `Add_Broadcast_2x1x1_3x4`, of shape 2x3x4.
fn hundreds_tens_units() -> Vec<f32> {
    (0..24).map(|i| (100 * (1 + i / 12) + 10 * (1 + (i / 4) % 3) + 1 + i % 4) as f32).collect()
}

#[test]
fn add_broadcast_2x1x4_1x3x1() {
    run2::<f32, f32, f32>(
        "Add",
        D,
        (&[2, 1, 4], &[101.0, 102.0, 103.0, 104.0, 201.0, 202.0, 203.0, 204.0]),
        (&[1, 3, 1], &[10.0, 20.0, 30.0]),
        (&[2, 3, 4], &hundreds_tens_units()),
    );
}

#[test]
fn add_broadcast_2x1x1_3x4() {
    let b = [11.0, 12.0, 13.0, 14.0, 21.0, 22.0, 23.0, 24.0, 31.0, 32.0, 33.0, 34.0];
    run2::<f32, f32, f32>(
        "Add",
        D,
        (&[2, 1, 1], &[100.0, 200.0]),
        (&[3, 4], &b),
        (&[2, 3, 4], &hundreds_tens_units()),
    );
}

// The original checks its message of an axis broadcast by a size other than 1; here the broadcasting's.
#[test]
fn add_invalid_broadcast() {
    fail2::<f32, f32, f32>(
        "Add",
        D,
        (&[2, 3], &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
        (&[3, 1], &[1.0, 2.0, 3.0]),
        (&[2, 3], &[0.0; 6]),
        "shapes do not broadcast",
    );
}

// Sub.

#[test]
fn sub_integers() {
    run2::<i8, i8, i8>("Sub", 14, (&[3], &[1, 5, 6]), (&[3], &[4, 5, 3]), (&[3], &[-3, 0, 3]));
    run2::<i16, i16, i16>("Sub", 14, (&[3], &[1, 5, 6]), (&[3], &[4, 5, 3]), (&[3], &[-3, 0, 3]));
    run2::<i32, i32, i32>("Sub", D, (&[3], &[1, 4, 3]), (&[3], &[4, 2, 4]), (&[3], &[-3, 2, -1]));
    run2::<i64, i64, i64>("Sub", D, (&[3], &[1, 5, 6]), (&[3], &[4, 5, 3]), (&[3], &[-3, 0, 3]));
    run2::<u8, u8, u8>("Sub", 14, (&[3], &[4, 5, 6]), (&[3], &[1, 5, 3]), (&[3], &[3, 0, 3]));
    run2::<u16, u16, u16>("Sub", 14, (&[3], &[4, 5, 6]), (&[3], &[1, 5, 3]), (&[3], &[3, 0, 3]));
    run2::<u32, u32, u32>("Sub", D, (&[3], &[4, 5, 6]), (&[3], &[1, 5, 3]), (&[3], &[3, 0, 3]));
    run2::<u64, u64, u64>("Sub", D, (&[3], &[4, 5, 6]), (&[3], &[1, 5, 3]), (&[3], &[3, 0, 3]));
}

#[test]
fn sub_float_and_double() {
    let out = [2.0, -2.4, -433.3, 0.0, -2.0, -164.0, 0.0, 0.0, -20000.0];
    run_float_and_double("Sub", &LHS, &RHS, &out);
}

#[test]
fn sub_broadcast_scalar() {
    let out = [-4.0, -3.0, -6.0, -5.0, -3.5, -105.0, -10.4, 4.3, -10005.0];
    run2::<f32, f32, f32>("Sub", D, (&[3, 3], &f32s(&LHS)), (&[], &[5.0]), (&[3, 3], &f32s(&out)));
}

// Mul.

#[test]
fn mul_integers() {
    run2::<i8, i8, i8>("Mul", 14, (&[3], &[1, 2, 3]), (&[3], &[4, -3, 6]), (&[3], &[4, -6, 18]));
    run2::<i16, i16, i16>(
        "Mul",
        14,
        (&[3], &[3, 6, -3]),
        (&[3], &[4, -3, -2]),
        (&[3], &[12, -18, 6]),
    );
    run2::<i32, i32, i32>("Mul", D, (&[3], &[1, 2, 3]), (&[3], &[4, -3, 6]), (&[3], &[4, -6, 18]));
    run2::<i64, i64, i64>(
        "Mul",
        D,
        (&[3], &[3, 6, -3]),
        (&[3], &[4, -3, -2]),
        (&[3], &[12, -18, 6]),
    );
    run2::<u8, u8, u8>("Mul", 14, (&[3], &[1, 2, 3]), (&[3], &[4, 3, 6]), (&[3], &[4, 6, 18]));
    run2::<u16, u16, u16>("Mul", 14, (&[3], &[3, 6, 3]), (&[3], &[4, 3, 2]), (&[3], &[12, 18, 6]));
    run2::<u32, u32, u32>("Mul", D, (&[3], &[1, 2, 3]), (&[3], &[4, 3, 6]), (&[3], &[4, 6, 18]));
    run2::<u64, u64, u64>("Mul", D, (&[3], &[3, 6, 3]), (&[3], &[4, 3, 2]), (&[3], &[12, 18, 6]));
}

#[test]
fn mul_float_and_double() {
    let lhs = [1.0, 2.0, -1.0, 0.0, 1.5, -100.0, -5.0, 9.3, -10000.0];
    let rhs = [-1.0, 4.4, 432.3, 0.0, 3.5, 64.0, -5.4, 9.0, 10000.0];
    let out = [-1.0, 8.8, -432.3, 0.0, 5.25, -6400.0, 27.0, 83.7, -100000000.0];
    run_float_and_double("Mul", &lhs, &rhs, &out);
}

// Div.

#[test]
fn div_integers() {
    run2::<i8, i8, i8>("Div", 14, (&[3], &[4, 8, 8]), (&[3], &[1, -3, 2]), (&[3], &[4, -2, 4]));
    run2::<i16, i16, i16>("Div", 14, (&[3], &[4, 8, -8]), (&[3], &[2, 3, 4]), (&[3], &[2, 2, -2]));
    run2::<i32, i32, i32>("Div", D, (&[3], &[4, 8, 8]), (&[3], &[1, 3, 2]), (&[3], &[4, 2, 4]));
    run2::<i64, i64, i64>("Div", D, (&[3], &[4, 8, 8]), (&[3], &[2, 3, 4]), (&[3], &[2, 2, 2]));
    run2::<u8, u8, u8>("Div", 14, (&[3], &[4, 8, 8]), (&[3], &[1, 3, 2]), (&[3], &[4, 2, 4]));
    run2::<u16, u16, u16>("Div", 14, (&[3], &[4, 8, 8]), (&[3], &[2, 3, 4]), (&[3], &[2, 2, 2]));
    run2::<u32, u32, u32>("Div", D, (&[3], &[4, 8, 8]), (&[3], &[1, 3, 2]), (&[3], &[4, 2, 4]));
    run2::<u64, u64, u64>("Div", D, (&[3], &[4, 8, 8]), (&[3], &[2, 3, 4]), (&[3], &[2, 2, 2]));
}

/// Runs `op` on `x` and on `y` given as a weight of the graph, and expects a failure whose reason holds `reason`.
fn fail_by_constant_initializer(op: &'static str, opset: i64, reason: &str) {
    let mut test = OpTester::with_opset(op, opset);
    test.add_input::<i32>(&[3], &[4, 8, 8]);
    test.add_input_initializer::<i32>(&[3], &[1, 0, 2], true);
    test.add_output::<i32>(&[3], &[0, 0, 0]);
    test.run_expect_failure(reason);
}

#[test]
fn div_int32_by_zero_constant_initializer() {
    fail_by_constant_initializer("Div", ORIGINAL_DEFAULT_OPSET, "Integer division by zero");
}

#[test]
fn div_integers_by_zero() {
    let reason = "Integer division by zero";
    fail2::<i8, i8, i8>("Div", 14, (&[3], &[4, 8, 8]), (&[3], &[1, 0, 2]), (&[3], &[0; 3]), reason);
    fail2::<i32, i32, i32>(
        "Div",
        D,
        (&[3], &[4, 8, 8]),
        (&[3], &[1, 0, 2]),
        (&[3], &[0; 3]),
        reason,
    );
    fail2::<i64, i64, i64>("Div", D, (&[3], &[4, 8, 8]), (&[], &[0]), (&[3], &[0; 3]), reason);
}

#[test]
fn div_float_and_double() {
    let d: &[usize] = &[2, 3];
    let lhs = [1000.0, 1.0, 6.0, 0.0, -10.0, -1.0];
    let rhs = [1000.0, 2.0, 3.0, 1.0, -1.0, 4.0];
    let out = [1.0, 0.5, 2.0, 0.0, 10.0, -0.25];
    run2::<f32, f32, f32>("Div", D, (d, &f32s(&lhs)), (d, &f32s(&rhs)), (d, &f32s(&out)));
    run2::<f64, f64, f64>("Div", D, (d, &lhs), (d, &rhs), (d, &out));
}

// Pow.

#[test]
fn pow_float_and_double_at_opsets_7_12_and_15() {
    let d: &[usize] = &[2, 2];
    for opset in [D, 12, 15] {
        run2::<f32, f32, f32>(
            "Pow",
            opset,
            (d, &[2.0, 2.0, 2.0f32.sqrt(), 1.0]),
            (d, &[0.0, 8.0, 2.0, 9.0]),
            (d, &[1.0, 256.0, 2.0, 1.0]),
        );
    }
    for opset in [D, 12] {
        run2::<f64, f64, f64>(
            "Pow",
            opset,
            (d, &[2.0, 2.0, 2.0f64.sqrt(), 1.0]),
            (d, &[0.0, 8.0, 2.0, 9.0]),
            (d, &[1.0, 256.0, 2.0, 1.0]),
        );
    }
}

#[test]
fn pow_broadcast_scalars() {
    for opset in [D, 12] {
        run2::<f32, f32, f32>(
            "Pow",
            opset,
            (&[], &[2.0]),
            (&[3], &[1.0, 2.0, 3.0]),
            (&[3], &[2.0, 4.0, 8.0]),
        );
        run2::<f32, f32, f32>(
            "Pow",
            opset,
            (&[3], &[1.0, 2.0, 3.0]),
            (&[], &[2.0]),
            (&[3], &[1.0, 4.0, 9.0]),
        );
    }
    run2::<f32, i32, f32>(
        "Pow",
        12,
        (&[3], &[1.0, 2.0, 3.0]),
        (&[], &[3]),
        (&[3], &[1.0, 8.0, 27.0]),
    );
}

#[test]
fn pow_of_mixed_types() {
    let d: &[usize] = &[3];
    run2::<f32, i64, f32>(
        "Pow",
        12,
        (d, &[1.0, 2.0, 3.0]),
        (d, &[4, 5, 6]),
        (d, &[1.0, 32.0, 729.0]),
    );
    run2::<i64, f32, i64>("Pow", 12, (d, &[1, 2, 3]), (d, &[4.0, 5.0, 6.0]), (d, &[1, 32, 729]));
    run2::<f32, i32, f32>(
        "Pow",
        12,
        (d, &[1.0, 2.0, 3.0]),
        (d, &[4, 5, 6]),
        (d, &[1.0, 32.0, 729.0]),
    );
    run2::<i32, f32, i32>("Pow", 12, (d, &[1, 2, 3]), (d, &[4.0, 5.0, 6.0]), (d, &[1, 32, 729]));
    run2::<i64, f64, i64>("Pow", 12, (d, &[1, 2, 3]), (d, &[4.0, 5.0, 6.0]), (d, &[1, 32, 729]));
    run2::<f64, i64, f64>(
        "Pow",
        12,
        (d, &[1.0, 2.0, 3.0]),
        (d, &[4, 5, 6]),
        (d, &[1.0, 32.0, 729.0]),
    );
}

/// Runs variadic `op` at `opset` in float and in double on `inputs`, against `out`.
fn run_n_float_and_double(
    op: &'static str,
    opset: i64,
    inputs: &[Operand<'_, f64>],
    out: Operand<'_, f64>,
) {
    let floats: Vec<Vec<f32>> = inputs.iter().map(|(_, v)| f32s(v)).collect();
    let float_inputs: Vec<Operand<'_, f32>> =
        inputs.iter().zip(&floats).map(|((d, _), v)| (*d, v.as_slice())).collect();
    run_n::<f32>(op, opset, &float_inputs, (out.0, &f32s(out.1)));
    run_n::<f64>(op, opset, inputs, out);
}

// Sum.

#[test]
fn sum_6() {
    let d: &[usize] = &[3, 3];
    run_n_float_and_double(
        "Sum",
        V6,
        &[
            (d, &[1.0, 0.0, 1.0, -1.0, 1.1, -100.0, -5.4, 0.01, -10000.0]),
            (d, &[1.0, 0.0, 2.0, -2.0, 2.2, 64.0, -1.0, 0.02, 0.25]),
            (d, &[1.0, 0.0, 3.0, -3.0, 3.3, 64.0, 5.4, 0.03, 10000.0]),
        ],
        (d, &[3.0, 0.0, 6.0, -6.0, 6.6, 28.0, -1.0, 0.06, 0.25]),
    );
}

#[test]
fn sum_8_test1() {
    let out: Vec<f64> = (0..27)
        .map(|i| f64::from(100 * (1 + i / 9) + 10 * (1 + (i / 3) % 3) + 1 + i % 3))
        .collect();
    run_n_float_and_double(
        "Sum",
        8,
        &[
            (&[3], &[1.0, 2.0, 3.0]),
            (&[3, 1], &[10.0, 20.0, 30.0]),
            (&[3, 1, 1], &[100.0, 200.0, 300.0]),
        ],
        (&[3, 3, 3], &out),
    );
}

#[test]
fn sum_8_test2() {
    run_n_float_and_double(
        "Sum",
        8,
        &[
            (&[3, 3], &[1.0, 0.0, 1.0, -1.0, 1.1, -100.0, -5.4, 0.01, -74.0]),
            (&[3], &[1.0, 0.0, 2.0]),
            (&[3, 1], &[-3.0, 3.3, 64.0]),
        ],
        (&[3, 3], &[-1.0, -3.0, 0.0, 3.3, 4.4, -94.7, 59.6, 64.01, -8.0]),
    );
}

#[test]
fn sum_multiple_inputs_no_broadcasting() {
    let d: &[usize] = &[3, 3, 3];
    let ones = [1.0; 27];
    for count in (2..=10).chain([15, 16]) {
        let inputs: Vec<Operand<'_, f64>> = (0..count).map(|_| (d, &ones[..])).collect();
        let out = [count as f64; 27];
        run_n_float_and_double("Sum", 8, &inputs, (d, &out));
    }
}

// Min and Max.

const MIN_MAX_6_INPUTS: [[f64; 9]; 3] = [
    [1.0, 0.0, 1.0, -1.0, 1.1, -100.0, -5.4, 0.01, -10000.0],
    [1.0, 0.0, 2.0, -2.0, 2.2, 64.0, -1.0, 0.02, 0.1],
    [1.0, 0.0, 3.0, -3.0, 3.3, 64.0, 5.4, 0.03, 10000.0],
];

#[test]
fn min_6_and_8_and_max_6() {
    let d: &[usize] = &[3, 3];
    let [a, b, c] = MIN_MAX_6_INPUTS.map(|v| f32s(&v));
    let inputs: [Operand<'_, f32>; 3] = [(d, &a), (d, &b), (d, &c)];
    let min = f32s(&[1.0, 0.0, 1.0, -3.0, 1.1, -100.0, -5.4, 0.01, -10000.0]);
    let max = f32s(&[1.0, 0.0, 3.0, -1.0, 3.3, 64.0, 5.4, 0.03, 10000.0]);
    run_n::<f32>("Min", V6, &inputs, (d, &min));
    run_n::<f32>("Min", 8, &inputs, (d, &min));
    run_n::<f32>("Max", V6, &inputs, (d, &max));
}

const ROW: [f64; 3] = [1.0, 2.0, 3.0];

#[test]
fn min_12_float_and_double_broadcast() {
    let m = [10.0, 20.0, 30.0, 40.0, 50.0, 60.0, -70.0, -80.0, -90.0];
    let out = [-1.0, -1.0, -1.0, 1.0, 2.0, 3.0, -70.0, -80.0, -90.0];
    run_n_float_and_double(
        "Min",
        12,
        &[(&[1, 3], &ROW), (&[3, 3], &m), (&[3, 1], &[-1.0, 20.0, 300.0])],
        (&[3, 3], &out),
    );
    let out2 = [-1.0, -1.0, -1.0, 20.0, 20.0, 20.0, -70.0, -80.0, -90.0];
    run_n_float_and_double(
        "Min",
        12,
        &[(&[3, 3], &m), (&[3, 1], &[-1.0, 20.0, 300.0])],
        (&[3, 3], &out2),
    );
}

#[test]
fn max_8_and_12_float_and_double_broadcast() {
    let m = [10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0];
    let out = [10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 300.0, 300.0, 300.0];
    for opset in [8, 12] {
        run_n_float_and_double(
            "Max",
            opset,
            &[(&[1, 3], &ROW), (&[3, 3], &m), (&[3, 1], &[-1.0, -2.0, 300.0])],
            (&[3, 3], &out),
        );
    }
    run_n_float_and_double("Max", 8, &[(&[1, 3], &ROW), (&[3, 3], &m)], (&[3, 3], &m));
}

const NAN: f64 = f64::NAN;

#[test]
fn min_and_max_12_propagate_nan() {
    let x = [NAN, NAN, NAN, -0.5, 0.0, -2.0, 0.5, 0.0, 2.0];
    let col: &[f64] = &[0.0, -1.0, 1.0];
    let min = [NAN, NAN, NAN, -1.0, -1.0, -2.0, 0.5, 0.0, 1.0];
    let max = [NAN, NAN, NAN, -0.5, 0.0, -1.0, 1.0, 1.0, 2.0];
    run_n_float_and_double("Min", 12, &[(&[3, 3], &x), (&[3, 1], col)], (&[3, 3], &min));
    run_n_float_and_double("Max", 12, &[(&[3, 3], &x), (&[3, 1], col)], (&[3, 3], &max));
    let y: &[f64] = &[NAN, -0.5, 0.5];
    run_n_float_and_double(
        "Min",
        12,
        &[(&[3, 1], y), (&[1], &[0.25])],
        (&[3, 1], &[NAN, -0.5, 0.25]),
    );
    run_n_float_and_double(
        "Max",
        12,
        &[(&[3, 1], y), (&[1], &[0.25])],
        (&[3, 1], &[NAN, 0.25, 0.5]),
    );
    let z: &[f64] = &[0.25, -0.25, -0.5, 0.5];
    run_n_float_and_double("Min", 12, &[(&[2, 2], z), (&[1], &[NAN])], (&[2, 2], &[NAN; 4]));
    run_n_float_and_double("Max", 12, &[(&[2, 2], z), (&[1], &[NAN])], (&[2, 2], &[NAN; 4]));
}

/// Min and Max at opset 12 on an integer type, with the inputs of the original's `Min_12_Int32`, `Min_12_UInt32` and
/// their Max counterparts.
macro_rules! min_max_integers {
    ($ty:ty, signed) => {{
        let m: [$ty; 9] = [10, 20, 30, 40, 50, 60, 0, 5, 9];
        let row: [$ty; 3] = [1, 2, 3];
        let col: [$ty; 3] = [0, 20, 100];
        let ins: [Operand<'_, $ty>; 3] = [(&[1, 3], &row), (&[3, 3], &m), (&[3, 1], &col)];
        run_n::<$ty>("Min", 12, &ins, (&[3, 3], &[0, 0, 0, 1, 2, 3, 0, 2, 3]));
        run_n::<$ty>("Max", 12, &ins, (&[3, 3], &[10, 20, 30, 40, 50, 60, 100, 100, 100]));
        let neg: [$ty; 3] = [-1, -128, 127];
        let ins2: [Operand<'_, $ty>; 2] = [(&[3], &neg), (&[], &[0])];
        run_n::<$ty>("Min", 13, &ins2, (&[3], &[-1, -128, 0]));
        run_n::<$ty>("Max", 13, &ins2, (&[3], &[0, 0, 127]));
    }};
    ($ty:ty, unsigned) => {{
        let row: [$ty; 3] = [1, 20, 30];
        let m: [$ty; 9] = [10, 20, 30, 40, 50, 60, 70, 80, 90];
        let col: [$ty; 3] = [1, 20, 30];
        let ins: [Operand<'_, $ty>; 3] = [(&[1, 3], &row), (&[3, 3], &m), (&[3, 1], &col)];
        run_n::<$ty>("Min", 12, &ins, (&[3, 3], &[1, 1, 1, 1, 20, 20, 1, 20, 30]));
        run_n::<$ty>("Max", 12, &ins, (&[3, 3], &[10, 20, 30, 40, 50, 60, 70, 80, 90]));
    }};
}

#[test]
fn min_and_max_12_integers() {
    min_max_integers!(i8, signed);
    min_max_integers!(i32, signed);
    min_max_integers!(i64, signed);
    min_max_integers!(u8, unsigned);
    min_max_integers!(u32, unsigned);
    min_max_integers!(u64, unsigned);
}

#[test]
fn min_6_refuses_inputs_of_different_shapes() {
    let mut test = OpTester::with_opset("Min", V6);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_input::<f32>(&[1], &[0.0]);
    test.add_output::<f32>(&[3], &[0.0; 3]);
    test.run_expect_failure("All inputs must have the same shape");
}

// Mean.

#[test]
fn mean_6() {
    let d: &[usize] = &[3, 3];
    let a = f32s(&[1.0, 0.0, 1.0, -1.0, 1.1, -100.0, -5.0, 0.01, -10.0]);
    let b = f32s(&[1.0, 0.0, 2.0, -2.0, 2.2, 65.0, -1.0, 0.02, -1.0]);
    let c = f32s(&[1.0, 0.0, 3.0, -3.0, 3.3, 65.0, -3.0, 0.03, -1.0]);
    let out = f32s(&[1.0, 0.0, 2.0, -2.0, 2.2, 10.0, -3.0, 0.02, -4.0]);
    run_n::<f32>("Mean", V6, &[(d, &a), (d, &b), (d, &c)], (d, &out));
}

#[test]
fn mean_8() {
    let m = [10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0];
    let out = [12.0, 22.0, 32.0, 43.0, 53.0, 63.0, 74.0, 84.0, 94.0].map(|v: f32| v / 3.0);
    run_n::<f32>(
        "Mean",
        8,
        &[(&[1], &[1.0]), (&[3, 1], &[1.0, 2.0, 3.0]), (&[3, 3], &m)],
        (&[3, 3], &out),
    );
}

// Not is in math/unary; And, Or, Xor.

#[test]
fn and_or_xor() {
    let d: &[usize] = &[4];
    let a = [false, true, false, true];
    let b = [false, false, true, true];
    run2::<bool, bool, bool>("And", D, (d, &a), (d, &b), (d, &[false, false, false, true]));
    run2::<bool, bool, bool>("Or", D, (d, &a), (d, &b), (d, &[false, true, true, true]));
    run2::<bool, bool, bool>("Xor", D, (d, &a), (d, &b), (d, &[false, true, true, false]));
    run2::<bool, bool, bool>("Xor", D, (&[1], &[true]), (&[1], &[false]), (&[1], &[true]));
}

#[test]
fn xor_bcast3v2d() {
    let a: Vec<bool> = (0..24).map(|i| i % 2 == 1).collect();
    let b: Vec<bool> = (0..12).map(|i| i % 4 >= 2).collect();
    let out: Vec<bool> = (0..24).map(|i| (i % 2 == 1) != (i % 4 >= 2)).collect();
    run2::<bool, bool, bool>("Xor", D, (&[2, 3, 4], &a), (&[3, 4], &b), (&[2, 3, 4], &out));
}

// Less, LessOrEqual, Greater, GreaterOrEqual, Equal.

#[test]
fn less_float() {
    let d: &[usize] = &[4];
    let (a, b) = ([1.0f32, 0.0, -1.0, -1.0], [1.0f32, 1.0, 2.0, -1.0]);
    run2::<f32, f32, bool>("Less", D, (d, &a), (d, &b), (d, &[false, true, true, false]));
    run2::<f32, f32, bool>("LessOrEqual", 12, (d, &a), (d, &b), (d, &[true, true, true, true]));
    run2::<f32, f32, bool>(
        "Less",
        D,
        (&[1], &[1.0]),
        (d, &[1.0, 1.5, 2.0, -1.0]),
        (d, &[false, true, true, false]),
    );
    run2::<f32, f32, bool>(
        "Less",
        D,
        (d, &[1.0, 0.5, 2.0, -1.0]),
        (&[1], &[1.0]),
        (d, &[false, true, false, true]),
    );
}

/// The comparison `op` of `a` and `b`, as the operator gives it.
fn compare<T: PartialOrd>(op: &str, a: T, b: T) -> bool {
    match op {
        "Less" => a < b,
        "LessOrEqual" => a <= b,
        "Greater" => a > b,
        "GreaterOrEqual" => a >= b,
        "Equal" => a == b,
        other => panic!("{other} is not a comparison"),
    }
}

const COMPARISONS: [&str; 5] = ["Less", "LessOrEqual", "Greater", "GreaterOrEqual", "Equal"];

/// The original's `<Op>_broadcastAB`, `_broadcastBA` and `_multidirectional_broadcastAB` and `BA` cases of every
/// comparison, over 32-bit integers at the opset each test names.
#[test]
fn comparisons_broadcast() {
    let m: [i32; 8] = [10, 11, 12, 13, 14, 15, 16, 17];
    let v: [i32; 2] = [15, 7];
    let col: [i32; 4] = [10, 11, 12, 13];
    for op in COMPARISONS {
        let opset = if op.ends_with("OrEqual") { 12 } else { 9 };
        let ab: Vec<bool> = (0..8).map(|i| compare(op, m[i], v[i % 2])).collect();
        let ba: Vec<bool> = (0..8).map(|i| compare(op, v[i % 2], m[i])).collect();
        run2::<i32, i32, bool>(op, opset, (&[4, 2], &m), (&[2], &v), (&[4, 2], &ab));
        run2::<i32, i32, bool>(op, opset, (&[2], &v), (&[4, 2], &m), (&[4, 2], &ba));
        let mab: Vec<bool> = (0..8).map(|i| compare(op, col[i / 2], v[i % 2])).collect();
        let mba: Vec<bool> = (0..8).map(|i| compare(op, v[i % 2], col[i / 2])).collect();
        run2::<i32, i32, bool>(op, opset, (&[4, 1], &col), (&[2], &v), (&[4, 2], &mab));
        run2::<i32, i32, bool>(op, opset, (&[2], &v), (&[4, 1], &col), (&[4, 2], &mba));
    }
    // Less_broadcastAB as the original writes it.
    let ab = [true, false, true, false, true, false, false, false];
    run2::<i32, i32, bool>("Less", 9, (&[4, 2], &m), (&[2], &v), (&[4, 2], &ab));
}

/// The first opset at which comparison `op` takes every numeric type.
fn first_opset_of_every_type(op: &str) -> i64 {
    match op {
        "LessOrEqual" | "GreaterOrEqual" => 12,
        "Equal" => 11,
        _ => 9,
    }
}

/// The original's `<Op>_<type>_Scalar1` cases: an input of four elements against a scalar of shape `[1]`.
macro_rules! scalar1 {
    ($ty:ty, $values:expr, $scalar:expr) => {{
        let a: [$ty; 4] = $values;
        let b: [$ty; 1] = [$scalar];
        for op in COMPARISONS {
            let opset = first_opset_of_every_type(op);
            let out: Vec<bool> = a.iter().map(|&x| compare(op, x, b[0])).collect();
            run2::<$ty, $ty, bool>(op, opset, (&[4], &a), (&[1], &b), (&[4], &out));
            run2::<$ty, $ty, bool>(op, L, (&[4], &a), (&[1], &b), (&[4], &out));
        }
    }};
}

#[test]
fn comparisons_of_each_type_against_a_scalar() {
    scalar1!(i8, [1, 0, 2, -1], 1);
    scalar1!(i16, [1, 0, 2, -1], 1);
    scalar1!(i32, [1, 0, 2, -1], 1);
    scalar1!(i64, [1, 0, 2, -1], 1);
    scalar1!(u8, [1, 0, 2, 3], 2);
    scalar1!(u16, [1, 0, 2, 3], 2);
    scalar1!(u32, [1, 0, 2, 3], 2);
    scalar1!(u64, [1, 0, 2, 3], 2);
    scalar1!(f32, [1.0, 0.0, 2.0, -1.0], 1.0);
    scalar1!(f64, [1.0, 0.0, 2.0, -1.0], 1.0);
}

#[test]
fn greater_7_and_comparisons_of_nan() {
    let d: &[usize] = &[4];
    let (a, b) = ([1.0f32, 0.0, -1.0, -1.0], [1.0f32, 1.0, 2.0, -1.0]);
    run2::<f32, f32, bool>("Greater", 7, (d, &a), (d, &b), (d, &[false, false, false, false]));
    let n = f32::NAN;
    for op in COMPARISONS {
        run2::<f32, f32, bool>(
            op,
            L,
            (&[2], &[n, 1.0]),
            (&[2], &[1.0, n]),
            (&[2], &[false, false]),
        );
    }
}

#[test]
fn equal_bool() {
    let d: &[usize] = &[4];
    let a = [false, true, false, true];
    let b = [false, false, true, true];
    // Equal_bool and Equal_11_bool (Equal_19_bool runs on another provider only).
    run2::<bool, bool, bool>("Equal", D, (d, &a), (d, &b), (d, &[true, false, false, true]));
    run2::<bool, bool, bool>("Equal", 11, (d, &a), (d, &[true; 4]), (d, &a));
    // Equal_bool_scalar0 and Equal_bool_scalar1.
    let out = [true, true, false, false];
    run2::<bool, bool, bool>("Equal", D, (&[1], &[false]), (d, &b), (d, &out));
    run2::<bool, bool, bool>("Equal", D, (d, &b), (&[1], &[false]), (d, &out));
    // Equal_multidirectional_broadcastAB_bool.
    let col = [true, false, false, false];
    let out = [true, true, false, false, false, false, false, false];
    run2::<bool, bool, bool>("Equal", D, (&[4, 1], &col), (&[2], &[true; 2]), (&[4, 2], &out));
}

// Mod.

#[test]
fn fmod_float_and_double_mixed_sign() {
    let x = [-4.3, 7.2, 5.0, 4.3, -7.2, 8.0];
    let y = [2.1, -3.4, 8.0, -2.1, 3.4, 5.0];
    let z = [-0.1, 0.4, 5.0, 0.1, -0.4, 3.0];
    let d: &[usize] = &[6];
    let mut test = OpTester::with_opset("Mod", 10);
    test.add_attribute_int("fmod", 1);
    test.add_input::<f32>(d, &f32s(&x))
        .add_input::<f32>(d, &f32s(&y))
        .add_output::<f32>(d, &f32s(&z));
    test.run();
    let mut test = OpTester::with_opset("Mod", 10);
    test.add_attribute_int("fmod", 1);
    test.add_input::<f64>(d, &x).add_input::<f64>(d, &y).add_output::<f64>(d, &z);
    test.run();
}

/// Mod of `x` by `y` on an integer type, with and without `fmod`, against the original's outputs.
macro_rules! mod_case {
    ($ty:ty, $x:expr, $y:expr, $mod:expr, $fmod:expr) => {{
        let (x, y): ([$ty; 6], [$ty; 6]) = ($x, $y);
        let (m, f): ([$ty; 6], [$ty; 6]) = ($mod, $fmod);
        for (attr, out) in [(0, m), (1, f)] {
            let mut test = OpTester::with_opset("Mod", 10);
            test.add_attribute_int("fmod", attr);
            test.add_input::<$ty>(&[6], &x)
                .add_input::<$ty>(&[6], &y)
                .add_output::<$ty>(&[6], &out);
            test.run();
        }
    }};
}

#[test]
fn mod_integers() {
    macro_rules! signed {
        ($ty:ty) => {
            mod_case!(
                $ty,
                [-4, 7, 5, 4, -7, 8],
                [2, -3, 8, -2, 3, 5],
                [0, -2, 5, 0, 2, 3],
                [0, 1, 5, 0, -1, 3]
            )
        };
    }
    macro_rules! unsigned {
        ($ty:ty) => {
            mod_case!(
                $ty,
                [4, 7, 5, 4, 7, 8],
                [2, 3, 8, 2, 3, 5],
                [0, 1, 5, 0, 1, 3],
                [0, 1, 5, 0, 1, 3]
            )
        };
    }
    signed!(i8);
    signed!(i16);
    signed!(i32);
    signed!(i64);
    unsigned!(u8);
    unsigned!(u16);
    unsigned!(u32);
    unsigned!(u64);
}

#[test]
fn mod_int32_bcast() {
    let x: Vec<i32> = (0..30).collect();
    let z: Vec<i32> = (0..30).map(|v| v % 7).collect();
    run2::<i32, i32, i32>("Mod", 10, (&[3, 2, 5], &x), (&[1], &[7]), (&[3, 2, 5], &z));
}

#[test]
fn mod_integers_by_zero() {
    let reason = "Integer modulo by zero";
    fail2::<i8, i8, i8>("Mod", 10, (&[3], &[4, 8, 8]), (&[3], &[1, 0, 2]), (&[3], &[0; 3]), reason);
    fail2::<i32, i32, i32>(
        "Mod",
        10,
        (&[3], &[4, 8, 8]),
        (&[3], &[1, 0, 2]),
        (&[3], &[0; 3]),
        reason,
    );
    fail2::<i64, i64, i64>("Mod", 10, (&[3], &[4, 8, 8]), (&[], &[0]), (&[3], &[0; 3]), reason);
}

#[test]
fn mod_int32_by_zero_constant_initializer() {
    fail_by_constant_initializer("Mod", 10, "Integer modulo by zero");
}

#[test]
fn mod_of_floats_needs_fmod() {
    fail2::<f32, f32, f32>(
        "Mod",
        13,
        (&[1], &[1.0]),
        (&[1], &[2.0]),
        (&[1], &[1.0]),
        "fmod attribute must be true for floating point types",
    );
}

// BitShift.

/// Runs BitShift in `direction` on `x` and `y` of one unsigned type against `z`.
fn shift<T: Element>(direction: &str, x: Operand<'_, T>, y: Operand<'_, T>, z: Operand<'_, T>) {
    let mut test = OpTester::with_opset("BitShift", 11);
    test.add_attribute_string("direction", direction);
    test.add_input::<T>(x.0, x.1).add_input::<T>(y.0, y.1).add_output::<T>(z.0, z.1);
    test.run();
}

#[test]
fn bit_shift() {
    shift::<u32>("LEFT", (&[3], &[16, 4, 1]), (&[3], &[1, 2, 3]), (&[3], &[32, 16, 8]));
    shift::<u32>("RIGHT", (&[3], &[16, 4, 1]), (&[3], &[1, 2, 3]), (&[3], &[8, 1, 0]));
    shift::<u32>("LEFT", (&[1], &[16]), (&[3], &[1, 2, 3]), (&[3], &[32, 64, 128]));
    shift::<u32>("LEFT", (&[3], &[16, 4, 1]), (&[1], &[1]), (&[3], &[32, 8, 2]));
    shift::<u32>("RIGHT", (&[1], &[16]), (&[3], &[1, 2, 3]), (&[3], &[8, 4, 2]));
    shift::<u32>("RIGHT", (&[3], &[16, 4, 1]), (&[1], &[1]), (&[3], &[8, 2, 0]));
    shift::<u64>(
        "LEFT",
        (&[3, 2], &[1, 2, 3, 4, 5, 6]),
        (&[2], &[1, 2]),
        (&[3, 2], &[2, 8, 6, 16, 10, 24]),
    );
    shift::<u64>(
        "RIGHT",
        (&[2], &[64, 32]),
        (&[3, 2], &[1, 2, 3, 4, 5, 6]),
        (&[3, 2], &[32, 8, 8, 2, 2, 0]),
    );
    shift::<u8>(
        "LEFT",
        (&[3, 2], &[1, 2, 3, 4, 5, 6]),
        (&[2], &[1, 2]),
        (&[3, 2], &[2, 8, 6, 16, 10, 24]),
    );
    shift::<u8>(
        "RIGHT",
        (&[2], &[64, 32]),
        (&[3, 2], &[1, 2, 3, 4, 5, 6]),
        (&[3, 2], &[32, 8, 8, 2, 2, 0]),
    );
}

#[test]
fn bit_shift_by_the_bit_width_or_more_gives_zero() {
    let x: [u64; 4] = [1000, 255, 1, 42];
    shift::<u64>("RIGHT", (&[4], &x), (&[4], &[64; 4]), (&[4], &[0; 4]));
    shift::<u64>("LEFT", (&[4], &x), (&[4], &[64; 4]), (&[4], &[0; 4]));
    shift::<u32>("RIGHT", (&[3], &[16, 4, 1]), (&[3], &[32; 3]), (&[3], &[0; 3]));
    shift::<u64>("RIGHT", (&[2], &[1000, 42]), (&[2], &[65, 128]), (&[2], &[0; 2]));
    shift::<u64>("RIGHT", (&[1], &[1000]), (&[3], &[64, 65, 128]), (&[3], &[0; 3]));
    shift::<u64>("LEFT", (&[3], &[1000, 255, 42]), (&[1], &[64]), (&[3], &[0; 3]));
}

#[test]
fn bit_shift_refuses_another_direction() {
    let mut test = OpTester::with_opset("BitShift", 11);
    test.add_attribute_string("direction", "UP");
    test.add_input::<u8>(&[1], &[1]).add_input::<u8>(&[1], &[1]).add_output::<u8>(&[1], &[2]);
    test.run_expect_failure("Invalid direction value of 'UP'");
}

// BitwiseAnd, BitwiseOr, BitwiseXor.

/// The original's bitwise cases of one type: the same values and their broadcast in both directions.
macro_rules! bitwise {
    ($ty:ty, $a:expr, $b:expr) => {{
        let (a, b): ([$ty; 3], [$ty; 3]) = ($a, $b);
        for (op, f) in [
            ("BitwiseAnd", (|x: $ty, y: $ty| x & y) as fn($ty, $ty) -> $ty),
            ("BitwiseOr", |x, y| x | y),
            ("BitwiseXor", |x, y| x ^ y),
        ] {
            let same: Vec<$ty> = a.iter().zip(&b).map(|(&x, &y)| f(x, y)).collect();
            run2::<$ty, $ty, $ty>(op, 18, (&[3], &a), (&[3], &b), (&[3], &same));
            let ab: Vec<$ty> = (0..6).map(|i| f(a[i / 2], b[i % 2])).collect();
            run2::<$ty, $ty, $ty>(op, 18, (&[3, 1], &a), (&[2], &b[..2]), (&[3, 2], &ab));
        }
    }};
}

#[test]
fn bitwise_and_or_xor() {
    bitwise!(i8, [-1, -2, 3], [1, 0, 3]);
    bitwise!(i16, [-1, -2, 3], [1, 0, 3]);
    bitwise!(i32, [-1, -2, 3], [1, 0, 3]);
    bitwise!(i64, [-1, -2, 3], [1, 0, 3]);
    bitwise!(u8, [255, 254, 3], [1, 0, 3]);
    bitwise!(u16, [65535, 65534, 3], [1, 0, 3]);
    bitwise!(u32, [u32::MAX, 254, 3], [1, 0, 3]);
    bitwise!(u64, [u64::MAX, 254, 3], [1, 0, 3]);
    run2::<i32, i32, i32>(
        "BitwiseAnd",
        18,
        (&[3], &[-1, -2, 3]),
        (&[3], &[1, 0, 3]),
        (&[3], &[1, 0, 3]),
    );
}

// Where, from the original's tensor tests.

/// The opset of every Where test of the original (`kOpVersion`).
const WHERE_OPSET: i64 = 9;

/// The original's `WhereBroadcastTest` cases of one type, with the values `x` and `y` of their two inputs.
macro_rules! where_broadcast {
    ($ty:ty, $x:expr, $y:expr) => {{
        let (x, y): ([$ty; 3], [$ty; 3]) = ($x, $y);
        let cond = [true, false, true];
        let first: Vec<$ty> =
            (0..27).map(|i| if cond[i % 3] { x[(i / 3) % 3] } else { y[i / 9] }).collect();
        let mut test = OpTester::with_opset("Where", WHERE_OPSET);
        test.add_input::<bool>(&[1, 1, 3], &cond).add_input::<$ty>(&[1, 3, 1], &x);
        test.add_input::<$ty>(&[3, 1, 1], &y).add_output::<$ty>(&[3, 3, 3], &first);
        test.run();
        let second: Vec<$ty> =
            (0..27).map(|i| if cond[i / 9] { x[i % 3] } else { y[(i / 3) % 3] }).collect();
        let mut test = OpTester::with_opset("Where", WHERE_OPSET);
        test.add_input::<bool>(&[3, 1, 1], &cond).add_input::<$ty>(&[1, 1, 3], &x);
        test.add_input::<$ty>(&[1, 3, 1], &y).add_output::<$ty>(&[3, 3, 3], &second);
        test.run();
    }};
}

#[test]
fn where_broadcast() {
    where_broadcast!(f32, [1.0, 2.0, 3.0], [-1.0, -2.0, -3.0]);
    where_broadcast!(f64, [1.0, 2.0, 3.0], [-1.0, -2.0, -3.0]);
    where_broadcast!(i32, [1, 2, 3], [-1, -2, -3]);
    where_broadcast!(i64, [1, 2, 3], [-1, -2, -3]);
    where_broadcast!(u8, [1, 2, 3], [11, 12, 13]);
}

#[test]
fn where_basic_and_with_zero_and_scalar() {
    let mut test = OpTester::with_opset("Where", WHERE_OPSET);
    test.add_input::<bool>(&[4], &[true, false, true, false]);
    test.add_input::<i64>(&[4], &[10, 20, 30, 40]).add_input::<i64>(&[4], &[1, 2, 3, 4]);
    test.add_output::<i64>(&[4], &[10, 2, 30, 4]);
    test.run();
    let mut test = OpTester::with_opset("Where", WHERE_OPSET);
    test.add_input::<bool>(&[3], &[true, false, true]);
    test.add_input::<i64>(&[1, 3], &[1, 2, 3]).add_input::<i64>(&[0, 1], &[]);
    test.add_output::<i64>(&[0, 3], &[]);
    test.run();
    let mut test = OpTester::with_opset("Where", WHERE_OPSET);
    test.add_input::<bool>(&[3], &[true, false, true]);
    test.add_input::<i64>(&[1, 3], &[1, 2, 3]).add_input::<i64>(&[], &[1]);
    test.add_output::<i64>(&[1, 3], &[1, 1, 3]);
    test.run();
    let mut test = OpTester::with_opset("Where", WHERE_OPSET);
    test.add_input::<bool>(&[1, 4], &[true, false, true, false]);
    test.add_input::<i64>(&[2, 4], &[10, 20, 30, 40, 50, 60, 70, 80]);
    test.add_input::<i64>(&[2, 4], &[1, 2, 3, 4, 5, 6, 7, 8]);
    test.add_output::<i64>(&[2, 4], &[10, 2, 30, 4, 50, 6, 70, 8]);
    test.run();
}

// PRelu, from the original's activation tests.

fn prelu(x: f32, slope: f32) -> f32 {
    if x < 0.0 { slope * x } else { x }
}

/// Runs PRelu on `x` and `slope`, the slope a weight of the graph when `slope_is_initializer` holds, against `y`.
fn run_prelu(x: Operand<'_, f32>, slope: Operand<'_, f32>, y: &[f32], slope_is_initializer: bool) {
    let mut test = OpTester::with_opset("PRelu", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(x.0, x.1);
    test.add_input_initializer::<f32>(slope.0, slope.1, slope_is_initializer);
    test.add_output::<f32>(x.0, y);
    test.run();
}

#[test]
fn prelu_single_slope() {
    let x = [1.0, 2.0, -4.0, 3.0, 0.0, 5.0, -9.0, 8.0];
    let y: Vec<f32> = x.iter().map(|&a| prelu(a, 1.5)).collect();
    for slope_is_initializer in [true, false] {
        run_prelu((&[2, 2, 2], &x), (&[], &[1.5]), &y, slope_is_initializer);
    }
}

#[test]
fn prelu_same_shape_and_channels() {
    let (x, s) = ([1.0, -4.0, 0.0, -9.0], [1.0, -2.0, 3.0, -4.0]);
    let y: Vec<f32> = x.iter().zip(&s).map(|(&a, &b)| prelu(a, b)).collect();
    run2::<f32, f32, f32>("PRelu", D, (&[2, 2], &x), (&[2, 2], &s), (&[2, 2], &y));
    let x = [1.0, 2.0, -4.0, 3.0, 0.0, 5.0, -9.0, 8.0];
    let s = [1.0, -2.0];
    let y: Vec<f32> = x.iter().enumerate().map(|(i, &a)| prelu(a, s[i / 2 % 2])).collect();
    run2::<f32, f32, f32>("PRelu", D, (&[2, 2, 2], &x), (&[2, 1], &s), (&[2, 2, 2], &y));
}

// The original's PRelu_MultiChannel4D, its values drawn from seed 2345 as its Linux build draws them (on macOS the
// original's C++ library draws others from the same seed).
#[test]
fn prelu_multi_channel_4d() {
    let mut random = RandomValueGenerator::new(2345);
    for (slope_is_initializer, n, c, h, w) in
        [(true, 5, 4, 3, 2), (false, 5, 4, 3, 2), (true, 3, 1, 1, 1), (false, 3, 1, 1, 1)]
    {
        let len = n * c * h * w;
        let x = random.uniform(len, -16.0, 16.0);
        let s = random.uniform(c, -1.0, 1.0);
        let y: Vec<f32> = (0..len).map(|i| prelu(x[i], s[i / (h * w) % c])).collect();
        run_prelu((&[n, c, h, w], &x), (&[c, 1, 1], &s), &y, slope_is_initializer);
    }
}

#[test]
fn prelu_infinities_and_nan() {
    let (inf, nan) = (f32::INFINITY, f32::NAN);
    let d: &[usize] = &[6];
    run2::<f32, f32, f32>(
        "PRelu",
        D,
        (d, &[inf, -inf, inf, -inf, 5e30, -2.5]),
        (d, &[0.25, 0.5, 0.0, 0.25, 0.25, 0.25]),
        (d, &[inf, -inf, inf, -inf, 5e30, -0.625]),
    );
    run2::<f32, f32, f32>(
        "PRelu",
        D,
        (&[4], &[inf, -inf, 1.0, -1.0]),
        (&[1], &[0.5]),
        (&[4], &[inf, -inf, 1.0, -0.5]),
    );
    run2::<f32, f32, f32>(
        "PRelu",
        D,
        (&[3], &[nan, nan, 1.0]),
        (&[3], &[0.5; 3]),
        (&[3], &[nan, nan, 1.0]),
    );
    run2::<f32, f32, f32>(
        "PRelu",
        D,
        (&[3], &[-inf, -inf, 1.0]),
        (&[3], &[0.0, 0.5, 0.0]),
        (&[3], &[nan, -inf, 1.0]),
    );
}

// The original's Pow_float_sqrt runs a model on another provider; here the same values on the CPU.
#[test]
fn pow_float_sqrt() {
    run2::<f32, f32, f32>("Pow", L, (&[1], &[576.0]), (&[1], &[0.5]), (&[1], &[24.0]));
}

// Every kernel of the family in import/runtime-ops.tsv, each version range at its first and last opset (7 at least,
// the first the executor loads) and each element type.

/// A version range: closed, or open at its end.
type Range = (i64, Option<i64>);

const FIRST_OPSET: i64 = 7;

const F32: &[DataType] = &[DataType::F32];
const FLOATS: &[DataType] = &[DataType::F32, DataType::F64];
const ARITH_7: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I32, DataType::I64, DataType::U32, DataType::U64];
const NUMERIC: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I8,
    DataType::I16,
    DataType::I32,
    DataType::I64,
    DataType::U8,
    DataType::U16,
    DataType::U32,
    DataType::U64,
];
const MIN_MAX_12: &[DataType] = &[
    DataType::F32,
    DataType::F64,
    DataType::I8,
    DataType::I32,
    DataType::U32,
    DataType::I64,
    DataType::U8,
    DataType::U64,
];
const EQUAL_7: &[DataType] =
    &[DataType::Bool, DataType::I32, DataType::I64, DataType::F32, DataType::F64];
const EQUAL: &[DataType] = &[
    DataType::Bool,
    DataType::F32,
    DataType::F64,
    DataType::I8,
    DataType::I16,
    DataType::I32,
    DataType::I64,
    DataType::U8,
    DataType::U16,
    DataType::U32,
    DataType::U64,
];
const SHIFT: &[DataType] = &[DataType::U8, DataType::U32, DataType::U64];
const BITWISE: &[DataType] = &[
    DataType::I8,
    DataType::I16,
    DataType::I32,
    DataType::I64,
    DataType::U8,
    DataType::U16,
    DataType::U32,
    DataType::U64,
];
const WHERE: &[DataType] =
    &[DataType::F32, DataType::F64, DataType::I32, DataType::I64, DataType::U8];
const BOOL: &[DataType] = &[DataType::Bool];

/// The kernels of the family: operator, version ranges and the element types of each range.
const ROWS: &[(&str, &[(Range, &[DataType])])] = &[
    ("Add", &[((7, Some(12)), ARITH_7), ((13, Some(13)), ARITH_7), ((14, None), NUMERIC)]),
    ("Sub", &[((7, Some(12)), ARITH_7), ((13, Some(13)), ARITH_7), ((14, None), NUMERIC)]),
    ("Mul", &[((7, Some(12)), ARITH_7), ((13, Some(13)), ARITH_7), ((14, None), NUMERIC)]),
    ("Div", &[((7, Some(12)), ARITH_7), ((13, Some(13)), ARITH_7), ((14, None), NUMERIC)]),
    ("Mod", &[((10, Some(12)), NUMERIC), ((13, None), NUMERIC)]),
    ("Sum", &[((6, Some(7)), FLOATS), ((8, Some(12)), FLOATS), ((13, None), FLOATS)]),
    ("Mean", &[((6, Some(7)), F32), ((8, Some(12)), F32), ((13, None), F32)]),
    (
        "Min",
        &[
            ((6, Some(7)), F32),
            ((8, Some(11)), FLOATS),
            ((12, Some(12)), MIN_MAX_12),
            ((13, None), MIN_MAX_12),
        ],
    ),
    (
        "Max",
        &[
            ((6, Some(7)), F32),
            ((8, Some(11)), FLOATS),
            ((12, Some(12)), MIN_MAX_12),
            ((13, None), MIN_MAX_12),
        ],
    ),
    ("And", &[((7, None), BOOL)]),
    ("Or", &[((7, None), BOOL)]),
    ("Xor", &[((7, None), BOOL)]),
    ("Less", &[((7, Some(8)), FLOATS), ((9, Some(12)), NUMERIC), ((13, None), NUMERIC)]),
    ("Greater", &[((7, Some(8)), FLOATS), ((9, Some(12)), NUMERIC), ((13, None), NUMERIC)]),
    ("LessOrEqual", &[((12, Some(15)), NUMERIC), ((16, None), NUMERIC)]),
    ("GreaterOrEqual", &[((12, Some(15)), NUMERIC), ((16, None), NUMERIC)]),
    (
        "Equal",
        &[
            ((7, Some(10)), EQUAL_7),
            ((11, Some(12)), EQUAL),
            ((13, Some(18)), EQUAL),
            ((19, None), EQUAL),
        ],
    ),
    ("BitShift", &[((11, None), SHIFT)]),
    ("BitwiseAnd", &[((18, None), BITWISE)]),
    ("BitwiseOr", &[((18, None), BITWISE)]),
    ("BitwiseXor", &[((18, None), BITWISE)]),
    ("Where", &[((9, Some(15)), WHERE), ((16, None), WHERE)]),
    ("PRelu", &[((7, Some(8)), F32), ((9, Some(15)), F32), ((16, None), F32)]),
];

/// An element type of the sweep: its samples and the operations of the family on it.
trait Sample: Element + PartialOrd {
    /// The element of value `v`.
    fn of(v: u8) -> Self;
    /// `op` of `a` and `b` as the operator gives it.
    fn binary(op: &str, a: Self, b: Self) -> Self;
    /// Whether the type is a float.
    const FLOAT: bool;
}

macro_rules! sample_integer {
    ($($ty:ty),*) => {$(
        impl Sample for $ty {
            const FLOAT: bool = false;
            fn of(v: u8) -> $ty {
                <$ty>::from(v)
            }
            fn binary(op: &str, a: $ty, b: $ty) -> $ty {
                match op {
                    "Add" | "Sum" => a + b,
                    "Sub" => a - b,
                    "Mul" => a * b,
                    "Div" => a / b,
                    "Mod" => a % b,
                    "Min" => if b < a { b } else { a },
                    "Max" => if b > a { b } else { a },
                    "BitShift" => a << b,
                    "BitwiseAnd" => a & b,
                    "BitwiseOr" => a | b,
                    "BitwiseXor" => a ^ b,
                    other => panic!("{other} has no reference over integers"),
                }
            }
        }
    )*};
}
sample_integer!(i16, i32, i64, u8, u16, u32, u64);

impl Sample for i8 {
    const FLOAT: bool = false;
    fn of(v: u8) -> i8 {
        i8::try_from(v).expect("sample of i8")
    }
    fn binary(op: &str, a: i8, b: i8) -> i8 {
        i16::binary(op, i16::from(a), i16::from(b)) as i8
    }
}

macro_rules! sample_float {
    ($($ty:ty),*) => {$(
        impl Sample for $ty {
            const FLOAT: bool = true;
            fn of(v: u8) -> $ty {
                <$ty>::from(v)
            }
            fn binary(op: &str, a: $ty, b: $ty) -> $ty {
                match op {
                    "Add" | "Sum" => a + b,
                    "Sub" => a - b,
                    "Mul" => a * b,
                    "Div" => a / b,
                    "Mod" => a % b,
                    "Min" => a.min(b),
                    "Max" => a.max(b),
                    "Mean" => (a + b) * (1.0 / 2.0),
                    "PRelu" => if a >= 0.0 { a } else { a * b },
                    other => panic!("{other} has no reference over floats"),
                }
            }
        }
    )*};
}
sample_float!(f32, f64);

/// Runs `op` of the family at `opset` on type `T`: `[7, 4, 2, 6, 3, 1]` of shape 2x3 against `[3, 2, 1]` broadcast
/// on the rows (of shape 2x3 for the versions before 8 of Sum, Mean, Min and Max, which do not broadcast).
fn sweep<T: Sample>(op: &'static str, opset: i64) {
    let a: Vec<T> = [7, 4, 2, 6, 3, 1].into_iter().map(T::of).collect();
    let row: Vec<T> = [3, 2, 1].into_iter().map(T::of).collect();
    let same_shape = opset < 8 && matches!(op, "Sum" | "Mean" | "Min" | "Max");
    let (b, b_dims): (Vec<T>, &[usize]) = if same_shape {
        (row.iter().chain(&row).copied().collect(), &[2, 3])
    } else {
        (row.clone(), &[3])
    };
    let mut test = OpTester::with_opset(op, opset);
    match op {
        "Mod" => {
            test.add_attribute_int("fmod", i64::from(T::FLOAT));
        }
        "BitShift" => {
            test.add_attribute_string("direction", "LEFT");
        }
        _ => {}
    }
    test.add_input::<T>(&[2, 3], &a).add_input::<T>(b_dims, &b);
    if COMPARISONS.contains(&op) {
        let out: Vec<bool> = (0..6).map(|i| compare(op, a[i], row[i % 3])).collect();
        test.add_output::<bool>(&[2, 3], &out);
    } else {
        let out: Vec<T> = (0..6).map(|i| T::binary(op, a[i], row[i % 3])).collect();
        test.add_output::<T>(&[2, 3], &out);
    }
    test.run();
}

/// Runs Where at `opset` on type `T`.
fn sweep_where<T: Sample>(opset: i64) {
    let x: Vec<T> = [1, 2, 3].into_iter().map(T::of).collect();
    let y: Vec<T> = [4, 5, 6].into_iter().map(T::of).collect();
    let mut test = OpTester::with_opset("Where", opset);
    test.add_input::<bool>(&[2, 1], &[true, false])
        .add_input::<T>(&[3], &x)
        .add_input::<T>(&[3], &y);
    let out: Vec<T> = x.iter().chain(&y).copied().collect();
    test.add_output::<T>(&[2, 3], &out);
    test.run();
}

/// Runs the logical `op` (And, Or, Xor, Equal) at `opset` over booleans.
fn sweep_bool(op: &'static str, opset: i64) {
    let (a, b) = ([false, true, false, true], [false, false, true, true]);
    let out: Vec<bool> = a
        .iter()
        .zip(&b)
        .map(|(&x, &y)| match op {
            "And" => x && y,
            "Or" => x || y,
            "Xor" => x != y,
            _ => x == y,
        })
        .collect();
    run2::<bool, bool, bool>(op, opset, (&[4], &a), (&[4], &b), (&[4], &out));
}

macro_rules! by_type {
    ($dtype:expr, $f:ident ( $($arg:expr),* )) => {
        match $dtype {
            DataType::F32 => $f::<f32>($($arg),*),
            DataType::F64 => $f::<f64>($($arg),*),
            DataType::I8 => $f::<i8>($($arg),*),
            DataType::I16 => $f::<i16>($($arg),*),
            DataType::I32 => $f::<i32>($($arg),*),
            DataType::I64 => $f::<i64>($($arg),*),
            DataType::U8 => $f::<u8>($($arg),*),
            DataType::U16 => $f::<u16>($($arg),*),
            DataType::U32 => $f::<u32>($($arg),*),
            DataType::U64 => $f::<u64>($($arg),*),
            DataType::Bool => panic!("booleans have their own sweep"),
        }
    };
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 23;

#[test]
fn every_kernel_of_the_family_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let mut cases = miri_sample::Sample::new(SWEEP_MIRI_STRIDE);
    let mut kernels = 0;
    for &(op, ranges) in ROWS {
        for &((start, end), types) in ranges {
            let end = end.unwrap_or(LATEST_OPSET);
            kernels += 2 * types.len();
            for opset in [start.max(FIRST_OPSET), end] {
                for &dtype in types.iter().filter(|_| cases.next()) {
                    match (op, dtype) {
                        (_, DataType::Bool) => sweep_bool(op, opset),
                        ("Where", _) => by_type!(dtype, sweep_where(opset)),
                        _ => by_type!(dtype, sweep(op, opset)),
                    }
                }
            }
        }
    }
    assert_eq!(cases.offered(), kernels);
}

/// Runs Pow at `opset` with base type `B` and exponent type `E`.
fn sweep_pow<B: Sample, E: Sample>(opset: i64) {
    let base: Vec<B> = [1, 2, 3].into_iter().map(B::of).collect();
    let exponent: Vec<E> = [4, 2, 3].into_iter().map(E::of).collect();
    let out: Vec<B> = [1, 4, 27].into_iter().map(B::of).collect();
    run2::<B, E, B>("Pow", opset, (&[3], &base), (&[3], &exponent), (&[3], &out));
}

macro_rules! pow_exponents {
    ($base:ty, $opset:expr) => {{
        sweep_pow::<$base, i32>($opset);
        sweep_pow::<$base, i64>($opset);
        sweep_pow::<$base, f32>($opset);
        sweep_pow::<$base, f64>($opset);
    }};
}

#[test]
fn every_kernel_of_pow_runs_for_each_base_and_exponent_type() {
    for opset in [7, 11] {
        sweep_pow::<f32, f32>(opset);
        sweep_pow::<f64, f64>(opset);
    }
    for opset in miri_sample::sample([12, 13, 14, 15, LATEST_OPSET], 2) {
        pow_exponents!(i32, opset);
        pow_exponents!(i64, opset);
        pow_exponents!(f32, opset);
        pow_exponents!(f64, opset);
    }
}

// Not in the original's tests: the split of the work over the job's threads, and the types refused.

/// Tasks Add of `a` of `rows` rows by a scalar 1 runs with 3 threads.
fn tasks_of_add_scalar(rows: usize) -> usize {
    let a: Vec<f32> = (0..rows * 100).map(|i| (i % 977) as f32).collect();
    let out: Vec<f32> = a.iter().map(|v| v + 1.0).collect();
    let mut test = OpTester::new("Add");
    test.set_threads(3);
    test.add_input::<f32>(&[rows, 100], &a).add_input::<f32>(&[1], &[1.0]);
    test.add_output::<f32>(&[rows, 100], &out);
    test.run();
    test.tasks_run()
}

/// An output of one span splits over its elements by the original's cost `{4, 4, 1}` (`element_wise_ops.h:971-1003`):
/// 10,000 elements cost 23,750 cycles and do not pay a second thread; 200,000 pay three, 12 blocks of 16,842.
#[test]
fn an_output_of_one_span_is_split_over_its_elements_by_their_cost() {
    assert_eq!(tasks_of_add_scalar(100), 0);
    assert_eq!(tasks_of_add_scalar(2_000), 12);
}

/// Tasks Add of `[rows, 30]` by `[30]` of 64-bit integers runs with 4 threads.
fn tasks_of_add_rows(rows: usize) -> usize {
    let len = rows * 30;
    let a: Vec<i64> = (0..len as i64).collect();
    let b: Vec<i64> = (0..30).map(|v| v * 1000).collect();
    let out: Vec<i64> = (0..len as i64).map(|i| i + (i % 30) * 1000).collect();
    let mut test = OpTester::new("Add");
    test.set_threads(4);
    test.add_input::<i64>(&[rows, 30], &a).add_input::<i64>(&[30], &b);
    test.add_output::<i64>(&[rows, 30], &out);
    test.run();
    test.tasks_run()
}

/// An output of several spans splits over its spans of 30 elements by `{8 * 30, 8 * 30, 30}` each
/// (`element_wise_ops.cc:2381-2398`): 300 spans cost 33,750 cycles and do not pay a second thread; 4,000 pay four,
/// in blocks of 355 spans, 12 blocks.
#[test]
fn an_output_of_several_spans_is_split_over_its_spans_by_their_cost() {
    assert_eq!(tasks_of_add_rows(300), 0);
    assert_eq!(tasks_of_add_rows(4_000), 12);
}

/// The span of the original's broadcaster: the run of last axes over which each input keeps advancing or keeps
/// repeating.
#[test]
fn the_span_of_a_broadcast_is_the_originals() {
    use super::broadcast::span_size;
    assert_eq!(span_size(&[100, 100], &[1]), 10_000);
    assert_eq!(span_size(&[10, 30, 30], &[30]), 30);
    assert_eq!(span_size(&[], &[4, 5]), 20);
    assert_eq!(span_size(&[4, 1], &[1, 5]), 5);
    assert_eq!(span_size(&[2, 3, 4], &[2, 1, 4]), 4);
    assert_eq!(span_size(&[1, 1, 6], &[3, 1, 6]), 6);
}

/// Mod and Where, which the original broadcasts without its thread pool, do not split at any length.
#[test]
fn mod_and_where_are_not_split() {
    let a: Vec<i64> = (1..=120_000).collect();
    let out: Vec<i64> = a.iter().map(|v| v % 7).collect();
    let mut test = OpTester::new("Mod");
    test.set_threads(4);
    test.add_input::<i64>(&[a.len()], &a).add_input::<i64>(&[1], &[7]);
    test.add_output::<i64>(&[a.len()], &out);
    test.run();
    assert_eq!(test.tasks_run(), 0);
    let cond: Vec<bool> = (0..120_000).map(|i| i % 2 == 0).collect();
    let picked: Vec<i64> = cond.iter().map(|&c| if c { 1 } else { 2 }).collect();
    let mut test = OpTester::new("Where");
    test.set_threads(4);
    test.add_input::<bool>(&[cond.len()], &cond);
    test.add_input::<i64>(&[1], &[1]).add_input::<i64>(&[1], &[2]);
    test.add_output::<i64>(&[picked.len()], &picked);
    test.run();
    assert_eq!(test.tasks_run(), 0);
}

#[test]
fn a_type_outside_the_kernels_is_refused_with_the_operator() {
    run2::<i8, i8, i8>("Add", 14, (&[1], &[1]), (&[1], &[1]), (&[1], &[2]));
    let mut test = OpTester::with_opset("Add", 13);
    test.add_input::<i8>(&[1], &[1]).add_input::<i8>(&[1], &[1]).add_output::<i8>(&[1], &[2]);
    test.run_expect_failure("no kernel of ai.onnx Add version 13");
}
