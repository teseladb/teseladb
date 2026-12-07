// Origin: ba8c286b54155a88140e353aed81bfb077c591a4a37b41a74f0f0ca839d31fed
// Origin: 8e7cfa3487dde882872cd12976383f60ffa1b1cc0fa29702082f1128f83d543e
// Origin: 6efc4c66f53bb5e7985517599ccdc696d7af0d110a3893af52cbe5d8c304e058
//! The original's tests of Softmax, LogSoftmax and Hardmax that run on tables (026 T241, FR-117): each test with the
//! input and the expected values the original writes, each value the same 32-bit float as the original's literal. The
//! tests that only fail (an axis outside the rank) and the ones of 16-bit floats or of other providers are elsewhere
//! or out with their kernels; so is GH15949_regression_test, which loads a model file of the original's test data.
//! The two tests of a row of 1025 compute their expected values in 32-bit floats as the original does. Its 60-value
//! tables make this file longer than the usual ceiling.

use crate::tests::support::{LATEST_OPSET, OpTester};

/// The original's input of 60 values, `np.abs(np.random.randn(3, 4, 5))` from seed 123, shared by its three files.
const INPUT_VALS_60: [f32; 60] = [
    1.0856307,
    0.99734545,
    0.2829785,
    1.5062947,
    0.5786002,
    1.6514366,
    2.4266791,
    0.42891264,
    1.2659363,
    0.8667404,
    0.6788862,
    0.09470897,
    1.4913896,
    0.638902,
    0.44398195,
    0.43435127,
    2.20593,
    2.1867862,
    1.004054,
    0.3861864,
    0.7373686,
    1.4907321,
    0.9358339,
    1.175829,
    1.2538806,
    0.6377515,
    0.9071052,
    1.4286807,
    0.14006872,
    0.8617549,
    0.25561938,
    2.798589,
    1.7715331,
    0.69987726,
    0.92746246,
    0.17363568,
    0.002845916,
    0.6882227,
    0.87953633,
    0.28362733,
    0.8053665,
    1.7276695,
    0.3908998,
    0.57380587,
    0.33858904,
    0.011830495,
    2.3923652,
    0.41291216,
    0.978736,
    2.2381434,
    1.2940853,
    1.0387882,
    1.7437122,
    0.79806274,
    0.02968323,
    1.0693159,
    0.8907064,
    1.7548862,
    1.4956441,
    1.0693927,
];

/// The original's RunTest of the three files: the axis is set only when it is not the default of the opset (1 before
/// opset 13, -1 from 13), an opset of -1 is the last one, and a tolerance replaces the absolute error.
fn run_test(
    op: &'static str,
    x: &[f32],
    expected: &[f32],
    dims: &[usize],
    opset: i64,
    axis: i64,
    tolerance: Option<f32>,
) {
    let mut test = OpTester::with_opset(op, if opset == -1 { LATEST_OPSET } else { opset });
    let default_axis = if opset < 13 { 1 } else { -1 };
    if axis != default_axis {
        test.add_attribute_int("axis", axis);
    }
    test.add_input::<f32>(dims, x).add_output::<f32>(dims, expected);
    if let Some(tolerance) = tolerance {
        test.set_output_abs_err(f64::from(tolerance));
    }
    test.run();
}

/// The expected values of SoftmaxOperator.Simple.
const SOFTMAX_SIMPLE: [f32; 3] = [0.09003058, 0.24472848, 0.66524094];

/// The expected values of SoftmaxOperator.LargeNumber.
const SOFTMAX_LARGE_NUMBER: [f32; 8] =
    [0.0320586, 0.08714432, 0.23688284, 0.6439143, 0.0320586, 0.08714432, 0.23688284, 0.6439143];

/// The expected values of SoftmaxOperator.ThreeAndFourDimsAxis0.
const SOFTMAX_THREE_AND_FOUR_DIMS_AXIS0: [f32; 60] = [
    0.01424391,
    0.013040296,
    0.0063832495,
    0.021693084,
    0.0085788425,
    0.02508162,
    0.054455176,
    0.007386185,
    0.017058268,
    0.011443698,
    0.009483798,
    0.0052878284,
    0.021372143,
    0.009112078,
    0.0074983323,
    0.0074264654,
    0.04366858,
    0.04284054,
    0.01312807,
    0.007077248,
    0.010054973,
    0.021358095,
    0.01226234,
    0.015588412,
    0.016853856,
    0.009101601,
    0.01191507,
    0.020073075,
    0.0055332067,
    0.0113867875,
    0.0062109763,
    0.07898735,
    0.028282179,
    0.009684978,
    0.012160114,
    0.005722092,
    0.004823717,
    0.009572758,
    0.011591072,
    0.006387392,
    0.010762473,
    0.027068434,
    0.007110686,
    0.00853781,
    0.0067482805,
    0.004867251,
    0.0526183,
    0.007268943,
    0.0127998665,
    0.045098193,
    0.017545262,
    0.0135920765,
    0.027506188,
    0.010684152,
    0.0049549243,
    0.01401341,
    0.011721271,
    0.027815264,
    0.021463264,
    0.014014485,
];

/// The expected values of SoftmaxOperator.ThreeAndFourDimsSecondLastAxis.
const SOFTMAX_THREE_AND_FOUR_DIMS_SECOND_LAST_AXIS: [f32; 60] = [
    0.04113652,
    0.037660476,
    0.018434875,
    0.0626498,
    0.024775764,
    0.072435915,
    0.15726697,
    0.021331362,
    0.049264412,
    0.03304949,
    0.027389284,
    0.015271291,
    0.061722923,
    0.026315752,
    0.021655245,
    0.021447688,
    0.1261152,
    0.12372383,
    0.03791397,
    0.020439148,
    0.032693777,
    0.069445916,
    0.039871037,
    0.05068577,
    0.054800365,
    0.029593885,
    0.03874189,
    0.06526767,
    0.01799124,
    0.037024178,
    0.02019501,
    0.25682762,
    0.091959596,
    0.031490736,
    0.03953865,
    0.018605402,
    0.01568433,
    0.031125855,
    0.037688408,
    0.020768626,
    0.031088287,
    0.0781894,
    0.020539802,
    0.024662167,
    0.019492965,
    0.014059456,
    0.15199229,
    0.020996941,
    0.036973465,
    0.13026986,
    0.050680935,
    0.03926183,
    0.079453886,
    0.030862054,
    0.014312706,
    0.040478885,
    0.033857856,
    0.080346674,
    0.06199841,
    0.040481992,
];

/// The expected values of SoftmaxOperator.ThreeAndFourDimsSecondLastAxis_opset13.
const SOFTMAX_THREE_AND_FOUR_DIMS_SECOND_LAST_AXIS_OPSET13: [f32; 60] = [
    0.253289, 0.11198013, 0.08185529, 0.35567388, 0.24795689, 0.44600812, 0.46761957, 0.09471639,
    0.2796827, 0.3307607, 0.16864346, 0.04540785, 0.27406466, 0.14939913, 0.2167266, 0.1320594,
    0.3749925, 0.5493636, 0.21524426, 0.20455585, 0.32341874, 0.18241648, 0.1747012, 0.36767146,
    0.36021632, 0.29275346, 0.10176494, 0.28598055, 0.13050734, 0.24336906, 0.19977638, 0.67461985,
    0.40293545, 0.22843185, 0.25989732, 0.18405138, 0.04119869, 0.13638285, 0.27338937, 0.13651732,
    0.22807457, 0.2577944, 0.10201685, 0.15962972, 0.09529332, 0.10314508, 0.5011263, 0.10428739,
    0.23931651, 0.63683724, 0.37181312, 0.12944824, 0.3946307, 0.19975942, 0.0699691, 0.29696727,
    0.11163106, 0.39906505, 0.4012943, 0.1979003,
];

/// The expected values of SoftmaxOperator.ThreeAndFourDimsLastAxis.
const SOFTMAX_THREE_AND_FOUR_DIMS_LAST_AXIS: [f32; 60] = [
    0.22277209,
    0.20394778,
    0.09983283,
    0.33927578,
    0.13417149,
    0.21729809,
    0.47177994,
    0.06399124,
    0.14778666,
    0.099144064,
    0.1797734,
    0.10023525,
    0.40512702,
    0.17272712,
    0.14213723,
    0.06506401,
    0.3825848,
    0.37533033,
    0.11501635,
    0.062004484,
    0.13209775,
    0.28059313,
    0.16109712,
    0.2047936,
    0.22141843,
    0.1568978,
    0.20539774,
    0.3460294,
    0.0953841,
    0.19629094,
    0.045896534,
    0.5836837,
    0.20899355,
    0.07156797,
    0.08985819,
    0.15019783,
    0.1266166,
    0.2512731,
    0.30425128,
    0.16766116,
    0.17869644,
    0.44943509,
    0.11806339,
    0.1417589,
    0.112046175,
    0.03968324,
    0.42900288,
    0.059264507,
    0.10435873,
    0.36769062,
    0.23619612,
    0.1829779,
    0.37029108,
    0.14383113,
    0.0667037,
    0.15740506,
    0.13165872,
    0.31243387,
    0.24108529,
    0.15741715,
];

/// The expected values of SoftmaxOperator.ThreeAndFourDimsLastAxis_opset13.
const SOFTMAX_THREE_AND_FOUR_DIMS_LAST_AXIS_OPSET13: [f32; 60] = [
    0.22277209,
    0.20394778,
    0.09983283,
    0.33927578,
    0.13417149,
    0.21729809,
    0.47177994,
    0.06399124,
    0.14778666,
    0.099144064,
    0.1797734,
    0.10023525,
    0.40512702,
    0.17272712,
    0.14213723,
    0.06506401,
    0.3825848,
    0.37533033,
    0.11501635,
    0.062004484,
    0.13209775,
    0.28059313,
    0.16109712,
    0.2047936,
    0.22141843,
    0.1568978,
    0.20539774,
    0.3460294,
    0.0953841,
    0.19629094,
    0.045896534,
    0.5836837,
    0.20899355,
    0.07156797,
    0.08985819,
    0.15019783,
    0.1266166,
    0.2512731,
    0.30425128,
    0.16766116,
    0.17869644,
    0.44943509,
    0.11806339,
    0.1417589,
    0.112046175,
    0.03968324,
    0.42900288,
    0.059264507,
    0.10435873,
    0.36769062,
    0.23619612,
    0.1829779,
    0.37029108,
    0.14383113,
    0.0667037,
    0.15740506,
    0.13165872,
    0.31243387,
    0.24108529,
    0.15741715,
];

/// The expected values of SoftmaxOperator.ThreeAndFourDimsDefaultAxis_opset13.
const SOFTMAX_THREE_AND_FOUR_DIMS_DEFAULT_AXIS_OPSET13: [f32; 60] = [
    0.22277209,
    0.20394778,
    0.09983283,
    0.33927578,
    0.13417149,
    0.21729809,
    0.47177994,
    0.06399124,
    0.14778666,
    0.099144064,
    0.1797734,
    0.10023525,
    0.40512702,
    0.17272712,
    0.14213723,
    0.06506401,
    0.3825848,
    0.37533033,
    0.11501635,
    0.062004484,
    0.13209775,
    0.28059313,
    0.16109712,
    0.2047936,
    0.22141843,
    0.1568978,
    0.20539774,
    0.3460294,
    0.0953841,
    0.19629094,
    0.045896534,
    0.5836837,
    0.20899355,
    0.07156797,
    0.08985819,
    0.15019783,
    0.1266166,
    0.2512731,
    0.30425128,
    0.16766116,
    0.17869644,
    0.44943509,
    0.11806339,
    0.1417589,
    0.112046175,
    0.03968324,
    0.42900288,
    0.059264507,
    0.10435873,
    0.36769062,
    0.23619612,
    0.1829779,
    0.37029108,
    0.14383113,
    0.0667037,
    0.15740506,
    0.13165872,
    0.31243387,
    0.24108529,
    0.15741715,
];

/// The expected values of SoftmaxOperator.ThreeAndFourDimsNegativeAxis.
const SOFTMAX_THREE_AND_FOUR_DIMS_NEGATIVE_AXIS: [f32; 60] = [
    0.22277209,
    0.20394778,
    0.09983283,
    0.33927578,
    0.13417149,
    0.21729809,
    0.47177994,
    0.06399124,
    0.14778666,
    0.099144064,
    0.1797734,
    0.10023525,
    0.40512702,
    0.17272712,
    0.14213723,
    0.06506401,
    0.3825848,
    0.37533033,
    0.11501635,
    0.062004484,
    0.13209775,
    0.28059313,
    0.16109712,
    0.2047936,
    0.22141843,
    0.1568978,
    0.20539774,
    0.3460294,
    0.0953841,
    0.19629094,
    0.045896534,
    0.5836837,
    0.20899355,
    0.07156797,
    0.08985819,
    0.15019783,
    0.1266166,
    0.2512731,
    0.30425128,
    0.16766116,
    0.17869644,
    0.44943509,
    0.11806339,
    0.1417589,
    0.112046175,
    0.03968324,
    0.42900288,
    0.059264507,
    0.10435873,
    0.36769062,
    0.23619612,
    0.1829779,
    0.37029108,
    0.14383113,
    0.0667037,
    0.15740506,
    0.13165872,
    0.31243387,
    0.24108529,
    0.15741715,
];

/// The expected values of SoftmaxOperator.DimWithZero.
const SOFTMAX_DIM_WITH_ZERO: [f32; 0] = [];

/// The expected values of LogSoftmaxOperator.Simple.
const LOG_SOFTMAX_SIMPLE: [f32; 3] = [-2.407606, -1.4076059, -0.4076059];

/// The expected values of LogSoftmaxOperator.LargeNumber.
const LOG_SOFTMAX_LARGE_NUMBER: [f32; 8] = [
    -3.4401896, -2.4401896, -1.4401897, -0.4401897, -3.4401896, -2.4401896, -1.4401897, -0.4401897,
];

/// The expected values of LogSoftmaxOperator.ThreeDimsAxis0.
const LOG_SOFTMAX_THREE_DIMS_AXIS0: [f32; 60] = [
    -4.2514257, -4.339711, -5.054078, -3.8307617, -4.758456, -3.6856198, -2.9103773, -4.908144,
    -4.0711203, -4.470316, -4.65817, -5.2423477, -3.845667, -4.6981544, -4.8930745, -4.902705,
    -3.1311264, -3.1502702, -4.3330026, -4.95087, -4.5996876, -3.8463244, -4.401222, -4.161227,
    -4.0831757, -4.6993046, -4.429951, -3.9083757, -5.1969876, -4.4753017, -5.081437, -2.5384674,
    -3.5655231, -4.6371794, -4.409594, -5.1634207, -5.3342104, -4.6488338, -4.45752, -5.053429,
    -4.5316896, -3.609387, -4.9461565, -4.7632504, -4.9984674, -5.325226, -2.9446912, -4.9241443,
    -4.35832, -3.098913, -4.042971, -4.2982683, -3.5933442, -4.538994, -5.307373, -4.2677402,
    -4.44635, -3.5821702, -3.8414123, -4.267664,
];

/// The expected values of LogSoftmaxOperator.ThreeDimsAxis1.
const LOG_SOFTMAX_THREE_DIMS_AXIS1: [f32; 60] = [
    -3.1908588, -3.2791443, -3.9935112, -2.770195, -3.6978893, -2.625053, -1.8498105, -3.847577,
    -3.0105534, -3.409749, -3.5976033, -4.181781, -2.7851, -3.6375875, -3.8325076, -3.8421383,
    -2.0705595, -2.0897036, -3.2724357, -3.8903031, -3.4205704, -2.667207, -3.222105, -2.98211,
    -2.9040585, -3.5201874, -3.250834, -2.7292585, -4.0178704, -3.296184, -3.90232, -1.3593501,
    -2.386406, -3.4580617, -3.2304766, -3.9843035, -4.155093, -3.4697165, -3.2784028, -3.874312,
    -3.4709241, -2.5486212, -3.8853908, -3.7024848, -3.9377017, -4.26446, -1.8839254, -3.8633785,
    -3.2975547, -2.0381472, -2.9822054, -3.2375026, -2.5325785, -3.4782279, -4.246608, -3.2069747,
    -3.3855844, -2.5214045, -2.7806466, -3.206898,
];

/// The expected values of LogSoftmaxOperator.ThreeDimsAxis1_opset13.
const LOG_SOFTMAX_THREE_DIMS_AXIS1_OPSET13: [f32; 60] = [
    -1.373224,
    -2.1894338,
    -2.5028024,
    -1.0337411,
    -1.3945004,
    -0.8074181,
    -0.7601002,
    -2.3568683,
    -1.2740996,
    -1.1063602,
    -1.7799685,
    -3.0920703,
    -1.2943912,
    -1.9011338,
    -1.5291187,
    -2.0245035,
    -0.9808493,
    -0.5989947,
    -1.5359819,
    -1.5869142,
    -1.1288074,
    -1.7014627,
    -1.7446783,
    -1.0005655,
    -1.0210506,
    -1.2284245,
    -2.2850897,
    -1.2518314,
    -2.036326,
    -1.4131763,
    -1.6105566,
    -0.3936059,
    -0.90897894,
    -1.4765173,
    -1.3474687,
    -1.6925404,
    -3.189349,
    -1.9922893,
    -1.2968583,
    -1.9913039,
    -1.4780827,
    -1.355593,
    -2.2826173,
    -1.8348985,
    -2.3507955,
    -2.2716188,
    -0.69089717,
    -2.2606049,
    -1.4299684,
    -0.45124117,
    -0.9893639,
    -2.0444741,
    -0.92980486,
    -1.6106415,
    -2.6597016,
    -1.2141333,
    -2.192556,
    -0.9186309,
    -0.9130602,
    -1.6199919,
];

/// The expected values of LogSoftmaxOperator.ThreeDimsAxis2.
const LOG_SOFTMAX_THREE_DIMS_AXIS2: [f32; 60] = [
    -1.5016061,
    -1.5898913,
    -2.3042583,
    -1.080942,
    -2.0086365,
    -1.5264852,
    -0.7512426,
    -2.7490091,
    -1.9119854,
    -2.3111813,
    -1.716058,
    -2.3002353,
    -0.9035546,
    -1.7560422,
    -1.9509623,
    -2.7323837,
    -0.96080494,
    -0.97994876,
    -2.162681,
    -2.7805486,
    -2.024213,
    -1.2708496,
    -1.8257477,
    -1.5857526,
    -1.507701,
    -1.8521607,
    -1.582807,
    -1.0612315,
    -2.3498435,
    -1.6281573,
    -3.0813656,
    -0.538396,
    -1.5654519,
    -2.6371078,
    -2.4095225,
    -1.8958019,
    -2.0665917,
    -1.3812149,
    -1.1899012,
    -1.7858102,
    -1.7220669,
    -0.79976386,
    -2.1365335,
    -1.9536276,
    -2.1888442,
    -3.2268262,
    -0.84629166,
    -2.8257446,
    -2.259921,
    -1.0005134,
    -1.4430928,
    -1.6983899,
    -0.9934659,
    -1.9391153,
    -2.7074947,
    -1.8489327,
    -2.027542,
    -1.1633625,
    -1.4226046,
    -1.848856,
];

/// The expected values of LogSoftmaxOperator.ThreeDimsAxis2_opset13.
const LOG_SOFTMAX_THREE_DIMS_AXIS2_OPSET13: [f32; 60] = [
    -1.5016061,
    -1.5898913,
    -2.3042583,
    -1.080942,
    -2.0086365,
    -1.5264852,
    -0.7512426,
    -2.7490091,
    -1.9119854,
    -2.3111813,
    -1.716058,
    -2.3002353,
    -0.9035546,
    -1.7560422,
    -1.9509623,
    -2.7323837,
    -0.96080494,
    -0.97994876,
    -2.162681,
    -2.7805486,
    -2.024213,
    -1.2708496,
    -1.8257477,
    -1.5857526,
    -1.507701,
    -1.8521607,
    -1.582807,
    -1.0612315,
    -2.3498435,
    -1.6281573,
    -3.0813656,
    -0.538396,
    -1.5654519,
    -2.6371078,
    -2.4095225,
    -1.8958019,
    -2.0665917,
    -1.3812149,
    -1.1899012,
    -1.7858102,
    -1.7220669,
    -0.79976386,
    -2.1365335,
    -1.9536276,
    -2.1888442,
    -3.2268262,
    -0.84629166,
    -2.8257446,
    -2.259921,
    -1.0005134,
    -1.4430928,
    -1.6983899,
    -0.9934659,
    -1.9391153,
    -2.7074947,
    -1.8489327,
    -2.027542,
    -1.1633625,
    -1.4226046,
    -1.848856,
];

/// The expected values of LogSoftmaxOperator.ThreeDimsDefaultAxis_opset13.
const LOG_SOFTMAX_THREE_DIMS_DEFAULT_AXIS_OPSET13: [f32; 60] = [
    -1.5016061,
    -1.5898913,
    -2.3042583,
    -1.080942,
    -2.0086365,
    -1.5264852,
    -0.7512426,
    -2.7490091,
    -1.9119854,
    -2.3111813,
    -1.716058,
    -2.3002353,
    -0.9035546,
    -1.7560422,
    -1.9509623,
    -2.7323837,
    -0.96080494,
    -0.97994876,
    -2.162681,
    -2.7805486,
    -2.024213,
    -1.2708496,
    -1.8257477,
    -1.5857526,
    -1.507701,
    -1.8521607,
    -1.582807,
    -1.0612315,
    -2.3498435,
    -1.6281573,
    -3.0813656,
    -0.538396,
    -1.5654519,
    -2.6371078,
    -2.4095225,
    -1.8958019,
    -2.0665917,
    -1.3812149,
    -1.1899012,
    -1.7858102,
    -1.7220669,
    -0.79976386,
    -2.1365335,
    -1.9536276,
    -2.1888442,
    -3.2268262,
    -0.84629166,
    -2.8257446,
    -2.259921,
    -1.0005134,
    -1.4430928,
    -1.6983899,
    -0.9934659,
    -1.9391153,
    -2.7074947,
    -1.8489327,
    -2.027542,
    -1.1633625,
    -1.4226046,
    -1.848856,
];

/// The expected values of LogSoftmaxOperator.ThreeDimsNegativeAxis.
const LOG_SOFTMAX_THREE_DIMS_NEGATIVE_AXIS: [f32; 60] = [
    -1.5016061,
    -1.5898913,
    -2.3042583,
    -1.080942,
    -2.0086365,
    -1.5264852,
    -0.7512426,
    -2.7490091,
    -1.9119854,
    -2.3111813,
    -1.716058,
    -2.3002353,
    -0.9035546,
    -1.7560422,
    -1.9509623,
    -2.7323837,
    -0.96080494,
    -0.97994876,
    -2.162681,
    -2.7805486,
    -2.024213,
    -1.2708496,
    -1.8257477,
    -1.5857526,
    -1.507701,
    -1.8521607,
    -1.582807,
    -1.0612315,
    -2.3498435,
    -1.6281573,
    -3.0813656,
    -0.538396,
    -1.5654519,
    -2.6371078,
    -2.4095225,
    -1.8958019,
    -2.0665917,
    -1.3812149,
    -1.1899012,
    -1.7858102,
    -1.7220669,
    -0.79976386,
    -2.1365335,
    -1.9536276,
    -2.1888442,
    -3.2268262,
    -0.84629166,
    -2.8257446,
    -2.259921,
    -1.0005134,
    -1.4430928,
    -1.6983899,
    -0.9934659,
    -1.9391153,
    -2.7074947,
    -1.8489327,
    -2.027542,
    -1.1633625,
    -1.4226046,
    -1.848856,
];

/// The expected values of HardmaxOperator.Simple.
const HARDMAX_SIMPLE: [f32; 3] = [0.0, 0.0, 1.0];

/// The expected values of HardmaxOperator.LargeNumber.
const HARDMAX_LARGE_NUMBER: [f32; 8] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// The expected values of HardmaxOperator.ThreeDimsAxis0.
const HARDMAX_THREE_DIMS_AXIS0: [f32; 60] = [
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0,
];

/// The expected values of HardmaxOperator.ThreeDimsAxis1.
const HARDMAX_THREE_DIMS_AXIS1: [f32; 60] = [
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0,
];

/// The expected values of HardmaxOperator.ThreeDimsAxis1_opset13.
const HARDMAX_THREE_DIMS_AXIS1_OPSET13: [f32; 60] = [
    0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
    0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 1.0, 0.0,
];

/// The expected values of HardmaxOperator.ThreeDimsAxis2.
const HARDMAX_THREE_DIMS_AXIS2: [f32; 60] = [
    0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 0.0,
];

/// The expected values of HardmaxOperator.ThreeDimsAxis2_opset13.
const HARDMAX_THREE_DIMS_AXIS2_OPSET13: [f32; 60] = [
    0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 0.0,
];

/// The expected values of HardmaxOperator.ThreeDimsDefaultAxis_opset13.
const HARDMAX_THREE_DIMS_DEFAULT_AXIS_OPSET13: [f32; 60] = [
    0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 0.0,
];

/// The expected values of HardmaxOperator.ThreeDimsNegAxis2.
const HARDMAX_THREE_DIMS_NEG_AXIS2: [f32; 60] = [
    0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
    1.0, 0.0, 0.0,
];

#[test]
fn softmax_simple() {
    run_test("Softmax", &[-1.0, 0.0, 1.0], &SOFTMAX_SIMPLE, &[1, 3], 7, 1, None);
}

#[test]
fn softmax_large_number() {
    run_test(
        "Softmax",
        &[0.0, 1.0, 2.0, 3.0, 1e+04, 10001.0, 10002.0, 10003.0],
        &SOFTMAX_LARGE_NUMBER,
        &[2, 4],
        7,
        1,
        None,
    );
}

#[test]
fn softmax_three_and_four_dims_axis0() {
    run_test("Softmax", &INPUT_VALS_60, &SOFTMAX_THREE_AND_FOUR_DIMS_AXIS0, &[3, 4, 5], 7, 0, None);
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_AXIS0,
        &[1, 3, 4, 5],
        7,
        0,
        None,
    );
}

#[test]
fn softmax_three_and_four_dims_second_last_axis() {
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_SECOND_LAST_AXIS,
        &[3, 4, 5],
        7,
        1,
        None,
    );
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_SECOND_LAST_AXIS,
        &[1, 3, 4, 5],
        7,
        2,
        None,
    );
}

#[test]
fn softmax_three_and_four_dims_second_last_axis_opset13() {
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_SECOND_LAST_AXIS_OPSET13,
        &[3, 4, 5],
        13,
        1,
        None,
    );
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_SECOND_LAST_AXIS_OPSET13,
        &[1, 3, 4, 5],
        13,
        2,
        None,
    );
}

#[test]
fn softmax_three_and_four_dims_last_axis() {
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_LAST_AXIS,
        &[3, 4, 5],
        7,
        2,
        None,
    );
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_LAST_AXIS,
        &[1, 3, 4, 5],
        7,
        3,
        None,
    );
}

#[test]
fn softmax_three_and_four_dims_last_axis_opset13() {
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_LAST_AXIS_OPSET13,
        &[3, 4, 5],
        13,
        2,
        None,
    );
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_LAST_AXIS_OPSET13,
        &[1, 3, 4, 5],
        13,
        3,
        None,
    );
}

#[test]
fn softmax_three_and_four_dims_default_axis_opset13() {
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_DEFAULT_AXIS_OPSET13,
        &[3, 4, 5],
        13,
        -1,
        None,
    );
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_DEFAULT_AXIS_OPSET13,
        &[1, 3, 4, 5],
        13,
        -1,
        None,
    );
}

#[test]
fn softmax_three_and_four_dims_negative_axis() {
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_NEGATIVE_AXIS,
        &[3, 4, 5],
        12,
        -1,
        None,
    );
    run_test(
        "Softmax",
        &INPUT_VALS_60,
        &SOFTMAX_THREE_AND_FOUR_DIMS_NEGATIVE_AXIS,
        &[1, 3, 4, 5],
        12,
        -1,
        None,
    );
}

#[test]
fn softmax_dim_with_zero() {
    run_test("Softmax", &[], &SOFTMAX_DIM_WITH_ZERO, &[1, 0], -1, 0, None);
}

#[test]
fn log_softmax_simple() {
    run_test("LogSoftmax", &[-1.0, 0.0, 1.0], &LOG_SOFTMAX_SIMPLE, &[1, 3], 7, 1, None);
}

#[test]
fn log_softmax_large_number() {
    run_test(
        "LogSoftmax",
        &[0.0, 1.0, 2.0, 3.0, 1e+04, 10001.0, 10002.0, 10003.0],
        &LOG_SOFTMAX_LARGE_NUMBER,
        &[2, 4],
        7,
        1,
        Some(0.0005),
    );
}

#[test]
fn log_softmax_three_dims_axis0() {
    run_test("LogSoftmax", &INPUT_VALS_60, &LOG_SOFTMAX_THREE_DIMS_AXIS0, &[3, 4, 5], 7, 0, None);
}

#[test]
fn log_softmax_three_dims_axis1() {
    run_test("LogSoftmax", &INPUT_VALS_60, &LOG_SOFTMAX_THREE_DIMS_AXIS1, &[3, 4, 5], 7, 1, None);
}

#[test]
fn log_softmax_three_dims_axis1_opset13() {
    run_test(
        "LogSoftmax",
        &INPUT_VALS_60,
        &LOG_SOFTMAX_THREE_DIMS_AXIS1_OPSET13,
        &[3, 4, 5],
        13,
        1,
        None,
    );
}

#[test]
fn log_softmax_three_dims_axis2() {
    run_test("LogSoftmax", &INPUT_VALS_60, &LOG_SOFTMAX_THREE_DIMS_AXIS2, &[3, 4, 5], 7, 2, None);
}

#[test]
fn log_softmax_three_dims_axis2_opset13() {
    run_test(
        "LogSoftmax",
        &INPUT_VALS_60,
        &LOG_SOFTMAX_THREE_DIMS_AXIS2_OPSET13,
        &[3, 4, 5],
        13,
        2,
        None,
    );
}

#[test]
fn log_softmax_three_dims_default_axis_opset13() {
    run_test(
        "LogSoftmax",
        &INPUT_VALS_60,
        &LOG_SOFTMAX_THREE_DIMS_DEFAULT_AXIS_OPSET13,
        &[3, 4, 5],
        13,
        -1,
        None,
    );
}

#[test]
fn log_softmax_three_dims_negative_axis() {
    run_test(
        "LogSoftmax",
        &INPUT_VALS_60,
        &LOG_SOFTMAX_THREE_DIMS_NEGATIVE_AXIS,
        &[3, 4, 5],
        12,
        -1,
        None,
    );
}

#[test]
fn hardmax_simple() {
    run_test("Hardmax", &[-1.0, 0.0, 1.0], &HARDMAX_SIMPLE, &[1, 3], 7, 1, None);
}

#[test]
fn hardmax_large_number() {
    run_test(
        "Hardmax",
        &[0.0, 1.0, 2.0, 3.0, 1e+04, 10001.0, 10002.0, 10003.0],
        &HARDMAX_LARGE_NUMBER,
        &[2, 4],
        7,
        1,
        None,
    );
}

#[test]
fn hardmax_three_dims_axis0() {
    run_test("Hardmax", &INPUT_VALS_60, &HARDMAX_THREE_DIMS_AXIS0, &[3, 4, 5], 7, 0, None);
}

#[test]
fn hardmax_three_dims_axis1() {
    run_test("Hardmax", &INPUT_VALS_60, &HARDMAX_THREE_DIMS_AXIS1, &[3, 4, 5], 7, 1, None);
}

#[test]
fn hardmax_three_dims_axis1_opset13() {
    run_test("Hardmax", &INPUT_VALS_60, &HARDMAX_THREE_DIMS_AXIS1_OPSET13, &[3, 4, 5], 13, 1, None);
}

#[test]
fn hardmax_three_dims_axis2() {
    run_test("Hardmax", &INPUT_VALS_60, &HARDMAX_THREE_DIMS_AXIS2, &[3, 4, 5], 7, 2, None);
}

#[test]
fn hardmax_three_dims_axis2_opset13() {
    run_test("Hardmax", &INPUT_VALS_60, &HARDMAX_THREE_DIMS_AXIS2_OPSET13, &[3, 4, 5], 13, 2, None);
}

#[test]
fn hardmax_three_dims_default_axis_opset13() {
    run_test(
        "Hardmax",
        &INPUT_VALS_60,
        &HARDMAX_THREE_DIMS_DEFAULT_AXIS_OPSET13,
        &[3, 4, 5],
        13,
        -1,
        None,
    );
}

#[test]
fn hardmax_three_dims_neg_axis2() {
    run_test("Hardmax", &INPUT_VALS_60, &HARDMAX_THREE_DIMS_NEG_AXIS2, &[3, 4, 5], 7, -1, None);
}

/// The original's 2DInputReduceOnAxis1WithLargeDim: 1025 values from 0.01 by steps of 0.01, their exponentials and
/// their sum in 32-bit floats, in order.
fn large_dim() -> (Vec<f32>, Vec<f32>, f32) {
    let mut x_vals = vec![0f32; 1025];
    let mut incre_val = 0.01f32;
    for x in &mut x_vals {
        *x = incre_val;
        incre_val += 0.01;
    }
    let exps: Vec<f32> = x_vals.iter().map(|x| x.exp()).collect();
    let mut sum = 0f32;
    for e in &exps {
        sum += e;
    }
    (x_vals, exps, sum)
}

#[test]
fn softmax_2d_input_reduce_on_axis1_with_large_dim() {
    let (x_vals, exps, sum) = large_dim();
    let expected_vals: Vec<f32> = exps.iter().map(|e| e / sum).collect();
    run_test("Softmax", &x_vals, &expected_vals, &[1, 1025], 7, 1, None);
}

#[test]
fn log_softmax_2d_input_reduce_on_axis1_with_large_dim() {
    let (x_vals, exps, sum) = large_dim();
    let expected_vals: Vec<f32> = exps.iter().map(|e| (e / sum).ln()).collect();
    run_test("LogSoftmax", &x_vals, &expected_vals, &[1, 1025], 7, 1, None);
}

/// The kernels of double, which the original's tests leave to the float ones: the 60 values in double against the
/// original's tables of Softmax at opset 7 on axis 1 and of LogSoftmax at opset 13 on axis 1.
#[test]
fn softmax_and_log_softmax_of_double() {
    let x: Vec<f64> = INPUT_VALS_60.iter().map(|&v| f64::from(v)).collect();
    let cases: [(&str, i64, Option<i64>, &[f32; 60]); 2] = [
        ("Softmax", 7, None, &SOFTMAX_THREE_AND_FOUR_DIMS_SECOND_LAST_AXIS),
        ("LogSoftmax", 13, Some(1), &LOG_SOFTMAX_THREE_DIMS_AXIS1_OPSET13),
    ];
    for (op, opset, axis, expected) in cases {
        let y: Vec<f64> = expected.iter().map(|&v| f64::from(v)).collect();
        let mut test = OpTester::with_opset(op, opset);
        if let Some(axis) = axis {
            test.add_attribute_int("axis", axis);
        }
        test.add_input::<f64>(&[3, 4, 5], &x).add_output::<f64>(&[3, 4, 5], &y);
        test.run();
    }
}

/// The original's `MlasComputeSoftmax` (`mlas/lib/compute.cpp:1063-1079`) splits the rows of float into no more tasks
/// than threads and rows, and one per 16,384 elements and one more.
#[test]
fn softmax_of_floats_splits_its_rows_as_the_math_library() {
    // One task per 16,384 elements and one more, no more than the threads or the rows. Under Miri, where these sizes
    // ran for five minutes, a size that splits in two and one that does not split. The native run checks both sets.
    let miri: &[(usize, usize, usize)] = &[(100, 10, 0), (2, 8192, 2)];
    let native: &[(usize, usize, usize)] = &[(1000, 100, 3), (1000, 10, 0), (2, 20_000, 2)];
    let cases: Vec<(usize, usize, usize)> =
        if cfg!(miri) { miri.to_vec() } else { native.iter().chain(miri).copied().collect() };
    for (rows, width, tasks) in cases {
        let mut test = OpTester::with_opset("Softmax", 13);
        test.set_threads(3);
        let y = vec![1.0 / width as f32; rows * width];
        test.add_input::<f32>(&[rows, width], &vec![0.0; rows * width]);
        test.add_output::<f32>(&[rows, width], &y).run();
        assert_eq!(test.tasks_run(), tasks);
    }
}
