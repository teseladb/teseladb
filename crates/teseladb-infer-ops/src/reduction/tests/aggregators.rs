//! The aggregators by element type (026 T248, T374): the fills of an empty boolean ReduceMax and ReduceMin, the
//! logarithm of an integer sum that is not positive, ArgMax and ArgMin over every element of a vector with and
//! without `select_last_index`, and the kernel's refusal of an element type its family does not take.

use std::sync::OnceLock;

use teseladb_infer::exec::KernelRegistry;
use teseladb_infer::tensor::DataType;

use super::super::{create_reduce, def};
use crate::tests::support::OpTester;

#[test]
fn an_empty_boolean_reduce_max_gives_false_and_reduce_min_true() {
    for (op, fill) in [("ReduceMax", false), ("ReduceMin", true)] {
        let mut test = OpTester::with_opset(op, 20);
        test.add_input::<bool>(&[2, 0], &[]);
        test.add_input::<i64>(&[1], &[1]);
        test.add_output::<bool>(&[2, 1], &[fill, fill]);
        test.run();
    }
}

#[test]
fn an_empty_integer_log_sum_gives_the_smallest_integer() {
    for op in ["ReduceLogSum", "ReduceLogSumExp"] {
        let mut test = OpTester::with_opset(op, 18);
        test.add_input::<i32>(&[2, 0], &[]);
        test.add_input::<i64>(&[1], &[1]);
        test.add_output::<i32>(&[2, 1], &[i32::MIN, i32::MIN]);
        test.run();
    }
}

/// The original's ReduceLogSum of an integer gives `min()` for a sum that is not positive, where the logarithm in
/// double has no value in the integer's range; a positive sum gives its logarithm truncated.
#[test]
fn an_integer_log_sum_that_is_not_positive_gives_the_smallest_integer() {
    let mut test = OpTester::with_opset("ReduceLogSum", 18);
    test.add_attribute_int("keepdims", 0);
    test.add_input::<i64>(&[3, 2], &[0, 0, -3, 1, 4, 4]);
    test.add_input::<i64>(&[1], &[1]);
    test.add_output::<i64>(&[3], &[i64::MIN, i64::MIN, 2]);
    test.run();
}

/// ArgMax and ArgMin of a vector reduce every element at once: the first index of the extreme, the last with
/// `select_last_index`.
#[test]
fn arg_max_and_arg_min_over_every_element_take_the_first_or_last_tie() {
    let x = [1.0f32, 3.0, 0.0, 3.0, 0.0];
    for (op, last, index) in
        [("ArgMax", 0, 1), ("ArgMax", 1, 3), ("ArgMin", 0, 2), ("ArgMin", 1, 4)]
    {
        let mut test = OpTester::with_opset(op, 13);
        test.add_attribute_int("axis", 0);
        test.add_attribute_int("select_last_index", last);
        test.add_input::<f32>(&[5], &x);
        test.add_output::<i64>(&[1], &[index]);
        test.run();
    }
}

/// A registry with ReduceSum, ReduceMax and ArgMax for unsigned 32-bit integers, which the schemas take and the
/// kernels do not.
fn uint32_registry() -> &'static KernelRegistry {
    static REGISTRY: OnceLock<KernelRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = KernelRegistry::new();
        for op in ["ReduceSum", "ReduceMax", "ArgMax"] {
            registry
                .register(def(op, (13, None), &[DataType::U32]), create_reduce)
                .expect("registry of the test");
        }
        registry
    })
}

#[test]
fn each_family_refuses_an_element_type_it_does_not_take() {
    for op in ["ReduceSum", "ReduceMax", "ArgMax"] {
        let mut test = OpTester::with_opset(op, 13);
        test.set_registry(uint32_registry());
        test.add_input::<u32>(&[2], &[1, 2]);
        if op == "ArgMax" {
            test.add_output::<i64>(&[1], &[0]);
        } else {
            test.add_output::<u32>(&[1], &[0]);
        }
        match test.outputs() {
            Err(e) => {
                assert!(e.contains(&format!("{op}: type uint32 is not supported")), "{e}")
            }
            Ok(_) => panic!("{op} ran over uint32"),
        }
    }
}
