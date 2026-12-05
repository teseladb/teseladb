// Origin: b6f1519c77f2d5c50424c540d4c74e56e04051b5c84298ec89947cf5f4bc85b0
// Origin: 750f7826090d5684b43d0b86363628af47c34009e436fba5c0e2283e466e0118
// Origin: 851e3e44127623054ac97ecaedd23359725a38ff73775ba1bde1a9a31c9a15b5
// Origin: 0d736977f5502371f02d01adfdf0c152617bf9a9faf8b955b74a7977a8494415
// Origin: 2e634269c2469e043a898f3a1244acd16aa96ddb4e0091f99fe8c87667059770
//! The tests of the original for the unary element-wise operators (026 T237, FR-117, FR-128), translated from its
//! element-wise, Round, Sign, IsInf and IsNaN tests on the CPU: the cases of the types of contracts/graph-runtime.md;
//! those of 16-bit floats and of other providers stay out with their kernels. After them, one test runs every kernel
//! of `import/runtime-ops.tsv` of the family, each version range at its first and last opset and each element type.

use crate::tests::support::{LATEST_OPSET, OpTester};

// Abs, Neg, Floor, Ceil, Reciprocal, Sqrt, Log.

#[test]
fn abs() {
    let mut test = OpTester::new("Abs");
    test.add_input::<f32>(&[2, 2], &[1.0, -2.0, -0.0, -10.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 0.0, 10.0]);
    test.run();
}

#[test]
fn abs_int8() {
    let mut test = OpTester::new("Abs");
    test.add_input::<i8>(&[4], &[1, 2, -1, -5]);
    test.add_output::<i8>(&[4], &[1, 2, 1, 5]);
    test.run();
}

#[test]
fn abs_int32() {
    let mut test = OpTester::new("Abs");
    test.add_input::<i32>(&[4], &[1, 2, -1, -5]);
    test.add_output::<i32>(&[4], &[1, 2, 1, 5]);
    test.run();
}

#[test]
fn neg_float() {
    let mut test = OpTester::new("Neg");
    test.add_input::<f32>(&[2, 2], &[1.0, -2.0, 0.0, -10.0]);
    test.add_output::<f32>(&[2, 2], &[-1.0, 2.0, -0.0, 10.0]);
    test.run();
}

#[test]
fn neg_double() {
    let mut test = OpTester::new("Neg");
    test.add_input::<f64>(&[2, 2], &[1.0, -2.0, 0.0, -10.0]);
    test.add_output::<f64>(&[2, 2], &[-1.0, 2.0, -0.0, 10.0]);
    test.run();
}

#[test]
fn neg_int8() {
    let mut test = OpTester::new("Neg");
    test.add_input::<i8>(&[4], &[1, -2, 0, -10]);
    test.add_output::<i8>(&[4], &[-1, 2, 0, 10]);
    test.run();
}

// The original's Neg_int16 feeds 8-bit integers, as here.
#[test]
fn neg_int16() {
    let mut test = OpTester::new("Neg");
    test.add_input::<i8>(&[4], &[1, -2, 0, -10]);
    test.add_output::<i8>(&[4], &[-1, 2, 0, 10]);
    test.run();
}

#[test]
fn neg_int32() {
    let mut test = OpTester::new("Neg");
    test.add_input::<i32>(&[4], &[1, -2, 0, -10]);
    test.add_output::<i32>(&[4], &[-1, 2, 0, 10]);
    test.run();
}

#[test]
fn neg_int64() {
    let mut test = OpTester::new("Neg");
    test.add_input::<i64>(&[4], &[1, -2, 0, -10]);
    test.add_output::<i64>(&[4], &[-1, 2, 0, 10]);
    test.run();
}

#[test]
fn floor() {
    let mut test = OpTester::new("Floor");
    test.add_input::<f32>(&[2, 2], &[-1.5, 0.2, -0.5, 10.3]);
    test.add_output::<f32>(&[2, 2], &[-2.0, 0.0, -1.0, 10.0]);
    test.run();
}

#[test]
fn floor_double() {
    let mut test = OpTester::new("Floor");
    test.add_input::<f64>(&[2, 2], &[-1.5, 0.2, -0.5, 10.3]);
    test.add_output::<f64>(&[2, 2], &[-2.0, 0.0, -1.0, 10.0]);
    test.run();
}

#[test]
fn ceil() {
    let mut test = OpTester::new("Ceil");
    test.add_input::<f32>(&[2, 2], &[-1.5, 0.2, -0.5, 10.3]);
    test.add_output::<f32>(&[2, 2], &[-1.0, 1.0, 0.0, 11.0]);
    test.run();
}

#[test]
fn ceil_double() {
    let mut test = OpTester::new("Ceil");
    test.add_input::<f64>(&[2, 2], &[-1.5, 0.2, -0.5, 10.3]);
    test.add_output::<f64>(&[2, 2], &[-1.0, 1.0, 0.0, 11.0]);
    test.run();
}

#[test]
fn reciprocal() {
    let mut test = OpTester::new("Reciprocal");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, -1.0, -2.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 0.5, -1.0, -0.5]);
    test.run();
}

#[test]
fn reciprocal_double() {
    let mut test = OpTester::new("Reciprocal");
    test.add_input::<f64>(&[2, 2], &[1.0, 2.0, -1.0, -2.0]);
    test.add_output::<f64>(&[2, 2], &[1.0, 0.5, -1.0, -0.5]);
    test.run();
}

#[test]
fn sqrt_float() {
    let mut test = OpTester::new("Sqrt");
    test.add_input::<f32>(&[2, 2], &[1.0, 4.0, 0.0, 9.0]);
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 0.0, 3.0]);
    test.run();
}

#[test]
fn sqrt_double() {
    let mut test = OpTester::new("Sqrt");
    test.add_input::<f64>(&[2, 2], &[1.0, 4.0, 0.0, 9.0]);
    test.add_output::<f64>(&[2, 2], &[1.0, 2.0, 0.0, 3.0]);
    test.run();
}

#[test]
fn log() {
    let mut test = OpTester::new("Log");
    test.add_input::<f32>(&[2, 2], &[1.0, 2.0, 5.0, 10.0]);
    test.add_output::<f32>(&[2, 2], &[0.0, 2.0f32.ln(), 5.0f32.ln(), 10.0f32.ln()]);
    test.run();
}

#[test]
fn log_double() {
    let mut test = OpTester::new("Log");
    test.add_input::<f64>(&[2, 2], &[1.0, 2.0, 5.0, 10.0]);
    test.add_output::<f64>(&[2, 2], &[0.0, 2.0f64.ln(), 5.0f64.ln(), 10.0f64.ln()]);
    test.set_output_rel_err(1e-7);
    test.run();
}

// Not and BitwiseNot.

#[test]
fn not() {
    let mut test = OpTester::new("Not");
    test.add_input::<bool>(&[2], &[false, true]);
    test.add_output::<bool>(&[2], &[true, false]);
    test.run();
}

#[test]
fn bitwise_not() {
    let mut test = OpTester::with_opset("BitwiseNot", 18);
    test.add_input::<i32>(&[3], &[-1, -2, 3]);
    test.add_output::<i32>(&[3], &[0, 1, -4]);
    test.run();
}

#[test]
fn bitwise_not_int64() {
    let mut test = OpTester::with_opset("BitwiseNot", 18);
    test.add_input::<i64>(&[3], &[-1, -2, 3]);
    test.add_output::<i64>(&[3], &[0, 1, -4]);
    test.run();
}

#[test]
fn bitwise_not_int8() {
    let mut test = OpTester::with_opset("BitwiseNot", 18);
    test.add_input::<i8>(&[3], &[-1, -2, 3]);
    test.add_output::<i8>(&[3], &[0, 1, -4]);
    test.run();
}

#[test]
fn bitwise_not_uint8() {
    let mut test = OpTester::with_opset("BitwiseNot", 18);
    test.add_input::<u8>(&[4], &[1, 4, 5, 3]);
    test.add_output::<u8>(&[4], &[254, 251, 250, 252]);
    test.run();
}

// The trigonometric and hyperbolic operators, against the functions of the platform's library as the original's
// TrigFloatTest and TrigDoubleTest compute their expected outputs.

fn trig_float(test: &mut OpTester, op: fn(f32) -> f32, input: &[f32]) {
    let output: Vec<f32> = input.iter().map(|&v| op(v)).collect();
    test.add_input::<f32>(&[input.len()], input);
    test.add_output::<f32>(&[input.len()], &output);
    test.run();
}

fn trig_double(test: &mut OpTester, op: fn(f64) -> f64, input: &[f64]) {
    let output: Vec<f64> = input.iter().map(|&v| op(v)).collect();
    test.add_input::<f64>(&[input.len()], input);
    test.add_output::<f64>(&[input.len()], &output);
    test.run();
}

#[test]
fn sin_float() {
    trig_float(&mut OpTester::new("Sin"), f32::sin, &[1.1, -1.1, 2.2, -2.2]);
}

#[test]
fn sin_double() {
    trig_double(&mut OpTester::new("Sin"), f64::sin, &[1.1, -1.1, 2.2, -2.2]);
}

#[test]
fn cos_float() {
    trig_float(&mut OpTester::new("Cos"), f32::cos, &[1.1, -1.1, 2.2, -2.2]);
}

#[test]
fn cos_double() {
    trig_double(&mut OpTester::new("Cos"), f64::cos, &[1.1, -1.1, 2.2, -2.2]);
}

#[test]
fn sin_opset22() {
    trig_float(&mut OpTester::with_opset("Sin", 22), f32::sin, &[1.1, -1.1, 2.2, -2.2]);
}

#[test]
fn cos_opset22() {
    trig_float(&mut OpTester::with_opset("Cos", 22), f32::cos, &[1.1, -1.1, 2.2, -2.2]);
}

#[test]
fn tan() {
    trig_float(&mut OpTester::new("Tan"), f32::tan, &[-100.0, -50.0, 0.0, 50.0, 100.0]);
}

#[test]
fn asin() {
    trig_float(&mut OpTester::new("Asin"), f32::asin, &[-1.0, -0.5, 0.0, 0.5, 1.0]);
}

#[test]
fn acos() {
    trig_float(&mut OpTester::new("Acos"), f32::acos, &[-1.0, -0.5, 0.0, 0.5, 1.0]);
}

#[test]
fn atan() {
    trig_float(&mut OpTester::new("Atan"), f32::atan, &[-10.0, -5.0, 0.0, 5.0, 10.0]);
}

#[test]
fn sinh() {
    trig_float(&mut OpTester::with_opset("Sinh", 9), f32::sinh, &[-1.0, -0.5, 0.0, 0.5, 1.0]);
}

#[test]
fn cosh() {
    trig_float(&mut OpTester::with_opset("Cosh", 9), f32::cosh, &[-1.0, -0.5, 0.0, 0.5, 1.0]);
}

#[test]
fn asinh() {
    trig_float(&mut OpTester::with_opset("Asinh", 9), f32::asinh, &[-1.0, -0.5, 0.0, 0.5, 1.0]);
}

#[test]
fn acosh() {
    trig_float(&mut OpTester::with_opset("Acosh", 9), f32::acosh, &[1.0, 1.1, 3.0, 10.0, 100.0]);
}

#[test]
fn atanh() {
    trig_float(&mut OpTester::with_opset("Atanh", 9), f32::atanh, &[-1.0, -0.5, 0.0, 0.5, 1.0]);
}

// Round.

#[test]
fn round_simple_test_float() {
    let mut test = OpTester::with_opset("Round", 11);
    test.add_input::<f32>(&[5], &[0.9, 2.5, 2.3, 1.5, -4.5]);
    test.add_output::<f32>(&[5], &[1.0, 2.0, 2.0, 2.0, -4.0]);
    test.run();
}

#[test]
fn round_simple_test_double() {
    let mut test = OpTester::with_opset("Round", 11);
    test.add_input::<f64>(&[5], &[0.9, 2.5, 2.3, 1.5, -4.5]);
    test.add_output::<f64>(&[5], &[1.0, 2.0, 2.0, 2.0, -4.0]);
    test.run();
}

// Sign: seven values, from 0 for an unsigned type and from -5 for a signed one, against their sign.

fn sign_case<T: teseladb_infer::tensor::Element>(make: fn(i32) -> T, signed: bool) {
    let first = if signed { -5 } else { 0 };
    let input: Vec<T> = (first..first + 7).map(make).collect();
    let output: Vec<T> = (first..first + 7).map(|v| make(v.signum())).collect();
    let mut test = OpTester::with_opset("Sign", 13);
    test.add_input::<T>(&[7], &input);
    test.add_output::<T>(&[7], &output);
    test.run();
}

#[test]
fn sign_uint64() {
    sign_case::<u64>(|v| v as u64, false);
}

#[test]
fn sign_int64() {
    sign_case::<i64>(i64::from, true);
}

#[test]
fn sign_float() {
    sign_case::<f32>(|v| v as f32, true);
}

#[test]
fn sign_double() {
    sign_case::<f64>(f64::from, true);
}

// IsInf.

fn is_inf<T: teseladb_infer::tensor::Element>(
    input: &[T],
    output: &[bool],
    detect_positive: i64,
    detect_negative: i64,
    opset: i64,
) {
    let mut test = OpTester::with_opset("IsInf", opset);
    test.add_attribute_int("detect_positive", detect_positive);
    test.add_attribute_int("detect_negative", detect_negative);
    test.add_input::<T>(&[input.len()], input);
    test.add_output::<bool>(&[output.len()], output);
    test.run();
}

const FLOATS: [f32; 6] = [-1.2, f32::NAN, f32::INFINITY, 2.8, f32::NEG_INFINITY, f32::INFINITY];
const DOUBLES: [f64; 6] = [-1.2, f64::NAN, f64::INFINITY, 2.8, f64::NEG_INFINITY, f64::INFINITY];
const SIGNED_FLOATS: [f32; 6] =
    [-1.7, f32::NAN, f32::INFINITY, 3.6, f32::NEG_INFINITY, f32::INFINITY];
const SIGNED_DOUBLES: [f64; 6] =
    [-1.7, f64::NAN, f64::INFINITY, 3.6, f64::NEG_INFINITY, f64::INFINITY];
const BOTH: [bool; 6] = [false, false, true, false, true, true];
const POSITIVE: [bool; 6] = [false, false, true, false, false, true];
const NEGATIVE: [bool; 6] = [false, false, false, false, true, false];

#[test]
fn test_isinf_float10() {
    is_inf(&FLOATS, &BOTH, 1, 1, 10);
}

#[test]
fn test_isinf_float20() {
    is_inf(&FLOATS, &BOTH, 1, 1, 20);
}

#[test]
fn test_isinf_double10() {
    is_inf(&DOUBLES, &BOTH, 1, 1, 10);
}

#[test]
fn test_isinf_double20() {
    is_inf(&DOUBLES, &BOTH, 1, 1, 20);
}

// The original's positive float tests list their inputs as doubles; their values are those of floats.
#[test]
fn test_isinf_positive_float10() {
    is_inf(&SIGNED_FLOATS, &POSITIVE, 1, 0, 10);
}

#[test]
fn test_isinf_positive_float20() {
    is_inf(&SIGNED_FLOATS, &POSITIVE, 1, 0, 20);
}

#[test]
fn test_isinf_positive_double10() {
    is_inf(&SIGNED_DOUBLES, &POSITIVE, 1, 0, 10);
}

#[test]
fn test_isinf_positive_double20() {
    is_inf(&SIGNED_DOUBLES, &POSITIVE, 1, 0, 20);
}

#[test]
fn test_isinf_negative_float10() {
    is_inf(&SIGNED_FLOATS, &NEGATIVE, 0, 1, 10);
}

#[test]
fn test_isinf_negative_float20() {
    is_inf(&SIGNED_FLOATS, &NEGATIVE, 0, 1, 20);
}

#[test]
fn test_isinf_negative_double10() {
    is_inf(&SIGNED_DOUBLES, &NEGATIVE, 0, 1, 10);
}

#[test]
fn test_isinf_negative_double20() {
    is_inf(&SIGNED_DOUBLES, &NEGATIVE, 0, 1, 20);
}

// Not in the original's tests: with neither sign to detect, every output is false, as its kernel writes.
#[test]
fn test_isinf_none_is_all_false() {
    is_inf(&FLOATS, &[false; 6], 0, 0, 20);
}

// IsNaN.

fn is_nan<T: teseladb_infer::tensor::Element>(opset: i64, input: &[T]) {
    let mut test = OpTester::with_opset("IsNaN", opset);
    test.add_input::<T>(&[2, 2], input);
    test.add_output::<bool>(&[2, 2], &[false, true, false, true]);
    test.run();
}

#[test]
fn is_nan_float9() {
    is_nan::<f32>(9, &[1.0, f32::NAN, 2.0, f32::NAN]);
}

#[test]
fn is_nan_float20() {
    is_nan::<f32>(20, &[1.0, f32::NAN, 2.0, f32::NAN]);
}

#[test]
fn is_nan_double9() {
    is_nan::<f64>(9, &[1.0, f64::NAN, 2.0, f64::NAN]);
}

#[test]
fn is_nan_double20() {
    is_nan::<f64>(20, &[1.0, f64::NAN, 2.0, f64::NAN]);
}

// Every kernel of the family in runtime-ops.tsv: each version range at its first opset the executor loads and at its
// last, each element type, over values where the operator is defined, against the same function of the platform.

/// The element types of a row, by their samples.
#[derive(Clone, Copy)]
enum Types {
    /// float and double.
    Floats,
    /// float only.
    Float,
    /// float, double and the signed integers of 8 to 64 bits.
    FloatsAndSigned,
    /// float, double and every integer of 8 to 64 bits.
    Numeric,
    /// The integers of 8 to 64 bits.
    Integers,
    /// bool.
    Bool,
}

/// A version range of a kernel: its first version and its last, `None` for an open one.
type Range = (i64, Option<i64>);

/// The kernels of the family: operator, version ranges and element types.
const ROWS: &[(&str, &[Range], Types)] = &[
    ("Abs", &[(6, Some(12)), (13, None)], Types::Numeric),
    ("Neg", &[(6, Some(12)), (13, None)], Types::FloatsAndSigned),
    ("Floor", &[(6, Some(12)), (13, None)], Types::Floats),
    ("Ceil", &[(6, Some(12)), (13, None)], Types::Floats),
    ("Reciprocal", &[(6, Some(12)), (13, None)], Types::Floats),
    ("Sqrt", &[(6, Some(12)), (13, None)], Types::Floats),
    ("Log", &[(6, Some(12)), (13, None)], Types::Floats),
    ("Not", &[(1, None)], Types::Bool),
    ("Sin", &[(7, Some(21)), (22, None)], Types::Floats),
    ("Cos", &[(7, Some(21)), (22, None)], Types::Floats),
    ("Tan", &[(7, Some(21)), (22, None)], Types::Float),
    ("Asin", &[(7, Some(21)), (22, None)], Types::Float),
    ("Acos", &[(7, Some(21)), (22, None)], Types::Float),
    ("Atan", &[(7, Some(21)), (22, None)], Types::Float),
    ("Sinh", &[(9, Some(21)), (22, None)], Types::Float),
    ("Cosh", &[(9, Some(21)), (22, None)], Types::Float),
    ("Asinh", &[(9, Some(21)), (22, None)], Types::Float),
    ("Acosh", &[(9, Some(21)), (22, None)], Types::Float),
    ("Atanh", &[(9, Some(21)), (22, None)], Types::Float),
    ("IsNaN", &[(9, Some(12)), (13, Some(19)), (20, None)], Types::Floats),
    ("Sign", &[(9, Some(12)), (13, None)], Types::Numeric),
    ("IsInf", &[(10, Some(19)), (20, None)], Types::Floats),
    ("Round", &[(11, Some(21)), (22, None)], Types::Floats),
    ("BitwiseNot", &[(18, None)], Types::Integers),
];

/// The first opset the executor loads.
const FIRST_OPSET: i64 = 7;

/// Samples where every float operator of the family is defined (Acosh needs 1 or more, Asin, Acos and Atanh 1 or
/// less in magnitude: each operator takes its own).
fn float_samples(op: &str) -> Vec<f64> {
    match op {
        "Acosh" => vec![1.0, 1.5, 3.0, 10.0],
        "Asin" | "Acos" | "Atanh" => vec![-0.75, -0.25, 0.0, 0.5],
        "Log" | "Sqrt" | "Reciprocal" => vec![0.25, 1.0, 2.5, 9.0],
        _ => vec![-2.5, -0.5, 0.0, 1.5],
    }
}

/// The operator on a double, as the platform's library computes it.
fn reference(op: &str, x: f64) -> f64 {
    match op {
        "Abs" => x.abs(),
        "Neg" => -x,
        "Floor" => x.floor(),
        "Ceil" => x.ceil(),
        "Reciprocal" => 1.0 / x,
        "Sqrt" => x.sqrt(),
        "Log" => x.ln(),
        "Sin" => x.sin(),
        "Cos" => x.cos(),
        "Tan" => x.tan(),
        "Asin" => x.asin(),
        "Acos" => x.acos(),
        "Atan" => x.atan(),
        "Sinh" => x.sinh(),
        "Cosh" => x.cosh(),
        "Asinh" => x.asinh(),
        "Acosh" => x.acosh(),
        "Atanh" => x.atanh(),
        "Sign" => {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        "Round" => x.round_ties_even(),
        other => panic!("{other} has no reference over floats"),
    }
}

fn run_floats(op: &'static str, opset: i64, double: bool) {
    let samples = float_samples(op);
    let n = samples.len();
    let mut test = OpTester::with_opset(op, opset);
    match (op, double) {
        ("IsNaN" | "IsInf", false) => {
            test.add_input::<f32>(&[3], &[1.0, f32::NAN, f32::INFINITY]);
            test.add_output::<bool>(&[3], &[false, op == "IsNaN", op == "IsInf"]);
        }
        ("IsNaN" | "IsInf", true) => {
            test.add_input::<f64>(&[3], &[1.0, f64::NAN, f64::INFINITY]);
            test.add_output::<bool>(&[3], &[false, op == "IsNaN", op == "IsInf"]);
        }
        (_, false) => {
            let input: Vec<f32> = samples.iter().map(|&v| v as f32).collect();
            let output: Vec<f32> = samples.iter().map(|&v| reference(op, v) as f32).collect();
            test.add_input::<f32>(&[n], &input);
            test.add_output::<f32>(&[n], &output);
        }
        (_, true) => {
            let output: Vec<f64> = samples.iter().map(|&v| reference(op, v)).collect();
            test.add_input::<f64>(&[n], &samples);
            test.add_output::<f64>(&[n], &output);
        }
    }
    test.run();
}

/// Runs `op` on a signed integer type over `values`, against the same operation in Rust.
macro_rules! run_integer {
    ($op:expr, $opset:expr, $ty:ty, $values:expr) => {{
        let input: Vec<$ty> = $values.to_vec();
        let output: Vec<$ty> = input
            .iter()
            .map(|&v| match $op {
                "Abs" => v.wrapping_abs(),
                "Neg" => v.wrapping_neg(),
                "Sign" => v.signum(),
                "BitwiseNot" => !v,
                other => panic!("{other} has no reference over signed integers"),
            })
            .collect();
        let mut test = OpTester::with_opset($op, $opset);
        test.add_input::<$ty>(&[input.len()], &input);
        test.add_output::<$ty>(&[output.len()], &output);
        test.run();
    }};
}

/// Runs `op` on an unsigned integer type over `0, 2, 200`, against the same operation in Rust.
macro_rules! run_unsigned {
    ($op:expr, $opset:expr, $ty:ty) => {{
        let input: Vec<$ty> = vec![0, 2, 200];
        let output: Vec<$ty> = input
            .iter()
            .map(|&v| match $op {
                "Abs" => v,
                "Sign" => <$ty>::from(v > 0),
                "BitwiseNot" => !v,
                other => panic!("{other} has no reference over unsigned integers"),
            })
            .collect();
        let mut test = OpTester::with_opset($op, $opset);
        test.add_input::<$ty>(&[input.len()], &input);
        test.add_output::<$ty>(&[output.len()], &output);
        test.run();
    }};
}

fn run_signed(op: &'static str, opset: i64) {
    run_integer!(op, opset, i8, [-3i8, 0, 2, i8::MIN]);
    run_integer!(op, opset, i16, [-3i16, 0, 2, i16::MIN]);
    run_integer!(op, opset, i32, [-3i32, 0, 2, i32::MIN]);
    run_integer!(op, opset, i64, [-3i64, 0, 2, i64::MIN]);
}

fn run_unsigned(op: &'static str, opset: i64) {
    run_unsigned!(op, opset, u8);
    run_unsigned!(op, opset, u16);
    run_unsigned!(op, opset, u32);
    run_unsigned!(op, opset, u64);
}

fn run_types(op: &'static str, opset: i64, types: Types) {
    match types {
        Types::Floats => {
            run_floats(op, opset, false);
            run_floats(op, opset, true);
        }
        Types::Float => run_floats(op, opset, false),
        Types::FloatsAndSigned => {
            run_floats(op, opset, false);
            run_floats(op, opset, true);
            run_signed(op, opset);
        }
        Types::Numeric => {
            run_floats(op, opset, false);
            run_floats(op, opset, true);
            run_signed(op, opset);
            run_unsigned(op, opset);
        }
        Types::Integers => {
            run_signed(op, opset);
            run_unsigned(op, opset);
        }
        Types::Bool => {
            let mut test = OpTester::with_opset(op, opset);
            test.add_input::<bool>(&[2], &[true, false]);
            test.add_output::<bool>(&[2], &[false, true]);
            test.run();
        }
    }
}

#[test]
fn every_kernel_of_the_family_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    for &(op, ranges, types) in ROWS {
        for &(start, end) in ranges {
            let end = end.unwrap_or(LATEST_OPSET);
            for opset in [start.max(FIRST_OPSET), end] {
                run_types(op, opset, types);
            }
        }
    }
}

// Not in the original's tests: the split of the work over the job's threads, and a weight as input.

#[test]
fn the_work_is_split_over_the_threads_of_the_job_in_stretches() {
    let input: Vec<f32> = (0..10_000).map(|i| i as f32).collect();
    let output: Vec<f32> = input.iter().map(|v| -v).collect();
    let mut test = OpTester::new("Neg");
    test.set_threads(3);
    test.add_input::<f32>(&[input.len()], &input);
    test.add_output::<f32>(&[output.len()], &output);
    test.run();
    assert_eq!(test.tasks_run(), input.len().div_ceil(super::ELEMENTS_PER_TASK));
}

#[test]
fn a_job_of_one_thread_or_a_short_input_is_not_split() {
    let mut test = OpTester::new("Neg");
    test.set_threads(3);
    test.add_input::<f32>(&[2], &[1.0, -2.0]);
    test.add_output::<f32>(&[2], &[-1.0, 2.0]);
    test.run();
    assert_eq!(test.tasks_run(), 0);
}

#[test]
fn the_elements_of_a_weight_over_borrowed_bytes_are_read() {
    use teseladb_infer::tensor::{DataType, Tensor, TensorShape};
    let bytes = [1u8, 0, 1];
    let weight = Tensor::borrowed(DataType::Bool, TensorShape::new(&[3]).expect("shape"), &bytes)
        .expect("weight");
    assert_eq!(&*super::elements::<bool>(&weight).expect("elements"), &[true, false, true]);
    assert!(super::elements::<u8>(&weight).is_err());
}

#[test]
fn a_type_outside_the_kernels_is_refused_with_the_operator() {
    let mut test = OpTester::new("Tan");
    test.add_input::<f64>(&[1], &[0.5]);
    test.add_output::<f64>(&[1], &[0.5f64.tan()]);
    test.run_expect_failure("no kernel of ai.onnx Tan version 26");
}
