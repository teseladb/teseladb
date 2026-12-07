//! Gemm of no columns and Gemm of doubles with B a weight of the graph, which the kernel does not pack (026 T374).

use teseladb_infer::tensor::Element;

use crate::tests::support::OpTester;

fn gemm<T: Element + Default>(
    a_dims: [usize; 2],
    b_dims: [usize; 2],
    constant_b: bool,
    out: &[T],
) -> Vec<T> {
    let mut t = OpTester::with_opset("Gemm", 13);
    t.add_input::<T>(&a_dims, &vec![T::default(); a_dims[0] * a_dims[1]]);
    t.add_input_initializer::<T>(&b_dims, &vec![T::default(); b_dims[0] * b_dims[1]], constant_b);
    t.add_output::<T>(&[a_dims[0], b_dims[1]], out);
    t.outputs().expect("Gemm runs")[0].to_vec::<T>().expect("elements")
}

#[test]
fn a_product_of_no_columns_is_empty() {
    assert!(gemm::<f32>([2, 3], [3, 0], true, &[]).is_empty());
}

#[test]
fn doubles_with_a_constant_b_run_unpacked() {
    assert_eq!(gemm::<f64>([2, 3], [3, 2], true, &[0.0; 4]), [0.0; 4]);
}
