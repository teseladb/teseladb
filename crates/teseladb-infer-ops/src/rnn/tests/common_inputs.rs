//! The original's `ValidateCommonRnnInputs` called directly (026 T374): each shape and length it refuses, in the
//! standard layout and in the transposed one of the quantized operators, with its message.

use crate::rnn::helpers::{
    CommonInputs, validate_common_rnn_inputs, validate_rnn_inputs_of_layout,
};

/// One direction, 3 gates of a hidden size of 2 (a GRU), a sequence of 4 over a batch of 2 with 5 inputs.
const X: [i64; 3] = [4, 2, 5];
const W: [i64; 3] = [1, 6, 5];
const R: [i64; 3] = [1, 6, 2];

fn inputs<'a>(w: &'a [i64], r: &'a [i64]) -> CommonInputs<'a> {
    CommonInputs { x: &X, w, r, b: None, sequence_lens: None, initial_h: None }
}

fn refusal(inputs: &CommonInputs<'_>) -> String {
    validate_common_rnn_inputs(inputs, 3, 1, 2).unwrap_err().to_string()
}

#[test]
fn the_shapes_of_a_gru_pass() {
    let lens = [4, 0];
    let full = CommonInputs {
        b: Some(&[1, 12]),
        sequence_lens: Some((&[2], &lens)),
        initial_h: Some(&[1, 2, 2]),
        ..inputs(&W, &R)
    };
    validate_common_rnn_inputs(&full, 3, 1, 2).unwrap();
    // Transposed: W {1, 5, 6} and R {1, 2, 6}.
    validate_rnn_inputs_of_layout(&inputs(&[1, 5, 6], &[1, 2, 6]), 3, (1, 2), true).unwrap();
}

#[test]
fn each_weight_of_the_wrong_shape_is_refused() {
    let w = "Input W must have shape {1,6,5}. Actual:";
    let r = "Input R must have shape {1,6,2}. Actual:";
    let cases: [(&[i64], &[i64], &str); 8] = [
        (&[6, 5], &R, w),
        (&[2, 6, 5], &R, w),
        (&[1, 5, 5], &R, w),
        (&[1, 6, 4], &R, w),
        (&W, &[6, 2], r),
        (&W, &[2, 6, 2], r),
        (&W, &[1, 5, 2], r),
        (&W, &[1, 6, 3], r),
    ];
    for (wd, rd, message) in cases {
        let got = refusal(&inputs(wd, rd));
        assert!(got.contains(message), "W {wd:?} R {rd:?}: {got}");
    }
    let transposed =
        validate_rnn_inputs_of_layout(&inputs(&W, &R), 3, (1, 2), true).unwrap_err().to_string();
    assert!(transposed.contains("Input W must have shape {1,5,6}"), "{transposed}");
}

#[test]
fn a_bias_or_an_initial_state_of_the_wrong_shape_is_refused() {
    for b in [&[12][..], &[2, 12], &[1, 6]] {
        let got = refusal(&CommonInputs { b: Some(b), ..inputs(&W, &R) });
        assert!(got.contains("Input B must have shape {1,6*2}. Actual:"), "{b:?}: {got}");
    }
    for h in [&[2, 2][..], &[2, 2, 2], &[1, 3, 2], &[1, 2, 3]] {
        let got = refusal(&CommonInputs { initial_h: Some(h), ..inputs(&W, &R) });
        assert!(got.contains("Input initial_h must have shape {1,2,2}. Actual:"), "{h:?}: {got}");
    }
}

#[test]
fn sequence_lengths_of_the_wrong_shape_or_out_of_range_are_refused() {
    let lens = [1, 1];
    for shape in [&[][..], &[3], &[2, 1]] {
        let got = refusal(&CommonInputs { sequence_lens: Some((shape, &lens)), ..inputs(&W, &R) });
        assert!(
            got.contains("Input sequence_lens must have shape {2}. Actual:"),
            "{shape:?}: {got}"
        );
    }
    for lens in [[-1, 2], [2, 5]] {
        let got = refusal(&CommonInputs { sequence_lens: Some((&[2], &lens)), ..inputs(&W, &R) });
        assert!(
            got.contains("Invalid value/s in sequence_lens. All values must be >= 0 and <= seq_length. seq_length=4"),
            "{lens:?}: {got}"
        );
    }
}
