// Origin: 48d43bfce4b8edead8f530fcf2ff7241f12043a7728348c67dffd57b9ec1e42c
//! The original's tests of `test/providers/cpu/nn/conv_transpose_op_test.cc`, translated (026 FR-117, FR-128): each
//! test keeps its name, opset, data
//! and expected values.
//! Out with their types (strings and 16-bit floats are not element types of the executor):
//! ConvTranspose_2D_Bias_1<MLFloat16>, ConvTranspose_2D_C2<MLFloat16>,
//! ConvTranspose_2D_outputpadding_strides2<MLFloat16>.
//! Out with their execution provider (they run only on another provider of the original):
//! ConvTranspose_2D_OutputShape_2_OpSet22_CUDA, ConvTranspose_ZeroDilation_Dml, ConvTranspose_ZeroStride_Dml.

use crate::tests::support::{ExpectResult, OpTester, dims};

/// The original's `TestConvTransposeOpInitializer` for `f32`: one ConvTranspose node at opset 11 with the attributes
/// of `attributes` (`pads`, or `auto_pad` when it has none), inputs `X`, `W` and, given three, `B` (the last two
/// weights of the graph when `is_weight_and_bias_initializer` holds), checked against the expected output with the
/// given tolerances (the tester's own where they are 0).
fn test_conv_transpose_op_initializer_f32(
    attributes: &ConvTransposeOpAttributes,
    (inputs, input_shapes): (&[&[f32]], &[&[i64]]),
    (expected_output, expected_output_shape): (&[f32], &[i64]),
    (rel_error, abs_error): (f32, f32),
    is_weight_and_bias_initializer: bool,
    (expect_result, err_str): (ExpectResult, &str),
) {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_attribute_ints("kernel_shape", &attributes.kernel_shape);
    test.add_attribute_int("group", attributes.group);
    if !attributes.pads.is_empty() {
        test.add_attribute_ints("pads", &attributes.pads);
    } else {
        test.add_attribute_string("auto_pad", attributes.auto_pad);
    }
    if !attributes.output_padding.is_empty() {
        test.add_attribute_ints("output_padding", &attributes.output_padding);
    }
    if !attributes.output_shape.is_empty() {
        test.add_attribute_ints("output_shape", &attributes.output_shape);
    }
    if !attributes.strides.is_empty() {
        test.add_attribute_ints("strides", &attributes.strides);
    }
    if !attributes.dilations.is_empty() {
        test.add_attribute_ints("dilations", &attributes.dilations);
    }
    let is_initializers = [false, is_weight_and_bias_initializer, is_weight_and_bias_initializer];
    for (i, input) in inputs.iter().enumerate() {
        test.add_input_initializer::<f32>(&dims(input_shapes[i]), input, is_initializers[i]);
    }
    if rel_error != 0.0 {
        test.set_output_rel_err(f64::from(rel_error));
    }
    if abs_error != 0.0 {
        test.set_output_abs_err(f64::from(abs_error));
    }
    test.add_output::<f32>(&dims(expected_output_shape), expected_output);
    test.run_as(expect_result, err_str);
}

/// The original's `TestConvTransposeOp` for `f32`: the test with the weights as weights of the graph, then as inputs.
macro_rules! test_conv_transpose_op_f32 {
    ($attributes:expr, $inputs:expr, $input_shapes:expr, $expected_output:expr, $expected_output_shape:expr,
     $expect_result:expr, $err_str:expr, $rel_error:expr, $abs_error:expr) => {{
        let inputs: &[&[f32]] = $inputs;
        let input_shapes: &[&[i64]] = $input_shapes;
        let expected: (&[f32], &[i64]) = ($expected_output, $expected_output_shape);
        let errors: (f32, f32) = ($rel_error, $abs_error);
        for is_weight_and_bias_initializer in [true, false] {
            test_conv_transpose_op_initializer_f32(
                $attributes,
                (inputs, input_shapes),
                expected,
                errors,
                is_weight_and_bias_initializer,
                ($expect_result, $err_str),
            );
        }
    }};
}

/// The original's `ConvTransposeOpAttributes`.
struct ConvTransposeOpAttributes {
    kernel_shape: Vec<i64>,
    output_padding: Vec<i64>,
    output_shape: Vec<i64>,
    pads: Vec<i64>,
    strides: Vec<i64>,
    dilations: Vec<i64>,
    group: i64,
    auto_pad: &'static str,
}

// ConvTransposeTest.ConvTranspose_1D
#[test]
fn conv_transpose_1_d() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0],
        strides: vec![1],
        dilations: vec![1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x_shape: Vec<i64> = vec![1, 2, 3];
    let x: Vec<f32> = vec![0.1, 1.0, 2.0, 3.0, 4.0, 5.0];
    let w_shape: Vec<i64> = vec![2, 2, 3];
    let w: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0];
    let y_shape: Vec<i64> = vec![1, 2, 5];
    let expected_vals: Vec<f32> = vec![18.1, 40.2, 66.3, 48.0, 26.0, 9.4, 22.5, 39.6, 3.0e1, 17.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_outputpadding_strides2<float>
#[test]
fn conv_transpose_2_d_outputpadding_strides2_f32() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![1, 1],
        output_shape: vec![],
        pads: vec![1, 1, 1, 1],
        strides: vec![2, 2],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let x: Vec<f32> = vec![
        0.16857791,
        -0.15161794,
        0.08540368,
        0.1820628,
        -0.21746576,
        0.08245695,
        0.1431433,
        -0.4315642,
        0.30591947,
    ];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![
        -0.06230065,
        0.37932432,
        -0.2538885,
        0.33878803,
        0.43709868,
        -0.22477469,
        0.04118127,
        -0.44696793,
        0.06373066,
    ];
    let y_shape: Vec<i64> = vec![1, 1, 6, 6];
    let expected_vals: Vec<f32> = vec![
        0.07368518,
        -0.08925839,
        -0.06627201,
        0.06301362,
        0.03732984,
        -0.01919658,
        -0.00628807,
        -0.02817563,
        -0.01472169,
        0.04392925,
        -0.00689478,
        -0.01549204,
        0.07957941,
        -0.11459791,
        -0.09505399,
        0.07681622,
        0.03604182,
        -0.01853423,
        -0.0270785,
        -0.00680824,
        -0.06650258,
        0.08004665,
        0.07918708,
        -0.0724144,
        0.06256775,
        -0.17838378,
        -0.18863615,
        0.20064656,
        0.133717,
        -0.06876295,
        -0.06398046,
        -0.00864975,
        0.19289537,
        -0.01490572,
        -0.13673618,
        0.01949645,
    ];
    {
        test_conv_transpose_op_f32!(
            &attrs,
            &[&x, &w],
            &[&x_shape, &w_shape],
            &expected_vals,
            &y_shape,
            ExpectResult::Success,
            "",
            0.0,
            0.0
        );
    }
}

// ConvTransposeTest.ConvTranspose_2D_C2<float>
#[test]
fn conv_transpose_2_d_c2_f32() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x_shape: Vec<i64> = vec![1, 2, 3, 3];
    let x: Vec<f32> = vec![
        0.43, 0.42871708, 0.29552767, 0.17258859, 0.6808702, 0.7090254, 0.60937387, 0.58646584,
        0.8452572, 0.47011843, 0.9585421, 0.3972888, 0.0585452, 0.1206734, 0.7672785, 0.46040913,
        0.8349532, 0.02409773,
    ];
    let w_shape: Vec<i64> = vec![2, 1, 2, 2];
    let w: Vec<f32> = vec![
        0.25616416, 0.10246604, 0.08771133, 0.30770606, 0.8436962, 0.3010619, 0.44524363, 0.6056068,
    ];
    let y_shape: Vec<i64> = vec![1, 1, 4, 4];
    let expected_vals: Vec<f32> = vec![
        0.5067877, 1.1041354, 0.7434041, 0.14989007, 0.34063846, 1.1929451, 1.8503029, 0.6351858,
        0.58575004, 1.2577411, 1.2347251, 0.7767055, 0.25844324, 0.8895322, 0.7709804, 0.27468452,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Bias_1<float>
#[test]
fn conv_transpose_2_d_bias_1_f32() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![0, 0],
        output_shape: vec![],
        pads: vec![1, 1, 1, 1],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.22572887,
        -0.07105902,
        -0.4039902,
        -0.14461157,
        0.05367219,
        -0.08353302,
        0.4102339,
        0.4274584,
        -0.3769345,
        -0.4205711,
        -0.1372498,
        0.05485916,
        0.34602994,
        -0.06402895,
        -0.06000063,
        0.07891446,
        -0.09410021,
        0.26251942,
        -0.11043271,
        0.47966552,
        0.34682763,
        -0.04511502,
        0.22414422,
        0.24618894,
        -0.21480265,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 5, 5];
    let w: Vec<f32> = vec![
        -0.0962126,
        0.19827795,
        0.03667754,
        0.367566,
        -0.01076147,
        -0.11781135,
        -0.11574665,
        -0.3840496,
        0.44403327,
    ];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let b: Vec<f32> = vec![0.04676145];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![1, 1, 5, 5];
    let expected_vals: Vec<f32> = vec![
        -0.03781903,
        -0.09041066,
        0.14239404,
        0.09704495,
        -0.03399426,
        0.08749044,
        0.35613984,
        0.07240347,
        -0.2784199,
        -0.00337578,
        0.07770107,
        -0.09561026,
        0.13388641,
        0.3094594,
        0.14015588,
        0.13079405,
        -0.00488365,
        -0.06758944,
        0.45621645,
        0.01566098,
        0.00703105,
        0.12956856,
        0.0103332,
        0.04221053,
        -0.21318194,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Bias_2
#[test]
fn conv_transpose_2_d_bias_2() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![0, 0],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.01270282,
        0.09657472,
        -0.36909008,
        -0.08085269,
        0.0242992,
        0.4087301,
        -0.46927932,
        0.34412372,
        -0.39574206,
        0.2623428,
        0.2735237,
        -0.22265741,
        0.43270493,
        -0.24710381,
        -0.03418651,
        -0.04413456,
        -0.16414353,
        0.3158558,
        0.1087395,
        -0.38577938,
        -0.3898666,
        -0.09614426,
        0.17591673,
        0.40140027,
        -0.0869683,
        -0.47193506,
        -0.05010766,
        0.29325962,
        0.2268027,
        -0.0793834,
        -0.3676449,
        0.20451134,
        0.46361887,
        -0.12190259,
        0.03413916,
        0.12307656,
        0.2856958,
        -0.392129,
        0.17179191,
        0.27161086,
        -0.12766263,
        0.1371125,
        0.28137422,
        -0.39899838,
        0.23824286,
        -0.19693244,
        0.3295678,
        0.46209556,
        -0.46913007,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 7, 7];
    let w: Vec<f32> = vec![-0.34922412, 0.1114341, -0.01778314, 0.46861196];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let b: Vec<f32> = vec![0.17402864];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![1, 1, 8, 8];
    let expected_vals: Vec<f32> = vec![
        0.1695925,
        0.14171794,
        0.31368554,
        0.16113512,
        0.15653302,
        0.033998,
        0.38345876,
        0.12173492,
        0.05362644,
        0.35481372,
        0.09013268,
        -0.06378071,
        0.24394518,
        0.00222442,
        0.5084224,
        -0.07341707,
        0.17984779,
        0.35392997,
        0.03631867,
        0.16350585,
        0.30338728,
        0.2088346,
        0.47435546,
        0.0147884,
        0.20821247,
        0.08664516,
        0.03569011,
        0.16659322,
        0.47522858,
        0.19675478,
        -0.10781619,
        0.02401161,
        0.0965334,
        0.1788421,
        0.36887163,
        0.2512877,
        0.00254938,
        0.04799958,
        0.11982619,
        0.31525785,
        0.12701407,
        0.19566584,
        0.31214368,
        -0.10558143,
        0.18591091,
        0.46830338,
        0.05418756,
        0.20530567,
        0.07357728,
        0.39731777,
        0.1872202,
        0.08253923,
        0.11266428,
        0.17892915,
        0.32709083,
        0.1860041,
        0.16902491,
        0.3129794,
        -0.01718347,
        0.28917417,
        0.07588299,
        0.3202505,
        0.39891475,
        -0.04581133,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_OutputShape_1
#[test]
fn conv_transpose_2_d_output_shape_1() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![],
        output_shape: vec![4, 4],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let image_size: i64 = 16;
    let input_channels: i64 = 3;
    let output_channels: i64 = 3;
    let mut x: Vec<f32> = Vec::new();
    x.extend(std::iter::repeat_n(1.0, input_channels as usize * image_size as usize));
    let mut w: Vec<f32> = Vec::new();
    let kernel_size: i64 = output_channels * input_channels * 3 * 3;
    w.extend(std::iter::repeat_n(1.0, kernel_size as usize));
    let x_shape: Vec<i64> = vec![1, 3, 4, 4];
    let w_shape: Vec<i64> = vec![3, 3, 3, 3];
    let y_shape: Vec<i64> = vec![1, 3, 4, 4];
    let expected_vals: Vec<f32> = vec![
        12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0, 18.0, 12.0, 18.0, 18.0,
        12.0, 12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0, 18.0, 12.0, 18.0,
        18.0, 12.0, 12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0, 18.0, 12.0,
        18.0, 18.0, 12.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_1D_OutputShape_1_group_2_for_transpose_path
#[test]
fn conv_transpose_1_d_output_shape_1_group_2_for_transpose_path() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3],
        output_padding: vec![],
        output_shape: vec![4],
        pads: vec![0, 0],
        strides: vec![1],
        dilations: vec![1],
        group: 2,
        auto_pad: "NOTSET",
    };
    let image_size: i64 = 4;
    let input_channels: i64 = 6;
    let output_channels: i64 = 3;
    let mut x: Vec<f32> = Vec::new();
    x.extend(std::iter::repeat_n(1.0, input_channels as usize * image_size as usize));
    let mut w: Vec<f32> = Vec::new();
    let kernel_size: i64 = output_channels * input_channels * 3;
    w.extend(std::iter::repeat_n(1.0, kernel_size as usize));
    let x_shape: Vec<i64> = vec![1, 6, 4];
    let w_shape: Vec<i64> = vec![6, 3, 3];
    let y_shape: Vec<i64> = vec![1, 6, 4];
    let expected_vals: Vec<f32> = vec![
        6.0, 9.0, 9.0, 6.0, 6.0, 9.0, 9.0, 6.0, 6.0, 9.0, 9.0, 6.0, 6.0, 9.0, 9.0, 6.0, 6.0, 9.0,
        9.0, 6.0, 6.0, 9.0, 9.0, 6.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_OutputShape_1_group_2_for_transpose_path
#[test]
fn conv_transpose_2_d_output_shape_1_group_2_for_transpose_path() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![],
        output_shape: vec![4, 4],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 2,
        auto_pad: "NOTSET",
    };
    let image_size: i64 = 16;
    let input_channels: i64 = 6;
    let output_channels: i64 = 3;
    let mut x: Vec<f32> = Vec::new();
    x.extend(std::iter::repeat_n(1.0, input_channels as usize * image_size as usize));
    let mut w: Vec<f32> = Vec::new();
    let kernel_size: i64 = output_channels * input_channels * 3 * 3;
    w.extend(std::iter::repeat_n(1.0, kernel_size as usize));
    let x_shape: Vec<i64> = vec![1, 6, 4, 4];
    let w_shape: Vec<i64> = vec![6, 3, 3, 3];
    let y_shape: Vec<i64> = vec![1, 6, 4, 4];
    let expected_vals: Vec<f32> = vec![
        12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0, 18.0, 12.0, 18.0, 18.0,
        12.0, 12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0, 18.0, 12.0, 18.0,
        18.0, 12.0, 12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0, 18.0, 12.0,
        18.0, 18.0, 12.0, 12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0, 18.0,
        12.0, 18.0, 18.0, 12.0, 12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0,
        18.0, 12.0, 18.0, 18.0, 12.0, 12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0,
        27.0, 18.0, 12.0, 18.0, 18.0, 12.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_OutputShape_2
#[test]
fn conv_transpose_2_d_output_shape_2() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![1, 5],
        output_padding: vec![],
        output_shape: vec![1, 14],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0];
    let x_shape: Vec<i64> = vec![1, 1, 1, 10];
    let w: Vec<f32> = vec![1.0, 2.0, 3.0, 2.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 1, 5];
    let b: Vec<f32> = vec![1.0];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![1, 1, 1, 14];
    let expected_vals: Vec<f32> =
        vec![1.0, 2.0, 5.0, 11.0, 19.0, 28.0, 37.0, 46.0, 55.0, 64.0, 63.0, 51.0, 27.0, 1.0e1];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_OutputShapeWithBatchSize
#[test]
fn conv_transpose_2_d_output_shape_with_batch_size() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![1, 5],
        output_padding: vec![],
        output_shape: vec![1, 14],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0,
    ];
    let x_shape: Vec<i64> = vec![2, 1, 1, 10];
    let w: Vec<f32> = vec![1.0, 2.0, 3.0, 2.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 1, 5];
    let b: Vec<f32> = vec![1.0];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![2, 1, 1, 14];
    let expected_vals: Vec<f32> = vec![
        1.0, 2.0, 5.0, 11.0, 19.0, 28.0, 37.0, 46.0, 55.0, 64.0, 63.0, 51.0, 27.0, 1.0e1, 11.0,
        32.0, 65.0, 91.0, 109.0, 118.0, 127.0, 136.0, 145.0, 154.0, 143.0, 111.0, 57.0, 2.0e1,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_InvalidKernelShape
#[test]
fn conv_transpose_invalid_kernel_shape() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![1, 1, 1, 5],
        output_padding: vec![],
        output_shape: vec![1, 14],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0,
    ];
    let x_shape: Vec<i64> = vec![2, 1, 1, 10];
    let w: Vec<f32> = vec![1.0, 2.0, 3.0, 2.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 1, 5];
    let b: Vec<f32> = vec![1.0];
    let b_shape: Vec<i64> = vec![1];
    let y_shape: Vec<i64> = vec![2, 1, 1, 14];
    let expected_vals: Vec<f32> = vec![
        1.0, 2.0, 5.0, 11.0, 19.0, 28.0, 37.0, 46.0, 55.0, 64.0, 63.0, 51.0, 27.0, 1.0e1, 11.0,
        32.0, 65.0, 91.0, 109.0, 118.0, 127.0, 136.0, 145.0, 154.0, 143.0, 111.0, 57.0, 2.0e1,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Failure,
        "Attribute kernel_shape has incorrect size",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_InvalidBiasShape_1
#[test]
fn conv_transpose_invalid_bias_shape_1() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![1, 5],
        output_padding: vec![],
        output_shape: vec![1, 14],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0,
    ];
    let x_shape: Vec<i64> = vec![2, 1, 1, 10];
    let w: Vec<f32> = vec![1.0, 2.0, 3.0, 2.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 1, 5];
    let b: Vec<f32> = vec![1.0, 2.0];
    let b_shape: Vec<i64> = vec![2];
    let y_shape: Vec<i64> = vec![2, 1, 1, 14];
    let expected_vals: Vec<f32> = vec![
        1.0, 2.0, 5.0, 11.0, 19.0, 28.0, 37.0, 46.0, 55.0, 64.0, 63.0, 51.0, 27.0, 1.0e1, 11.0,
        32.0, 65.0, 91.0, 109.0, 118.0, 127.0, 136.0, 145.0, 154.0, 143.0, 111.0, 57.0, 2.0e1,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Failure,
        "Bias shape is not compatible with number of output channels. It should be a 1-D tensor with size num_output_channels(M).",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_InvalidBiasShape_2
#[test]
fn conv_transpose_invalid_bias_shape_2() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![1, 5],
        output_padding: vec![],
        output_shape: vec![1, 14],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0,
    ];
    let x_shape: Vec<i64> = vec![2, 1, 1, 10];
    let w: Vec<f32> = vec![1.0, 2.0, 3.0, 2.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 1, 5];
    let b: Vec<f32> = vec![1.0, 2.0];
    let b_shape: Vec<i64> = vec![1, 2];
    let y_shape: Vec<i64> = vec![2, 1, 1, 14];
    let expected_vals: Vec<f32> = vec![
        1.0, 2.0, 5.0, 11.0, 19.0, 28.0, 37.0, 46.0, 55.0, 64.0, 63.0, 51.0, 27.0, 1.0e1, 11.0,
        32.0, 65.0, 91.0, 109.0, 118.0, 127.0, 136.0, 145.0, 154.0, 143.0, 111.0, 57.0, 2.0e1,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Failure,
        "Bias shape is not compatible with number of output channels. It should be a 1-D tensor with size num_output_channels(M).",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_onnx
#[test]
fn conv_transpose_onnx() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0,
    ];
    let w_shape: Vec<i64> = vec![1, 2, 3, 3];
    let y_shape: Vec<i64> = vec![1, 2, 5, 5];
    let expected_vals: Vec<f32> = vec![
        0.0, 0.0, 1.0, 4.0, 4.0, 0.0, 6.0, 2.0e1, 26.0, 2.0e1, 9.0, 36.0, 84.0, 84.0, 57.0, 36.0,
        9.0e1, 164.0, 134.0, 8.0e1, 36.0, 84.0, 145.0, 112.0, 64.0, 0.0, 9.0, 28.0, 31.0, 22.0,
        27.0, 78.0, 155.0, 134.0, 83.0, 9.0e1, 225.0, 408.0, 327.0, 192.0, 117.0, 2.7e2, 461.0,
        3.5e2, 197.0, 9.0e1, 201.0, 334.0, 247.0, 136.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_onnx2
#[test]
fn conv_transpose_onnx2() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0,
    ];
    let x_shape: Vec<i64> = vec![1, 2, 3, 3];
    let w: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0,
    ];
    let w_shape: Vec<i64> = vec![2, 3, 2, 2];
    let y_shape: Vec<i64> = vec![1, 3, 4, 4];
    let expected_vals: Vec<f32> = vec![
        108.0, 237.0, 263.0, 145.0, 2.7e2, 592.0, 652.0, 358.0, 354.0, 772.0, 832.0, 454.0, 222.0,
        481.0, 515.0, 279.0, 144.0, 317.0, 359.0, 197.0, 366.0, 8.0e2, 892.0, 486.0, 498.0, 1076.0,
        1168.0, 6.3e2, 306.0, 657.0, 707.0, 379.0, 1.8e2, 397.0, 455.0, 249.0, 462.0, 1008.0,
        1132.0, 614.0, 642.0, 1.38e3, 1504.0, 806.0, 3.9e2, 833.0, 899.0, 479.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_onnx_group
#[test]
fn conv_transpose_onnx_group() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![1, 1],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 4,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> =
        vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0];
    let x_shape: Vec<i64> = vec![1, 16, 1, 1];
    let w: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0, 24.0, 25.0, 26.0, 27.0, 28.0, 29.0, 3.0e1,
        31.0,
    ];
    let w_shape: Vec<i64> = vec![16, 2, 1, 1];
    let y_shape: Vec<i64> = vec![1, 8, 1, 1];
    let expected_vals: Vec<f32> = vec![28.0, 34.0, 252.0, 274.0, 732.0, 7.7e2, 1468.0, 1522.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_1
#[test]
fn conv_transpose_2_d_dilation_1() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![2, 2],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![11.0, 12.0, 21.0, 22.0];
    let x_shape: Vec<i64> = vec![1, 1, 2, 2];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 4, 4];
    let expected_vals: Vec<f32> = vec![
        11.0, 12.0, 11.0, 12.0, 21.0, 22.0, 21.0, 22.0, 11.0, 12.0, 11.0, 12.0, 21.0, 22.0, 21.0,
        22.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_2
#[test]
fn conv_transpose_2_d_dilation_2() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![3, 3],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![11.0, 12.0, 21.0, 22.0];
    let x_shape: Vec<i64> = vec![1, 1, 2, 2];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 5, 5];
    let expected_vals: Vec<f32> = vec![
        11.0, 12.0, 0.0, 11.0, 12.0, 21.0, 22.0, 0.0, 21.0, 22.0, 0.0, 0.0, 0.0, 0.0, 0.0, 11.0,
        12.0, 0.0, 11.0, 12.0, 21.0, 22.0, 0.0, 21.0, 22.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_3
#[test]
fn conv_transpose_2_d_dilation_3() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![2, 2],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![3.0, 8.0, 1.0, 9.0, 5.0, 7.0, 3.0, 2.0, 6.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![7.0, 2.0, 1.0, 9.0];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 5, 5];
    let expected_vals: Vec<f32> = vec![
        21.0, 56.0, 13.0, 16.0, 2.0, 63.0, 35.0, 67.0, 1.0e1, 14.0, 24.0, 22.0, 76.0, 76.0, 21.0,
        9.0, 5.0, 88.0, 45.0, 63.0, 3.0, 2.0, 33.0, 18.0, 54.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_4
#[test]
fn conv_transpose_2_d_dilation_4() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![3, 3],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![3.0, 8.0, 1.0, 9.0, 5.0, 7.0, 3.0, 2.0, 6.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![7.0, 2.0, 1.0, 9.0];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 6, 6];
    let expected_vals: Vec<f32> = vec![
        21.0, 56.0, 7.0, 6.0, 16.0, 2.0, 63.0, 35.0, 49.0, 18.0, 1.0e1, 14.0, 21.0, 14.0, 42.0,
        6.0, 4.0, 12.0, 3.0, 8.0, 1.0, 27.0, 72.0, 9.0, 9.0, 5.0, 7.0, 81.0, 45.0, 63.0, 3.0, 2.0,
        6.0, 27.0, 18.0, 54.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_AsymmetricPads_1
#[test]
fn conv_transpose_2_d_dilation_asymmetric_pads_1() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![2, 2, 1, 1],
        strides: vec![1, 1],
        dilations: vec![3, 3],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![3.0, 8.0, 1.0, 9.0, 5.0, 7.0, 3.0, 2.0, 6.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![7.0, 2.0, 1.0, 9.0];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 3, 3];
    let expected_vals: Vec<f32> = vec![42.0, 6.0, 4.0, 1.0, 27.0, 72.0, 7.0, 81.0, 45.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_AsymmetricPads_2
#[test]
fn conv_transpose_2_d_dilation_asymmetric_pads_2() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![1, 1, 2, 2],
        strides: vec![1, 1],
        dilations: vec![3, 3],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![3.0, 8.0, 1.0, 9.0, 5.0, 7.0, 3.0, 2.0, 6.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![7.0, 2.0, 1.0, 9.0];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 3, 3];
    let expected_vals: Vec<f32> = vec![35.0, 49.0, 18.0, 14.0, 42.0, 6.0, 8.0, 1.0, 27.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_AsymmetricPads_3
#[test]
fn conv_transpose_2_d_dilation_asymmetric_pads_3() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![2, 2, 0, 0],
        strides: vec![1, 1],
        dilations: vec![3, 3],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![3.0, 8.0, 1.0, 9.0, 5.0, 7.0, 3.0, 2.0, 6.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![7.0, 2.0, 1.0, 9.0];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 4, 4];
    let expected_vals: Vec<f32> = vec![
        42.0, 6.0, 4.0, 12.0, 1.0, 27.0, 72.0, 9.0, 7.0, 81.0, 45.0, 63.0, 6.0, 27.0, 18.0, 54.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_AsymmetricPads_4
#[test]
fn conv_transpose_2_d_dilation_asymmetric_pads_4() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 2, 2],
        strides: vec![1, 1],
        dilations: vec![3, 3],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![3.0, 8.0, 1.0, 9.0, 5.0, 7.0, 3.0, 2.0, 6.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![7.0, 2.0, 1.0, 9.0];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 4, 4];
    let expected_vals: Vec<f32> = vec![
        21.0, 56.0, 7.0, 6.0, 63.0, 35.0, 49.0, 18.0, 21.0, 14.0, 42.0, 6.0, 3.0, 8.0, 1.0, 27.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_Group_1
#[test]
fn conv_transpose_2_d_dilation_group_1() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![2, 2],
        group: 2,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        3.0, 8.0, 1.0, 9.0, 5.0, 7.0, 3.0, 2.0, 3.0, 7.0, 9.0, 1.0, 5.0, 2.0, 3.0, 9.0, 0.0, 2.0,
    ];
    let x_shape: Vec<i64> = vec![1, 2, 3, 3];
    let w: Vec<f32> = vec![9.0, 3.0, 1.0, 2.0, 3.0, 7.0, 0.0, 8.0];
    let w_shape: Vec<i64> = vec![2, 1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 2, 5, 5];
    let expected_vals: Vec<f32> = vec![
        27.0, 72.0, 18.0, 24.0, 3.0, 81.0, 45.0, 9.0e1, 15.0, 21.0, 3.0e1, 26.0, 43.0, 22.0, 11.0,
        9.0, 5.0, 25.0, 1.0e1, 14.0, 3.0, 2.0, 9.0, 4.0, 6.0, 21.0, 27.0, 52.0, 63.0, 7.0, 15.0,
        6.0, 44.0, 14.0, 21.0, 27.0, 0.0, 125.0, 72.0, 22.0, 0.0, 0.0, 4.0e1, 16.0, 24.0, 0.0, 0.0,
        72.0, 0.0, 16.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_DefaultStridesAndDilations
#[test]
fn conv_transpose_default_strides_and_dilations() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![],
        dilations: vec![],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0,
    ];
    let x_shape: Vec<i64> = vec![1, 2, 3, 3];
    let w: Vec<f32> = vec![
        0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 1.0e1, 11.0, 12.0, 13.0, 14.0, 15.0,
        16.0, 17.0, 18.0, 19.0, 2.0e1, 21.0, 22.0, 23.0,
    ];
    let w_shape: Vec<i64> = vec![2, 3, 2, 2];
    let y_shape: Vec<i64> = vec![1, 3, 4, 4];
    let expected_vals: Vec<f32> = vec![
        108.0, 237.0, 263.0, 145.0, 2.7e2, 592.0, 652.0, 358.0, 354.0, 772.0, 832.0, 454.0, 222.0,
        481.0, 515.0, 279.0, 144.0, 317.0, 359.0, 197.0, 366.0, 8.0e2, 892.0, 486.0, 498.0, 1076.0,
        1168.0, 6.3e2, 306.0, 657.0, 707.0, 379.0, 1.8e2, 397.0, 455.0, 249.0, 462.0, 1008.0,
        1132.0, 614.0, 642.0, 1.38e3, 1504.0, 806.0, 3.9e2, 833.0, 899.0, 479.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_NonDefaultStridesAndDilations
#[test]
fn conv_transpose_2_d_non_default_strides_and_dilations() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![1, 4],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 2],
        dilations: vec![1, 3],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![1.0, 2.0];
    let x_shape: Vec<i64> = vec![1, 1, 1, 2];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 1, 4];
    let y_shape: Vec<i64> = vec![1, 1, 1, 12];
    let expected_vals: Vec<f32> = vec![1.0, 0.0, 2.0, 1.0, 0.0, 2.0, 1.0, 0.0, 2.0, 1.0, 0.0, 2.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_NonDefaultStridesAndDilations_T
#[test]
fn conv_transpose_2_d_non_default_strides_and_dilations_t() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![4, 1],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0],
        strides: vec![2, 1],
        dilations: vec![3, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![1.0, 2.0];
    let x_shape: Vec<i64> = vec![1, 1, 2, 1];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 1, 4, 1];
    let y_shape: Vec<i64> = vec![1, 1, 12, 1];
    let expected_vals: Vec<f32> = vec![1.0, 0.0, 2.0, 1.0, 0.0, 2.0, 1.0, 0.0, 2.0, 1.0, 0.0, 2.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.DimWithZero
#[test]
fn dim_with_zero() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![1, 1],
        output_shape: vec![],
        pads: vec![1, 1, 1, 1],
        strides: vec![2, 2],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![];
    let x_shape: Vec<i64> = vec![0, 1, 3, 3];
    let w: Vec<f32> = vec![
        -0.06230065,
        0.37932432,
        -0.2538885,
        0.33878803,
        0.43709868,
        -0.22477469,
        0.04118127,
        -0.44696793,
        0.06373066,
    ];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let y_shape: Vec<i64> = vec![0, 1, 6, 6];
    let expected_vals: Vec<f32> = vec![];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_3D
#[test]
fn conv_transpose_3_d() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3, 3],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![0, 0, 0, 0, 0, 0],
        strides: vec![1, 1, 1],
        dilations: vec![1, 1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![
        0.82670355,
        -0.041401573,
        0.026631273,
        -0.9765811,
        -0.1628872,
        0.6781846,
        0.38049284,
        0.5573809,
        -0.56348205,
        0.6192993,
        -1.3645133,
        -0.025706587,
        0.3444407,
        1.6839422,
        0.44769225,
        -0.94038606,
        0.1865747,
        0.22024752,
        -1.3399711,
        0.48898873,
        1.3871458,
        -0.4798906,
        -1.3498452,
        1.9507161,
        -0.36717513,
        -1.3160661,
        0.04001215,
        -1.6359671,
        -0.27051282,
        1.3602601,
        -0.6915065,
        -1.480801,
        0.008796313,
        -0.42371505,
        0.2846156,
        -0.041113783,
        -0.8274711,
        1.649845,
        -1.4032182,
        0.9754836,
        -1.061012,
        1.9735539,
        1.5394408,
        0.46846536,
        1.5393354,
        -0.10323338,
        -0.25534126,
        0.03429055,
        0.3142054,
        -0.4348722,
        -1.399293,
        0.8268838,
        0.061832584,
        1.32346,
        1.326872,
        0.015338173,
        -0.7772104,
        0.82150716,
        -0.8285072,
        -0.745792,
    ];
    let x_shape: Vec<i64> = vec![1, 1, 3, 4, 5];
    let w: Vec<f32> = vec![
        0.042848215,
        0.063926056,
        -0.01786653,
        -0.007932588,
        -0.06435914,
        0.045959294,
        -0.03683681,
        0.076584175,
        -0.083441734,
        -0.08745442,
        -0.053135775,
        -0.07282642,
        -0.11123853,
        -0.114605635,
        0.050257847,
        0.03769763,
        0.008607149,
        -2.6613474e-5,
        -0.06418988,
        0.11692271,
        0.12203565,
        0.042627826,
        0.098034576,
        -0.010402724,
        -0.12522504,
        -0.10751359,
        0.12747335,
        -0.056666218,
        -0.02816818,
        -0.00018641353,
        -0.053967796,
        0.08958836,
        -0.060138382,
        -0.108521,
        -0.12912428,
        0.05260901,
        0.1330998,
        -0.09916313,
        -0.12123653,
        0.022630543,
        -0.018046886,
        0.08967489,
        -0.033889048,
        -0.006379664,
        0.059431687,
        0.04010451,
        0.103126734,
        0.0036035478,
        0.030677304,
        0.017750308,
        0.012351051,
        0.017721564,
        -0.013308428,
        -0.011259012,
    ];
    let w_shape: Vec<i64> = vec![1, 2, 3, 3, 3];
    let b_shape: Vec<i64> = vec![2];
    let b: Vec<f32> = vec![-0.1178409, -0.060990237];
    let y_shape: Vec<i64> = vec![1, 2, 5, 6, 7];
    let expected_vals: Vec<f32> = vec![
        -0.08241813,
        -0.06676699,
        -0.13411677,
        -0.15724352,
        -0.18772511,
        -0.11080553,
        -0.114930674,
        -0.0953398,
        -0.111061305,
        -0.0413035,
        -0.10902196,
        -0.071916685,
        -0.102583766,
        -0.13639182,
        -0.21214074,
        -0.18799849,
        -0.15122052,
        0.00434383,
        -0.011207409,
        -0.11604968,
        -0.08378546,
        -0.1722928,
        -0.044016793,
        -0.1914465,
        -0.16952308,
        -0.39505655,
        0.080385,
        -0.15767722,
        -0.060116887,
        -0.16235165,
        -0.075614765,
        -0.14631891,
        0.05837299,
        -0.31712085,
        -0.13272354,
        -0.08320008,
        -0.1967324,
        -0.033198006,
        -0.06718128,
        -0.2568521,
        0.0314174,
        -0.15864298,
        -0.13070306,
        -0.09003539,
        -0.29147533,
        -0.024966106,
        0.079442084,
        -0.096389435,
        -0.09941827,
        -0.3365072,
        -0.4451772,
        -0.13154466,
        -0.08992967,
        -0.16572365,
        0.06494926,
        -0.21230686,
        -0.11307171,
        -0.056943115,
        -0.35291147,
        -0.317253,
        -0.070464894,
        -0.6300395,
        -0.031246513,
        0.19395588,
        0.011135533,
        0.096916616,
        -0.3942836,
        -0.29872403,
        0.16881491,
        -0.24881886,
        -0.038873613,
        -0.032735735,
        -0.21593677,
        0.088557824,
        0.13849314,
        -0.30753696,
        -0.07219358,
        -0.15177673,
        -0.09156879,
        -0.2286228,
        0.080623806,
        -0.39201033,
        0.07819712,
        -0.19924995,
        -0.3376814,
        -0.033524483,
        0.230105,
        -0.0377952,
        -0.12315659,
        -0.28858358,
        -0.13848148,
        -0.16134796,
        0.012239918,
        0.27276647,
        0.020731017,
        -0.4651906,
        -0.14341736,
        -0.07956973,
        0.1342433,
        -0.16956037,
        0.310399,
        0.34338957,
        -0.040192716,
        0.12504166,
        -0.21490449,
        -0.15410437,
        -0.1338158,
        -0.39244395,
        0.29117042,
        -0.26415867,
        -0.4450379,
        0.0699404,
        0.042872816,
        -0.14961651,
        -0.17582522,
        -0.6919577,
        -0.13723494,
        -0.0681901,
        -0.16183335,
        -0.0021959245,
        -0.0418434,
        -0.32134426,
        0.16967098,
        -0.08680786,
        -0.32077473,
        0.0066963434,
        -0.114091426,
        -0.041066267,
        -0.080250874,
        -0.72594404,
        -0.30254412,
        -0.03862554,
        -0.27475363,
        0.15282185,
        -0.22887689,
        -0.72043663,
        -0.47111863,
        -0.3755179,
        -0.20074406,
        0.16101281,
        -0.20939936,
        -0.21245953,
        0.11726546,
        -0.8030824,
        -0.5866715,
        0.20001571,
        -0.26259118,
        0.17054747,
        0.061063558,
        -0.6348493,
        0.2620284,
        -0.782919,
        -0.31278569,
        0.2926497,
        -0.08745579,
        0.20646049,
        -0.050303012,
        -0.13460274,
        0.060659587,
        -0.037006564,
        -0.1292249,
        -0.11211421,
        -0.038967483,
        -0.21644044,
        -0.24912538,
        0.08591288,
        -0.40798867,
        0.006527111,
        -0.049734667,
        -0.3685795,
        -0.11538547,
        0.27292788,
        0.025990233,
        0.119311824,
        0.0700129,
        -0.156443,
        -0.13340846,
        0.10764159,
        -0.014803357,
        0.046525866,
        0.015691683,
        -0.1869241,
        0.1004442,
        -0.4885978,
        -0.7585998,
        -0.047841772,
        -0.07570776,
        0.0471261,
        0.24483289,
        -0.16554686,
        -0.1250152,
        -0.15132052,
        -0.08515984,
        0.14412321,
        -0.1030291,
        -0.2780918,
        0.05803944,
        -0.10257156,
        -0.4341917,
        -0.13150966,
        -0.53996617,
        -0.15628646,
        0.059058204,
        -0.11976162,
        -0.022163756,
        -0.13519828,
        -0.20148787,
        0.16934697,
        -0.14327072,
        -0.2129095,
        -0.107836396,
        -0.0819309,
        -0.06148723,
        -0.0063935146,
        -0.02425649,
        -0.056219954,
        -0.06095987,
        -0.14403576,
        -0.025357183,
        -0.15828207,
        0.012748428,
        -0.16061643,
        -0.03419252,
        -0.05130991,
        -0.109983265,
        -0.08312916,
        -0.07035978,
        -0.008285124,
        -0.10610263,
        -0.01489019,
        -0.106886685,
        -0.007659614,
        -0.2947925,
        -0.09132287,
        -0.040577132,
        0.089866154,
        -0.24528673,
        -0.055424154,
        0.13783869,
        0.023674607,
        -0.10545369,
        -0.20873478,
        -0.4685722,
        0.09418375,
        -0.06684458,
        0.0410614,
        0.04018917,
        -0.15845582,
        0.06580096,
        0.070554025,
        -0.19462511,
        -0.03526502,
        -0.02956047,
        -0.16035908,
        -0.0638171,
        -0.261022,
        -0.022948403,
        0.08353848,
        -0.041173913,
        0.04770004,
        0.091520615,
        0.006987013,
        -0.39962748,
        0.23266485,
        -0.32719564,
        -0.12885109,
        -0.29559937,
        -0.08031146,
        0.76168066,
        0.0009028502,
        -0.4091536,
        -0.14801738,
        -0.17058557,
        -0.05754847,
        0.2955231,
        -0.089874476,
        0.17254886,
        -0.13203058,
        -0.007648442,
        0.010943003,
        0.04123217,
        0.26074114,
        -0.24313056,
        0.1008903,
        -0.26472318,
        0.01998391,
        -0.03422378,
        -0.024659738,
        0.033793047,
        -0.1998924,
        -0.110185415,
        0.10620246,
        -0.3435271,
        0.019390412,
        0.21691665,
        -0.26076952,
        -0.5040901,
        0.28383943,
        -0.34750903,
        -0.32484284,
        -0.01734912,
        -0.08909689,
        -0.0466362,
        0.21648785,
        0.06733417,
        0.009496197,
        0.18728223,
        -0.35110205,
        -0.04908372,
        -0.36729553,
        -0.346236,
        -0.13589534,
        -0.16435221,
        -0.16853788,
        0.12264759,
        -0.019215636,
        -0.38316554,
        0.35669535,
        -0.56980205,
        -0.059346225,
        0.15008381,
        -0.1751053,
        0.059508912,
        0.116622455,
        -0.32607535,
        -0.22282779,
        -0.29149055,
        -0.3829086,
        0.15905643,
        -0.077926554,
        0.06549884,
        -0.09004557,
        -0.15897253,
        0.26810864,
        -0.08931713,
        -0.047756508,
        -0.14657992,
        0.43070868,
        -0.021787114,
        -0.4532621,
        0.092385404,
        -0.30126676,
        -0.24893704,
        -0.10896815,
        -0.14514503,
        -0.21353528,
        0.018723361,
        0.037694372,
        0.11514955,
        0.13013864,
        -0.25713888,
        -0.056000195,
        -0.3505367,
        0.0836427,
        -0.032017898,
        -0.26742116,
        -0.14740711,
        -0.13330215,
        -0.18958306,
        -0.08968873,
        0.014723815,
        -0.20343366,
        0.3098968,
        0.114284225,
        -0.026738256,
        -0.14110464,
        -0.054464605,
        -0.17529932,
        -0.0030034669,
        -0.050670102,
        -0.04016705,
        -0.062238634,
        -0.04886609,
        -0.042247344,
        -0.12185234,
        0.0357792,
        -0.10265522,
        -0.116296895,
        -0.1035416,
        -0.09126053,
        0.20045105,
        0.12366664,
        0.05460281,
        0.09944453,
        -0.055443168,
        -0.09767935,
        -0.040166672,
        -0.01716708,
        0.020299219,
        0.02864775,
        -0.07159522,
        -0.04354491,
        -0.1390779,
        -0.13270372,
        0.02992779,
        -0.025869183,
        0.12530258,
        0.05101595,
        -0.07891131,
        -0.1051311,
        -0.093200594,
        -0.10368025,
        0.047598884,
        -0.12069465,
        -0.098738566,
        -0.042393237,
        -0.08531736,
        -0.051284637,
        -0.04354899,
        -0.06810297,
        -0.083224006,
        -0.11702064,
        -0.08514082,
        -0.06071842,
        -0.07496775,
        -0.03626109,
        -0.07785503,
        -0.07243007,
        -0.041736744,
        -0.052593358,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w, &b],
        &[&x_shape, &w_shape, &b_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_1D_AsymmetricPads
#[test]
fn conv_transpose_1_d_asymmetric_pads() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![1, 0],
        strides: vec![1],
        dilations: vec![1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0];
    let x_shape: Vec<i64> = vec![1, 1, 4];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 2, 4];
    let expected_vals: Vec<f32> = vec![3.0, 5.0, 7.0, 4.0, 3.0, 5.0, 7.0, 4.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_1D_AutoPad_SameUpper
#[test]
fn conv_transpose_1_d_auto_pad_same_upper() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![],
        strides: vec![1],
        dilations: vec![1],
        group: 1,
        auto_pad: "SAME_UPPER",
    };
    let x: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0];
    let x_shape: Vec<i64> = vec![1, 1, 4];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 2, 4];
    let expected_vals: Vec<f32> = vec![1.0, 3.0, 5.0, 7.0, 1.0, 3.0, 5.0, 7.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_1D_AutoPad_SameLower
#[test]
fn conv_transpose_1_d_auto_pad_same_lower() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![],
        strides: vec![1],
        dilations: vec![1],
        group: 1,
        auto_pad: "SAME_LOWER",
    };
    let x: Vec<f32> = vec![1.0, 2.0, 3.0, 4.0];
    let x_shape: Vec<i64> = vec![1, 1, 4];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let w_shape: Vec<i64> = vec![1, 2, 2];
    let y_shape: Vec<i64> = vec![1, 2, 4];
    let expected_vals: Vec<f32> = vec![3.0, 5.0, 7.0, 4.0, 3.0, 5.0, 7.0, 4.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_AutoPad_with_non_default_strides
#[test]
fn conv_transpose_auto_pad_with_non_default_strides() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![],
        output_shape: vec![],
        pads: vec![],
        strides: vec![2, 2],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "SAME_UPPER",
    };
    let x: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![
        1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
    ];
    let w_shape: Vec<i64> = vec![1, 2, 3, 3];
    let expected_vals: Vec<f32> = vec![
        0.0, 0.0, 1.0, 1.0, 3.0, 2.0, 0.0, 0.0, 1.0, 1.0, 3.0, 2.0, 3.0, 3.0, 8.0, 5.0, 12.0, 7.0,
        3.0, 3.0, 7.0, 4.0, 9.0, 5.0, 9.0, 9.0, 2.0e1, 11.0, 24.0, 13.0, 6.0, 6.0, 13.0, 7.0, 15.0,
        8.0, 0.0, 0.0, 1.0, 1.0, 3.0, 2.0, 0.0, 0.0, 1.0, 1.0, 3.0, 2.0, 3.0, 3.0, 8.0, 5.0, 12.0,
        7.0, 3.0, 3.0, 7.0, 4.0, 9.0, 5.0, 9.0, 9.0, 2.0e1, 11.0, 24.0, 13.0, 6.0, 6.0, 13.0, 7.0,
        15.0, 8.0,
    ];
    let y_shape: Vec<i64> = vec![1, 2, 6, 6];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_ZeroStride
#[test]
fn conv_transpose_zero_stride() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_int("group", 1);
    test.add_attribute_ints("strides", &[0, 0]);
    let x: Vec<f32> = vec![1.0; 16];
    test.add_input::<f32>(&[1, 1, 4, 4], &x);
    let w: Vec<f32> = vec![1.0; 9];
    test.add_input::<f32>(&[1, 1, 3, 3], &w);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All stride values must be positive");
}

// ConvTransposeTest.ConvTranspose_ZeroDilation
#[test]
fn conv_transpose_zero_dilation() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_int("group", 1);
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("dilations", &[0, 0]);
    let x: Vec<f32> = vec![1.0; 16];
    test.add_input::<f32>(&[1, 1, 4, 4], &x);
    let w: Vec<f32> = vec![1.0; 9];
    test.add_input::<f32>(&[1, 1, 3, 3], &w);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("All dilation values must be positive");
}

// ConvTransposeTest.ConvTranspose_InvalidInputRank0
#[test]
fn conv_transpose_invalid_input_rank0() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("at least 3 dimensions");
}

// ConvTransposeTest.ConvTranspose_InvalidInputRank1
#[test]
fn conv_transpose_invalid_input_rank1() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_input::<f32>(&[2], &[1.0, 2.0]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("at least 3 dimensions");
}

// ConvTransposeTest.ConvTranspose_InvalidInputRank2
#[test]
fn conv_transpose_invalid_input_rank2() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_input::<f32>(&[1, 1], &[1.0]);
    test.add_input::<f32>(&[1, 1], &[1.0]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("at least 3 dimensions");
}

// ConvTransposeTest.ConvTranspose_InvalidWeightRank0
#[test]
fn conv_transpose_invalid_weight_rank0() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_input::<f32>(&[1, 1, 3], &[1.0, 2.0, 3.0]);
    test.add_input::<f32>(&[], &[1.0]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("at least 3 dimensions");
}

// ConvTransposeTest.ConvTranspose_InvalidOutputPaddingSize
#[test]
fn conv_transpose_invalid_output_padding_size() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("output_padding", &[0, 0, 0]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("output_padding size");
}

// ConvTransposeTest.ConvTranspose_OutputPaddingExceedsStride
#[test]
fn conv_transpose_output_padding_exceeds_stride() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("strides", &[2, 2]);
    test.add_attribute_ints("output_padding", &[2, 2]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("output_padding");
}

// ConvTransposeTest.ConvTranspose_InconsistentOutputShape
#[test]
fn conv_transpose_inconsistent_output_shape() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("output_shape", &[100, 100]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("inconsistent with input spatial dimensions");
}

// ConvTransposeTest.ConvTranspose_ZeroOutputShape
#[test]
fn conv_transpose_zero_output_shape() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("output_shape", &[0, 0]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("output size must be positive");
}

// ConvTransposeTest.ConvTranspose_1D_InconsistentOutputShape
#[test]
fn conv_transpose_1_d_inconsistent_output_shape() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("kernel_shape", &[3]);
    test.add_attribute_ints("strides", &[2]);
    test.add_attribute_ints("output_shape", &[50]);
    test.add_input::<f32>(&[1, 1, 5], &[1.0; 5]);
    test.add_input::<f32>(&[1, 1, 3], &[1.0; 3]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("inconsistent with input spatial dimensions");
}

// ConvTransposeTest.ConvTranspose_3D_InconsistentOutputShape
#[test]
fn conv_transpose_3_d_inconsistent_output_shape() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("kernel_shape", &[2, 2, 2]);
    test.add_attribute_ints("output_shape", &[10, 10, 10]);
    test.add_input::<f32>(&[1, 1, 2, 2, 2], &[1.0; 8]);
    test.add_input::<f32>(&[1, 1, 2, 2, 2], &[1.0; 8]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("inconsistent with input spatial dimensions");
}

// ConvTransposeTest.ConvTranspose_3D_ValidOutputShape
#[test]
fn conv_transpose_3_d_valid_output_shape() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2, 2],
        output_padding: vec![],
        output_shape: vec![3, 3, 3],
        pads: vec![0, 0, 0, 0, 0, 0],
        strides: vec![1, 1, 1],
        dilations: vec![1, 1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![1.0; 8];
    let w: Vec<f32> = vec![1.0; 8];
    let x_shape: Vec<i64> = vec![1, 1, 2, 2, 2];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2, 2];
    let y_shape: Vec<i64> = vec![1, 1, 3, 3, 3];
    let expected_vals: Vec<f32> = vec![
        1.0, 2.0, 1.0, 2.0, 4.0, 2.0, 1.0, 2.0, 1.0, 2.0, 4.0, 2.0, 4.0, 8.0, 4.0, 2.0, 4.0, 2.0,
        1.0, 2.0, 1.0, 2.0, 4.0, 2.0, 1.0, 2.0, 1.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Group2_OutputShape
#[test]
fn conv_transpose_2_d_group2_output_shape() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![],
        output_shape: vec![5, 5],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 2,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![1.0; 18];
    let w: Vec<f32> = vec![1.0; 18];
    let x_shape: Vec<i64> = vec![1, 2, 3, 3];
    let w_shape: Vec<i64> = vec![2, 1, 3, 3];
    let y_shape: Vec<i64> = vec![1, 2, 5, 5];
    let expected_vals: Vec<f32> = vec![
        1.0, 2.0, 3.0, 2.0, 1.0, 2.0, 4.0, 6.0, 4.0, 2.0, 3.0, 6.0, 9.0, 6.0, 3.0, 2.0, 4.0, 6.0,
        4.0, 2.0, 1.0, 2.0, 3.0, 2.0, 1.0, 1.0, 2.0, 3.0, 2.0, 1.0, 2.0, 4.0, 6.0, 4.0, 2.0, 3.0,
        6.0, 9.0, 6.0, 3.0, 2.0, 4.0, 6.0, 4.0, 2.0, 1.0, 2.0, 3.0, 2.0, 1.0,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_LargeBatch_OutputShape
#[test]
fn conv_transpose_2_d_large_batch_output_shape() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![2, 2],
        output_padding: vec![],
        output_shape: vec![3, 3],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![1.0; 16];
    let w: Vec<f32> = vec![1.0, 1.0, 1.0, 1.0];
    let x_shape: Vec<i64> = vec![4, 1, 2, 2];
    let w_shape: Vec<i64> = vec![1, 1, 2, 2];
    let y_shape: Vec<i64> = vec![4, 1, 3, 3];
    let single_output: Vec<f32> = vec![1.0, 2.0, 1.0, 2.0, 4.0, 2.0, 1.0, 2.0, 1.0];
    let mut expected_vals: Vec<f32> = Vec::new();
    for _ in 0..4 {
        expected_vals.extend_from_slice(&single_output);
    }
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_2D_Stride2_BoundaryOutputShape
#[test]
fn conv_transpose_2_d_stride2_boundary_output_shape() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("strides", &[2, 2]);
    test.add_attribute_ints("output_shape", &[9, 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("inconsistent with input spatial dimensions");
}

// ConvTransposeTest.ConvTranspose_2D_Stride2_InconsistentOutputShape
#[test]
fn conv_transpose_2_d_stride2_inconsistent_output_shape() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("strides", &[2, 2]);
    test.add_attribute_ints("output_shape", &[20, 20]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("inconsistent with input spatial dimensions");
}

// ConvTransposeTest.ConvTranspose_2D_Dilation_InconsistentOutputShape
#[test]
fn conv_transpose_2_d_dilation_inconsistent_output_shape() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("dilations", &[2, 2]);
    test.add_attribute_ints("output_shape", &[30, 30]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("inconsistent with input spatial dimensions");
}

// ConvTransposeTest.ConvTranspose_2D_OutputShape_RequiringPadding
#[test]
fn conv_transpose_2_d_output_shape_requiring_padding() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![],
        output_shape: vec![3, 3],
        pads: vec![0, 0, 0, 0],
        strides: vec![1, 1],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x: Vec<f32> = vec![1.0; 9];
    let w: Vec<f32> = vec![1.0; 9];
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let y_shape: Vec<i64> = vec![1, 1, 3, 3];
    let expected_vals: Vec<f32> = vec![4.0, 6.0, 4.0, 6.0, 9.0, 6.0, 4.0, 6.0, 4.0];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// ConvTransposeTest.ConvTranspose_ImplicitPath_OutputPaddingExceedsStride
#[test]
fn conv_transpose_implicit_path_output_padding_exceeds_stride() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("strides", &[2, 1]);
    test.add_attribute_ints("dilations", &[3, 1]);
    test.add_attribute_ints("kernel_shape", &[3, 1]);
    test.add_attribute_ints("output_padding", &[2, 0]);
    test.add_input::<f32>(&[1, 1, 3, 1], &[1.0; 3]);
    test.add_input::<f32>(&[1, 1, 3, 1], &[1.0; 3]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("inconsistent with input spatial dimensions");
}

// ConvTransposeTest.ConvTranspose_2D_ValidOutputPadding_ConsistencyCheck
#[test]
fn conv_transpose_2_d_valid_output_padding_consistency_check() {
    let attrs = ConvTransposeOpAttributes {
        kernel_shape: vec![3, 3],
        output_padding: vec![1, 1],
        output_shape: vec![],
        pads: vec![1, 1, 1, 1],
        strides: vec![2, 2],
        dilations: vec![1, 1],
        group: 1,
        auto_pad: "NOTSET",
    };
    let x_shape: Vec<i64> = vec![1, 1, 3, 3];
    let x: Vec<f32> = vec![
        0.16857791,
        -0.15161794,
        0.08540368,
        0.1820628,
        -0.21746576,
        0.08245695,
        0.1431433,
        -0.4315642,
        0.30591947,
    ];
    let w_shape: Vec<i64> = vec![1, 1, 3, 3];
    let w: Vec<f32> = vec![
        -0.06230065,
        0.37932432,
        -0.2538885,
        0.33878803,
        0.43709868,
        -0.22477469,
        0.04118127,
        -0.44696793,
        0.06373066,
    ];
    let y_shape: Vec<i64> = vec![1, 1, 6, 6];
    let expected_vals: Vec<f32> = vec![
        0.07368518,
        -0.08925839,
        -0.06627201,
        0.06301362,
        0.03732984,
        -0.01919658,
        -0.00628807,
        -0.02817563,
        -0.01472169,
        0.04392925,
        -0.00689478,
        -0.01549204,
        0.07957941,
        -0.11459791,
        -0.09505399,
        0.07681622,
        0.03604182,
        -0.01853423,
        -0.0270785,
        -0.00680824,
        -0.06650258,
        0.08004665,
        0.07918708,
        -0.0724144,
        0.06256775,
        -0.17838378,
        -0.18863615,
        0.20064656,
        0.133717,
        -0.06876295,
        -0.06398046,
        -0.00864975,
        0.19289537,
        -0.01490572,
        -0.13673618,
        0.01949645,
    ];
    test_conv_transpose_op_f32!(
        &attrs,
        &[&x, &w],
        &[&x_shape, &w_shape],
        &expected_vals,
        &y_shape,
        ExpectResult::Success,
        "",
        0.0,
        0.0
    );
}

// The three tests below come with the original's fix between 1.29.0 and 1.31.1 (026 T338).

// ConvTransposeTest.ZeroInputChannelsWithLargeSpatialDimensions
#[test]
fn zero_input_channels_with_large_spatial_dimensions() {
    let large = 1i64 << 32;
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("kernel_shape", &[large]);
    test.add_attribute_ints("pads", &[large - 1, large - 1]);
    test.add_input::<f32>(&[1, 0, large as usize], &[]);
    test.add_input::<f32>(&[0, 1, large as usize], &[]);
    test.add_output::<f32>(&[1, 1, 1], &[0.0]);
    test.run();
}

// ConvTransposeTest.ZeroInputChannelsFillOutputWithBias
#[test]
fn zero_input_channels_fill_output_with_bias() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_attribute_ints("kernel_shape", &[1]);
    test.add_input::<f32>(&[2, 0, 2], &[]);
    test.add_input::<f32>(&[0, 3, 1], &[]);
    test.add_input::<f32>(&[3], &[1.0, 2.0, 3.0]);
    test.add_output::<f32>(
        &[2, 3, 2],
        &[1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0],
    );
    test.run();
}

// ConvTransposeTest.NonzeroInputChannelsRejectColBufferSizeOverflow
#[test]
fn nonzero_input_channels_reject_col_buffer_size_overflow() {
    assert!(crate::nn::conv::conv_transpose::col_buffer_len(usize::MAX, 2).is_err());
}

// ConvTransposeTest.ConvTranspose_OverflowInPadComputation
#[test]
fn conv_transpose_overflow_in_pad_computation() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    let k_large_dilation: i64 = 4611686018427387904 - 1;
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("dilations", &[k_large_dilation, k_large_dilation]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("Integer overflow");
}

// ConvTransposeTest.ConvTranspose_OverflowInExplicitOutputShapePath
#[test]
fn conv_transpose_overflow_in_explicit_output_shape_path() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    let k_large_val: i64 = 2305843009213693952;
    test.add_attribute_ints("strides", &[k_large_val, 1]);
    test.add_attribute_ints("dilations", &[k_large_val, 1]);
    test.add_attribute_ints("kernel_shape", &[3, 3]);
    test.add_attribute_ints("output_shape", &[5, 5]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_input::<f32>(&[1, 1, 3, 3], &[1.0; 9]);
    test.add_output::<f32>(&[0], &[]);
    test.run_expect_failure("Integer overflow");
}

// ConvTransposeTest.ConvTranspose_RankPlus2_OutputShape_DynamicRankInput_Runtime
// The original builds a model whose X has no shape, so that the schema's inference leaves the node alone and the
// kernel meets the `output_shape` of rank 2 more than the spatial axes; the tester does the same when the inputs'
// shapes are not given to the inference.
#[test]
fn conv_transpose_rank_plus2_output_shape_dynamic_rank_input_runtime() {
    let mut test = OpTester::with_opset("ConvTranspose", 11);
    test.add_shape_to_tensor_data(false);
    test.add_attribute_ints("kernel_shape", &[1, 5]);
    test.add_attribute_ints("output_shape", &[1, 1, 1, 14]);
    test.add_attribute_ints("pads", &[0, 0, 0, 0]);
    test.add_attribute_ints("strides", &[1, 1]);
    test.add_attribute_ints("dilations", &[1, 1]);
    test.add_attribute_int("group", 1);
    test.add_input::<f32>(&[1, 1, 1, 10], &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
    test.add_input::<f32>(&[1, 1, 1, 5], &[1.0, 2.0, 3.0, 2.0, 1.0]);
    test.add_input::<f32>(&[1], &[1.0]);
    test.add_output::<f32>(
        &[1, 1, 1, 14],
        &[1.0, 2.0, 5.0, 11.0, 19.0, 28.0, 37.0, 46.0, 55.0, 64.0, 63.0, 51.0, 27.0, 10.0],
    );
    test.run();
}

// ConvTransposeTest.SharedPrepackedWeights
// Two sessions with the same weight: each packs the same number of weights (the executor keeps a packed weight in
// its kernel and shares none among sessions, so the second session packs as many as the first).
#[test]
fn shared_prepacked_weights() {
    let image_size = 4 * 4;
    let input_channels = 3 * 2;
    let output_channels = 3;
    let x = vec![1.0f32; input_channels * image_size];
    let w = vec![1.0f32; output_channels * input_channels * 3 * 3];
    let plane = [
        12.0, 18.0, 18.0, 12.0, 18.0, 27.0, 27.0, 18.0, 18.0, 27.0, 27.0, 18.0, 12.0, 18.0, 18.0,
        12.0,
    ];
    let expected_vals: Vec<f32> = plane.iter().copied().cycle().take(6 * 16).collect();
    let session = || {
        let mut test = OpTester::with_opset("ConvTranspose", 11);
        test.add_attribute_ints("kernel_shape", &[3, 3]);
        test.add_attribute_int("group", 2);
        test.add_attribute_ints("pads", &[0, 0, 0, 0]);
        test.add_attribute_ints("output_shape", &[4, 4]);
        test.add_input_initializer::<f32>(&[1, 6, 4, 4], &x, false);
        test.add_input_initializer::<f32>(&[6, 3, 3, 3], &w, true);
        test.add_output::<f32>(&[1, 6, 4, 4], &expected_vals);
        test.run();
        test.pre_packed_weights()
    };
    // The original stops here when its platform packs nothing; the kernel packs the weight on every platform.
    let session_1 = session();
    assert_eq!(session_1, 1);
    let session_2 = session();
    assert_eq!(session_1, session_2);
}
