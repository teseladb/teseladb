//! QLinearSoftmax (026 T263, T374): rows split over the job's threads against one thread (same bytes), an output
//! scale that saturates every row's largest value, an empty input, and the refusals of a node without its opset, with
//! an axis out of its rank, or with a constant input scale that is not one value.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, uniform};

/// A QLinearSoftmax of opset 13 over `dims` of `x`, `y_scale` the output's scale, on `threads` threads.
fn softmax(dims: &[usize], x: &[u8], y_scale: f32, threads: usize) -> OpTester {
    let mut t = OpTester::with_domain("QLinearSoftmax", 1, ONNX_DOMAIN_CONTRIB);
    t.set_threads(threads);
    t.add_attribute_int("opset", 13);
    t.add_input::<u8>(dims, x);
    t.add_input::<f32>(&[], &[0.05]);
    t.add_input::<u8>(&[], &[128]);
    t.add_input::<f32>(&[], &[y_scale]);
    t.add_input::<u8>(&[], &[0]);
    t.add_output::<u8>(dims, &vec![0; x.len()]);
    t
}

fn bytes(mut t: OpTester) -> Vec<u8> {
    t.outputs().unwrap()[0].as_slice::<u8>().unwrap().to_vec()
}

#[test]
fn rows_over_threads_give_the_bytes_of_one_thread() {
    let x: Vec<u8> = uniform(1, 64 * 32, 0.0, 255.0).into_iter().map(|v| v as u8).collect();
    let one = bytes(softmax(&[64, 32], &x, 1.0 / 256.0, 1));
    for threads in [2, 5, 64] {
        assert_eq!(bytes(softmax(&[64, 32], &x, 1.0 / 256.0, threads)), one, "{threads} threads");
    }
}

#[test]
fn a_small_output_scale_saturates_the_largest_values() {
    // One value far above the rest takes the whole row: 1 / 0.001 steps, beyond what a byte holds.
    let x = [255u8, 0, 0, 0];
    assert_eq!(bytes(softmax(&[1, 4], &x, 0.001, 1)), [255, 0, 0, 0]);
}

#[test]
fn an_empty_input_gives_an_empty_output() {
    assert!(bytes(softmax(&[0, 4], &[], 1.0 / 256.0, 1)).is_empty());
}

#[test]
fn refuses_a_node_without_its_opset_an_axis_out_of_range_and_a_scale_of_several_values() {
    let mut t = OpTester::with_domain("QLinearSoftmax", 1, ONNX_DOMAIN_CONTRIB);
    t.add_input::<u8>(&[1, 4], &[1, 2, 3, 4]);
    let refusal = t.create_kernel().unwrap_err();
    assert!(refusal.contains("opset must be existed in attributes of QlinearSoftmax"), "{refusal}");

    for axis in [2, -3] {
        let mut t = softmax(&[1, 4], &[1, 2, 3, 4], 1.0 / 256.0, 1);
        t.add_attribute_int("axis", axis);
        let refusal = t.create_kernel().unwrap_err();
        assert!(refusal.contains("is not in valid range [-2,1]"), "{axis}: {refusal}");
    }

    let mut t = OpTester::with_domain("QLinearSoftmax", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_int("opset", 13);
    t.add_input::<u8>(&[1, 4], &[1, 2, 3, 4]);
    t.add_input_initializer::<f32>(&[2], &[0.05, 0.05], true);
    t.add_input::<u8>(&[], &[128]);
    t.add_input::<f32>(&[], &[1.0 / 256.0]);
    t.add_output::<u8>(&[1, 4], &[0; 4]);
    let refusal = t.create_kernel().unwrap_err();
    assert!(refusal.contains("input X_scale must be a scalar or 1D tensor of size 1"), "{refusal}");
}
