//! The tests of the other operators of the original's own domain (026 T267, FR-117, FR-128): CDist, ExpandDims,
//! Inverse, Pad, Range, Trilu, Unique, GatherND and AttnLSTM. The original's tests are translated one file each with
//! its name: those of `test/contrib_ops`, and the part of the standard tests of Pad, Range and GatherND that runs the
//! kernel of this domain. After them one test runs every kernel of `import/runtime-ops.tsv` of the family for each
//! type it registers.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

/// A test of `op` of the original's own domain, at its only version.
fn contrib(op: &'static str) -> OpTester {
    OpTester::with_domain(op, 1, ONNX_DOMAIN_CONTRIB)
}

/// A one-by-one matrix through Inverse, Trilu (upper and lower) and, for floats, CDist.
fn matrix_kernels<T: Element>(of: fn(f64) -> T, float: bool) {
    let mut test = contrib("Trilu");
    test.add_input::<T>(&[1, 1], &[of(2.0)]);
    test.add_output::<T>(&[1, 1], &[of(2.0)]);
    test.run();
    let mut test = contrib("Trilu");
    test.add_attribute_int("upper", 0);
    test.add_input::<T>(&[1, 1], &[of(2.0)]);
    test.add_output::<T>(&[1, 1], &[of(2.0)]);
    test.run();
    if !float {
        return;
    }
    let mut test = contrib("Inverse");
    test.add_input::<T>(&[1, 1], &[of(2.0)]);
    test.add_output::<T>(&[1, 1], &[of(0.5)]);
    test.run();
    for (metric, distance) in [("euclidean", 3.0), ("sqeuclidean", 9.0)] {
        let mut test = contrib("CDist");
        test.add_attribute_string("metric", metric);
        test.add_input::<T>(&[1, 1], &[of(0.0)]);
        test.add_input::<T>(&[1, 1], &[of(3.0)]);
        test.add_output::<T>(&[1, 1], &[of(distance)]);
        test.run();
    }
}

/// Range from 0 to 2 by 1, with the delta given and left out.
fn range_kernel<T: Element>(of: fn(f64) -> T) {
    for with_delta in [true, false] {
        let mut test = contrib("Range");
        test.add_input::<T>(&[], &[of(0.0)]);
        test.add_input::<T>(&[], &[of(2.0)]);
        if with_delta {
            test.add_input::<T>(&[], &[of(1.0)]);
        }
        test.add_output::<T>(&[2], &[of(0.0), of(1.0)]);
        test.run();
    }
}

/// GatherND of the second element of a vector, with indices of `I`.
fn gather_nd_kernel<T: Element, I: Element>(values: [T; 2], index: I) {
    let mut test = contrib("GatherND");
    test.add_input::<T>(&[2], &values);
    test.add_input::<I>(&[1], &[index]);
    test.add_output::<T>(&[], &[values[1]]);
    test.run();
}

fn gather_nd_kernels<T: Element>(values: [T; 2]) {
    gather_nd_kernel::<T, i32>(values, 1);
    gather_nd_kernel::<T, i64>(values, 1);
}

#[test]
fn every_kernel_of_the_family_runs_for_each_type_it_registers() {
    // ExpandDims, Pad and Unique: float.
    let mut test = contrib("ExpandDims");
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<i32>(&[], &[0]);
    test.add_output::<f32>(&[1, 2], &[1.0, 2.0]);
    test.run();
    let mut test = contrib("Pad");
    test.add_input::<f32>(&[1], &[1.0]);
    test.add_input::<i64>(&[2], &[1, 0]);
    test.add_input::<f32>(&[1], &[5.0]);
    test.add_output::<f32>(&[2], &[5.0, 1.0]);
    test.run();
    let mut test = contrib("Unique");
    test.add_input::<f32>(&[2], &[1.0, 1.0]);
    test.add_output::<f32>(&[1], &[1.0]);
    test.add_output::<i64>(&[2], &[0, 0]);
    test.add_output::<i64>(&[1], &[2]);
    test.run();
    // CDist, Inverse and Trilu: float and double; Trilu int64 too.
    matrix_kernels::<f32>(|v| v as f32, true);
    matrix_kernels::<f64>(|v| v, true);
    matrix_kernels::<i64>(|v| v as i64, false);
    // Range: the types of the standard kernel.
    range_kernel::<f32>(|v| v as f32);
    range_kernel::<f64>(|v| v);
    range_kernel::<i16>(|v| v as i16);
    range_kernel::<i32>(|v| v as i32);
    range_kernel::<i64>(|v| v as i64);
    // GatherND: every element type, with int32 and int64 indices.
    gather_nd_kernels::<f32>([1.0, 2.0]);
    gather_nd_kernels::<f64>([1.0, 2.0]);
    gather_nd_kernels::<bool>([false, true]);
    gather_nd_kernels::<i8>([1, 2]);
    gather_nd_kernels::<u8>([1, 2]);
    gather_nd_kernels::<i16>([1, 2]);
    gather_nd_kernels::<u16>([1, 2]);
    gather_nd_kernels::<i32>([1, 2]);
    gather_nd_kernels::<u32>([1, 2]);
    gather_nd_kernels::<i64>([1, 2]);
    gather_nd_kernels::<u64>([1, 2]);
}

/// AttnLSTM registers double, and its kernel then fails with the original's reason (`deep_cpu_attn_lstm.cc`); float
/// runs in the translated tests.
#[test]
fn attn_lstm_of_double_fails_with_the_original_reason() {
    let mut test = contrib("AttnLSTM");
    test.add_attribute_string("direction", "forward");
    test.add_attribute_int("hidden_size", 1);
    test.add_input::<f64>(&[1, 1, 1], &[1.0]);
    test.add_input::<f64>(&[1, 4, 2], &[0.5; 8]);
    test.add_input::<f64>(&[1, 4, 1], &[0.5; 4]);
    test.add_optional_input_edge::<f64>();
    test.add_optional_input_edge::<i32>();
    test.add_optional_input_edge::<f64>();
    test.add_optional_input_edge::<f64>();
    test.add_optional_input_edge::<f64>();
    test.add_input::<f64>(&[1, 1, 1], &[0.5]);
    test.add_input::<f64>(&[1, 1, 1], &[0.5]);
    test.add_input::<f64>(&[1, 1], &[0.5]);
    test.add_input::<f64>(&[1, 1, 1], &[1.0]);
    test.add_optional_input_edge::<i32>();
    test.add_input::<f64>(&[1, 2, 1], &[0.5; 2]);
    test.add_output::<f64>(&[1, 1, 1, 1], &[0.0]);
    test.run_expect_failure("LSTM operator does not support double yet");
}

mod attention_lstm_op;
mod attention_lstm_paths;
mod cdist_op;
mod cdist_split;
mod expand_dims;
mod gather_nd_op;
mod inverse;
mod misc_edges;
mod pad;
mod range;
mod trilu;
mod unique_op;
