//! Transpose's refusals of `perm` and a batch of matrices of no elements (026 T374).

use crate::tests::support::OpTester;

#[test]
fn a_perm_outside_the_rank_or_repeated_is_refused() {
    for (perm, text) in
        [(&[0, 2][..], "Value 1 is outside range."), (&[0, 0], "Value 0 is repeated.")]
    {
        let mut t = OpTester::with_opset("Transpose", 21);
        t.add_attribute_ints("perm", perm);
        t.add_input::<f32>(&[2, 2], &[1.0; 4]);
        t.add_output::<f32>(&[2, 2], &[0.0; 4]);
        let err = t.outputs().expect_err("perm");
        assert!(err.contains(text), "{perm:?}: {err}");
    }
}

#[test]
fn a_batch_of_matrices_of_no_elements_is_empty() {
    let mut t = OpTester::with_opset("Transpose", 21);
    t.add_attribute_ints("perm", &[0, 2, 1]);
    t.add_input::<f32>(&[2, 0, 3], &[]);
    t.add_output::<f32>(&[2, 3, 0], &[]);
    t.run();
}
