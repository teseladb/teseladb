//! Tests of the inference of the standard family `tensor` (026 FR-120) beyond the translated cases: the versions and
//! the refusals the cases do not reach, each with the format's message.

use super::tests::{Inferred, OneNode, fixed};
use crate::tensor::{DataType, Dim};

pub(super) const F32: DataType = DataType::F32;
pub(super) const I32: DataType = DataType::I32;
pub(super) const I64: DataType = DataType::I64;
pub(super) const BOOL: DataType = DataType::Bool;

pub(super) fn some(dtype: DataType, dims: &[usize]) -> Option<Inferred> {
    Some((dtype, fixed(dims)))
}

pub(super) fn first(node: &OneNode) -> Option<Inferred> {
    node.infer().expect("infers").swap_remove(0)
}

pub(super) fn refusal(node: &OneNode) -> String {
    node.infer().expect_err("refused").reason()
}

pub(super) fn i64s(values: &[i64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub(super) fn op(name: &'static str) -> OneNode {
    OneNode::new("", name)
}

pub(super) fn param(name: &str) -> Dim {
    Dim::Param(name.to_string())
}

#[test]
fn bit_cast_needs_types_of_the_same_width() {
    let node = op("BitCast").version(26).input("x", F32, &[2]);
    assert_eq!(
        refusal(&node.int("to", 7)),
        "[ShapeInferenceError] BitCast requires input and output types to have the same bit-width, but input type has \
         32 bits and output type has 64 bits."
    );
    let node = op("BitCast").version(26).input("x", F32, &[2]).int("to", 6);
    assert_eq!(first(&node), some(I32, &[2]));
}

#[test]
fn compress_leaves_the_compressed_axis_unknown() {
    let compress = |dims: &[usize]| op("Compress").input("x", F32, dims).input("c", BOOL, &[3]);
    assert_eq!(
        first(&compress(&[2, 3]).int("axis", -1)),
        Some((F32, Some(vec![Dim::Value(2), Dim::Unknown])))
    );
    assert_eq!(first(&compress(&[2, 3])), Some((F32, Some(vec![Dim::Unknown]))));
    assert_eq!(
        refusal(&compress(&[]).int("axis", 0)),
        "[ShapeInferenceError] Indices tensor must have rank >= 1"
    );
    for axis in [2, -3] {
        assert_eq!(
            refusal(&compress(&[2, 3]).int("axis", axis)),
            "[ShapeInferenceError] 'axis' must be in [-rank(indices), rank(indices)-1]"
        );
    }
    let unshaped = op("Compress").input_dims("x", F32, None).input("c", BOOL, &[3]).int("axis", 0);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn gather_nd_counts_the_batch_and_refuses_too_long_indices() {
    let node = |data: &[usize], indices: Vec<Dim>| {
        op("GatherND").input("data", F32, data).input_dims("indices", I64, Some(indices))
    };
    let fixed_dims = |d: &[usize]| d.iter().map(|&v| Dim::Value(v)).collect::<Vec<_>>();
    assert_eq!(
        first(&node(&[2, 3, 4], fixed_dims(&[2, 1])).int("batch_dims", 1)),
        some(F32, &[2, 4])
    );
    assert_eq!(
        refusal(&node(&[2, 3], fixed_dims(&[5, 3]))),
        "[ShapeInferenceError] Last dimension of `indices` input tensor in GatherND op must not be larger than the \
         rank of `data` tensor"
    );
    assert_eq!(
        refusal(&node(&[], fixed_dims(&[5, 1]))),
        "[ShapeInferenceError] Both `data` and `indices` input tensors in GatherND op need to have rank larger than 0."
    );
    // A last dimension that is not a number leaves the shape unknown.
    assert_eq!(first(&node(&[2, 3], vec![Dim::Value(5), param("k")])), Some((F32, None)));
}

#[test]
fn is_inf_and_is_nan_give_booleans_of_the_input_shape() {
    for name in ["IsInf", "IsNaN"] {
        assert_eq!(first(&op(name).input("x", F32, &[2, 3])), some(BOOL, &[2, 3]), "{name}");
        assert_eq!(first(&op(name).input_dims("x", F32, None)), Some((BOOL, None)), "{name}");
    }
}

fn one_hot(indices: &[usize], depth: &[usize], values: &[usize]) -> OneNode {
    op("OneHot")
        .input("indices", I64, indices)
        .input("depth", I64, depth)
        .input("values", F32, values)
}

#[test]
fn one_hot_checks_depth_and_values_and_inserts_the_depth_at_the_axis() {
    let refused = |node: OneNode| refusal(&node);
    assert_eq!(
        refused(one_hot(&[3], &[1, 1], &[2])),
        "[TypeInferenceError] Input 'depth' must be a scalar or rank 1 tensor."
    );
    assert_eq!(
        refused(one_hot(&[3], &[2], &[2])),
        "[TypeInferenceError] Input 'depth' must have exactly one element."
    );
    assert_eq!(
        refused(one_hot(&[3], &[], &[2, 1])),
        "[TypeInferenceError] Input 'values' must be rank 1 tensor."
    );
    assert_eq!(
        refused(one_hot(&[3], &[], &[3])),
        "[TypeInferenceError] Input 'values' must have exactly two elements."
    );
    assert_eq!(
        refused(one_hot(&[], &[], &[2])),
        "[ShapeInferenceError] Indices tensor must have rank >= 1"
    );
    assert_eq!(
        refused(one_hot(&[3], &[], &[2]).int("axis", 2)),
        "[ShapeInferenceError] 'axis' must be in [-rank(indices), rank(indices)-1]"
    );
    assert_eq!(
        first(&one_hot(&[3], &[1], &[2])),
        Some((F32, Some(vec![Dim::Value(3), Dim::Unknown])))
    );
    let constant = |dtype: DataType, bytes: Vec<u8>| {
        op("OneHot").input("indices", I64, &[3]).weight("depth", dtype, &[], bytes).input(
            "values",
            F32,
            &[2],
        )
    };
    assert_eq!(first(&constant(I64, i64s(&[4])).int("axis", 0)), some(F32, &[4, 3]));
    assert_eq!(first(&constant(F32, 4.0f32.to_le_bytes().to_vec())), some(F32, &[3, 4]));
    assert_eq!(
        first(&constant(DataType::F64, 4.0f64.to_le_bytes().to_vec())),
        Some((F32, Some(vec![Dim::Value(3), Dim::Unknown])))
    );
    let unshaped = op("OneHot").input_dims("indices", I64, None).input("depth", I64, &[]).input(
        "values",
        F32,
        &[2],
    );
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn pad_2_reads_its_pads_from_the_attribute() {
    let pad = |dims: Vec<Dim>| op("Pad").version(7).input_dims("x", F32, Some(dims));
    let two = vec![Dim::Value(2), param("n")];
    assert_eq!(
        first(&pad(two.clone()).ints("pads", &[1, 0, 1, 1])),
        Some((F32, Some(vec![Dim::Value(4), Dim::Unknown])))
    );
    assert_eq!(
        refusal(&pad(two).ints("pads", &[1, 1])),
        "[ShapeInferenceError] Attribute pads has incorrect length"
    );
    let unshaped = op("Pad").version(7).input_dims("x", F32, None).ints("pads", &[1, 1]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn pad_11_checks_its_constant_pads_and_keeps_an_unpadded_named_size() {
    let pad = || op("Pad").version(13).input_dims("x", F32, Some(vec![Dim::Value(2), param("n")]));
    assert_eq!(
        first(&pad().weight("pads", I64, &[4], i64s(&[1, 0, 1, 0]))),
        Some((F32, Some(vec![Dim::Value(4), param("n")])))
    );
    assert_eq!(
        refusal(&pad().weight("pads", I64, &[2], i64s(&[1, 1]))),
        "[ShapeInferenceError] Pads has incorrect number of values"
    );
    assert_eq!(
        refusal(&pad().weight("pads", I64, &[2, 2], i64s(&[1, 1, 1, 1]))),
        "[ShapeInferenceError] 'pads' input must be a 1D (shape: [2 * input_rank]) tensor of type int64"
    );
    assert_eq!(
        first(&pad().input("pads", I64, &[4])),
        Some((F32, Some(vec![Dim::Unknown, Dim::Unknown])))
    );
    let unshaped = op("Pad").version(13).input_dims("x", F32, None).input("pads", I64, &[4]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn pad_18_pads_the_axes_it_is_given() {
    let pad = || op("Pad").version(18).input("x", F32, &[2, 3]);
    let node = pad().weight("pads", I64, &[2], i64s(&[1, 2])).missing().weight(
        "axes",
        I64,
        &[1],
        i64s(&[-1]),
    );
    assert_eq!(first(&node), some(F32, &[2, 6]));
    let node = pad().weight("pads", I64, &[4], i64s(&[1, 2, 0, 0])).missing().weight(
        "axes",
        I64,
        &[1],
        i64s(&[1]),
    );
    assert_eq!(
        refusal(&node),
        "[ShapeInferenceError] Pads has incorrect number of values. Expected 2 * 1 values. Got 4 values."
    );
    // Axes from an input leave the shape unknown; no axes leave every size unknown.
    let node = pad().weight("pads", I64, &[2], i64s(&[1, 2])).missing().input("axes", I64, &[1]);
    assert_eq!(first(&node), Some((F32, None)));
    let node =
        pad().weight("pads", I64, &[0], Vec::new()).missing().weight("axes", I64, &[0], Vec::new());
    assert_eq!(first(&node), Some((F32, Some(vec![Dim::Unknown, Dim::Unknown]))));
    let unshaped =
        op("Pad").version(18).input_dims("x", F32, None).weight("pads", I64, &[2], i64s(&[1, 2]));
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn reverse_sequence_needs_a_batch_of_sequences_and_their_lengths() {
    let node = |x: &[usize], lens: &[usize]| {
        op("ReverseSequence").input("x", F32, x).input("lens", I64, lens)
    };
    assert_eq!(first(&node(&[4, 2, 3], &[2])), some(F32, &[4, 2, 3]));
    assert_eq!(refusal(&node(&[4], &[2])), "[ShapeInferenceError] 'input' must have rank >= 2");
    assert_eq!(
        refusal(&node(&[4, 2], &[2, 1])),
        "[ShapeInferenceError] 'sequence_lens' must have rank of 1"
    );
    let unshaped = op("ReverseSequence").input_dims("x", F32, None).input("lens", I64, &[2]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

fn tensor_scatter(cache: &[usize], update: &[usize]) -> OneNode {
    op("TensorScatter").version(24).input("cache", F32, cache).input("update", F32, update)
}

#[test]
fn tensor_scatter_unifies_the_cache_and_the_update_outside_the_axis() {
    assert_eq!(first(&tensor_scatter(&[2, 8, 4], &[2, 1, 4])), some(F32, &[2, 8, 4]));
    assert_eq!(
        first(&tensor_scatter(&[2, 8, 4], &[2, 1, 4]).input("idx", I64, &[2])),
        some(F32, &[2, 8, 4])
    );
    assert_eq!(
        refusal(&tensor_scatter(&[2, 8, 4], &[2, 4])),
        "[ShapeInferenceError] past_cache and update must have the same rank. past_cache_rank=3, update_rank=2"
    );
    assert_eq!(
        refusal(&tensor_scatter(&[2, 8, 4], &[2, 1, 4]).int("axis", 0)),
        "[ShapeInferenceError] axis 0 is out of range for rank 3"
    );
    assert_eq!(
        refusal(&tensor_scatter(&[2, 8, 4], &[2, 1, 4]).int("axis", 3)),
        "[ShapeInferenceError] axis 3 is out of range for rank 3"
    );
    assert!(refusal(&tensor_scatter(&[2, 8, 4], &[3, 1, 4])).contains("[ShapeInferenceError]"));
    let unshaped =
        op("TensorScatter").version(24).input_dims("cache", F32, None).input("update", F32, &[2]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn tile_multiplies_each_size_by_its_constant_repeat() {
    let tile = |repeats: OneNode| repeats;
    let base = || op("Tile").input_dims("x", F32, Some(vec![Dim::Value(2), param("n")]));
    assert_eq!(
        first(&tile(base().weight("r", I64, &[2], i64s(&[3, 2])))),
        Some((F32, Some(vec![Dim::Value(6), Dim::Unknown])))
    );
    assert_eq!(
        refusal(&base().weight("r", I64, &[1], i64s(&[3]))),
        "[ShapeInferenceError] 'Repeats' input has incorrect number of values. The number of values in 'repeats' \
         must be equal to the number of input dimensions."
    );
    assert_eq!(
        refusal(&base().weight("r", I64, &[1, 2], i64s(&[3, 2]))),
        "[ShapeInferenceError] 'Repeats' input must be 1D tensor of type int64"
    );
    assert_eq!(
        first(&base().input("r", I64, &[2])),
        Some((F32, Some(vec![Dim::Unknown, Dim::Unknown])))
    );
    let unshaped = op("Tile").input_dims("x", F32, None).input("r", I64, &[2]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

#[test]
fn standard_trilu_and_unique_check_their_input() {
    assert_eq!(
        refusal(&op("Trilu").input("x", F32, &[3])),
        "[ShapeInferenceError] Input rank must be >= 2."
    );
    assert_eq!(first(&op("Trilu").input_dims("x", F32, None)), Some((F32, None)));
    let unique = |axis: i64| {
        op("Unique").input("x", F32, &[2, 3]).int("axis", axis).outputs(&["y", "i", "inv", "c"])
    };
    let out = unique(-1).infer().expect("infers");
    assert_eq!(out[0], Some((F32, Some(vec![Dim::Value(2), Dim::Unknown]))));
    assert_eq!(out[3], Some((I64, Some(vec![Dim::Unknown]))));
    for axis in [2, -3] {
        assert_eq!(
            refusal(&unique(axis)),
            "[ShapeInferenceError] Invalid value for attribute axis"
        );
    }
    let out = op("Unique").input_dims("x", F32, None).int("axis", 0).infer().expect("infers");
    assert_eq!(out[0], Some((F32, None)));
}

fn slice_1(dims: Vec<Dim>) -> OneNode {
    op("Slice").version(7).input_dims("x", F32, Some(dims))
}

fn fixed_dims(d: &[usize]) -> Vec<Dim> {
    d.iter().map(|&v| Dim::Value(v)).collect()
}

#[test]
fn slice_1_reads_starts_ends_and_axes_from_attributes() {
    let x = || slice_1(fixed_dims(&[4, 5, 6]));
    assert_eq!(
        first(&x().ints("starts", &[1, -2]).ints("ends", &[3, -1]).ints("axes", &[0, 2])),
        some(F32, &[2, 5, 1])
    );
    // An end past the size is clamped; a start past the end gives no shape for the axis.
    assert_eq!(
        first(&x().ints("starts", &[3]).ints("ends", &[1])),
        Some((F32, Some(vec![Dim::Unknown, Dim::Value(5), Dim::Value(6)])))
    );
    assert_eq!(
        first(&x().ints("starts", &[-9]).ints("ends", &[2])),
        Some((F32, Some(vec![Dim::Unknown, Dim::Value(5), Dim::Value(6)])))
    );
    // A named size stays unknown.
    assert_eq!(
        first(&slice_1(vec![param("n"), Dim::Value(5)]).ints("starts", &[0]).ints("ends", &[1])),
        Some((F32, Some(vec![Dim::Unknown, Dim::Value(5)])))
    );
    // Negative axes leave every size unknown; unsorted ones leave no shape.
    assert_eq!(
        first(&x().ints("starts", &[0]).ints("ends", &[1]).ints("axes", &[-1])),
        Some((F32, Some(vec![Dim::Unknown; 3])))
    );
    assert_eq!(
        first(&x().ints("starts", &[0, 0]).ints("ends", &[1, 1]).ints("axes", &[2, 0])),
        Some((F32, None))
    );
    assert_eq!(
        refusal(&x().ints("starts", &[0, 0]).ints("ends", &[1])),
        "[ShapeInferenceError] Incorrect or missing attribute value for starts and ends"
    );
    assert_eq!(
        refusal(&x().ints("starts", &[0]).ints("ends", &[1]).ints("axes", &[0, 1])),
        "[ShapeInferenceError] Attribute axes has incorrect length"
    );
    let unshaped =
        op("Slice").version(7).input_dims("x", F32, None).ints("starts", &[0]).ints("ends", &[1]);
    assert_eq!(first(&unshaped), Some((F32, None)));
}

/// A `Slice` of a version from 10 with constant starts, ends, axes and steps (an empty list leaves one out).
fn slice(
    version: i64,
    dims: &[usize],
    starts: &[i64],
    ends: &[i64],
    axes: &[i64],
    steps: &[i64],
) -> OneNode {
    let mut node = op("Slice")
        .version(version)
        .input("x", F32, dims)
        .weight("starts", I64, &[starts.len()], i64s(starts))
        .weight("ends", I64, &[ends.len()], i64s(ends));
    if !axes.is_empty() || !steps.is_empty() {
        node = node.weight("axes", I64, &[axes.len()], i64s(axes));
    }
    if !steps.is_empty() {
        node = node.weight("steps", I64, &[steps.len()], i64s(steps));
    }
    node
}

#[test]
fn slice_10_counts_the_elements_of_each_step() {
    assert_eq!(first(&slice(10, &[10, 4], &[1], &[8], &[0], &[3])), some(F32, &[3, 4]));
    assert_eq!(first(&slice(10, &[10, 4], &[-1], &[-11], &[0], &[-2])), some(F32, &[5, 4]));
    assert_eq!(first(&slice(10, &[0, 4], &[0], &[1], &[0], &[1])), some(F32, &[0, 4]));
    assert_eq!(first(&slice(10, &[10, 4], &[0], &[3], &[], &[])), some(F32, &[3, 4]));
    let refused = |node: OneNode| refusal(&node);
    assert_eq!(
        refused(slice(10, &[10], &[0], &[3], &[0], &[0])),
        "[ShapeInferenceError] 'step' cannot be 0"
    );
    assert_eq!(
        refused(slice(10, &[10], &[0], &[3], &[1], &[1])),
        "[ShapeInferenceError] Input axes has invalid data"
    );
    assert_eq!(
        refused(slice(10, &[10, 4], &[0, 0], &[3, 3], &[0, -2], &[1, 1])),
        "[ShapeInferenceError] 'axes' has duplicates"
    );
    assert_eq!(
        refused(slice(10, &[10, 4], &[0, 0], &[3, 3], &[0, 1], &[1])),
        "[ShapeInferenceError] Input steps has incorrect length"
    );
    assert_eq!(
        refused(slice(10, &[10, 4], &[0, 0], &[3], &[0], &[])),
        "[ShapeInferenceError] Incorrect or missing input value for starts and ends"
    );
    assert_eq!(
        refused(slice(10, &[10, 4], &[0], &[3], &[0, 1], &[])),
        "[ShapeInferenceError] Input axes has incorrect length"
    );
    let named = op("Slice")
        .version(10)
        .input_dims("x", F32, Some(vec![param("n")]))
        .weight("starts", I64, &[1], i64s(&[0]))
        .weight("ends", I64, &[1], i64s(&[1]));
    assert_eq!(first(&named), Some((F32, Some(vec![Dim::Unknown]))));
    // Starts of another type than integers are refused; starts from an input leave every size unknown.
    let floats = op("Slice")
        .version(10)
        .input("x", F32, &[4])
        .weight("starts", F32, &[1], 0f32.to_le_bytes().to_vec())
        .weight("ends", F32, &[1], 1f32.to_le_bytes().to_vec());
    assert!(floats.infer().is_err());
    let dynamic = op("Slice").version(10).input("x", F32, &[4]).input("starts", I64, &[1]).input(
        "ends",
        I64,
        &[1],
    );
    assert_eq!(first(&dynamic), Some((F32, Some(vec![Dim::Unknown]))));
}

#[test]
fn slice_13_checks_its_axes_and_steps() {
    let refused = |node: OneNode| refusal(&node);
    assert_eq!(
        refused(slice(13, &[10, 4], &[0], &[3], &[2], &[1])),
        "[ShapeInferenceError] Unexpected axis value: 2. Expected range [-2, 2)"
    );
    assert_eq!(
        refused(slice(13, &[10, 4], &[0, 0], &[3, 3], &[1, -1], &[1, 1])),
        // The axes are made positive before the check, as the format's Slice-13 does.
        "[ShapeInferenceError] Axis 1 is referred to more than once."
    );
    assert_eq!(
        refused(slice(13, &[10, 4], &[0, 0], &[3, 3], &[0, 1], &[1])),
        "[ShapeInferenceError] Input steps has incorrect length"
    );
    let named = op("Slice")
        .version(13)
        .input_dims("x", F32, Some(vec![param("n"), Dim::Value(4)]))
        .weight("starts", I64, &[2], i64s(&[0, 1]))
        .weight("ends", I64, &[2], i64s(&[1, 3]));
    assert_eq!(first(&named), Some((F32, Some(vec![Dim::Unknown, Dim::Value(2)]))));
}
