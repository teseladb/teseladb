//! The tests of the normalization operators (026 T251, FR-117, FR-128): the original's tests, translated one file each
//! with its name (`batch_norm_op_test.cc`, `instance_norm_op_test.cc`, `lp_norm_op_test.cc` and `rms_norm_op_test.cc`
//! of `test/providers/cpu/nn`, `mean_variance_normalization_test.cc` of `test/providers/cpu/tensor`, and the tests of
//! the standard LayerNormalization in `layer_norm_op_test.cc` of `test/contrib_ops`), and after them every kernel of
//! `import/runtime-ops.tsv` at the first and last opset of its range for each type.

use teseladb_infer::tensor::Element;

use crate::tests::miri_sample::Sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

/// The first opset of the standard domain whose schemas the executor has: a range that starts before it runs from it.
const FIRST_SCHEMA_OPSET: i64 = 7;

/// The first and the last opset of a range.
fn opsets(since: i64, until: Option<i64>) -> [i64; 2] {
    [since.max(FIRST_SCHEMA_OPSET), until.unwrap_or(LATEST_OPSET)]
}

fn batch_norm_case<T: Element>(opset: i64, of: fn(f64) -> T) {
    let mut test = OpTester::with_opset("BatchNormalization", opset);
    test.add_attribute_float("epsilon", 0.0);
    test.add_input::<T>(&[1, 2, 1, 1], &[of(1.0), of(2.0)]);
    for value in [1.0, 0.0, 0.0, 1.0] {
        test.add_input::<T>(&[2], &[of(value), of(value)]);
    }
    test.add_output::<T>(&[1, 2, 1, 1], &[of(1.0), of(2.0)]).run();
}

fn instance_norm_case(opset: i64) {
    let mut test = OpTester::with_opset("InstanceNormalization", opset);
    test.add_attribute_float("epsilon", 0.0);
    test.add_input::<f32>(&[1, 1, 2], &[1.0, 3.0]);
    test.add_input::<f32>(&[1], &[1.0]);
    test.add_input::<f32>(&[1], &[0.0]);
    test.add_output::<f32>(&[1, 1, 2], &[-1.0, 1.0]).run();
}

fn lp_norm_case<T: Element>(opset: i64, of: fn(f64) -> T) {
    let mut test = OpTester::with_opset("LpNormalization", opset);
    test.add_input::<T>(&[1, 2], &[of(3.0), of(4.0)]);
    test.add_output::<T>(&[1, 2], &[of(0.6), of(0.8)]).run();
}

fn mean_variance_normalization_case(opset: i64) {
    let mut test = OpTester::with_opset("MeanVarianceNormalization", opset);
    test.add_input::<f32>(&[1, 1, 1, 2], &[1.0, 3.0]);
    test.add_output::<f32>(&[1, 1, 1, 2], &[-1.0, 1.0]).run();
}

/// Tasks LayerNormalization of `rows` rows of `[1, -1, 1, -1]` and InstanceNormalization of the same values as
/// `[rows, 1, 4]` run with 3 threads.
fn tasks_of_norms(rows: usize) -> (usize, usize) {
    let x: Vec<f32> = (0..rows * 4).map(|i| if i % 2 == 0 { 1.0 } else { -1.0 }).collect();
    let mut layer = OpTester::with_opset("LayerNormalization", LATEST_OPSET);
    layer.set_threads(3);
    layer.add_attribute_float("epsilon", 0.0);
    layer.add_input::<f32>(&[rows, 4], &x).add_input::<f32>(&[4], &[1.0; 4]);
    layer.add_output::<f32>(&[rows, 4], &x).run();
    let mut instance = OpTester::with_opset("InstanceNormalization", LATEST_OPSET);
    instance.set_threads(3);
    instance.add_attribute_float("epsilon", 0.0);
    instance.add_input::<f32>(&[rows, 1, 4], &x);
    instance.add_input::<f32>(&[1], &[1.0]).add_input::<f32>(&[1], &[0.0]);
    instance.add_output::<f32>(&[rows, 1, 4], &x).run();
    (layer.tasks_run(), instance.tasks_run())
}

/// LayerNormalization hands its rows to `TryBatchParallelFor` with 0 batches (`nn/layer_norm_impl.cc:612-626`): one
/// batch per thread, at most one per row; InstanceNormalization loops over its rows on the calling thread
/// (`nn/instance_norm.cc:38`).
#[test]
fn layer_norm_splits_its_rows_one_batch_per_thread_and_instance_norm_does_not_split() {
    assert_eq!(tasks_of_norms(1), (0, 0));
    assert_eq!(tasks_of_norms(2), (2, 0));
    assert_eq!(tasks_of_norms(1_000), (3, 0));
}

fn layer_norm_case<T: Element>(opset: i64, of: fn(f64) -> T) {
    let mut test = OpTester::with_opset("LayerNormalization", opset);
    test.add_attribute_float("epsilon", 0.0);
    test.add_input::<T>(&[1, 2], &[of(1.0), of(3.0)]);
    test.add_input::<T>(&[2], &[of(1.0), of(1.0)]);
    test.add_output::<T>(&[1, 2], &[of(-1.0), of(1.0)]).run();
}

fn rms_norm_case<T: Element>(opset: i64, of: fn(f64) -> T) {
    let mut test = OpTester::with_opset("RMSNormalization", opset);
    test.add_attribute_float("epsilon", 0.0);
    test.add_input::<T>(&[1, 2], &[of(3.0), of(4.0)]);
    test.add_input::<T>(&[2], &[of(1.0), of(1.0)]);
    let rms = 12.5f64.sqrt();
    test.add_output::<T>(&[1, 2], &[of(3.0 / rms), of(4.0 / rms)]).run();
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 4;

#[test]
fn every_kernel_of_the_family_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    for (since, until) in [(7, Some(8)), (9, Some(13)), (14, Some(14)), (15, None)] {
        for opset in opsets(since, until) {
            if cases.next() {
                batch_norm_case::<f32>(opset, |v| v as f32);
            }
            if cases.next() {
                batch_norm_case::<f64>(opset, |v| v);
            }
        }
    }
    for (since, until) in [(6, Some(21)), (22, None)] {
        for opset in opsets(since, until) {
            if cases.next() {
                instance_norm_case(opset);
            }
        }
    }
    for (since, until) in [(1, Some(21)), (22, None)] {
        for opset in opsets(since, until) {
            if cases.next() {
                lp_norm_case::<f32>(opset, |v| v as f32);
            }
            if cases.next() {
                lp_norm_case::<f64>(opset, |v| v);
            }
        }
    }
    for (since, until) in [(1, Some(8)), (9, Some(12)), (13, None)] {
        for opset in opsets(since, until) {
            if cases.next() {
                mean_variance_normalization_case(opset);
            }
        }
    }
    for (since, until) in [(1, Some(16)), (17, None)] {
        for opset in opsets(since, until) {
            if cases.next() {
                layer_norm_case::<f32>(opset, |v| v as f32);
            }
            if cases.next() {
                layer_norm_case::<f64>(opset, |v| v);
            }
        }
    }
    for opset in opsets(23, None) {
        if cases.next() {
            rms_norm_case::<f32>(opset, |v| v as f32);
        }
        if cases.next() {
            rms_norm_case::<f64>(opset, |v| v);
        }
    }
    // The runs of the sweep: one per kernel, opset and type.
    assert_eq!(cases.offered(), 16 + 4 + 8 + 6 + 8 + 4);
}

mod batch_norm;
mod instance_norm;
mod layer_norm_op;
mod lp_norm;
mod mean_variance_normalization;
mod rms_norm;
