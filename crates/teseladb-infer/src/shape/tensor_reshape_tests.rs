//! Tests of the inference of `Reshape`, `Shape` and `Concat` (026 FR-120) in every version the executor runs, with the
//! refusals the translated cases do not reach.

use super::tensor_tests::{F32, I64, first, i64s, op, param, refusal, some};
use super::tests::OneNode;
use crate::tensor::Dim;

fn reshape(version: i64, data: Vec<Dim>, target: &[i64]) -> OneNode {
    op("Reshape").version(version).input_dims("x", F32, Some(data)).weight(
        "shape",
        I64,
        &[target.len()],
        i64s(target),
    )
}

fn sizes(d: &[usize]) -> Vec<Dim> {
    d.iter().map(|&v| Dim::Value(v)).collect()
}

#[test]
fn reshape_infers_the_minus_one_and_copies_the_zeros() {
    for version in [7, 14] {
        assert_eq!(
            first(&reshape(version, sizes(&[2, 3, 4]), &[0, -1])),
            some(F32, &[2, 12]),
            "{version}"
        );
        assert_eq!(
            first(&reshape(version, vec![param("n"), Dim::Value(6)], &[0, 2, 3])),
            Some((F32, Some(vec![param("n"), Dim::Value(2), Dim::Value(3)]))),
            "{version}"
        );
        // A named size the zero does not copy leaves the minus one unknown.
        assert_eq!(
            first(&reshape(version, vec![param("n"), Dim::Value(6)], &[-1, 3])),
            Some((F32, Some(vec![Dim::Unknown, Dim::Value(3)]))),
            "{version}"
        );
        assert_eq!(
            first(&reshape(version, vec![Dim::Unknown, Dim::Value(6)], &[0, -1])),
            Some((F32, Some(vec![Dim::Unknown, Dim::Value(6)]))),
            "{version}"
        );
        assert_eq!(
            refusal(&reshape(version, sizes(&[2, 3]), &[-2, 3])),
            "[ShapeInferenceError] Invalid dimension value: -2"
        );
        assert_eq!(
            refusal(&reshape(version, sizes(&[2, 3]), &[-1, 4])),
            "[ShapeInferenceError] Dimension could not be inferred: incompatible shapes"
        );
        assert_eq!(
            refusal(&reshape(version, sizes(&[2, 3]), &[i64::MAX, 2])),
            "[ShapeInferenceError] Dimension product overflow in Reshape"
        );
        let unshaped = op("Reshape").version(version).input_dims("x", F32, None).weight(
            "shape",
            I64,
            &[2],
            i64s(&[0, 3]),
        );
        assert_eq!(
            first(&unshaped),
            Some((F32, Some(vec![Dim::Unknown, Dim::Value(3)]))),
            "{version}"
        );
        let dynamic =
            op("Reshape").version(version).input("x", F32, &[6]).input("shape", I64, &[2]);
        assert!(first(&dynamic).is_some_and(|t| t.0 == F32), "{version}");
    }
}

#[test]
fn reshape_messages_differ_between_versions() {
    assert_eq!(
        refusal(&reshape(7, sizes(&[2, 3]), &[-1, -1])),
        "[ShapeInferenceError] Target shape may not have multiple -1 dimensions"
    );
    assert_eq!(
        refusal(&reshape(14, sizes(&[2, 3]), &[-1, -1])),
        "[ShapeInferenceError] Target shape may not have multiple -1 dimensions."
    );
    assert_eq!(
        refusal(&reshape(7, sizes(&[2]), &[0, 0])),
        "[ShapeInferenceError] Invalid position of 0"
    );
    assert_eq!(
        refusal(&reshape(14, sizes(&[2]), &[0, 0])),
        "[ShapeInferenceError] Invalid position of 0."
    );
    assert_eq!(
        refusal(&reshape(14, sizes(&[2, 0]), &[-1, 0]).int("allowzero", 1)),
        "[ShapeInferenceError] Invalid Target shape product of 0. Product cannot be 0 in combination with -1"
    );
    assert_eq!(
        refusal(&reshape(7, sizes(&[0, 3]), &[0, -1])),
        "[ShapeInferenceError] Invalid Target shape product of 0"
    );
    // A size of the input past the range of the format's integers cannot enter the product.
    let huge = vec![Dim::Value(usize::MAX)];
    for target in [[0], [-1]] {
        assert_eq!(
            refusal(&reshape(14, huge.clone(), &target)),
            "[ShapeInferenceError] Dimension product overflow in Reshape"
        );
    }
    // With allowzero a zero is a size of zero.
    assert_eq!(
        first(&reshape(14, sizes(&[0, 3]), &[3, 0]).int("allowzero", 1)),
        some(F32, &[3, 0])
    );
}

#[test]
fn shape_counts_the_rank_between_start_and_end() {
    let shape = |version: i64| op("Shape").version(version).input("x", F32, &[2, 3, 4]);
    assert_eq!(first(&shape(7)), some(I64, &[3]));
    assert_eq!(first(&shape(15).int("start", -2)), some(I64, &[2]));
    assert_eq!(first(&shape(15).int("start", 1).int("end", -5)), some(I64, &[0]));
    for version in [7, 15] {
        let unshaped = op("Shape").version(version).input_dims("x", F32, None);
        assert_eq!(first(&unshaped), Some((I64, Some(vec![Dim::Unknown]))), "{version}");
    }
}

fn concat(version: i64, a: &[usize], b: &[usize]) -> OneNode {
    op("Concat").version(version).input("a", F32, a).input("b", F32, b)
}

#[test]
fn concat_4_adds_the_axis_and_refuses_an_axis_past_the_rank() {
    assert_eq!(first(&concat(7, &[2, 3], &[4, 3]).int("axis", 0)), some(F32, &[6, 3]));
    assert_eq!(
        refusal(&concat(7, &[2, 3], &[4, 3]).int("axis", 2)),
        "[ShapeInferenceError] rank must be greater than axis"
    );
    assert_eq!(
        refusal(&concat(7, &[2, 3], &[4]).int("axis", 0)),
        "[ShapeInferenceError] All inputs to Concat must have same rank"
    );
    // A negative axis is not the first version's: the shape stays unknown.
    assert_eq!(first(&concat(7, &[2, 3], &[4, 3]).int("axis", -1)), Some((F32, None)));
    // The axis is required: the inference refuses a node without it.
    for version in [7, 13] {
        assert_eq!(
            refusal(&concat(version, &[2, 3], &[4, 3])),
            "[ShapeInferenceError] Required attribute axis is missing",
            "{version}"
        );
    }
}

#[test]
fn concat_11_counts_negative_axes_and_names_the_input_of_another_rank() {
    assert_eq!(first(&concat(13, &[2, 3], &[2, 5]).int("axis", -1)), some(F32, &[2, 8]));
    for axis in [2, -3] {
        assert_eq!(
            refusal(&concat(13, &[2, 3], &[2, 3]).int("axis", axis)),
            "[ShapeInferenceError] axis must be in [-rank, rank-1]."
        );
    }
    assert_eq!(
        refusal(&concat(13, &[2, 3], &[2]).int("axis", 0)),
        "[ShapeInferenceError] All inputs to Concat must have same rank. Input 1 has rank 1 != 2"
    );
    let one = op("Concat").input_dims("a", F32, Some(vec![param("n")])).int("axis", 0);
    assert_eq!(first(&one), Some((F32, Some(vec![param("n")]))));
    let named = op("Concat")
        .input_dims("a", F32, Some(vec![param("n")]))
        .input("b", F32, &[2])
        .int("axis", 0);
    assert_eq!(first(&named), Some((F32, Some(vec![Dim::Unknown]))));
    let unshaped = op("Concat").input_dims("a", F32, None).input("b", F32, &[2]).int("axis", 0);
    assert_eq!(first(&unshaped), Some((F32, None)));
}
