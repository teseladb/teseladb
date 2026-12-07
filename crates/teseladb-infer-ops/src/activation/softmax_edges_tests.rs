//! Hardmax and Softmax on the rows the original's tests leave out (026 T374): rows with NaN, an axis outside the
//! input, and Hardmax of doubles.

use crate::tests::support::OpTester;

/// Rows of `width` elements built as the probe of the original did: element `j` is `(7j + 3) mod 11`, then one row
/// without NaN, one row with a NaN at each position, one row all NaN and, from width 3, one row with a NaN first and
/// last. All rows go in one tensor, so each row starts `width` elements after the previous one.
fn probe_rows(width: usize) -> (usize, Vec<f32>) {
    let mut cases: Vec<Vec<usize>> = vec![Vec::new()];
    cases.extend((0..width).map(|p| vec![p]));
    cases.push((0..width).collect());
    if width > 2 {
        cases.push(vec![0, width - 1]);
    }
    let mut x = Vec::with_capacity(cases.len() * width);
    for nans in &cases {
        let start = x.len();
        x.extend((0..width).map(|j| ((j * 7 + 3) % 11) as f32));
        for &p in nans {
            x[start + p] = f32::NAN;
        }
    }
    (cases.len(), x)
}

/// Runs Hardmax 13 on the probe rows of `width` and expects the 1 of each row at `ones` (`None`: the row all zeros).
fn expect_probe_rows(width: usize, ones: &[Option<usize>]) {
    let (rows, x) = probe_rows(width);
    assert_eq!(rows, ones.len(), "one expectation per probe row");
    let mut y = vec![0.0_f32; rows * width];
    for (row, one) in ones.iter().enumerate() {
        if let Some(j) = one {
            y[row * width + j] = 1.0;
        }
    }
    let mut t = OpTester::with_opset("Hardmax", 13);
    t.add_input::<f32>(&[rows, width], &x);
    t.add_output::<f32>(&[rows, width], &y);
    t.run();
}

// The expectations below are the outputs of the original's Hardmax on x86_64, recorded in lane e026-ix's notes: its
// row maximum is a vectorized reduction whose result with NaN depends on where the row falls among the packets.

/// Width 3: too short for a packet, the maximum folds left to right and keeps a NaN only when it comes first.
#[test]
fn hardmax_nan_rows_of_width_3_match_the_original() {
    expect_probe_rows(3, &[Some(1), None, Some(2), Some(1), None, None]);
}

/// Width 8: every row starts on a packet; a NaN in the first lane of the first packet survives the packet maximum.
#[test]
fn hardmax_nan_rows_of_width_8_match_the_original() {
    let mut ones = vec![Some(1), None, Some(4)];
    ones.extend([Some(1); 6]);
    ones.extend([None, None]);
    expect_probe_rows(8, &ones);
}

/// Width 9: rows start at every offset within a packet, so a NaN first is outside the packets in most rows.
#[test]
fn hardmax_nan_rows_of_width_9_match_the_original() {
    let mut ones = vec![Some(1), Some(1), Some(4)];
    ones.extend([Some(1); 7]);
    ones.extend([None, Some(1)]);
    expect_probe_rows(9, &ones);
}

/// Width 16: two packets side by side; a NaN at 4, 8 or 12 is dropped where it meets the other packet's lane.
#[test]
fn hardmax_nan_rows_of_width_16_match_the_original() {
    let mut ones = vec![Some(1), None, Some(12)];
    ones.extend([Some(1); 14]);
    ones.extend([None, None]);
    expect_probe_rows(16, &ones);
}

/// Width 17: packets, a scalar head or tail depending on the row, and a NaN first dropped in every row.
#[test]
fn hardmax_nan_rows_of_width_17_match_the_original() {
    let mut ones = vec![Some(1), Some(1), Some(12)];
    ones.extend([Some(1); 15]);
    ones.extend([None, Some(1)]);
    expect_probe_rows(17, &ones);
}

/// From version 13 a row along a middle axis is gathered contiguous first, as the original's transposition does: the
/// rows of width 3 of a [1, 3, 2] input on axis 1 are the columns.
#[test]
fn hardmax_on_a_middle_axis_drops_a_nan_row_like_the_original() {
    let mut t = OpTester::with_opset("Hardmax", 13);
    t.add_attribute_int("axis", 1);
    t.add_input::<f32>(&[1, 3, 2], &[f32::NAN, 1.0, 2.0, f32::NAN, 1.0, 0.0]);
    t.add_output::<f32>(&[1, 3, 2], &[0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
    t.run();
}

/// The original moves the axis last by swapping it with the last axis, so with four axes and axis 1 its rows of a
/// [1, 5, 2, 3] input follow the order (last axis, third axis), not (third axis, last axis). The row at third index 1
/// and last index 1 is row 3 of that buffer: it starts at element 15, one before a packet, so its first element
/// stays out of the packets and its NaN is dropped. Row 4 of the other order would start on a packet and keep it.
#[test]
fn hardmax_places_rows_as_the_original_transposition_does() {
    let mut x: Vec<f32> = (0..30).map(|i| (i / 6 + 1) as f32).collect();
    x[4] = f32::NAN;
    let mut y = vec![0.0_f32; 30];
    y[24..].fill(1.0);
    let mut t = OpTester::with_opset("Hardmax", 13);
    t.add_attribute_int("axis", 1);
    t.add_input::<f32>(&[1, 5, 2, 3], &x);
    t.add_output::<f32>(&[1, 5, 2, 3], &y);
    t.run();
}

#[test]
fn an_axis_outside_the_input_is_refused() {
    let mut t = OpTester::with_opset("Softmax", 13);
    t.add_attribute_int("axis", 2);
    t.add_input::<f32>(&[2, 3], &[0.0; 6]);
    t.add_output::<f32>(&[2, 3], &[0.0; 6]);
    let err = t.outputs().expect_err("axis");
    assert!(err.contains("axis 2 is outside the rank 2 of the input"), "{err}");
}

#[test]
fn hardmax_of_doubles_is_refused() {
    let mut t = OpTester::with_opset("Hardmax", 13);
    t.add_input::<f64>(&[3], &[1.0, 2.0, 3.0]);
    t.add_output::<f64>(&[3], &[0.0; 3]);
    assert!(t.outputs().is_err());
}
