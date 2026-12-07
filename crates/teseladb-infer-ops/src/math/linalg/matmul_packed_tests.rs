//! MatMul with B a weight of the graph on the edges the original's tests leave out (026 T374): empty products and
//! products over no K with packed B, weights the kernel does not pack, and FusedMatMul's alpha that is not finite.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// MatMul of A of `a_dims` by a constant B of `b_dims` (A constant too when `constant_a`), of zeros at `out_dims`.
fn run<T: Element + Default>(
    a_dims: &[usize],
    b_dims: &[usize],
    constant_a: bool,
    out: &[T],
) -> Vec<T> {
    let count = |d: &[usize]| d.iter().product::<usize>();
    let mut t = OpTester::with_opset("MatMul", 13);
    t.add_input_initializer::<T>(a_dims, &vec![T::default(); count(a_dims)], constant_a);
    t.add_input_initializer::<T>(b_dims, &vec![T::default(); count(b_dims)], true);
    let out_dims: Vec<usize> =
        a_dims[..a_dims.len() - 1].iter().chain(&b_dims[b_dims.len() - 1..]).copied().collect();
    t.add_output::<T>(&out_dims, out);
    t.outputs().expect("MatMul runs")[0].to_vec::<T>().expect("elements")
}

#[test]
fn packed_products_of_no_rows_or_no_k() {
    assert!(run::<f32>(&[0, 2], &[2, 3], false, &[]).is_empty());
    assert_eq!(run::<f32>(&[2, 0], &[0, 3], false, &[0.0; 6]), [0.0; 6]);
}

#[test]
fn weights_the_kernel_does_not_pack_run_unpacked() {
    assert_eq!(run::<f64>(&[2, 2], &[2, 3], false, &[0.0; 6]), [0.0; 6]);
    assert_eq!(run::<f32>(&[2, 2], &[1, 2, 3], false, &[0.0; 6]), [0.0; 6]);
    assert_eq!(run::<f32>(&[2, 2], &[2, 3], true, &[0.0; 6]), [0.0; 6]);
}

#[test]
fn an_alpha_that_is_not_finite_is_refused() {
    let mut t = OpTester::with_domain("FusedMatMul", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_float("alpha", f32::INFINITY);
    t.add_input::<f32>(&[1, 1], &[1.0]);
    t.add_input::<f32>(&[1, 1], &[1.0]);
    t.add_output::<f32>(&[1, 1], &[0.0]);
    let err = t.outputs().expect_err("alpha");
    assert!(err.contains("FusedMatMul alpha attribute must be finite"), "{err}");
}
