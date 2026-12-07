//! Split's refusals of its sizes run past the schema (026 T374): an axis that does not split evenly into the outputs,
//! sizes of another count than the outputs, and sizes that do not cover the axis.

use crate::tests::support::OpTester;

fn split(outputs: usize, sizes: Option<&[i64]>) -> String {
    let mut t = OpTester::with_opset("Split", 13);
    t.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    if let Some(sizes) = sizes {
        t.add_input::<i64>(&[sizes.len()], sizes);
    }
    for _ in 0..outputs {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t.outputs().expect_err("a refusal")
}

#[test]
fn an_axis_that_does_not_split_evenly_is_refused() {
    assert!(split(2, None).contains("Input cannot be split evenly on selected axis"));
}

#[test]
fn sizes_of_another_count_or_sum_are_refused() {
    for sizes in [&[1, 2][..], &[1, 1, 0]] {
        let err = split(3, Some(sizes));
        assert!(err.contains("Cannot split using values in 'split' attribute"), "{sizes:?}: {err}");
    }
}
