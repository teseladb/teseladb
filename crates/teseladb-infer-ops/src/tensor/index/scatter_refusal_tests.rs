//! The refusals of the scatters (026 T249, T374): ScatterND's shape checks called directly, the reductions the
//! original refuses for booleans, the index and shape checks of ScatterElements and ScatterND, and every check of
//! TensorScatter, each with its message; and the reductions of 64-bit floats against their scalar result.

use super::scatter::validate_scatter_nd;
use crate::tests::support::OpTester;

/// The kernel itself (not the schema's inference) refuses the node with `message`.
fn fails_in_kernel(t: &mut OpTester, message: &str) {
    match t.outputs() {
        Err(e) => assert!(e.contains(message), "{e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

fn nd_refusal(dims: &[usize], index_dims: &[usize], update_dims: &[usize]) -> String {
    validate_scatter_nd(dims, index_dims, update_dims).unwrap_err().to_string()
}

#[test]
fn scatter_nd_checks_its_shapes() {
    validate_scatter_nd(&[4, 3], &[2, 1], &[2, 3]).unwrap();
    assert!(nd_refusal(&[], &[1, 1], &[1]).contains("must have rank larger than 0"));
    assert!(nd_refusal(&[4], &[], &[1]).contains("must have rank larger than 0"));
    assert_eq!(
        nd_refusal(&[4], &[1, 2], &[1]),
        "last dimension of indices must not be larger than rank of input tensor"
    );
    for updates in [&[2][..], &[3, 3], &[2, 2]] {
        assert!(
            nd_refusal(&[4, 3], &[2, 1], updates)
                .contains("updates tensor should have shape equal to")
        );
    }
}

#[test]
fn scatter_nd_refuses_indices_outside_the_data() {
    for index in [4i64, -5] {
        let mut t = OpTester::with_opset("ScatterND", 18);
        t.add_input::<f32>(&[4], &[1.0, 2.0, 3.0, 4.0]);
        t.add_input::<i64>(&[1, 1], &[index]);
        t.add_input::<f32>(&[1], &[9.0]);
        t.add_output::<f32>(&[4], &[0.0; 4]);
        fails_in_kernel(&mut t, &format!("invalid indice found, indice = {index}"));
    }
}

#[test]
fn booleans_take_neither_min_nor_max() {
    for (op, reduction) in [("ScatterElements", "max"), ("ScatterND", "min")] {
        let mut t = OpTester::with_opset(op, 18);
        t.add_attribute_string("reduction", reduction);
        t.add_input::<bool>(&[2], &[true, false]);
        t.add_input::<i64>(&[1, 1][..if op == "ScatterND" { 2 } else { 1 }], &[0]);
        t.add_input::<bool>(&[1], &[true]);
        t.add_output::<bool>(&[2], &[true, false]);
        fails_in_kernel(
            &mut t,
            &format!(
                "data type is not supported with {op} opset 18 when reduction is '{reduction}'."
            ),
        );
    }
}

#[test]
fn doubles_add_and_multiply_into_place() {
    for (reduction, want) in [("add", [1.5, 4.0, 3.0]), ("mul", [1.0, 4.0, 3.0])] {
        let mut t = OpTester::with_opset("ScatterElements", 18);
        t.add_attribute_string("reduction", reduction);
        t.add_input::<f64>(&[3], &[1.0, 2.0, 3.0]);
        t.add_input::<i64>(&[2], &[1, 0]);
        t.add_input::<f64>(&[2], &[2.0, if reduction == "add" { 0.5 } else { 1.0 }]);
        t.add_output::<f64>(&[3], &want);
        t.run();
    }
}

#[test]
fn scatter_elements_checks_its_shapes() {
    let cases: [(&[usize], &[usize], &[usize], &str); 4] = [
        (&[2, 2], &[2], &[2, 1], "Indices and updates must have the same rank"),
        (&[2, 2], &[2, 1], &[1, 1], "Indices vs updates dimensions differs at position=0 2 vs 1"),
        (
            &[4],
            &[1, 1],
            &[1, 1],
            "Indices must have the same rank as Input. Indices rank=2. Input rank=1",
        ),
        (&[2, 2], &[2, 3], &[2, 3], "Indices dim=3 at pos=1 is greater than input dim=2"),
    ];
    for (data, indices, updates, message) in cases {
        let mut t = OpTester::with_opset("ScatterElements", 18);
        t.add_input::<f32>(data, &vec![0.0; data.iter().product()]);
        t.add_input::<i64>(indices, &vec![0; indices.iter().product()]);
        t.add_input::<f32>(updates, &vec![1.0; updates.iter().product()]);
        t.add_output::<f32>(data, &vec![0.0; data.iter().product()]);
        fails_in_kernel(&mut t, message);
    }
}

/// A TensorScatter of a cache of `cache` dims, an update of `update` dims and the write indices, if any.
fn tensor_scatter(
    cache: &[usize],
    update: &[usize],
    indices: Option<&[i64]>,
    axis: Option<i64>,
) -> OpTester {
    let mut t = OpTester::with_opset("TensorScatter", 24);
    if let Some(axis) = axis {
        t.add_attribute_int("axis", axis);
    }
    t.add_input::<f32>(cache, &vec![0.0; cache.iter().product()]);
    t.add_input::<f32>(update, &vec![1.0; update.iter().product()]);
    if let Some(indices) = indices {
        t.add_input::<i64>(&[indices.len()], indices);
    }
    t.add_output::<f32>(cache, &vec![0.0; cache.iter().product()]);
    t
}

/// A refused TensorScatter: cache, update, write indices, axis and the message.
type Row<'a> = (&'a [usize], &'a [usize], Option<&'a [i64]>, Option<i64>, &'a str);

#[test]
fn tensor_scatter_checks_its_inputs() {
    let cases: [Row<'_>; 6] = [
        (&[4], &[1], None, None, "TensorScatter: past_cache must have at least 2 dimensions"),
        (
            &[2, 4, 3],
            &[2, 1],
            None,
            None,
            "TensorScatter: past_cache and update must have the same number of dimensions",
        ),
        (
            &[2, 4, 3],
            &[2, 1, 3],
            None,
            Some(0),
            "TensorScatter: axis must be in [1, ndim-1] after normalization, got 0",
        ),
        (
            &[2, 4, 3],
            &[2, 5, 3],
            None,
            None,
            "TensorScatter: update sequence_length (5) exceeds max_sequence_length (4)",
        ),
        (
            &[2, 4, 3],
            &[2, 1, 2],
            None,
            None,
            "TensorScatter: shape mismatch in dimension 2: past_cache=3 vs update=2",
        ),
        (
            &[2, 4, 3],
            &[2, 1, 3],
            Some(&[0]),
            None,
            "TensorScatter: write_indices must have shape [batch_size]",
        ),
    ];
    for (cache, update, indices, axis, message) in cases {
        fails_in_kernel(&mut tensor_scatter(cache, update, indices, axis), message);
    }
    let mut t = tensor_scatter(&[2, 4, 3], &[2, 1, 3], None, None);
    t.add_attribute_string("mode", "ring");
    assert!(
        t.create_kernel()
            .unwrap_err()
            .contains("TensorScatter: mode must be 'linear' or 'circular', got 'ring'")
    );
}
