//! Det on the pivots and shapes the original's tests leave out (026 T374): matrices of no rows, pivots that stay, a
//! row swap, a singular matrix, and the kernel's refusals.

use crate::tests::support::OpTester;

fn det(dims: &[usize], x: &[f32]) -> Vec<f32> {
    let mut t = OpTester::with_opset("Det", 22);
    t.add_input::<f32>(dims, x);
    let out_dims = &dims[..dims.len() - 2];
    t.add_output::<f32>(out_dims, &vec![0.0; out_dims.iter().product()]);
    t.outputs().expect("Det runs")[0].as_slice::<f32>().expect("floats").to_vec()
}

#[test]
fn determinants_of_each_pivot_path() {
    // No rows: 1 each.
    assert_eq!(det(&[2, 0, 0], &[]), [1.0, 1.0]);
    // The diagonal is the largest: no swap. A swap of the rows: the sign changes. A singular matrix: 0.
    let x = [3.0, 1.0, 1.0, 2.0, 1.0, 2.0, 3.0, 4.0, 0.0, 0.0, 0.0, 0.0];
    let got = det(&[3, 2, 2], &x);
    for (g, w) in got.iter().zip([5.0f32, -2.0, 0.0]) {
        assert!((g - w).abs() <= 1e-5, "{got:?}");
    }
}

#[test]
fn the_kernel_refuses_a_vector_and_a_matrix_that_is_not_square() {
    for (dims, text) in [
        (&[3][..], "Input tensor should have a rank of at least 2"),
        (&[2, 3], "Square matrix is expected"),
    ] {
        let mut t = OpTester::with_opset("Det", 22);
        t.add_input::<f32>(dims, &vec![1.0; dims.iter().product()]);
        t.add_output::<f32>(&[1], &[0.0]);
        let err = t.outputs().expect_err("refused");
        assert!(err.contains(text), "{dims:?}: {err}");
    }
}
