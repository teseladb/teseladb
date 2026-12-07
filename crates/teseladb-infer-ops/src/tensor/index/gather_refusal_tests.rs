//! The refusals and empty outputs of the gathers the kernels decide themselves (026 T374): indices outside the
//! data, ranks GatherElements and GatherND do not take, a negative `batch_dims`, and empty outputs.

use crate::tests::support::OpTester;

/// The kernel itself (not the schema's inference) refuses the node with `message`.
fn fails_in_kernel(t: &mut OpTester, message: &str) {
    match t.outputs() {
        Err(e) => assert!(e.contains(message), "{e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

fn node(op: &'static str, data_dims: &[usize], index_dims: &[usize], indices: &[i64]) -> OpTester {
    let mut t = OpTester::with_opset(op, 13);
    let data: Vec<f32> = (0..data_dims.iter().product::<usize>()).map(|i| i as f32).collect();
    t.add_input::<f32>(data_dims, &data);
    t.add_input::<i64>(index_dims, indices);
    t
}

#[test]
fn gather_refuses_indices_outside_the_axis() {
    for index in [3i64, -4] {
        let mut t = node("Gather", &[3, 2], &[1], &[index]);
        t.add_output::<f32>(&[1, 2], &[0.0; 2]);
        fails_in_kernel(&mut t, "indices element out of data bounds");
    }
}

#[test]
fn gather_of_no_indices_or_empty_rows_gives_an_empty_output() {
    let mut t = node("Gather", &[3, 2], &[0], &[]);
    t.add_output::<f32>(&[0, 2], &[]);
    t.run();
    let mut t = node("Gather", &[3, 0], &[2], &[0, 2]);
    t.add_output::<f32>(&[2, 0], &[]);
    t.run();
}

#[test]
fn gather_elements_refuses_a_scalar_and_another_rank() {
    let mut t = node("GatherElements", &[], &[1], &[0]);
    t.add_output::<f32>(&[1], &[0.0]);
    // The axis, read before the shapes are checked, refuses a scalar.
    fails_in_kernel(&mut t, "axis 0 is not in valid range");
    let mut t = node("GatherElements", &[3, 2], &[2], &[0, 1]);
    t.add_output::<f32>(&[2], &[0.0; 2]);
    fails_in_kernel(&mut t, "needs to be equal to rank of input 'indices'");
}

#[test]
fn gather_elements_of_empty_indices_gives_an_empty_output() {
    let mut t = node("GatherElements", &[3, 2], &[2, 0], &[]);
    t.add_output::<f32>(&[2, 0], &[]);
    t.run();
}

#[test]
fn gather_nd_refuses_indices_outside_the_data_and_too_many_coordinates() {
    for index in [3i64, -4] {
        let mut t = node("GatherND", &[3, 2], &[1, 1], &[index]);
        t.add_output::<f32>(&[1, 2], &[0.0; 2]);
        fails_in_kernel(&mut t, "invalid index found");
    }
    let mut t = node("GatherND", &[3, 2], &[1, 3], &[0, 0, 0]);
    t.add_output::<f32>(&[1], &[0.0]);
    fails_in_kernel(
        &mut t,
        "last dimension of indices must not be larger than rank of input tensor",
    );
}

#[test]
fn gather_nd_of_no_slices_gives_an_empty_output() {
    let mut t = node("GatherND", &[3, 2], &[0, 1], &[]);
    t.add_output::<f32>(&[0, 2], &[]);
    t.run();
}

#[test]
fn gather_nd_refuses_a_negative_batch_dims() {
    let mut t = node("GatherND", &[3, 2], &[1, 1], &[0]);
    t.add_attribute_int("batch_dims", -1);
    t.add_output::<f32>(&[1, 2], &[0.0; 2]);
    fails_in_kernel(&mut t, "batch_dims -1 is negative");
}
