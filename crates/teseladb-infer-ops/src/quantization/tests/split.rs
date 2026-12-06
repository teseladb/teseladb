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

/// `quantize_linear_matmul.cc:140-172`: the batch of MatMulInteger's test with the requantization inside each share
/// (`MLAS_QGEMM_REQUANT_OUTPUT_PROCESSOR`): the same tasks, no task more for the requantization, per-column scales
/// read at each share's columns.
#[test]
fn qlinear_matmul_requantizes_inside_each_share() {
    let a = bytes(3 * 64 * 32, 1);
    let matmul = |b_dims: &'static [usize]| {
        let b = bytes(b_dims.iter().product(), 2);
        let a = a.clone();
        move || {
            // Per column of each matrix of `B`: `[64]` for one matrix, `[3, 1, 64]` for three.
            let param_dims: &[usize] = if b_dims.len() == 2 { &[64] } else { &[3, 1, 64] };
            let count: usize = param_dims.iter().product();
            let scales: Vec<f32> = (0..count).map(|c| 0.001 * (1 + c % 7) as f32).collect();
            let zero_points: Vec<u8> = (0..count).map(|c| (c % 9) as u8).collect();
            let mut t = OpTester::with_opset("QLinearMatMul", 10);
            t.add_input::<u8>(&[3, 64, 32], &a);
            t.add_input::<f32>(&[], &[0.05]).add_input::<u8>(&[], &[3]);
            t.add_input::<u8>(b_dims, &b);
            t.add_input::<f32>(param_dims, &scales).add_input::<u8>(param_dims, &zero_points);
            t.add_input::<f32>(&[], &[0.5]).add_input::<u8>(&[], &[100]);
            t.add_output::<u8>(&[3, 64, 64], &[0; 3 * 64 * 64]);
            t
        }
    };
    assert_eq!(tasks_by_threads::<u8>(&[4, 8], matmul(&[3, 32, 64])), [3, 6]);
    assert_eq!(tasks_by_threads::<u8>(&[4, 8], matmul(&[32, 64])), [4, 7]);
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
/// at any count of threads above one. Around them the image goes channels last and back with `MlasTranspose` and the
/// pool (`:823,1037`), `min(threads, rows)` tasks each: the 19 channels, then the 324 pixels. 2 threads: 2 + 4 + 2; 8
/// threads: 8 + 4 + 8.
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
    assert_eq!(tasks, [8, 20]);
}

/// A QLinearConv of `x_dims` by `w_dims` with constant `u8` filters of zero point 128: the general product.
fn qlinear_conv(
    x_dims: &'static [usize],
    w_dims: &'static [usize],
    y_dims: &'static [usize],
) -> OpTester {
    let x = bytes(x_dims.iter().product(), 7);
    let w = bytes(w_dims.iter().product(), 8);
    let mut t = OpTester::with_opset("QLinearConv", 10);
    t.add_input::<u8>(x_dims, &x);
    t.add_input_initializer::<f32>(&[], &[0.05], true);
    t.add_input_initializer::<u8>(&[], &[120], true);
    t.add_input_initializer::<u8>(w_dims, &w, true);
    t.add_input_initializer::<f32>(&[], &[0.01], true);
    t.add_input_initializer::<u8>(&[], &[128], true);
    t.add_input_initializer::<f32>(&[], &[2.0], true);
    t.add_input_initializer::<u8>(&[], &[100], true);
    t.add_output::<u8>(y_dims, &vec![0; y_dims.iter().product()]);
    t
}

/// `qlinearconv.cc:835-851,968-971`: a kernel of three axes has the columns of every group built before the tasks,
/// which read their pixels of them. 8 filters of 4 · 2 · 2 · 2 make 256 weights, a stripe of 256 pixels (258 with the
/// stride 6 of x86_64's AVX2 kernels): 512 pixels, 2 stripes; the transposes take min(threads, 4) and min(threads,
/// 512) tasks.
#[test]
fn qlinear_conv_of_three_axes_splits_the_columns_built_before_the_tasks() {
    let tasks = tasks_by_threads::<u8>(&[2, 8], || {
        qlinear_conv(&[1, 4, 9, 9, 9], &[8, 4, 2, 2, 2], &[1, 8, 8, 8, 8])
    });
    assert_eq!(tasks, [2 + 2 + 2, 4 + 2 + 8]);
}

/// `qlinearconv.cc:974-977`: a pointwise convolution with strides of 1 and no padding reads the input channels last
/// in place. 8 filters of 16 values make 128 weights, a stripe of 512 pixels (516 with the stride 6): 1,600 pixels, 4
/// stripes; the transposes take min(threads, 16) and min(threads, 1,600) tasks.
#[test]
fn pointwise_qlinear_conv_reads_the_transposed_input_in_place() {
    let tasks = tasks_by_threads::<u8>(&[2, 8], || {
        qlinear_conv(&[1, 16, 40, 40], &[8, 16, 1, 1], &[1, 8, 40, 40])
    });
    assert_eq!(tasks, [2 + 4 + 2, 8 + 4 + 8]);
}
