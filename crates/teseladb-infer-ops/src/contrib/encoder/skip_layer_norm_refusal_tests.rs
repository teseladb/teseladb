//! The refusals of SkipLayerNormalization the kernel makes itself (026 T374): the epsilon, the ranks and sizes of the
//! input, the skip and gamma, and the inputs the node leaves out.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

fn fails_in_kernel(t: &mut OpTester, message: &str) {
    match t.outputs() {
        Err(e) => assert!(e.contains(message), "{e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

fn count(dims: &[usize]) -> usize {
    dims.iter().product()
}

/// The node with the input, skip and gamma of the given shapes (`None` leaves the input out).
fn node(
    input: &[usize],
    skip: Option<&[usize]>,
    gamma: Option<&[usize]>,
    epsilon: f32,
) -> OpTester {
    let mut t = OpTester::with_domain("SkipLayerNormalization", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_float("epsilon", epsilon);
    t.add_input::<f32>(input, &vec![0.5; count(input)]);
    match skip {
        Some(dims) => t.add_input::<f32>(dims, &vec![0.25; count(dims)]),
        None => t.add_optional_input_edge::<f32>(),
    };
    match gamma {
        Some(dims) => t.add_input::<f32>(dims, &vec![1.0; count(dims)]),
        None => t.add_optional_input_edge::<f32>(),
    };
    t.add_output::<f32>(input, &vec![0.0; count(input)]);
    t
}

#[test]
fn a_negative_epsilon_is_refused() {
    fails_in_kernel(
        &mut node(&[2, 4], Some(&[2, 4]), Some(&[4]), -1e-5),
        "epsilon -0.00001 is negative",
    );
}

#[test]
fn inputs_of_another_rank_are_refused() {
    for input in [&[4][..], &[1, 1, 2, 4]] {
        fails_in_kernel(
            &mut node(input, Some(&[2, 4]), Some(&[4]), 1e-5),
            "input is expected to have 3 or 2 dimensions",
        );
    }
}

#[test]
fn rows_of_no_values_or_more_than_an_int_are_refused() {
    fails_in_kernel(
        &mut node(&[2, 0], Some(&[2, 0]), Some(&[0]), 1e-5),
        "hidden_size must be positive",
    );
    let wide = 1usize << 31;
    let mut t = OpTester::with_domain("SkipLayerNormalization", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_float("epsilon", 1e-5);
    t.add_input::<f32>(&[0, wide], &[]);
    t.add_input::<f32>(&[0, wide], &[]);
    t.add_input::<f32>(&[1], &[1.0]);
    t.add_output::<f32>(&[0, wide], &[]);
    fails_in_kernel(&mut t, "hidden_size must be positive and no greater than 2147483647");
}

#[test]
fn a_skip_of_another_rank_or_batch_is_refused() {
    for skip in [&[4][..], &[1, 1, 2, 4]] {
        fails_in_kernel(
            &mut node(&[2, 4], Some(skip), Some(&[4]), 1e-5),
            "skip is expected to have 3 or 2 dimensions",
        );
    }
    fails_in_kernel(
        &mut node(&[2, 4], Some(&[3, 2, 4]), Some(&[4]), 1e-5),
        "skip is expected to have same shape as input",
    );
    // A skip of one row for an input of two dimensions: its last two dimensions differ.
    fails_in_kernel(
        &mut node(&[2, 4], Some(&[1, 4]), Some(&[4]), 1e-5),
        "last two dimensions of skip",
    );
}

#[test]
fn a_gamma_of_two_dimensions_is_refused() {
    fails_in_kernel(
        &mut node(&[2, 4], Some(&[2, 4]), Some(&[1, 4]), 1e-5),
        "gamma is expected to have 1 dimension",
    );
}

#[test]
fn a_node_without_skip_or_gamma_is_refused() {
    fails_in_kernel(
        &mut node(&[2, 4], None, Some(&[4]), 1e-5),
        "skip is expected but not provided",
    );
    fails_in_kernel(
        &mut node(&[2, 4], Some(&[2, 4]), None, 1e-5),
        "gamma is expected but not provided",
    );
}
