//! How a convolution splits over the threads of the pool, as the original's `MlasConvPrepare` and `MlasConv`
//! (`convolve.cpp:961-1047, 1114-1222, 1755-1815`): the same output as on the calling thread, in the original's
//! number of tasks.

use super::{Activation, Algorithm, Conv};
use crate::parallel::testing::Counting;
use crate::platform::FloatKernel;

fn values(len: usize, seed: usize) -> Vec<f32> {
    (0..len).map(|i| (((i * 7 + seed * 13) % 23) as f32 - 11.0) / 8.0).collect()
}

/// A 2-D convolution of `batch` images of `channels × 32 × 32` by `filters` filters of `kernel × kernel`, padded to
/// keep the size: its algorithm and its tasks at 8 threads, checked against the run on the calling thread.
fn tasks_of(
    batch: usize,
    channels: usize,
    filters: usize,
    kernel: usize,
    beta: f32,
) -> (Algorithm, usize) {
    let pad = kernel / 2;
    let conv = Conv {
        batch,
        groups: 1,
        input_channels: channels,
        filter_count: filters,
        input_shape: &[32, 32],
        kernel_shape: &[kernel, kernel],
        dilations: &[1, 1],
        padding: &[pad, pad, pad, pad],
        strides: &[1, 1],
        output_shape: &[32, 32],
        activation: Activation::Identity,
        beta,
    };
    let input = values(batch * channels * 1024, 1);
    let filter = values(filters * channels * kernel * kernel, 2);
    let bias = values(filters, 3);
    let initial = values(batch * filters * 1024, 4);
    let kernel_choice = FloatKernel::scalar();
    let mut whole = initial.clone();
    let plan = conv.prepare(kernel_choice).expect("a valid convolution");
    plan.run(&input, &filter, Some(&bias), &mut whole).expect("a valid run");
    let pool = Counting::new(8);
    let threaded = conv.prepare_threaded(kernel_choice, 8).expect("a valid convolution");
    let mut split = initial;
    threaded.run_threaded(&pool, &input, &filter, Some(&bias), &mut split).expect("a valid run");
    assert_eq!(whole, split);
    (threaded.algorithm(), pool.tasks.get())
}

#[test]
fn segments_of_one_image_are_one_task_each() {
    // 8 × 1024 × 27 multiplications ask for 4 threads: segments of 256 columns.
    assert_eq!(tasks_of(1, 3, 8, 3, 0.0), (Algorithm::ExpandThenGemmSegmented, 4));
    assert_eq!(tasks_of(1, 3, 8, 3, 1.0), (Algorithm::ExpandThenGemmSegmented, 4));
    // A small convolution stays on the calling thread.
    assert_eq!(tasks_of(1, 2, 1, 3, 0.0), (Algorithm::ExpandThenGemmSegmented, 0));
}

#[test]
fn images_are_shared_among_the_threads() {
    assert_eq!(tasks_of(2, 3, 8, 3, 0.0), (Algorithm::ExpandThenGemmSegmented, 2));
    assert_eq!(tasks_of(11, 3, 8, 3, 0.5), (Algorithm::ExpandThenGemmSegmented, 8));
    assert_eq!(tasks_of(3, 16, 64, 1, 0.0), (Algorithm::GemmDirect, 3));
}

#[test]
fn direct_product_of_one_image_splits_as_the_product() {
    // 64 × 1024 × 16 multiplications ask for 17 threads, capped at 8, along the 1024 columns.
    assert_eq!(tasks_of(1, 16, 64, 1, 0.0), (Algorithm::GemmDirect, 8));
}

#[test]
fn working_buffer_follows_the_threads() {
    let conv = |batch| Conv {
        batch,
        groups: 1,
        input_channels: 3,
        filter_count: 8,
        input_shape: &[32, 32],
        kernel_shape: &[3, 3],
        dilations: &[1, 1],
        padding: &[1, 1, 1, 1],
        strides: &[1, 1],
        output_shape: &[32, 32],
        activation: Activation::Identity,
        beta: 0.0,
    };
    let tile = 128 * 128;
    let size = |batch, threads| {
        conv(batch).prepare_threaded(FloatKernel::scalar(), threads).unwrap().working_buffer_size()
    };
    assert_eq!(size(1, 1), tile);
    assert_eq!(size(1, 8), 4 * tile);
    assert_eq!(size(3, 8), 3 * tile);
}
