//! The refusals of Concat and Split (026 T249, T374) and the attributes Split ignores: a Concat without its axis, with
//! no inputs or with inputs of two types; a Split whose split input is not a vector or holds a negative value, whose
//! split attribute holds one or does not add up to the axis, an axis that does not split evenly, a `num_outputs` below
//! one or given with the split input; the split attribute next to the split input and `num_outputs` before opset 18,
//! both ignored; and an output the node leaves out.

use crate::tests::support::OpTester;

#[test]
fn concat_refuses_a_missing_axis_no_inputs_and_mixed_types() {
    let mut t = OpTester::with_opset("Concat", 13);
    t.add_input::<f32>(&[2], &[1.0, 2.0]);
    let refusal = t.create_kernel().unwrap_err();
    assert!(refusal.contains("Must have valid 'axis' attribute"), "{refusal}");

    let mut t = OpTester::with_opset("Concat", 13);
    t.add_attribute_int("axis", 0);
    t.add_output::<f32>(&[0], &[]);
    t.run_expect_failure("Must have 1 or more inputs");

    let mut t = OpTester::with_opset("Concat", 13);
    t.add_attribute_int("axis", 0);
    t.add_input::<f32>(&[2], &[1.0, 2.0]);
    t.add_input::<i32>(&[2], &[3, 4]);
    t.add_output::<f32>(&[4], &[0.0; 4]);
    t.run_expect_failure("Data type mismatch");
}

/// A Split of opset `opset` of a vector of 6, with `ints` attributes, the split input when given, and `outputs`
/// outputs.
fn split(
    opset: i64,
    ints: &[(&str, i64)],
    split: Option<(&[usize], &[i64])>,
    outputs: usize,
) -> OpTester {
    let mut t = OpTester::with_opset("Split", opset);
    for (name, value) in ints {
        t.add_attribute_int(name, *value);
    }
    t.add_input::<f32>(&[6], &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
    if let Some((dims, values)) = split {
        t.add_input::<i64>(dims, values);
    }
    for _ in 0..outputs {
        t.add_output::<f32>(&[1], &[0.0]);
    }
    t
}

#[test]
fn split_refuses_sizes_that_do_not_split_the_axis() {
    split(13, &[], Some((&[1, 2], &[3, 3])), 2)
        .run_expect_failure("The split tensor must be a vector tensor.");
    split(13, &[], Some((&[2], &[7, -1])), 2)
        .run_expect_failure("Invalid value in 'split' input. All values must be >= 0.");
    split(13, &[], None, 4).run_expect_failure("Input cannot be split evenly on selected axis.");

    let mut t = split(11, &[], None, 2);
    t.add_attribute_ints("split", &[2, -2]);
    let refusal = t.create_kernel().unwrap_err();
    assert!(refusal.contains("All values must be > 0"), "{refusal}");
    let mut t = split(11, &[], None, 2);
    t.add_attribute_ints("split", &[2, 3]);
    t.run_expect_failure("Cannot split using values in 'split' attribute.");

    let t = split(18, &[("num_outputs", 0)], None, 1);
    let refusal = t.create_kernel().unwrap_err();
    assert!(refusal.contains("cannot be lower than 1"), "{refusal}");
    let t = split(18, &[("num_outputs", 2)], Some((&[2], &[3, 3])), 2);
    let refusal = t.create_kernel().unwrap_err();
    assert!(refusal.contains("the 'split' input should not be provided"), "{refusal}");
}

fn values(t: &mut OpTester) -> Vec<Vec<f32>> {
    t.outputs().unwrap().iter().map(|o| o.as_slice::<f32>().unwrap().to_vec()).collect()
}

#[test]
fn split_ignores_the_attributes_its_opset_does_not_read() {
    // The split attribute next to the split input: the input decides.
    let mut t = split(13, &[], Some((&[2], &[1, 5])), 2);
    t.add_attribute_ints("split", &[3, 3]);
    assert_eq!(values(&mut t), [vec![0.0], vec![1.0, 2.0, 3.0, 4.0, 5.0]]);
    // `num_outputs` before opset 18: the outputs split the axis evenly.
    let mut t = split(13, &[("num_outputs", 2)], None, 3);
    assert_eq!(values(&mut t), [vec![0.0, 1.0], vec![2.0, 3.0], vec![4.0, 5.0]]);
}

#[test]
fn split_skips_an_output_the_node_leaves_out() {
    let mut t = OpTester::with_opset("Split", 13);
    t.add_input::<f32>(&[6], &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
    t.add_optional_output_edge::<f32>();
    t.add_output::<f32>(&[1], &[0.0]);
    t.add_output::<f32>(&[1], &[0.0]);
    assert_eq!(values(&mut t), [vec![2.0, 3.0], vec![4.0, 5.0]]);
}
