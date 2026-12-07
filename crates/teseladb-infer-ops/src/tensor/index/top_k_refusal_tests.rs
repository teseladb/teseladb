//! TopK's refusals of k run past the schema (026 T374): an absent k, a k that is not one value, a negative k, and an
//! attribute k of opset 1 that is not positive.

use crate::tests::support::OpTester;

fn fails_in_kernel(t: &mut OpTester, message: &str) {
    match t.outputs() {
        Err(e) => assert!(e.contains(message), "{e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

fn top_k(k: Option<(&[usize], &[i64])>) -> OpTester {
    let mut t = OpTester::with_opset("TopK", 11);
    t.add_input::<f32>(&[4], &[1.0, 3.0, 2.0, 4.0]);
    match k {
        Some((dims, values)) => t.add_input::<i64>(dims, values),
        None => t.add_optional_input_edge::<i64>(),
    };
    t.add_output::<f32>(&[1], &[0.0]);
    t.add_output::<i64>(&[1], &[0]);
    t
}

#[test]
fn k_absent_not_one_value_or_negative_is_refused() {
    fails_in_kernel(&mut top_k(None), "input count mismatch");
    fails_in_kernel(&mut top_k(Some((&[2], &[1, 1]))), "k tensor should be a 1D tensor of size 1");
    fails_in_kernel(&mut top_k(Some((&[1], &[-1]))), "value of k must not be negative");
}

#[test]
fn an_attribute_k_that_is_not_positive_is_refused() {
    let mut t = OpTester::with_opset("TopK", 9);
    t.add_attribute_int("k", 0);
    t.add_input::<f32>(&[4], &[1.0, 3.0, 2.0, 4.0]);
    t.add_output::<f32>(&[1], &[0.0]);
    t.add_output::<i64>(&[1], &[0]);
    fails_in_kernel(&mut t, "TopK: k 0 must be positive");
}
