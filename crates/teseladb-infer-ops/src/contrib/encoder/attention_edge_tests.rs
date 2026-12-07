//! Attention of the original's own domain on the edges of its shapes (026 T374): empty sequences, heads of size
//! zero, constant inputs besides the weights, and the refusals of the kernel.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

const ATTENTION: &str = "Attention";
const CONTRIB_VERSION: i64 = 1;

/// The node of two heads over an input of `(1, s, 4)` and weights of `(4, columns)`, a weight of the graph when
/// `constant`; `qkv` is the attribute `qkv_hidden_sizes` when not empty.
fn node(s: usize, columns: usize, qkv: &[i64], constant: bool) -> OpTester {
    let mut tester = OpTester::with_domain(ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 2);
    if !qkv.is_empty() {
        tester.add_attribute_ints("qkv_hidden_sizes", qkv);
    }
    let input: Vec<f32> = (0..s * 4).map(|i| i as f32 * 0.1).collect();
    let weights: Vec<f32> = (0..4 * columns).map(|i| (i % 7) as f32 * 0.05).collect();
    tester.add_input::<f32>(&[1, s, 4], &input);
    tester.add_input_initializer::<f32>(&[4, columns], &weights, constant);
    tester.add_input::<f32>(&[columns], &vec![0.25; columns]);
    tester
}

/// An empty sequence gives an empty output, with the weights as an input and as a weight of the graph.
#[test]
fn an_empty_sequence_gives_an_empty_output() {
    for constant in [false, true] {
        let mut tester = node(0, 12, &[], constant);
        tester.add_output::<f32>(&[1, 0, 4], &[]);
        tester.run();
    }
}

/// Weights of no columns give heads of size zero: an empty output, not a panic. The constant weights cannot be
/// reordered into heads of size zero and run as they are.
#[test]
fn heads_of_size_zero_give_an_empty_output() {
    for constant in [false, true] {
        let mut tester = node(2, 0, &[], constant);
        tester.add_output::<f32>(&[1, 2, 0], &[]);
        tester.run();
        assert_eq!(tester.pre_packed_weights(), 0);
    }
}

/// Values of size zero (`qkv_hidden_sizes` of `[2, 2, 0]`, the weights an input) give an empty output.
#[test]
fn values_of_size_zero_give_an_empty_output() {
    let mut tester = node(2, 4, &[2, 2, 0], false);
    tester.add_output::<f32>(&[1, 2, 0], &[]);
    tester.run();
}

/// A constant bias is not reordered: only the weights are.
#[test]
fn a_constant_bias_is_not_reordered() {
    let mut tester = OpTester::with_domain(ATTENTION, CONTRIB_VERSION, ONNX_DOMAIN_CONTRIB);
    tester.add_attribute_int("num_heads", 2);
    tester.add_input::<f32>(&[1, 1, 4], &[0.0; 4]);
    tester.add_input_initializer::<f32>(&[4, 12], &[0.0; 48], true);
    tester.add_input_initializer::<f32>(&[12], &[0.5; 12], true);
    tester.add_output::<f32>(&[1, 1, 4], &[0.5; 4]);
    tester.run();
    assert_eq!(tester.pre_packed_weights(), 1);
}

/// `qkv_hidden_sizes` of two elements is refused when the weights are reordered.
#[test]
fn the_reorder_refuses_two_hidden_sizes() {
    let mut tester = node(1, 8, &[4, 4], true);
    tester.add_output::<f32>(&[1, 1, 4], &[0.0; 4]);
    tester.run_expect_failure("qkv_hidden_sizes attribute should have 3 elements");
}

/// The kernel does not take the rotary embedding.
#[test]
fn the_rotary_embedding_is_refused() {
    let mut tester = node(1, 12, &[], false);
    tester.add_attribute_int("do_rotary", 1);
    tester.add_output::<f32>(&[1, 1, 4], &[0.0; 4]);
    let err = tester.outputs().expect_err("rotary");
    assert!(err.contains("Rotary embedding is not supported"), "{err}");
}

/// A mask of four dimensions passes the checks of the inputs but not the CPU kernel.
#[test]
fn a_mask_of_four_dimensions_is_refused_by_the_kernel() {
    let mut tester = node(1, 12, &[], false);
    tester.add_input::<i32>(&[1, 1, 1, 1], &[1]);
    tester.add_output::<f32>(&[1, 1, 4], &[0.0; 4]);
    let err = tester.outputs().expect_err("4D mask");
    assert!(err.contains("4D mask in attention cpu kernel is not supported"), "{err}");
}

/// A past state without the output of the present state is refused.
#[test]
fn a_past_without_the_present_is_refused() {
    let mut tester = node(1, 12, &[], false);
    tester.add_optional_input_edge::<i32>();
    tester.add_input::<f32>(&[2, 1, 2, 1, 2], &[0.0; 8]);
    tester.add_output::<f32>(&[1, 1, 4], &[0.0; 4]);
    let err = tester.outputs().expect_err("past without present");
    assert!(err.contains("Expect to have present state output"), "{err}");
}
