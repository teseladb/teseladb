// Origin: 2b6bd8a35e8a08c4270656650e1fccb26162a40613235bd29c38200dc4593ca3
//! The original's tests of `test/contrib_ops/cdist_op_test.cc`, translated (026 FR-117, FR-128): each test keeps its
//! name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

// CDistOpTest.Euclidean
#[test]
fn euclidean() {
    let mut test = OpTester::with_domain("CDist", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_string("metric", "euclidean");
    test.add_input::<f32>(
        &[4, 2],
        &[
            -1.0856307,
            0.99734545,
            0.2829785,
            -1.5062947,
            -0.5786002,
            1.6514366,
            -2.4266791,
            -0.42891264,
        ],
    );
    test.add_input::<f32>(
        &[3, 2],
        &[1.2659363, -0.8667404, -0.6788862, -0.09470897, 1.4913896, -0.638902],
    );
    test.add_output::<f32>(
        &[4, 3],
        &[
            3.0007803, 1.1653428, 3.0525956, 1.1727045, 1.7081447, 1.4874904, 3.1214628, 1.749023,
            3.0871522, 3.718481, 1.7794584, 3.923692,
        ],
    );
    test.run();
}

// CDistOpTest.Sqeuclidean
#[test]
fn sqeuclidean() {
    let mut test = OpTester::with_domain("CDist", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_string("metric", "sqeuclidean");
    test.add_input::<f32>(
        &[4, 2],
        &[
            -1.0856307,
            0.99734545,
            0.2829785,
            -1.5062947,
            -0.5786002,
            1.6514366,
            -2.4266791,
            -0.42891264,
        ],
    );
    test.add_input::<f32>(
        &[3, 2],
        &[1.2659363, -0.8667404, -0.6788862, -0.09470897, 1.4913896, -0.638902],
    );
    test.add_output::<f32>(
        &[4, 3],
        &[
            9.004683, 1.3580238, 9.318338, 1.3752356, 2.917758, 2.2126276, 9.74353, 3.0590816,
            9.530509, 13.827101, 3.1664724, 15.395359,
        ],
    );
    test.run();
}

// CDistOpTest.DoubleEuclidean
#[test]
fn double_euclidean() {
    let mut test = OpTester::with_domain("CDist", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_string("metric", "euclidean");
    test.add_input::<f64>(
        &[2, 3],
        &[0.17251948, 1.6354825, 0.0373364, -0.8841497, -1.1431923, -0.621366],
    );
    test.add_input::<f64>(
        &[3, 3],
        &[
            -1.3486496,
            -0.81973106,
            -0.1342539,
            1.5996001,
            -0.28360364,
            -0.5063398,
            0.06890842,
            1.4522595,
            -1.6390957,
        ],
    );
    test.add_output::<f64>(
        &[2, 3],
        &[2.8933496, 2.4525568, 1.6895947, 0.7467701, 2.6308053, 2.9462626],
    );
    test.run();
}
