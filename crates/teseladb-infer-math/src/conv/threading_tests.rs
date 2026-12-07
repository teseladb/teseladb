//! How a convolution splits over the threads of the pool, as the original's `MlasConvPrepare` and `MlasConv`
//! (`convolve.cpp:961-1047, 1114-1222, 1755-1815`): the same output as on the calling thread, in the original's
//! number of tasks.

use super::{Activation, Algorithm, Conv};
use crate::parallel::testing::Counting;
use crate::platform::FloatKernel;

fn values(len: usize, seed: usize) -> Vec<f32> {
    (0..len).map(|i| (((i * 7 + seed * 13) % 23) as f32 - 11.0) / 8.0).collect()
}

/// The side of the images of the cases at the original's sizes.
const SIDE: usize = 32;
/// The side of the images of the smaller cases, the only ones Miri runs: the cases of `SIDE` ran there for over
/// half an hour each (a million multiplications of the scalar kernel, twice), and the tasks of a product follow its
/// multiplications, one per 65,536, so a split needs that many and these cases stay near it.
const MIRI_SIDE: usize = 16;

/// A case: images, channels, filters, side of the kernel, `beta`, and the algorithm and tasks it must give.
type Case = (usize, usize, usize, usize, f32, (Algorithm, usize));

/// Checks the cases of `SIDE` natively and those of `MIRI_SIDE` natively and under Miri.
fn check(cases: &[Case], miri_cases: &[Case]) {
    let sets: &[(&[Case], usize)] = if cfg!(miri) {
        &[(miri_cases, MIRI_SIDE)]
    } else {
        &[(cases, SIDE), (miri_cases, MIRI_SIDE)]
    };
    for &(set, side) in sets {
        for &(batch, channels, filters, kernel, beta, want) in set {
            let got = tasks_of(side, batch, channels, filters, kernel, beta);
            assert_eq!(
                got, want,
                "side {side}, {batch} images, {channels} channels, {filters} filters, kernel {kernel}"
            );
        }
    }
}

/// A 2-D convolution of `batch` images of `channels × side × side` by `filters` filters of `kernel × kernel`, padded
/// to keep the size: its algorithm and its tasks at 8 threads, checked against the run on the calling thread.
fn tasks_of(
    side: usize,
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
        input_shape: &[side, side],
        kernel_shape: &[kernel, kernel],
        dilations: &[1, 1],
        padding: &[pad, pad, pad, pad],
        strides: &[1, 1],
        output_shape: &[side, side],
        activation: Activation::Identity,
        beta,
    };
    let plane = side * side;
    let input = values(batch * channels * plane, 1);
    let filter = values(filters * channels * kernel * kernel, 2);
    let bias = values(filters, 3);
    let initial = values(batch * filters * plane, 4);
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
    use Algorithm::ExpandThenGemmSegmented as Segmented;
    check(
        &[
            // 8 × 1024 × 27 multiplications ask for 4 threads: segments of 256 columns.
            (1, 3, 8, 3, 0.0, (Segmented, 4)),
            (1, 3, 8, 3, 1.0, (Segmented, 4)),
            // A small convolution stays on the calling thread.
            (1, 2, 1, 3, 0.0, (Segmented, 0)),
        ],
        &[
            // 8 × 256 × 36 multiplications ask for 2 threads: segments of 128 columns.
            (1, 4, 8, 3, 0.0, (Segmented, 2)),
            (1, 4, 8, 3, 1.0, (Segmented, 2)),
            (1, 2, 1, 3, 0.0, (Segmented, 0)),
        ],
    );
}

#[test]
fn images_are_shared_among_the_threads() {
    use Algorithm::{ExpandThenGemmSegmented as Segmented, GemmDirect};
    check(
        &[
            (2, 3, 8, 3, 0.0, (Segmented, 2)),
            (11, 3, 8, 3, 0.5, (Segmented, 8)),
            (3, 16, 64, 1, 0.0, (GemmDirect, 3)),
        ],
        &[
            (2, 1, 2, 3, 0.0, (Segmented, 2)),
            (9, 2, 2, 3, 0.5, (Segmented, 8)),
            (3, 2, 4, 1, 0.0, (GemmDirect, 3)),
        ],
    );
}

#[test]
fn direct_product_of_one_image_splits_as_the_product() {
    check(
        // 64 × 1024 × 16 multiplications ask for 17 threads, capped at 8, along the 1024 columns.
        &[(1, 16, 64, 1, 0.0, (Algorithm::GemmDirect, 8))],
        // 16 × 256 × 17 multiplications ask for 2 threads, along the 256 columns.
        &[(1, 17, 16, 1, 0.0, (Algorithm::GemmDirect, 2))],
    );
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
