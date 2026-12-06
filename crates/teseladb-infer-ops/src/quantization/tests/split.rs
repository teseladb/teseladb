//! The split of the quantized products over the job's threads as the original's (026 T280): the tasks of
//! MatMulInteger, ConvInteger and QLinearConv at several threads, and the same output as on one thread.

use teseladb_infer::tensor::Element;

use crate::tests::support::OpTester;

fn bytes(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 31 + seed * 17) % 253) as u8).collect()
}

/// The tasks at each count of threads of the node `build` gives, after checking its first output against the one of
/// one thread, which runs on the calling thread.
fn tasks_by_threads<T: Element + Copy + PartialEq + std::fmt::Debug>(
    threads: &[usize],
    build: impl Fn() -> OpTester,
) -> Vec<usize> {
    let run = |count: usize| {
        let mut tester = build();
        tester.set_threads(count);
        let outputs = tester.outputs().expect("the node runs");
        let values = outputs[0].as_slice::<T>().expect("the output's type").to_vec();
        (values, tester.tasks_run())
    };
    let (alone, none) = run(1);
    assert_eq!(none, 0, "one thread runs on the calling thread");
    threads
        .iter()
        .map(|&count| {
            let (values, tasks) = run(count);
            assert_eq!(values, alone, "{count} threads");
            tasks
        })
        .collect()
}

/// `matmul_integer.cc:123`: one `MlasGemmBatch` over the 3 matrices of 64 × 64 × 32. The batch asks for 393,216 /
/// 65,536 + 1 = 7 threads: 4 threads give 1 share per matrix, 8 give 7 threads, 2 shares of rows per matrix. With a
/// `B` of two axes the helper folds the 3 matrices of `A` into one of 192 rows, a batch of one: 4 and 7 shares.
#[test]
fn matmul_integer_splits_its_batch_as_one_quantized_gemm_batch() {
    let a = bytes(3 * 64 * 32, 1);
    let matmul = |b_dims: &'static [usize]| {
        let b = bytes(b_dims.iter().product(), 2);
        let a = a.clone();
        move || {
            let mut t = OpTester::with_opset("MatMulInteger", 10);
            t.add_input::<u8>(&[3, 64, 32], &a).add_input::<u8>(b_dims, &b);
            t.add_input::<u8>(&[], &[3]).add_input::<u8>(&[], &[5]);
            t.add_output::<i32>(&[3, 64, 64], &[0; 3 * 64 * 64]);
            t
        }
    };
    assert_eq!(tasks_by_threads::<i32>(&[4, 8], matmul(&[3, 32, 64])), [3, 6]);
    assert_eq!(tasks_by_threads::<i32>(&[4, 8], matmul(&[32, 64])), [4, 7]);
}

/// `conv_integer.cc:211`: `MlasGemm` with the pool for each image and group. 16 filters by 256 outputs by 72 asks for
/// 294,912 / 65,536 + 1 = 5 threads, along the outputs (more columns than rows): 4 on 4 threads, 5 on 8.
#[test]
fn conv_integer_splits_each_product_over_the_pool() {
    let (x, w) = (bytes(8 * 18 * 18, 3), bytes(16 * 8 * 9, 4));
    let tasks = tasks_by_threads::<i32>(&[4, 8], || {
        let mut t = OpTester::with_opset("ConvInteger", 10);
        t.add_input::<u8>(&[1, 8, 18, 18], &x).add_input::<u8>(&[16, 8, 3, 3], &w);
        t.add_input::<u8>(&[], &[7]).add_input::<u8>(&[], &[9]);
        t.add_output::<i32>(&[1, 16, 16, 16], &[0; 16 * 256]);
        t
    });
    assert_eq!(tasks, [4, 5]);
}

/// `qlinearconv.cc:126-167,1033`: stripes of output pixels. 4 filters of 19 · 3 · 3 values make 684 weights, so a
/// stripe holds at least ⌈65,536 / 684⌉ = 96 pixels, a multiple of the rows of every kernel: 324 pixels make 4 tasks
/// at any count of threads above one.
#[test]
fn qlinear_conv_splits_its_output_pixels_in_stripes() {
    let (x, w) = (bytes(19 * 20 * 20, 5), bytes(4 * 19 * 9, 6));
    let tasks = tasks_by_threads::<u8>(&[2, 8], || {
        let mut t = OpTester::with_opset("QLinearConv", 10);
        t.add_input::<u8>(&[1, 19, 20, 20], &x);
        t.add_input_initializer::<f32>(&[], &[0.05], true);
        t.add_input_initializer::<u8>(&[], &[120], true);
        t.add_input_initializer::<u8>(&[4, 19, 3, 3], &w, true);
        t.add_input_initializer::<f32>(&[], &[0.01], true);
        t.add_input_initializer::<u8>(&[], &[128], true);
        t.add_input_initializer::<f32>(&[], &[2.0], true);
        t.add_input_initializer::<u8>(&[], &[100], true);
        t.add_output::<u8>(&[1, 4, 18, 18], &[0; 4 * 324]);
        t
    });
    assert_eq!(tasks, [4, 4]);
}
