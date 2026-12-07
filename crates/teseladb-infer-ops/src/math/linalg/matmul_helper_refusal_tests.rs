//! The refusals of the shapes of a product (026 T374): `MatMulComputeHelper::compute` called directly with each pair
//! of shapes the original refuses, each with its reason.

use teseladb_infer::tensor::TensorShape;

use super::matmul_helper::MatMulComputeHelper;

fn shape(dims: &[usize]) -> TensorShape {
    TensorShape::new(dims).expect("shape")
}

fn refusal(left: &[usize], right: &[usize], trans: (bool, bool), batch: (bool, bool)) -> String {
    match MatMulComputeHelper::compute(&shape(left), &shape(right), trans, batch) {
        Ok(_) => panic!("{left:?} × {right:?} multiplied"),
        Err(e) => e.to_string(),
    }
}

const PLAIN: (bool, bool) = (false, false);

#[test]
fn scalars_are_refused() {
    for (left, right) in [(&[][..], &[2][..]), (&[2], &[])] {
        assert!(refusal(left, right, PLAIN, PLAIN).contains("must be >= 1"), "{left:?} {right:?}");
    }
}

#[test]
fn mismatched_inner_dimensions_are_refused() {
    // Folded into one matrix, general, 1-D left, 1-D right.
    for (left, right, trans) in [
        (&[2, 3, 4][..], &[5, 6][..], PLAIN),
        (&[2, 3, 4], &[5, 6], (false, true)),
        (&[2, 4], &[3, 5, 6], PLAIN),
        (&[4], &[3, 5], PLAIN),
        (&[3, 4], &[5], PLAIN),
    ] {
        assert!(
            refusal(left, right, trans, PLAIN).contains("MatMul dimension mismatch"),
            "{left:?} {right:?}"
        );
    }
}

#[test]
fn batches_that_do_not_broadcast_are_refused() {
    assert!(
        refusal(&[2, 3, 4], &[3, 4, 5], PLAIN, PLAIN).contains("operand cannot broadcast on dim 0")
    );
    assert!(refusal(&[3, 3, 4], &[2, 4, 5], PLAIN, PLAIN).contains("cannot broadcast on dim 0"));
}

#[test]
fn batch_transposes_need_operands_of_one_rank_of_three_or_more() {
    for (left, right) in [(&[2, 3, 4][..], &[2, 4, 5, 1][..]), (&[3, 4], &[4, 5])] {
        assert!(
            refusal(left, right, PLAIN, (true, false))
                .contains("should have same rank and rank >= 3"),
            "{left:?} {right:?}"
        );
    }
}
