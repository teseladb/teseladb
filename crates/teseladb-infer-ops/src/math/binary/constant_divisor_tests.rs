//! The divisor of Div and Mod read at the kernel's creation (026 T240), as the constructors of `element_wise_ops.h`
//! and `element_wise_ops.cc` read it with `TryGetConstantInput(1)`: a constant integer divisor with a 0 fails the
//! creation, a constant one without zeros is not checked again at each run, and a divisor that is not constant is
//! checked at each run.

use crate::tests::support::{ORIGINAL_DEFAULT_OPSET, OpTester};

/// The opset of Mod in these tests.
const MOD_OPSET: i64 = 13;

/// A test of `op` dividing `[4, 8, 9]` by `divisor`, constant or not.
fn tester(op: &'static str, opset: i64, divisor: &[i32], constant: bool, want: &[i32]) -> OpTester {
    let mut test = OpTester::with_opset(op, opset);
    test.add_input::<i32>(&[3], &[4, 8, 9]);
    test.add_input_initializer::<i32>(&[3], divisor, constant);
    test.add_output::<i32>(&[3], want);
    test
}

#[test]
fn a_constant_divisor_with_a_zero_fails_the_creation() {
    for (op, opset, reason) in [
        ("Div", ORIGINAL_DEFAULT_OPSET, "Integer division by zero"),
        ("Mod", MOD_OPSET, "Integer modulo by zero"),
    ] {
        let test = tester(op, opset, &[1, 0, 2], true, &[0; 3]);
        let err = test.create_kernel().expect_err("the creation fails");
        assert!(err.contains(reason), "{op}: {err}");
    }
}

#[test]
fn a_divisor_given_at_run_time_is_checked_at_each_run() {
    for (op, opset, reason) in [
        ("Div", ORIGINAL_DEFAULT_OPSET, "Integer division by zero"),
        ("Mod", MOD_OPSET, "Integer modulo by zero"),
    ] {
        let mut test = tester(op, opset, &[1, 0, 2], false, &[0; 3]);
        assert_eq!(test.create_kernel(), Ok(()), "{op}: the creation does not read it");
        let err = test.outputs().map(|_| ()).expect_err("the run fails");
        assert!(err.contains(reason), "{op}: {err}");
    }
}

#[test]
fn a_constant_divisor_without_zeros_is_built_and_runs() {
    for (op, opset, want) in
        [("Div", ORIGINAL_DEFAULT_OPSET, [2, 2, 3]), ("Mod", MOD_OPSET, [0, 0, 0])]
    {
        for constant in [true, false] {
            let mut test = tester(op, opset, &[2, 4, 3], constant, &want);
            assert_eq!(test.create_kernel(), Ok(()), "{op}");
            test.run();
        }
    }
}

#[test]
fn a_constant_float_divisor_with_a_zero_is_built() {
    // The original checks only integer divisors: a float 0 gives an infinity or NaN at the run, not a failure.
    let mut test = OpTester::with_opset("Div", ORIGINAL_DEFAULT_OPSET);
    test.add_input::<f32>(&[2], &[1.0, 0.0]);
    test.add_input_initializer::<f32>(&[2], &[0.0, 0.0], true);
    test.add_output::<f32>(&[2], &[f32::INFINITY, f32::NAN]);
    assert_eq!(test.create_kernel(), Ok(()));
}
