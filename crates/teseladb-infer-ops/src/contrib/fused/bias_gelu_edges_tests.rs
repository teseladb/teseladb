//! BiasGelu's and FastGelu's refusals run past the schema (026 T374): a scalar input, a bias of two dimensions, and
//! BiasGelu without its bias.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

fn refusal(op: &'static str, x_dims: &[usize], bias: Option<&[usize]>) -> String {
    let mut t = OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<f32>(x_dims, &vec![0.5; x_dims.iter().product()]);
    match bias {
        Some(dims) => t.add_input::<f32>(dims, &vec![0.1; dims.iter().product()]),
        None => t.add_optional_input_edge::<f32>(),
    };
    t.add_output::<f32>(x_dims, &vec![0.0; x_dims.iter().product()]);
    t.outputs().expect_err("a refusal")
}

#[test]
fn a_scalar_input_and_a_bias_of_two_dimensions_are_refused() {
    assert!(
        refusal("FastGelu", &[], None).contains("Input 0 is expected to have 1 or more dimensions")
    );
    assert!(
        refusal("BiasGelu", &[2, 3], Some(&[1, 3]))
            .contains("Input 1 is expected to have 1 dimensions")
    );
}

#[test]
fn bias_gelu_without_its_bias_is_refused() {
    assert!(refusal("BiasGelu", &[2, 3], None).contains("BiasGelu needs its bias"));
}
