// Origin: 0b40b0db6334d21be1a00a6d0de9f8918f4e3f7b35c754c8aadd4320124218f4
//! The original's tests of `test/providers/cpu/nn/conv_op_test.cc`, translated (026 FR-117, FR-128): each test keeps
//! its name, opset, data
//! and expected values.
//! Out with their execution provider (they run only on another provider of the original): Conv2D_ZeroDilation_Dml,
//! Conv2D_ZeroStride_Dml.

use crate::tests::support::{
    ExpectResult, LATEST_OPSET, ORIGINAL_DEFAULT_OPSET, OpTester, RandomValueGenerator, dims,
};

/// The original's `TestConvOp`: one Conv node with the attributes of `attributes` (`pads`, or `auto_pad` when it has
/// none), inputs `X`, `W` (a weight of the graph when `weight_is_initializer` holds) and, given three, `B`, run at
/// `opset` (the latest for -1) and checked against the expected output, within `epsilon` when it is given.
macro_rules! test_conv_op {
    ($attributes:expr, $inputs:expr, $input_shapes:expr, $expected_output:expr, $expected_output_shape:expr,
     $weight_is_initializer:expr, $epsilon:expr, $expect_result:expr, $err_str:expr, $opset:expr) => {{
        let attributes: &ConvOpAndTestAttributes = $attributes;
        let inputs: &[&[f32]] = $inputs;
        let input_shapes: &[&[i64]] = $input_shapes;
        let expected_output: &[f32] = $expected_output;
        let expected_output_shape: &[i64] = $expected_output_shape;
        let epsilon: Option<f32> = $epsilon;
        let opset: i64 = $opset;
        let mut test = OpTester::with_opset("Conv", if opset == -1 { LATEST_OPSET } else { opset });
        test.add_attribute_int("group", attributes.group);
        test.add_attribute_ints("kernel_shape", &attributes.kernel_shape);
        if !attributes.dilations.is_empty() {
            test.add_attribute_ints("dilations", &attributes.dilations);
        }
        if !attributes.pads.is_empty() {
            test.add_attribute_ints("pads", &attributes.pads);
        } else {
            test.add_attribute_string("auto_pad", attributes.auto_pad);
        }
        if !attributes.strides.is_empty() {
            test.add_attribute_ints("strides", &attributes.strides);
        }
        test.add_input::<f32>(&dims(input_shapes[0]), inputs[0]);
        test.add_input_initializer::<f32>(
            &dims(input_shapes[1]),
            inputs[1],
            $weight_is_initializer,
        );
        if inputs.len() == 3 {
            test.add_input::<f32>(&dims(input_shapes[2]), inputs[2]);
        }
        test.add_output::<f32>(&dims(expected_output_shape), expected_output);
        if let Some(epsilon) = epsilon {
            test.set_output_abs_err(f64::from(epsilon));
        }
        test.run_as($expect_result, $err_str);
    }};
}

/// The original's `ConvOpAndTestAttributes`.
struct ConvOpAndTestAttributes {
    auto_pad: &'static str,
    dilations: Vec<i64>,
    group: i64,
    kernel_shape: Vec<i64>,
    pads: Vec<i64>,
    strides: Vec<i64>,
}

// ConvTest.Conv1D_1
#[test]
fn conv1_d_1() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1],
        group: 1,
        kernel_shape: vec![1],
        pads: vec![0, 0],
        strides: vec![1],
    };
    let x: Vec<f32> =
        vec![-0.21559301, 0.46916878, 0.44267005, -0.45174667, -0.052164197, 0.29067183, 0.25101];
    let x_shape: Vec<i64> = vec![1, 1, 7];
    let w: Vec<f32> = vec![0.24472862];
    let w_shape: Vec<i64> = vec![1, 1, 1];
    let y_shape: Vec<i64> = vec![1, 1, 7];
    let expected_vals: Vec<f32> = vec![
        -0.052761782,
        0.11481903,
        0.108334035,
        -0.11055534,
        -0.0127660725,
        0.071135715,
        0.061429333,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv1D_1_DefaultStridesAndDilations
#[test]
fn conv1_d_1_default_strides_and_dilations() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![],
        group: 1,
        kernel_shape: vec![1],
        pads: vec![0, 0],
        strides: vec![],
    };
    let x: Vec<f32> =
        vec![-0.21559301, 0.46916878, 0.44267005, -0.45174667, -0.052164197, 0.29067183, 0.25101];
    let x_shape: Vec<i64> = vec![1, 1, 7];
    let w: Vec<f32> = vec![0.24472862];
    let w_shape: Vec<i64> = vec![1, 1, 1];
    let y_shape: Vec<i64> = vec![1, 1, 7];
    let expected_vals: Vec<f32> = vec![
        -0.052761782,
        0.11481903,
        0.108334035,
        -0.11055534,
        -0.0127660725,
        0.071135715,
        0.061429333,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv1D_2
#[test]
fn conv1_d_2() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![2],
        group: 1,
        kernel_shape: vec![2],
        pads: vec![2, 2],
        strides: vec![2],
    };
    let x: Vec<f32> = vec![
        0.11094123,
        -0.0038032234,
        0.38961232,
        0.33259106,
        0.027943492,
        -0.08360505,
        -0.4100455,
        -0.09502679,
        -0.11361867,
        -0.02549532,
        0.36965364,
        0.35291445,
        -0.34991077,
        -0.22024286,
        0.23085934,
        -0.4575522,
        -0.17685726,
        -0.060305357,
        -0.39961392,
        -0.19385704,
        -0.10454908,
        -0.14503944,
        -0.31941986,
        -0.15372398,
    ];
    let x_shape: Vec<i64> = vec![3, 1, 8];
    let w: Vec<f32> = vec![0.13225573, 0.09750444, 0.34698492, 0.474343];
    let w_shape: Vec<i64> = vec![2, 1, 2];
    let y_shape: Vec<i64> = vec![3, 2, 5];
    let expected_vals: Vec<f32> = vec![
        0.010817262,
        0.052661546,
        0.054253075,
        -0.03628557,
        -0.05423087,
        0.052624196,
        0.22330481,
        0.1484444,
        -0.18480624,
        -0.14227961,
        -0.011078324,
        0.021016147,
        0.014770962,
        -0.023767896,
        0.030532472,
        -0.05389422,
        0.13591865,
        -0.037713483,
        -0.01190725,
        0.08010471,
        -0.017244367,
        -0.062354516,
        -0.063045226,
        -0.04497207,
        -0.04224511,
        -0.083891004,
        -0.25092086,
        -0.18825212,
        -0.18779153,
        -0.110833876,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv1D_Bias
#[test]
fn conv1_d_bias() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![2],
        group: 1,
        kernel_shape: vec![1],
        pads: vec![1, 1],
        strides: vec![3],
    };
    let x: Vec<f32> = vec![
        0.45822722,
        0.3877706,
        -0.054139197,
        -0.3013982,
        0.19299334,
        -0.47585696,
        0.46709865,
        0.4078403,
        0.24010122,
        0.41645896,
        -0.038333237,
        0.22969317,
        0.3565492,
        0.12812334,
        0.100966275,
        0.2568252,
        0.41700226,
        0.34114283,
        -0.42999798,
        0.3545404,
        0.40339237,
        0.10174298,
        0.4571312,
        0.085748315,
        0.3808658,
        0.1637851,
        0.12321442,
        -0.19936135,
        0.26019394,
        -0.1840643,
        0.3110783,
        0.1555323,
        -0.14629847,
        -0.17793271,
        -0.013903469,
        -0.09264758,
    ];
    let x_shape: Vec<i64> = vec![2, 2, 9];
    let w: Vec<f32> = vec![-0.17206085, 0.32363158];
    let w_shape: Vec<i64> = vec![1, 2, 1];
    let b: Vec<f32> = vec![0.37892163];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![2, 1, 4];
    let expected_vals: Vec<f32> = vec![
        0.37892163, 0.4625728, 0.49347386, 0.4480142, 0.37892163, 0.24994457, 0.3168209, 0.32773757,
    ];
    let epsilon: f32 = 1.1e-5;
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        Some(epsilon),
        ExpectResult::Success,
        "",
        10
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        Some(epsilon),
        ExpectResult::Success,
        "",
        10
    );
}

// ConvTest.Conv2D_1
#[test]
fn conv2_d_1() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![3, 3],
        pads: vec![1, 1, 1, 2],
        strides: vec![3, 1],
    };
    let x: Vec<f32> = vec![-0.09103918, -0.3251363];
    let x_shape: Vec<i64> = vec![2, 1, 1, 1];
    let w: Vec<f32> = vec![
        0.4312485,
        -0.1255903,
        0.4488955,
        -0.31006178,
        0.13522828,
        -0.067913085,
        0.2267167,
        -0.17391828,
        -0.31299442,
        -0.31545523,
        0.06560016,
        0.26565868,
        0.41363758,
        0.31231558,
        -0.37601823,
        -0.0057088137,
        0.3492285,
        0.4509521,
    ];
    let w_shape: Vec<i64> = vec![2, 1, 3, 3];
    let y_shape: Vec<i64> = vec![2, 2, 1, 2];
    let expected_vals: Vec<f32> = vec![
        -0.012311071,
        0.02822777,
        -0.028432954,
        -0.037657227,
        -0.043967623,
        0.10081234,
        -0.10154513,
        -0.1344886,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv1D_Invalid_Input_Shape
#[test]
fn conv1_d_invalid_input_shape() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1],
        group: 1,
        kernel_shape: vec![2],
        pads: vec![0, 0],
        strides: vec![1],
    };
    let x: Vec<f32> = vec![1.0; 1];
    let x_shape: Vec<i64> = vec![1, 1, 1];
    let dummy_shape: Vec<i64> = vec![1, 1, 2];
    let dummy_vals: Vec<f32> = vec![0.0, 0.0];
    test_conv_op!(
        &attrs,
        &[&x, &dummy_vals],
        &[&x_shape, &dummy_shape],
        &dummy_vals,
        &dummy_shape,
        false,
        None,
        ExpectResult::Failure,
        "Node:node1 Output:Y [ShapeInferenceError] Can't merge shape info. Both inferred and declared dimension have values but they differ. Inferred=0 Declared=2 Dimension=2",
        -1
    );
}

// ConvTest.Conv2D_Invalid_Input_Shape
#[test]
fn conv2_d_invalid_input_shape() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![3, 3],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![1.0; 333];
    let x_shape: Vec<i64> = vec![1, 3, 1, 111];
    let dummy_shape: Vec<i64> = vec![2, 2, 1, 2];
    let dummy_vals: Vec<f32> = vec![-0.0, 0.0, -0.0, -0.0, -0.0, 0.0, -0.0, -0.0];
    test_conv_op!(
        &attrs,
        &[&x, &dummy_vals],
        &[&x_shape, &dummy_shape],
        &dummy_vals,
        &dummy_shape,
        false,
        None,
        ExpectResult::Failure,
        "Node:node1 Output:Y [ShapeInferenceError] Can't merge shape info. Both inferred and declared dimension have values but they differ. Inferred=1 Declared=2 Dimension=0",
        -1
    );
}

// ConvTest.Conv2D_2
#[test]
fn conv2_d_2() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![1, 1],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![
        0.45246148,
        0.15498269,
        0.11199361,
        -0.39421093,
        0.2626859,
        0.13414544,
        -0.27184486,
        -0.43028733,
        -0.26825494,
        0.3893144,
        -0.13631997,
        -0.009590477,
        -0.48771554,
        -0.25256503,
        -0.28128976,
        0.40432018,
        0.07795024,
        0.32698178,
        0.13114393,
        -0.44164258,
        0.124469995,
        0.36739975,
        0.1698916,
        0.20087445,
        0.23339951,
        0.3861373,
        0.111172974,
        0.3877098,
        0.2081275,
        -0.3429794,
        -0.029246658,
        -0.20483524,
        -0.19244328,
        -0.11104947,
        -0.3283049,
        -0.018006772,
        0.36189467,
        -0.40949053,
        -0.18248388,
        -0.33494538,
        -0.3409108,
        0.00649786,
        0.45375645,
        0.08006561,
        -0.1478875,
        0.034442365,
        -0.33322954,
        0.060492396,
        0.42619407,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 7, 7];
    let w: Vec<f32> = vec![-0.44062617];
    let w_shape: Vec<i64> = vec![1, 1, 1, 1];
    let y_shape: Vec<i64> = vec![1, 1, 7, 7];
    let expected_vals: Vec<f32> = vec![
        -0.19936638,
        -0.06828943,
        -0.049347315,
        0.17369966,
        -0.11574628,
        -0.059107993,
        0.11978196,
        0.18959586,
        0.118200146,
        -0.17154212,
        0.060066145,
        0.004225815,
        0.21490024,
        0.11128676,
        0.12394363,
        -0.17815405,
        -0.034346916,
        -0.14407673,
        -0.057785448,
        0.19459929,
        -0.054844737,
        -0.16188595,
        -0.07485868,
        -0.08851054,
        -0.102841936,
        -0.1701422,
        -0.048985723,
        -0.17083508,
        -0.091706425,
        0.1511257,
        0.012886843,
        0.09025577,
        0.08479555,
        0.048931304,
        0.14465973,
        0.007934255,
        -0.15946026,
        0.18043225,
        0.08040717,
        0.1475857,
        0.15021423,
        -0.0028631273,
        -0.19993697,
        -0.035279002,
        0.065163106,
        -0.015176208,
        0.14682966,
        -0.026654534,
        -0.18779226,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_3
#[test]
fn conv2_d_3() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 2,
        kernel_shape: vec![2, 2],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x_shape: Vec<i64> = vec![2, 2, 3, 3];
    let x: Vec<f32> = vec![
        1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
        17.0, 18.0, 1.0, 2.0, 3.0, 7.0, 8.0, 9.0, 4.0, 5.0, 6.0, 13.0, 14.0, 15.0, 1.0e1, 11.0,
        12.0, 16.0, 17.0, 18.0,
    ];
    let w_shape: Vec<i64> = vec![2, 1, 2, 2];
    let w: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 2.0, 4.0, 6.0, 8.0];
    let y_shape: Vec<i64> = vec![2, 2, 2, 2];
    let y: Vec<f32> = vec![
        37.0, 47.0, 67.0, 77.0, 254.0, 274.0, 314.0, 334.0, 58.0, 68.0, 55.0, 65.0, 2.3e2, 2.5e2,
        296.0, 316.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &y,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &y,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_4
#[test]
fn conv2_d_4() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![2, 2],
        pads: vec![1, 2, 3, 1],
        strides: vec![1, 1],
    };
    let x_shape: Vec<i64> = vec![1, 4, 3, 3];
    let x: Vec<f32> = vec![1.0; 36];
    let w_shape: Vec<i64> = vec![2, 4, 2, 2];
    let w: Vec<f32> = vec![1.0; 32];
    let y_shape: Vec<i64> = vec![1, 2, 6, 5];
    let y: Vec<f32> = vec![
        0.0, 4.0, 8.0, 8.0, 4.0, 0.0, 8.0, 16.0, 16.0, 8.0, 0.0, 8.0, 16.0, 16.0, 8.0, 0.0, 4.0,
        8.0, 8.0, 4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 4.0, 8.0, 8.0, 4.0,
        0.0, 8.0, 16.0, 16.0, 8.0, 0.0, 8.0, 16.0, 16.0, 8.0, 0.0, 4.0, 8.0, 8.0, 4.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &y,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &y,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_5
#[test]
fn conv2_d_5() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![2, 2],
        pads: vec![1, 2, 3, 1],
        strides: vec![1, 1],
    };
    let x_shape: Vec<i64> = vec![1, 6, 3, 3];
    let mut x: Vec<f32> = vec![0.0; 54];
    for (i, value) in x.iter_mut().enumerate().take(54) {
        *value = i as f32 + 1.0;
    }
    let w_shape: Vec<i64> = vec![2, 6, 2, 2];
    let w: Vec<f32> = vec![1.0; 48];
    let y_shape: Vec<i64> = vec![1, 2, 6, 5];
    let y: Vec<f32> = vec![
        0.0, 141.0, 288.0, 3.0e2, 153.0, 0.0, 3.0e2, 612.0, 636.0, 324.0, 0.0, 336.0, 684.0, 708.0,
        3.6e2, 0.0, 177.0, 3.6e2, 372.0, 189.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        0.0, 141.0, 288.0, 3.0e2, 153.0, 0.0, 3.0e2, 612.0, 636.0, 324.0, 0.0, 336.0, 684.0, 708.0,
        3.6e2, 0.0, 177.0, 3.6e2, 372.0, 189.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &y,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &y,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_Bias_1
#[test]
fn conv2_d_bias_1() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![2, 2],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![2, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 2, 2, 2];
    let b: Vec<f32> = vec![1.0, -1.0];
    let b_shape: Vec<i64> = vec![2];
    let expected_vals: Vec<f32> = vec![13.0, 17.0, 25.0, 29.0, 11.0, 15.0, 23.0, 27.0];
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_Bias_2
#[test]
fn conv2_d_bias_2() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![4, 4],
        pads: vec![1, 2, 3, 1],
        strides: vec![2, 3],
    };
    let x: Vec<f32> = vec![
        -0.22904816,
        -0.2027832,
        -0.47231445,
        0.02788049,
        0.26858568,
        -0.19361669,
        -0.3985728,
        0.40285516,
        0.20966709,
        -0.39234158,
        -0.075023025,
        0.46628994,
        -0.25671482,
        -0.11862692,
        -0.1897755,
        -0.39676943,
        -0.42689437,
        -0.34458458,
        -0.44834656,
        -0.41608483,
        -0.23649904,
        -0.41952395,
        0.32779032,
        -0.11628741,
        0.2873996,
        0.21717703,
        -0.26514798,
        0.082727134,
        0.005099714,
        -0.41409194,
        0.282655,
        0.48910648,
        -0.15224808,
        -0.2554397,
        0.040990293,
        -0.3579386,
        0.25575548,
        0.41162676,
        -0.06953108,
        0.02951771,
        0.32956594,
        0.4615175,
        -0.32168478,
        0.15545696,
        -0.37791267,
        -0.017123729,
        0.07461834,
        0.38875824,
        0.19808936,
        -0.19913813,
        -0.01129663,
        0.30053526,
        0.44610882,
        0.02503419,
        -0.33702308,
        -0.21012545,
        -0.41627753,
        -0.43801138,
        0.13566172,
        -0.47898364,
        -0.4552694,
        -0.3007912,
        0.06994933,
        -0.074985564,
        -0.22754917,
        -0.46913174,
        0.08644283,
        0.061574936,
        -0.39207458,
        0.4587978,
        0.18890488,
        0.40145808,
    ];
    let x_shape: Vec<i64> = vec![1, 2, 6, 6];
    let w: Vec<f32> = vec![
        -0.48007914,
        -0.21048793,
        0.25050348,
        0.16105676,
        -0.2495164,
        0.1918456,
        0.44247758,
        0.06943017,
        -0.10510382,
        -0.41663575,
        -0.30535555,
        -0.19126329,
        -0.4233232,
        0.49879098,
        0.08122665,
        -0.21777049,
        0.46603143,
        -0.43488777,
        -0.30802524,
        -0.3844331,
        -0.17214277,
        -0.36500064,
        0.21724021,
        0.16365296,
        -0.2292448,
        0.044009626,
        0.27461416,
        -0.06811443,
        0.45061964,
        0.46117294,
        0.20782197,
        -0.31367147,
    ];
    let w_shape: Vec<i64> = vec![1, 2, 4, 4];
    let b: Vec<f32> = vec![-0.4037891];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![1, 1, 4, 2];
    let expected_vals: Vec<f32> = vec![
        -0.34195316,
        -0.61167234,
        -0.3967771,
        -0.7316848,
        -0.56471974,
        0.027880251,
        -0.30450714,
        -0.67867756,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_AutoPad1
#[test]
fn conv2_d_auto_pad1() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "SAME_UPPER",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![3, 3],
        pads: vec![],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![1.0; 25];
    let x_shape: Vec<i64> = vec![1, 1, 5, 5];
    let w: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let y_shape: Vec<i64> = vec![1, 1, 5, 5];
    let expected_vals: Vec<f32> = vec![
        24.0, 33.0, 33.0, 33.0, 2.0e1, 27.0, 36.0, 36.0, 36.0, 21.0, 27.0, 36.0, 36.0, 36.0, 21.0,
        27.0, 36.0, 36.0, 36.0, 21.0, 12.0, 15.0, 15.0, 15.0, 8.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_AutoPad_SAME_UPPER_Stride2
#[test]
fn conv2_d_auto_pad_same_upper_stride2() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "SAME_UPPER",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![3, 3],
        pads: vec![],
        strides: vec![2, 2],
    };
    let x: Vec<f32> = vec![
        1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 4, 4];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let y_shape: Vec<i64> = vec![1, 1, 2, 2];
    let expected_vals: Vec<f32> = vec![54.0, 45.0, 72.0, 54.0];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_AutoPad2
#[test]
fn conv2_d_auto_pad2() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "SAME_LOWER",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![3, 3],
        pads: vec![],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![
        1.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 1.0,
        0.0, 1.0, 1.0, 0.0, 1.0, 0.0, 1.0,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 5, 5];
    let w: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let y_shape: Vec<i64> = vec![1, 1, 5, 5];
    let expected_vals: Vec<f32> = vec![
        11.0, 22.0, 11.0, 22.0, 11.0, 12.0, 24.0, 12.0, 24.0, 12.0, 12.0, 24.0, 12.0, 24.0, 12.0,
        12.0, 24.0, 12.0, 24.0, 12.0, 5.0, 1.0e1, 5.0, 1.0e1, 5.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_AutoPad3
#[test]
fn conv2_d_auto_pad3() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "SAME_UPPER",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![3, 3],
        pads: vec![],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![1.0; 100];
    let x_shape: Vec<i64> = vec![1, 4, 5, 5];
    let w: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0,
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0,
    ];
    let w_shape: Vec<i64> = vec![1, 4, 3, 3];
    let y_shape: Vec<i64> = vec![1, 1, 5, 5];
    let expected_vals: Vec<f32> = vec![
        24.0 * 4.0,
        33.0 * 4.0,
        33.0 * 4.0,
        33.0 * 4.0,
        2.0e1 * 4.0,
        27.0 * 4.0,
        36.0 * 4.0,
        36.0 * 4.0,
        36.0 * 4.0,
        21.0 * 4.0,
        27.0 * 4.0,
        36.0 * 4.0,
        36.0 * 4.0,
        36.0 * 4.0,
        21.0 * 4.0,
        27.0 * 4.0,
        36.0 * 4.0,
        36.0 * 4.0,
        36.0 * 4.0,
        21.0 * 4.0,
        12.0 * 4.0,
        15.0 * 4.0,
        15.0 * 4.0,
        15.0 * 4.0,
        8.0 * 4.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv3D_1
#[test]
fn conv3_d_1() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1, 1],
        group: 1,
        kernel_shape: vec![1, 1, 1],
        pads: vec![0, 0, 0, 0, 0, 0],
        strides: vec![1, 1, 1],
    };
    let x: Vec<f32> = vec![
        -0.43337247,
        -0.4838529,
        -0.30954963,
        0.16074687,
        -0.4667091,
        0.46576786,
        -0.37056273,
        0.4060498,
        -0.035478413,
        -0.31255767,
        0.4267717,
        0.39851123,
        -0.39061406,
        0.25904626,
        -0.20646808,
        0.13824368,
        -0.20149192,
        0.10030073,
        -0.2413364,
        0.12312245,
        0.032734215,
        0.29610634,
        -0.23117441,
        0.33458263,
        0.025674224,
        0.24579227,
        0.11724985,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3, 3];
    let w: Vec<f32> = vec![-0.44214118];
    let w_shape: Vec<i64> = vec![1, 1, 1, 1, 1];
    let y_shape: Vec<i64> = vec![1, 1, 3, 3, 3];
    let expected_vals: Vec<f32> = vec![
        0.19161181,
        0.21393129,
        0.13686463,
        -0.07107281,
        0.20635131,
        -0.20593515,
        0.16384104,
        -0.17953134,
        0.015686467,
        0.13819462,
        -0.18869334,
        -0.17619823,
        0.17270656,
        -0.11453502,
        0.09128804,
        -0.061123222,
        0.08908787,
        -0.04434708,
        0.106704764,
        -0.054437507,
        -0.014473144,
        -0.1309208,
        0.10221173,
        -0.14793275,
        -0.011351632,
        -0.108674884,
        -0.051840983,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv3D_2
#[test]
fn conv3_d_2() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1, 1],
        group: 1,
        kernel_shape: vec![1, 1, 1],
        pads: vec![2, 2, 2, 2, 2, 2],
        strides: vec![2, 2, 2],
    };
    let x: Vec<f32> = vec![
        0.010772407,
        -0.43806642,
        0.45539153,
        -0.2865725,
        0.45676887,
        -0.03205073,
        0.42294002,
        -0.1873087,
        -0.45851585,
        0.04205495,
        -0.13332295,
        -0.2537443,
        -0.23845628,
        0.12214112,
        -0.17781577,
        0.18918455,
        0.37962496,
        -0.033982307,
        0.12737131,
        -0.04028496,
        0.4642703,
        -0.22687292,
        0.17398334,
        -0.30140463,
        -0.4043419,
        -0.33206478,
        0.046553016,
        -0.49479067,
        0.07551575,
        0.11730254,
        0.4704312,
        0.48247373,
        -0.37734976,
        -0.056491584,
        -0.10790631,
        0.043476224,
        0.24469024,
        -0.4100032,
        0.061622262,
        0.2296961,
        0.27883387,
        0.08150351,
        0.2453773,
        0.0825097,
        -0.14718142,
        -0.43011275,
        0.027180076,
        0.3605625,
        0.24954385,
        -0.22505927,
        -0.36272895,
        -0.47674263,
        0.112752974,
        0.49773407,
        0.26863652,
        0.025525272,
        -0.303787,
        0.41126758,
        0.36149073,
        0.008834064,
        -0.07959524,
        0.36013234,
        0.17322391,
        -0.012007326,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 4, 4, 4];
    let w: Vec<f32> = vec![0.32824618];
    let w_shape: Vec<i64> = vec![1, 1, 1, 1, 1];
    let y_shape: Vec<i64> = vec![1, 1, 4, 4, 4];
    let expected_vals: Vec<f32> = vec![
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0035360013,
        0.14948052,
        0.0,
        0.0,
        -0.15050608,
        -0.04376275,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        -0.123863615,
        -0.035419833,
        0.0,
        0.0,
        0.09152615,
        0.08054416,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv3D_Bias
#[test]
fn conv3_d_bias() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![2, 2, 2],
        group: 1,
        kernel_shape: vec![2, 2, 2],
        pads: vec![2, 2, 2, 2, 2, 2],
        strides: vec![2, 2, 2],
    };
    let x: Vec<f32> = vec![
        0.46796227,
        -0.4613912,
        0.33512795,
        -0.40104607,
        0.41722816,
        -0.048133403,
        0.20415884,
        0.031897068,
        -0.04779184,
        -0.079550356,
        0.49876308,
        0.35063732,
        0.48065758,
        0.26985526,
        -0.24634445,
        0.19044137,
        -0.11830494,
        -0.2576888,
        -0.33940935,
        -0.25795102,
        -0.08279827,
        0.3513314,
        -0.29122066,
        -0.43358397,
        -0.13429928,
        0.44032156,
        0.053082585,
        -0.34998703,
        -0.2847461,
        -0.4420995,
        -0.07418054,
        -0.10919416,
        0.28454393,
        0.34987462,
        -0.1931352,
        0.32609254,
        0.48801458,
        0.055740714,
        -0.46457428,
        -0.025244623,
        -0.18780941,
        -0.1472016,
        0.20758587,
        0.4715774,
        -0.055673867,
        -0.49871665,
        0.22741455,
        0.45894253,
        -0.47251898,
        -0.43587658,
        0.28414536,
        -0.27037883,
        0.34227508,
        0.33575428,
        -0.194852,
        -0.2767992,
        -0.42380798,
        -0.43851197,
        0.43724072,
        0.30651176,
        0.45696545,
        0.052919924,
        -0.02361837,
        -0.18608847,
        0.08669537,
        0.32541,
        0.184618,
        -0.19848344,
        -0.2754466,
        0.32004625,
        -0.34846532,
        0.09995961,
        -0.11374691,
        0.21225297,
        -0.023153126,
        0.16713703,
        0.22319108,
        0.03609824,
        -0.15870228,
        0.059984565,
        -0.03951651,
        -0.48414436,
        0.32919085,
        -0.23115817,
        0.3944108,
        -0.35549444,
        -0.17022762,
        -0.055081308,
        0.15856129,
        -0.41834491,
        -0.24744451,
        0.036036372,
        -0.28368875,
        0.46025062,
        0.29092926,
        -0.19932145,
        0.38085645,
        -0.13847029,
        -0.23839748,
        -0.19071233,
        -0.110619366,
        -0.08717871,
        0.2444914,
        -0.14727482,
        0.14371961,
        0.3955056,
        -0.12538022,
        0.115905225,
        0.45980668,
        -0.30005723,
        -0.46578652,
        -0.33955082,
        -0.26718873,
        0.3611911,
        -0.11423084,
        -0.08382437,
        -0.31819308,
        0.14515334,
        0.31572586,
        0.33179206,
        -0.25588572,
        0.11888683,
        0.12824327,
        -0.3310618,
        0.25491595,
        -0.46760574,
        -0.119832575,
        0.18344188,
    ];
    let x_shape: Vec<i64> = vec![2, 1, 4, 4, 4];
    let w: Vec<f32> = vec![
        0.38807797,
        -0.16366065,
        -0.4287191,
        0.42764324,
        0.21517694,
        0.007908165,
        0.33897722,
        0.21843165,
        0.34095365,
        -0.17043981,
        -0.013571739,
        -0.26793742,
        -0.34863436,
        -0.2672276,
        -0.36691007,
        0.37296557,
    ];
    let w_shape: Vec<i64> = vec![2, 1, 2, 2, 2];
    let b: Vec<f32> = vec![0.43101835, -0.4564093];
    let b_shape: Vec<i64> = vec![2];
    let y_shape: Vec<i64> = vec![2, 2, 3, 3, 3];
    let expected_vals: Vec<f32> = vec![
        0.53323615,
        0.6628494,
        0.5446191,
        0.42427984,
        0.6271086,
        0.6721995,
        0.4306404,
        0.42467895,
        0.5383407,
        0.6932926,
        0.42797625,
        0.22187416,
        0.2952202,
        0.832939,
        0.3760535,
        0.43735477,
        0.29207286,
        0.669245,
        0.55270165,
        0.22643596,
        0.5138191,
        0.30413428,
        0.74234235,
        0.2670708,
        0.46175537,
        0.32416004,
        0.51157784,
        -0.2818755,
        -0.50311816,
        -0.5793711,
        -0.59928644,
        -0.5055557,
        -0.75624764,
        -0.443638,
        -0.5730307,
        -0.6302953,
        -0.47566882,
        -0.7289885,
        -0.39009434,
        -0.6694479,
        -0.3882229,
        -0.35774708,
        -0.39807582,
        -0.54770905,
        -0.3587258,
        -0.5326493,
        -0.4085229,
        -0.45378813,
        -0.45458576,
        -0.3795462,
        -0.52507675,
        -0.4243991,
        -0.5558245,
        -0.38563216,
        0.44995537,
        0.50073254,
        0.49359965,
        0.40685803,
        0.4075182,
        0.4628955,
        0.43011883,
        0.40635955,
        0.42603633,
        0.55128413,
        0.5498291,
        0.27105778,
        0.40259144,
        0.5747093,
        0.41879204,
        0.4507708,
        0.42059857,
        0.3950542,
        0.59388906,
        0.16578883,
        0.5332239,
        0.43014786,
        0.5026033,
        0.39225444,
        0.4074971,
        0.5073126,
        0.38236105,
        -0.42407492,
        -0.41936255,
        -0.5241475,
        -0.5220004,
        -0.5028697,
        -0.5122784,
        -0.426013,
        -0.41056606,
        -0.44833732,
        -0.3375919,
        -0.7357061,
        -0.37144446,
        -0.48888147,
        -0.61913705,
        -0.26403207,
        -0.47542816,
        -0.50784606,
        -0.4205916,
        -0.558455,
        -0.39770257,
        -0.45317385,
        -0.55983025,
        -0.25427896,
        -0.5359902,
        -0.48090485,
        -0.3860378,
        -0.49915814,
    ];
    let epsilon: f32 = 0.00021;
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        Some(epsilon),
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_group
#[test]
fn conv2_d_group() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 2,
        kernel_shape: vec![1, 1],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0,
    ];
    let x_shape: Vec<i64> = vec![1, 2, 3, 3];
    let w: Vec<f32> = vec![1.0, 2.0];
    let w_shape: Vec<i64> = vec![2, 1, 1, 1];
    let y_shape: Vec<i64> = vec![1, 2, 3, 3];
    let expected_vals: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 18.0, 2.0e1, 22.0, 24.0, 26.0, 28.0, 3.0e1,
        32.0, 34.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Depthwise2D_Bias_Group1_Issue18992
#[test]
fn depthwise2_d_bias_group1_issue18992() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![1, 1],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![1.0];
    let x_shape: Vec<i64> = vec![1, 1, 1, 1];
    let w: Vec<f32> = vec![0.5];
    let w_shape: Vec<i64> = vec![1, 1, 1, 1];
    let b: Vec<f32> = vec![0.5];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![1, 1, 1, 1];
    let expected_vals: Vec<f32> = vec![1.0];
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Depthwise2D_Bias_Group1_Issue18992_Packed
#[test]
fn depthwise2_d_bias_group1_issue18992_packed() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![1, 1],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![1.0];
    let x_shape: Vec<i64> = vec![1, 1, 1, 1];
    let w: Vec<f32> = vec![0.5; 32];
    let w_shape: Vec<i64> = vec![32, 1, 1, 1];
    let b: Vec<f32> = vec![0.5; 32];
    let b_shape: Vec<i64> = vec![32];
    let y_shape: Vec<i64> = vec![1, 32, 1, 1];
    let expected_vals: Vec<f32> = vec![
        1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
        1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Depthwise2D_Bias_Group1_Issue18992_Packed4
#[test]
fn depthwise2_d_bias_group1_issue18992_packed4() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![8, 8],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![1.0; 64];
    let x_shape: Vec<i64> = vec![1, 1, 8, 8];
    let w: Vec<f32> = vec![0.5; 2048];
    let w_shape: Vec<i64> = vec![32, 1, 8, 8];
    let b: Vec<f32> = vec![0.5; 32];
    let b_shape: Vec<i64> = vec![32];
    let y_shape: Vec<i64> = vec![1, 32, 1, 1];
    let expected_vals: Vec<f32> = vec![
        32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5,
        32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5, 32.5,
        32.5, 32.5,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Depthwise2D_Bias_Group2
#[test]
fn depthwise2_d_bias_group2() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 2,
        kernel_shape: vec![1, 1],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0,
    ];
    let x_shape: Vec<i64> = vec![1, 2, 3, 3];
    let w: Vec<f32> = vec![1.0, 2.0];
    let w_shape: Vec<i64> = vec![2, 1, 1, 1];
    let b: Vec<f32> = vec![1.0, -1.0];
    let b_shape: Vec<i64> = vec![2];
    let y_shape: Vec<i64> = vec![1, 2, 3, 3];
    let expected_vals: Vec<f32> = vec![
        1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 17.0, 19.0, 21.0, 23.0, 25.0, 27.0, 29.0,
        31.0, 33.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Depthwise2D_Bias_Group15
#[test]
fn depthwise2_d_bias_group15() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 15,
        kernel_shape: vec![2, 2],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1,
        31.0, 32.0, 33.0, 34.0, 35.0, 36.0, 37.0, 38.0, 39.0, 4.0e1, 41.0, 42.0, 43.0, 44.0, 45.0,
        46.0, 47.0, 48.0, 49.0, 5.0e1, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0, 57.0, 58.0, 59.0,
    ];
    let x_shape: Vec<i64> = vec![1, 15, 2, 2];
    let w: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1,
        31.0, 32.0, 33.0, 34.0, 35.0, 36.0, 37.0, 38.0, 39.0, 4.0e1, 41.0, 42.0, 43.0, 44.0, 45.0,
        46.0, 47.0, 48.0, 49.0, 5.0e1, 51.0, 52.0, 53.0, 54.0, 55.0, 56.0, 57.0, 58.0, 59.0,
    ];
    let w_shape: Vec<i64> = vec![15, 1, 2, 2];
    let b: Vec<f32> = vec![
        101.0, 102.0, 103.0, 104.0, 105.0, 106.0, 107.0, 108.0, 109.0, 1.1e2, 111.0, 112.0, 113.0,
        114.0, 115.0,
    ];
    let b_shape: Vec<i64> = vec![15];
    let y_shape: Vec<i64> = vec![1, 15, 1, 1];
    let expected_vals: Vec<f32> = vec![
        115.0, 228.0, 469.0, 838.0, 1335.0, 1.96e3, 2713.0, 3594.0, 4603.0, 5.74e3, 7005.0, 8398.0,
        9919.0, 11568.0, 13345.0,
    ];
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.MobileClipDepthwiseMultiplier2_64x64
#[test]
fn mobile_clip_depthwise_multiplier2_64x64() {
    test_mobile_clip_depthwise_multiplier2(64, 64);
}

// ConvTest.MobileClipDepthwiseMultiplier2_128x32
#[test]
fn mobile_clip_depthwise_multiplier2_128x32() {
    test_mobile_clip_depthwise_multiplier2(128, 32);
}

// ConvTest.MobileClipDepthwiseMultiplier2_256x16
#[test]
fn mobile_clip_depthwise_multiplier2_256x16() {
    test_mobile_clip_depthwise_multiplier2(256, 16);
}

// ConvTest.ConvDimWithZero
#[test]
fn conv_dim_with_zero() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![1, 1],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    };
    let x: Vec<f32> = Vec::new();
    let x_shape: Vec<i64> = vec![0, 2, 4, 4];
    let w: Vec<f32> = vec![1.0, 2.0, 1.0, 2.0];
    let w_shape: Vec<i64> = vec![2, 2, 1, 1];
    let out_shape: Vec<i64> = vec![0, 2, 4, 4];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &[],
        &out_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        10
    );
}

// ConvTest.Conv1D_asymmetric_padding
#[test]
fn conv1_d_asymmetric_padding() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1],
        group: 1,
        kernel_shape: vec![3],
        pads: vec![1, 0],
        strides: vec![1],
    };
    let x: Vec<f32> = vec![1.0, 2.0, 3.0];
    let x_shape: Vec<i64> = vec![1, 1, 3];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 3];
    let b: Vec<f32> = vec![0.0];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![1, 1, 2];
    let expected_vals: Vec<f32> = vec![3.0, 6.0];
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv_AutoPad_with_non_default_strides
#[test]
fn conv_auto_pad_with_non_default_strides() {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "SAME_LOWER",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![3, 3],
        pads: vec![],
        strides: vec![2, 2],
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 5, 5];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let expected_vals: Vec<f32> = vec![12.0, 27.0, 24.0, 63.0, 108.0, 81.0, 72.0, 117.0, 84.0];
    let y_shape: Vec<i64> = vec![1, 1, 3, 3];
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        false,
        None,
        ExpectResult::Success,
        "",
        7
    );
    test_conv_op!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        true,
        None,
        ExpectResult::Success,
        "",
        7
    );
}

// ConvTest.Conv2D_ZeroStride
#[test]
fn conv2_d_zero_stride() {
    let mut test = OpTester::with_opset("Conv", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_int("group", 1);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_ints("strides", &[0, 0]);
    let x: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x);
    let w: Vec<f32> = vec![1.0; 9];
    test.add_input::<f32>(&[1, 1, 3, 3], &w);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All stride values must be positive");
}

// ConvTest.Conv2D_NegativeStride
#[test]
fn conv2_d_negative_stride() {
    let mut test = OpTester::with_opset("Conv", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_int("group", 1);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_ints("strides", &[-1, 1]);
    let x: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x);
    let w: Vec<f32> = vec![1.0; 9];
    test.add_input::<f32>(&[1, 1, 3, 3], &w);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All stride values must be positive");
}

// ConvTest.Conv2D_ZeroDilation
#[test]
fn conv2_d_zero_dilation() {
    let mut test = OpTester::with_opset("Conv", ORIGINAL_DEFAULT_OPSET);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_int("group", 1);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("dilations", &[0, 0]);
    let x: Vec<f32> = vec![1.0; 64];
    test.add_input::<f32>(&[1, 1, 8, 8], &x);
    let w: Vec<f32> = vec![1.0; 9];
    test.add_input::<f32>(&[1, 1, 3, 3], &w);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All dilation values must be positive");
}

// ConvTest.Conv2D_InvalidBiasSize (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn conv2_d_invalid_bias_size() {
    let mut test = OpTester::with_opset("Conv", 22);
    test.add_input::<f32>(&[1, 1, 1, 1], &[1.0]);
    test.add_input::<f32>(&[4, 1, 1, 1], &[0.0; 4]);
    test.add_input::<f32>(&[1], &[0.0]);
    test.add_output::<f32>(&[1, 4, 1, 1], &[0.0; 4]);
    test.run_expect_failure("bias must be a 1D tensor of size output_channels");
}

// ConvTest.Conv2D_InvalidBiasRank (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn conv2_d_invalid_bias_rank() {
    let mut test = OpTester::with_opset("Conv", 22);
    test.add_shape_to_tensor_data(false);
    test.add_input::<f32>(&[1, 1, 1, 1], &[1.0]);
    test.add_input::<f32>(&[4, 1, 1, 1], &[0.0; 4]);
    test.add_input::<f32>(&[1, 4], &[0.0; 4]);
    test.add_output::<f32>(&[1, 4, 1, 1], &[0.0; 4]);
    test.run_expect_failure("bias must be a 1D tensor of size output_channels");
}

/// The original's `ComputeDepthwiseMultiplier2Reference`: the depthwise convolution with two filters per channel,
/// summed from the bias in the order of the kernel's rows and columns.
fn compute_depthwise_multiplier2_reference(
    input: &[f32],
    input_shape: &[i64],
    (weights, weight_shape): (&[f32], &[i64]),
    bias: &[f32],
    output_shape: &[i64],
    (stride_h, stride_w): (i64, i64),
    (pad_h, pad_w): (i64, i64),
) -> Vec<f32> {
    let [batch, channels, input_h, input_w] = [0, 1, 2, 3].map(|i| input_shape[i]);
    let [output_channels, _, kernel_h, kernel_w] = [0, 1, 2, 3].map(|i| weight_shape[i]);
    let (output_h, output_w) = (output_shape[2], output_shape[3]);
    let multiplier = output_channels / channels;
    let mut output = vec![0.0f32; (batch * output_channels * output_h * output_w) as usize];
    for n in 0..batch {
        for c in 0..channels {
            for m in 0..multiplier {
                let out_c = c * multiplier + m;
                for oh in 0..output_h {
                    for ow in 0..output_w {
                        let mut sum = bias[out_c as usize];
                        for kh in 0..kernel_h {
                            let ih = oh * stride_h + kh - pad_h;
                            if ih < 0 || ih >= input_h {
                                continue;
                            }
                            for kw in 0..kernel_w {
                                let iw = ow * stride_w + kw - pad_w;
                                if iw < 0 || iw >= input_w {
                                    continue;
                                }
                                let input_index =
                                    ((n * channels + c) * input_h + ih) * input_w + iw;
                                let weight_index = (out_c * kernel_h + kh) * kernel_w + kw;
                                sum += input[input_index as usize] * weights[weight_index as usize];
                            }
                        }
                        let output_index =
                            ((n * output_channels + out_c) * output_h + oh) * output_w + ow;
                        output[output_index as usize] = sum;
                    }
                }
            }
        }
    }
    output
}

/// The original's `TestMobileClipDepthwiseMultiplier2`: a 7×7 depthwise convolution with two filters per channel,
/// stride 2 and padding 3, on random data, against the reference.
fn test_mobile_clip_depthwise_multiplier2(channels: i64, input_hw: i64) {
    let attrs = ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: channels,
        kernel_shape: vec![7, 7],
        pads: vec![3, 3, 3, 3],
        strides: vec![2, 2],
    };
    let mut random = RandomValueGenerator::new((channels + input_hw) as u32);
    let input_shape = [1, channels, input_hw, input_hw];
    let weight_shape = [channels * 2, 1, 7, 7];
    let bias_shape = [channels * 2];
    let output_shape = [1, channels * 2, input_hw / 2, input_hw / 2];
    let count = |shape: &[i64]| shape.iter().product::<i64>() as usize;
    let input = random.uniform(count(&input_shape), -1.0, 1.0);
    let weights = random.uniform(count(&weight_shape), -0.5, 0.5);
    let bias = random.uniform(count(&bias_shape), -0.25, 0.25);
    let expected_output = compute_depthwise_multiplier2_reference(
        &input,
        &input_shape,
        (&weights, &weight_shape),
        &bias,
        &output_shape,
        (2, 2),
        (3, 3),
    );
    test_conv_op!(
        &attrs,
        &[&input, &weights, &bias],
        &[&input_shape, &weight_shape, &bias_shape],
        &expected_output,
        &output_shape,
        true,
        Some(1e-4),
        ExpectResult::Success,
        "",
        12
    );
}

/// The expected output of the original's matrix-product convolutions: `batch` products of `W` (`n × k`) by `X`
/// (`k × m`), each sum from zero in the order of `k`, then the bias of its filter when there is one.
fn matmul_expected(
    (batch, m_count, k_count, n_count): (usize, usize, usize, usize),
    x: &[f32],
    w: &[f32],
    b: Option<&[f32]>,
) -> Vec<f32> {
    let mut expected_vals = vec![0.0f32; batch * n_count * m_count];
    for b_index in 0..batch {
        for m in 0..m_count {
            for n in 0..n_count {
                let mut sum = 0.0f32;
                for k in 0..k_count {
                    sum += x[b_index * k_count * m_count + k * m_count + m] * w[n * k_count + k];
                }
                if let Some(b) = b {
                    sum += b[n];
                }
                expected_vals[b_index * n_count * m_count + n * m_count + m] = sum;
            }
        }
    }
    expected_vals
}

/// The attributes of the original's matrix-product convolutions: a 1×1 kernel, no padding, unit strides.
fn matmul_attributes() -> ConvOpAndTestAttributes {
    ConvOpAndTestAttributes {
        auto_pad: "",
        dilations: vec![1, 1],
        group: 1,
        kernel_shape: vec![1, 1],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
    }
}

/// The original's matrix-product tests: `batch` images of 768 channels by 16 points, 64 filters, Gaussian data
/// drawn from `seed` (and a bias when `with_bias`), with the weight given as an input and then as a weight.
fn matmul_conv(seed: u32, batch: i64, with_bias: bool) {
    const M: i64 = 16;
    const K: i64 = 768;
    const N: i64 = 64;
    let attrs = matmul_attributes();
    let x_shape = [batch, K, M, 1];
    let w_shape = [N, K, 1, 1];
    let y_shape = [batch, N, M, 1];
    let b_shape = [N];
    let mut random = RandomValueGenerator::new(seed);
    let x = random.gaussian((batch * K * M) as usize, 0.0, 0.025);
    let w = random.gaussian((N * K) as usize, 0.0, 0.025);
    let b = if with_bias { random.gaussian(N as usize, 0.0, 0.25) } else { Vec::new() };
    let sizes = (batch as usize, M as usize, K as usize, N as usize);
    let expected_vals = matmul_expected(sizes, &x, &w, with_bias.then_some(&b[..]));
    for weight_is_initializer in [false, true] {
        if with_bias {
            test_conv_op!(
                &attrs,
                &[&x, &w, &b],
                &[&x_shape, &w_shape, &b_shape],
                &expected_vals,
                &y_shape,
                weight_is_initializer,
                None,
                ExpectResult::Success,
                "",
                7
            );
        } else {
            test_conv_op!(
                &attrs,
                &[&x, &w],
                &[&x_shape, &w_shape],
                &expected_vals,
                &y_shape,
                weight_is_initializer,
                None,
                ExpectResult::Success,
                "",
                7
            );
        }
    }
}

// ConvTest.Conv2D_MatMul_SplitK_No_Bias
#[test]
fn conv2_d_mat_mul_split_k_no_bias() {
    matmul_conv(1234, 1, false);
}

// ConvTest.Conv2D_MatMul_SplitK_With_Bias
#[test]
fn conv2_d_mat_mul_split_k_with_bias() {
    matmul_conv(1234, 1, true);
}

// ConvTest.Conv2D_MatMul_Batched_No_Bias
#[test]
fn conv2_d_mat_mul_batched_no_bias() {
    matmul_conv(5678, 2, false);
}

// ConvTest.Conv2D_MatMul_Batched_With_Bias
#[test]
fn conv2_d_mat_mul_batched_with_bias() {
    matmul_conv(5678, 2, true);
}
