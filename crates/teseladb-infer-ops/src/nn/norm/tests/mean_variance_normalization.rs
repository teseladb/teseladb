// Origin: b46d5d8fa27b0b72f0506e081a9fc91d20b1953717f86aca488870a9852133da
//! The original's tests of `test/providers/cpu/tensor/mean_variance_normalization_test.cc`, translated (026 FR-117,
//! FR-128): each test keeps its name, opset, data
//! and expected values.

use crate::tests::support::{OpTester, RandomValueGenerator, value_range};

/// The original's `MeanStdev`: the mean and the standard deviation of `v`, summed in `f32` in order.
fn mean_stdev(v: &[f32]) -> (f32, f32) {
    let sum = v.iter().fold(0.0f32, |acc, &x| acc + x);
    let mean = sum / v.len() as f32;
    let sq_sum = v.iter().fold(0.0f32, |acc, &x| acc + (x - mean) * (x - mean));
    (mean, (sq_sum / v.len() as f32).sqrt())
}

/// The original's `Normalize` with `normalize_variance`.
fn normalize(v: &[f32], (mean, stdev): (f32, f32)) -> Vec<f32> {
    v.iter().map(|&x| (x - mean) / stdev).collect()
}

// MeanVarianceNormalizationTest.DefaultAxes
#[test]
fn default_axes() {
    const N: usize = 2;
    const C: usize = 2;
    const H: usize = 2;
    const W: usize = 3;
    let n1c1 = [3.0f32, -3.0, -1.0, 1.0, 2.0, -1.0];
    let n1c2 = [-2.0f32, -2.0, -2.0, 4.0, 1.0, 4.0];
    let n2c1 = [0.0f32, -2.0, -2.0, -4.0, 5.0, 7.0];
    let n2c2 = [5.0f32, -5.0, -5.0, 3.0, 4.0, 4.0];
    let x = [n1c1, n1c2, n2c1, n2c2].concat();
    let c1_mean_stdev = mean_stdev(&[n1c1, n2c1].concat());
    let c2_mean_stdev = mean_stdev(&[n1c2, n2c2].concat());
    let result = [
        normalize(&n1c1, c1_mean_stdev),
        normalize(&n1c2, c2_mean_stdev),
        normalize(&n2c1, c1_mean_stdev),
        normalize(&n2c2, c2_mean_stdev),
    ]
    .concat();
    let mut test = OpTester::with_opset("MeanVarianceNormalization", 9);
    test.add_input::<f32>(&[N, C, H, W], &x);
    test.add_output::<f32>(&[N, C, H, W], &result);
    test.run();
}

/// The original's `TestMeanVarianceNormalizationOverAllAxes`: X drawn from -5 to 5 by the original's fixed pattern
/// generator (`std::default_random_engine` seeded with 0).
fn test_mean_variance_normalization_over_all_axes(shape: &[usize]) {
    let mut generator = RandomValueGenerator::new(0);
    let candidates = value_range::<f32>(11, -5.0, 1.0);
    let x = generator.discrete(shape.iter().product(), &candidates);
    let y = normalize(&x, mean_stdev(&x));
    let mut test = OpTester::with_opset("MeanVarianceNormalization", 9);
    let all_axes: Vec<i64> = (0..shape.len() as i64).collect();
    test.add_attribute_ints("axes", &all_axes);
    test.add_input::<f32>(shape, &x);
    test.add_output::<f32>(shape, &y);
    test.run();
}

// MeanVarianceNormalizationTest.AllAxes
#[test]
fn all_axes() {
    test_mean_variance_normalization_over_all_axes(&[2, 2, 4]);
    test_mean_variance_normalization_over_all_axes(&[2, 2, 2, 3]);
    test_mean_variance_normalization_over_all_axes(&[2, 2, 2, 2, 2]);
}

// MeanVarianceNormalizationTest.AxesSubsets5D
#[test]
fn axes_subsets5_d() {
    let x = [
        0.6369617, 0.2697867, 0.0409735, 0.0165276, 0.8132702, 0.9127556, 0.6066358, 0.7294966,
        0.543625, 0.9350724, 0.8158536, 0.0027385, 0.8574043, 0.0335856, 0.7296554, 0.1756556,
        0.8631789, 0.5414612, 0.2997119, 0.4226872, 0.0283197, 0.1242833, 0.6706244, 0.6471895,
        0.6153851, 0.3836776, 0.9972099, 0.9808353, 0.685542, 0.6504593, 0.6884467, 0.3889214,
    ];
    let cases: &[(&[i64], &[f32])] = &[
        (
            &[0, 2, 4],
            &[
                0.3508345, -0.7870349, -1.4605863, -1.5525494, 0.8972119, 1.2055154, 0.6673803,
                1.1295706, -0.168333, 1.3134559, 0.6321192, -1.7208749, 1.0194501, -2.0990412,
                0.3826789, -1.220487, 1.0518781, 0.0548801, -0.4872377, -0.0246164, -1.5353374,
                -1.2379477, 0.9080993, 0.8199395, 0.1033084, -0.7737996, 1.1569287, 1.1095439,
                0.3688809, 0.2360785, 0.2634291, -0.6033379,
            ],
        ),
        (
            &[1, 2, 3],
            &[
                0.0260567, -0.3008327, -2.395034, -0.9652744, 0.7422773, 1.386038, -0.0971367,
                0.905246, -0.3531062, 1.4445876, 0.7527716, -1.001451, 0.9215636, -0.9205217,
                0.4026078, -0.5477917, 0.8924309, 0.1015335, -1.0632416, -0.4004898, -2.0051854,
                -1.6617568, 0.2241158, 0.5484163, 0.0323921, -0.5653723, 1.3576236, 1.9586405,
                0.2758914, 0.5622366, 0.2859732, -0.543208,
            ],
        ),
        (
            &[0, 1, 4],
            &[
                0.1843672, -1.5822912, -1.0098907, -1.0706838, 0.8350127, 1.1118551, 0.1472972,
                0.8161319, -0.2647213, 1.6187238, 0.9171133, -1.1049752, 0.9578265, -1.3346525,
                0.8169968, -2.1988904, 1.2728089, -0.2751323, -0.3664493, -0.0606291, -1.3493062,
                -1.0822638, 0.4956413, 0.3680653, 0.0805517, -1.0343066, 1.3681179, 1.3273969,
                0.4795772, 0.3819509, 0.5926631, -1.0379052,
            ],
        ),
    ];
    for &(axes, y) in cases {
        let mut test = OpTester::with_opset("MeanVarianceNormalization", 9);
        test.add_attribute_ints("axes", axes);
        test.add_input::<f32>(&[2, 2, 2, 2, 2], &x);
        test.add_output::<f32>(&[2, 2, 2, 2, 2], y);
        test.run();
    }
}
