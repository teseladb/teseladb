//! Tests of the inference of `Split`, `Transpose`, `Gather`, `Squeeze` and `Unsqueeze` (026 FR-120) in every version
//! the executor runs, with the refusals the translated cases do not reach.

use super::tensor_tests::{F32, I64, first, i64s, op, param, refusal, some};
use super::tests::OneNode;
use crate::tensor::Dim;

fn split(version: i64, dims: Vec<Dim>, outputs: &[&'static str]) -> OneNode {
    op("Split").version(version).input_dims("x", F32, Some(dims)).outputs(outputs)
}

fn sizes(d: &[usize]) -> Vec<Dim> {
    d.iter().map(|&v| Dim::Value(v)).collect()
}

fn shapes(node: &OneNode) -> Vec<Option<Vec<Dim>>> {
    node.infer().expect("infers").into_iter().map(|o| o.and_then(|t| t.1)).collect()
}

#[test]
fn split_2_splits_evenly_or_by_its_attribute() {
    let two = ["a", "b"];
    assert_eq!(shapes(&split(7, sizes(&[6, 2]), &two)), vec![Some(sizes(&[3, 2])); 2]);
    assert_eq!(
        shapes(&split(7, sizes(&[6, 2]), &two).ints("split", &[4, 2])),
        vec![Some(sizes(&[4, 2])), Some(sizes(&[2, 2]))]
    );
    assert_eq!(
        refusal(&split(7, sizes(&[5, 2]), &two)),
        "[ShapeInferenceError] The input is not evenly splittable"
    );
    assert_eq!(
        refusal(&split(7, sizes(&[6, 2]), &two).ints("split", &[4, 1])),
        "[ShapeInferenceError] Mismatch between the sum of 'split' (5) and the split dimension of the input (6)"
    );
    assert_eq!(
        refusal(&split(7, sizes(&[6, 2]), &two).ints("split", &[2, 2, 2])),
        "[ShapeInferenceError] Mismatch between number of splits (3) and outputs (2)"
    );
    assert_eq!(
        refusal(&split(7, sizes(&[6, 2]), &two).int("axis", 2)),
        "[TypeInferenceError] Invalid value of attribute 'axis'. Rank=2 Value=2"
    );
    // A named size along the axis leaves it unknown in every output.
    assert_eq!(
        shapes(&split(7, vec![param("n"), Dim::Value(2)], &two)),
        vec![Some(vec![Dim::Unknown, Dim::Value(2)]); 2]
    );
    let unshaped = op("Split").version(7).input_dims("x", F32, None).outputs(&two);
    assert_eq!(shapes(&unshaped), vec![None, None]);
}

#[test]
fn split_13_reads_its_sizes_from_an_input() {
    let two = ["a", "b"];
    let node = split(13, sizes(&[6]), &two).weight("split", I64, &[2], i64s(&[1, 5]));
    assert_eq!(shapes(&node), vec![Some(sizes(&[1])), Some(sizes(&[5]))]);
    assert_eq!(shapes(&split(13, sizes(&[6]), &two)), vec![Some(sizes(&[3])); 2]);
    let dynamic = split(13, sizes(&[6]), &two).input("split", I64, &[2]);
    assert_eq!(shapes(&dynamic), vec![None, None]);
}

#[test]
fn split_18_takes_its_sizes_or_its_number_of_outputs() {
    let three = ["a", "b", "c"];
    assert_eq!(
        shapes(&split(18, sizes(&[7]), &three).int("num_outputs", 3)),
        vec![Some(sizes(&[3])), Some(sizes(&[3])), Some(sizes(&[1]))]
    );
    assert_eq!(
        shapes(&split(18, sizes(&[6]), &three).int("num_outputs", 3)),
        vec![Some(sizes(&[2])); 3]
    );
    let node = split(18, sizes(&[6]), &three).weight("split", I64, &[3], i64s(&[1, 2, 3]));
    assert_eq!(shapes(&node), vec![Some(sizes(&[1])), Some(sizes(&[2])), Some(sizes(&[3]))]);
    let both = split(18, sizes(&[6]), &three)
        .weight("split", I64, &[3], i64s(&[1, 2, 3]))
        .int("num_outputs", 3);
    assert_eq!(
        refusal(&both),
        "[ShapeInferenceError] Both 'split' input and 'num_outputs' attribute were given"
    );
    assert_eq!(
        refusal(&split(18, sizes(&[6]), &three)),
        "[ShapeInferenceError] Neither 'split' input nor 'num_outputs' attribute has been given"
    );
    assert_eq!(
        refusal(&split(18, sizes(&[6]), &three).int("num_outputs", 0)),
        "[ShapeInferenceError] Attribute `num_outputs` value cannot be lower than 1"
    );
    assert_eq!(
        refusal(&split(18, sizes(&[6]), &three).int("num_outputs", 2)),
        "[ShapeInferenceError] Mismatch between number of splits (2) and outputs (3)"
    );
    let dynamic = split(18, sizes(&[6]), &three).input("split", I64, &[3]);
    assert_eq!(shapes(&dynamic), vec![None, None, None]);
}

#[test]
fn transpose_refuses_a_permutation_out_of_range_or_repeated() {
    let node = || op("Transpose").input_dims("x", F32, Some(vec![Dim::Value(2), param("n")]));
    assert_eq!(
        refusal(&node().ints("perm", &[0, 2])),
        "[TypeInferenceError] Invalid attribute perm {0, 2}, input shape = {2, 0}"
    );
    assert_eq!(
        refusal(&node().ints("perm", &[1, 1])),
        "[TypeInferenceError] Attribute perm for Transpose has repeated value: 1"
    );
    assert_eq!(
        refusal(&op("Transpose").input("x", F32, &[]).ints("perm", &[0])),
        "[TypeInferenceError] Invalid attribute perm {0}, input shape = {"
    );
}

#[test]
fn gather_needs_data_of_some_rank_and_an_axis_in_it() {
    let gather = |data: &[usize]| op("Gather").input("data", F32, data).input("i", I64, &[4]);
    assert_eq!(refusal(&gather(&[])), "[ShapeInferenceError] data tensor must have rank >= 1");
    for axis in [2, -3] {
        assert_eq!(
            refusal(&gather(&[2, 3]).int("axis", axis)),
            "[ShapeInferenceError] axis must be in [-r, r-1]"
        );
    }
    assert_eq!(first(&gather(&[2, 3]).int("axis", -1)), some(F32, &[2, 4]));
    let unshaped = op("Gather").input_dims("data", F32, None).input("i", I64, &[4]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

fn squeeze(version: i64, dims: Vec<Dim>) -> OneNode {
    op("Squeeze").version(version).input_dims("x", F32, Some(dims))
}

#[test]
fn squeeze_drops_the_axes_of_size_one_in_every_version() {
    let one_two_one = || sizes(&[1, 2, 1]);
    for version in [7, 11, 13] {
        assert_eq!(first(&squeeze(version, one_two_one())), some(F32, &[2]), "{version}");
        // A named size: no axis is known to be of size one.
        assert_eq!(
            first(&squeeze(version, vec![param("n"), Dim::Value(1)])),
            Some((F32, None)),
            "{version}"
        );
        let unshaped = op("Squeeze").version(version).input_dims("x", F32, None);
        assert_eq!(first(&unshaped), Some((F32, None)), "{version}");
    }
    assert_eq!(first(&squeeze(7, one_two_one()).ints("axes", &[0])), some(F32, &[2, 1]));
    assert_eq!(
        refusal(&squeeze(7, one_two_one()).ints("axes", &[1])),
        "[ShapeInferenceError] Dimension of input 1 must be 1 instead of 2"
    );
    assert_eq!(first(&squeeze(11, one_two_one()).ints("axes", &[-1])), some(F32, &[1, 2]));
    assert_eq!(
        refusal(&squeeze(11, one_two_one()).ints("axes", &[1])),
        "[ShapeInferenceError] Dimension of input 1 must be 1 instead of 2"
    );
    let axes = |a: &[i64]| squeeze(13, one_two_one()).weight("axes", I64, &[a.len()], i64s(a));
    assert_eq!(first(&axes(&[-3])), some(F32, &[2, 1]));
    assert_eq!(
        refusal(&axes(&[3])),
        "[ShapeInferenceError] Unexpected axis value: 3. Expected range [-3, 3)"
    );
    assert_eq!(first(&squeeze(13, one_two_one()).input("axes", I64, &[1])), Some((F32, None)));
}

fn unsqueeze(version: i64, dims: &[usize]) -> OneNode {
    op("Unsqueeze").version(version).input("x", F32, dims)
}

#[test]
fn unsqueeze_inserts_ones_in_every_version() {
    assert_eq!(first(&unsqueeze(7, &[2, 3]).ints("axes", &[2, 0])), some(F32, &[1, 2, 1, 3]));
    assert_eq!(first(&unsqueeze(11, &[2, 3]).ints("axes", &[-1])), some(F32, &[2, 3, 1]));
    assert_eq!(
        refusal(&unsqueeze(11, &[2, 3]).ints("axes", &[0, 0])),
        "[ShapeInferenceError] 'axes' attribute must not contain any duplicates"
    );
    for axis in [3, -4] {
        assert_eq!(
            refusal(&unsqueeze(11, &[2, 3]).ints("axes", &[axis])),
            "[ShapeInferenceError] values in 'axes' are beyond the bounds of the computed output shape"
        );
    }
    let axes = |a: &[i64]| unsqueeze(13, &[2, 3]).weight("axes", I64, &[a.len()], i64s(a));
    assert_eq!(first(&axes(&[0, -1])), some(F32, &[1, 2, 3, 1]));
    assert_eq!(
        refusal(&axes(&[1, -3])),
        "[ShapeInferenceError] Axis -3 is referred to more than once."
    );
    assert_eq!(first(&unsqueeze(13, &[2]).input("axes", I64, &[1])), Some((F32, None)));
    for version in [7, 11, 13] {
        let unshaped = op("Unsqueeze").version(version).input_dims("x", F32, None);
        let unshaped = if version == 13 {
            unshaped.weight("axes", I64, &[1], i64s(&[0]))
        } else {
            unshaped.ints("axes", &[0])
        };
        assert_eq!(first(&unshaped), Some((F32, None)), "{version}");
    }
}
