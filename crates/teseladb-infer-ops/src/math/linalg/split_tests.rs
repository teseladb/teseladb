//! How the products of MatMul, Gemm and Einsum split over the job's threads, as the original's do (T280): the `f32`
//! matrices of MatMul in one `MlasGemmBatch` (`matmul.cc:546-559`), the `f64` ones and those of Einsum one `MlasGemm`
//! each (`matmul.cc:196-208`, `einsum_auxiliary_ops.cc:48-57`), Gemm one `MlasGemm`; `MlasGemmBatch` asks for one
//! thread per 65,536 multiplications and one more, and shares them among the matrices (`sgemm.cpp:1545-1595`). The
//! integers multiply with Eigen on the calling thread (`math_cpu.cc:41-49`).

use crate::tests::support::OpTester;

/// The tasks of one run of `op` on ones of `a` by ones of `b` at 3 threads.
fn tasks_of<T: teseladb_infer::tensor::Element + Copy>(
    op: &'static str,
    (a, b, y): (&[usize], &[usize], &[usize]),
    one: T,
    k: T,
) -> usize {
    let mut test = OpTester::with_opset(op, 13);
    test.set_threads(3);
    let len = |d: &[usize]| d.iter().product::<usize>();
    test.add_input::<T>(a, &vec![one; len(a)]).add_input::<T>(b, &vec![one; len(b)]);
    test.add_output::<T>(y, &vec![k; len(y)]).run();
    test.tasks_run()
}

#[test]
fn matmul_of_floats_splits_as_one_batch_of_products() {
    // Four small products ask for one thread each: one task per matrix.
    let small = (&[4, 8, 8][..], &[4, 8, 8][..], &[4, 8, 8][..]);
    assert_eq!(tasks_of::<f32>("MatMul", small, 1.0, 8.0), 4);
    // 64 × 64 × 16 multiplications ask for two threads, along the rows.
    let one = (&[64, 16][..], &[16, 64][..], &[64, 64][..]);
    assert_eq!(tasks_of::<f32>("MatMul", one, 1.0, 16.0), 2);
    // Doubles: one product per matrix, each of one task, on the calling thread.
    assert_eq!(tasks_of::<f64>("MatMul", small, 1.0, 8.0), 0);
    assert_eq!(tasks_of::<f64>("MatMul", one, 1.0, 16.0), 2);
    // Integers do not split.
    assert_eq!(tasks_of::<i32>("MatMul", one, 1, 16), 0);
}

#[test]
fn gemm_splits_as_one_product() {
    let one = (&[64, 16][..], &[16, 64][..], &[64, 64][..]);
    assert_eq!(tasks_of::<f32>("Gemm", one, 1.0, 16.0), 2);
    let small = (&[8, 8][..], &[8, 8][..], &[8, 8][..]);
    assert_eq!(tasks_of::<f32>("Gemm", small, 1.0, 8.0), 0);
}

#[test]
fn einsum_splits_each_matrix_on_its_own() {
    let mut test = OpTester::with_opset("Einsum", 12);
    test.set_threads(3);
    test.add_attribute_string("equation", "bij,bjk->bik");
    test.add_input::<f32>(&[2, 64, 16], &[1.0; 2 * 64 * 16]);
    test.add_input::<f32>(&[2, 16, 64], &[1.0; 2 * 16 * 64]);
    test.add_output::<f32>(&[2, 64, 64], &[16.0; 2 * 64 * 64]).run();
    assert_eq!(test.tasks_run(), 4);
}
