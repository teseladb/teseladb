//! The filters and the bias of Conv as constants of the graph or as inputs of the run (026 T254). The original's
//! `Conv<float>` (`nn/conv.h`) reads them at its creation only for `NhwcFusedConv` built with KleidiAI, a library the
//! copy does not carry; a Conv node of the standard domain reads them at each run either way, so every combination
//! gives the same values.

use crate::tests::support::OpTester;

/// One 2-D convolution of 2 images of 3 channels into 4, 3×3 filters, padding 1, with the filters and the bias
/// constant or not: its output.
fn run(filters_constant: bool, bias_constant: bool) -> Vec<f32> {
    let x: Vec<f32> =
        (0..2 * 3 * 5 * 5).map(|i| ((i * 37 + 11) % 29) as f32 * 0.25 - 3.0).collect();
    let w: Vec<f32> =
        (0..4 * 3 * 3 * 3).map(|i| ((i * 53 + 5) % 23) as f32 * 0.125 - 1.0).collect();
    let b = [0.5f32, -1.25, 2.0, 0.0];
    let mut test = OpTester::with_opset("Conv", 11);
    test.add_attribute_ints("pads", &[1, 1, 1, 1]);
    test.add_input::<f32>(&[2, 3, 5, 5], &x);
    test.add_input_initializer::<f32>(&[4, 3, 3, 3], &w, filters_constant);
    test.add_input_initializer::<f32>(&[4], &b, bias_constant);
    test.add_output::<f32>(&[2, 4, 5, 5], &[0.0; 2 * 4 * 5 * 5]);
    let outputs = test.outputs().expect("Conv runs");
    outputs[0].to_vec::<f32>().expect("f32 output")
}

#[test]
fn constant_and_run_time_filters_and_bias_give_the_same_values() {
    let want = run(false, false);
    for (filters_constant, bias_constant) in [(true, true), (true, false), (false, true)] {
        assert_eq!(
            run(filters_constant, bias_constant),
            want,
            "{filters_constant} {bias_constant}"
        );
    }
}
