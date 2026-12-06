// Origin: 5cea01b2e98684e2d19f30d158b00e157b991895b8f0b0882a69623b22a58d0e
//! The original's tests of `test/providers/cpu/generator/range_test.cc`, translated (026 FR-117, FR-128): each test
//! keeps its name, opset, data
//! and expected values.
//! Here only the part of the contrib domain: the run of `RunTest` at opset 11 of the standard domain goes with the
//! standard kernel (`tensor/layout/range_tests.rs`). The tests that build a model of one Range node whose inputs are
//! weights check the shape inference of the contrib schema with the executor's model and weights: the original's
//! `raw_data` is the weight's bytes, and its int16 values in the typed field are written in two bytes each, as the
//! executor holds them; a model the original's session does not initialize is one the shape inference refuses.
//! Out with their execution provider (they run only on another provider of the original):
//! CudaKernel_CountExceedsInt64Range_FailsAtRuntime, CudaKernel_NonFiniteCount_FailsAtRuntime.

use teseladb_infer::tensor::Element;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

use std::borrow::Cow;

use teseladb_infer::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use teseladb_infer::shape::infer_model;
use teseladb_infer::tensor::{DataType, Dim, SymbolicShape, TensorShape};

// RangeTest.ContribOp_Kernel_CountExceedsInt64Range_FailsAtRuntime
#[test]
fn contrib_op_kernel_count_exceeds_int64_range_fails_at_runtime() {
    let mut test = OpTester::with_domain("Range", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f64>(&[], &[0.0]);
    test.add_input::<f64>(&[], &[1e+19]);
    test.add_input::<f64>(&[], &[1.0]);
    test.add_output::<f64>(&[0], &[]);
    test.run_expect_failure("Range: the computed number of elements exceeds the supported range.");
}

// RangeTest.ContribOp_Kernel_NonFiniteCount_FailsAtRuntime
#[test]
fn contrib_op_kernel_non_finite_count_fails_at_runtime() {
    let mut test = OpTester::with_domain("Range", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<f64>(&[], &[-1e+308]);
    test.add_input::<f64>(&[], &[1e+308]);
    test.add_input::<f64>(&[], &[1.0]);
    test.add_output::<f64>(&[0], &[]);
    test.run_expect_failure("Range: the computed number of elements is not a finite value.");
}

/// The run of the original's `RunTest` on the contrib domain: `delta` is left out when it is 1, as only that
/// domain's schema lets it.
fn run_test<T: Element + PartialEq + From<i8>>(
    start: T,
    limit: T,
    delta: T,
    output_dims: &[usize],
    output: &[T],
) {
    let mut test = OpTester::with_domain("Range", 1, ONNX_DOMAIN_CONTRIB);
    test.add_input::<T>(&[], &[start]);
    test.add_input::<T>(&[], &[limit]);
    if delta != T::from(1) {
        test.add_input::<T>(&[], &[delta]);
    }
    test.add_output::<T>(output_dims, output);
    test.run();
}

// RangeTest.Int32_DeltaDefault
#[test]
fn int32_delta_default() {
    run_test::<i32>(0, 5, 1, &[5], &[0, 1, 2, 3, 4]);
}

// RangeTest.Int64_DeltaDefault
#[test]
fn int64_delta_default() {
    run_test::<i64>(0, 5, 1, &[5], &[0, 1, 2, 3, 4]);
}

// RangeTest.Float_DeltaDefault
#[test]
fn float_delta_default() {
    run_test::<f32>(0.0, 5.0, 1.0, &[5], &[0.0, 1.0, 2.0, 3.0, 4.0]);
}

// RangeTest.Double_DeltaDefault
#[test]
fn double_delta_default() {
    run_test::<f64>(0.0, 5.0, 1.0, &[5], &[0.0, 1.0, 2.0, 3.0, 4.0]);
}

// RangeTest.Int32_Delta_NonDefault
#[test]
fn int32_delta_non_default() {
    run_test::<i32>(0, 10, 2, &[5], &[0, 2, 4, 6, 8]);
}

// RangeTest.Int64_Delta_NonDefault_0
#[test]
fn int64_delta_non_default_0() {
    run_test::<i64>(0, 9, 2, &[5], &[0, 2, 4, 6, 8]);
}

// RangeTest.Int64_Delta_NonDefault_1
#[test]
fn int64_delta_non_default_1() {
    run_test::<i64>(1, 2, 2, &[1], &[1]);
}

// RangeTest.Int32_NegativeDelta_0
#[test]
fn int32_negative_delta_0() {
    run_test::<i32>(2, -9, -2, &[6], &[2, 0, -2, -4, -6, -8]);
}

// RangeTest.Int32_NegativeDelta_1
#[test]
fn int32_negative_delta_1() {
    run_test::<i32>(2, 9, -2, &[0], &[]);
}

// RangeTest.Float_NegativeDelta_0
#[test]
fn float_negative_delta_0() {
    run_test::<f32>(2.0, -8.1, -2.0, &[6], &[2.0, 0.0, -2.0, -4.0, -6.0, -8.0]);
}

// RangeTest.Float_SameStartAndLimit
#[test]
fn float_same_start_and_limit() {
    run_test::<f32>(2.0, 2.0, 1.0, &[0], &[]);
}

// RangeTest.AlmostSameStartAndLimitHighDelta
#[test]
fn almost_same_start_and_limit_high_delta() {
    run_test::<f32>(2.0, 2.01, 1_000_000.0, &[1], &[2.0]);
}

/// One input of the model of the original's `BuildAndInitializeContribRangeModel`, given as a weight: its
/// dimensions and its bytes (the original's `raw_data`, or the int16 values its typed field holds, written in two
/// bytes each as the executor's tensors hold them).
struct RangeInputSpec {
    dims: Vec<usize>,
    data: Vec<u8>,
}

/// A scalar weight holding one value (the original's `ScalarInput`).
fn scalar_input<T: Element>(value: T) -> RangeInputSpec {
    let mut data = vec![0u8; T::DATA_TYPE.size()];
    value.write_le(&mut data);
    RangeInputSpec { dims: Vec::new(), data }
}

/// A weight of no elements and no bytes (the original's `EmptyInput`).
fn empty_input() -> RangeInputSpec {
    RangeInputSpec { dims: vec![0], data: Vec::new() }
}

/// A scalar int16 weight (the original's `Int16TypedInput`).
fn int16_typed_input(value: i16) -> RangeInputSpec {
    scalar_input(value)
}

/// The original's `BuildAndInitializeContribRangeModel` and `GetInferredOutputDim`: a model of one Range node of
/// the contrib domain whose three inputs are weights of `dtype`, resolved by the shape inference; the inferred
/// size of its output, `-1` when the shape inference gives none, or the reason it refuses the model.
fn build_and_initialize_contrib_range_model(
    dtype: DataType,
    start: &RangeInputSpec,
    limit: &RangeInputSpec,
    delta: &RangeInputSpec,
) -> Result<i64, String> {
    let specs = [start, limit, delta];
    let typed = |name: &str, shape: Option<SymbolicShape>| Value {
        name: name.to_string(),
        ty: Some(ValueType { dtype, shape }),
    };
    let mut values: Vec<Value> = ["start", "limit", "delta"]
        .iter()
        .zip(specs)
        .map(|(name, spec)| typed(name, Some(SymbolicShape::from_fixed(&shape(&spec.dims)))))
        .collect();
    values.push(typed("Y", None));
    let node = Node {
        name: "Range".to_string(),
        domain: ONNX_DOMAIN_CONTRIB.to_string(),
        op_type: "Range".to_string(),
        overload: String::new(),
        version: 1,
        inputs: vec![Some(0), Some(1), Some(2)],
        outputs: vec![Some(3)],
        attributes: Vec::new(),
    };
    let graph = Graph {
        name: "ContribRangeGraph".to_string(),
        values,
        inputs: Vec::new(),
        outputs: vec![3],
        initializers: (0..3).map(|i| Initializer { value: i, tensor: i }).collect(),
        nodes: vec![node],
    };
    let weights: Vec<Weight<'_>> = ["start", "limit", "delta"]
        .iter()
        .zip(specs)
        .map(|(name, spec)| Weight {
            name: name.to_string(),
            dtype,
            dims: spec.dims.clone(),
            data: Cow::Borrowed(&spec.data),
        })
        .collect();
    let opsets = vec![
        Opset { domain: String::new(), version: 11 },
        Opset { domain: ONNX_DOMAIN_CONTRIB.to_string(), version: 1 },
    ];
    let model = infer_model(&Model { opsets, graph, functions: Vec::new() }, &weights)
        .map_err(|e| e.to_string())?;
    let inferred = model.graph.values[3].ty.as_ref().and_then(|t| t.shape.as_ref());
    Ok(match inferred.map(SymbolicShape::dims) {
        Some([Dim::Value(dim)]) => i64::try_from(*dim).unwrap_or(-1),
        _ => -1,
    })
}

fn shape(extent: &[usize]) -> TensorShape {
    TensorShape::new(extent).expect("shape of the test")
}

// RangeTest.ContribOp_BackwardRange_InfersZeroDim
#[test]
fn contrib_op_backward_range_infers_zero_dim() {
    let status = build_and_initialize_contrib_range_model(
        DataType::F64,
        &scalar_input(5.0f64),
        &scalar_input(0.0f64),
        &scalar_input(1.0f64),
    );
    assert_eq!(status, Ok(0));
}

// RangeTest.ContribOp_ExactSizeRawData_LoadsSuccessfully
#[test]
fn contrib_op_exact_size_raw_data_loads_successfully() {
    let status = build_and_initialize_contrib_range_model(
        DataType::F64,
        &scalar_input(0.0f64),
        &scalar_input(5.0f64),
        &scalar_input(1.0f64),
    );
    assert_eq!(status, Ok(5));
}

// RangeTest.ContribOp_Int16TypedField_InfersDim
#[test]
fn contrib_op_int16_typed_field_infers_dim() {
    let status = build_and_initialize_contrib_range_model(
        DataType::I16,
        &int16_typed_input(0),
        &int16_typed_input(5),
        &int16_typed_input(1),
    );
    assert_eq!(status, Ok(5));
}

// RangeTest.ContribOp_TruncatedStartRawData_FailsCleanly
#[test]
fn contrib_op_truncated_start_raw_data_fails_cleanly() {
    let status = build_and_initialize_contrib_range_model(
        DataType::F64,
        &empty_input(),
        &scalar_input(5.0f64),
        &scalar_input(1.0f64),
    );
    assert!(status.is_err(), "{status:?}");
}

// RangeTest.ContribOp_TruncatedLimitRawData_FailsCleanly
#[test]
fn contrib_op_truncated_limit_raw_data_fails_cleanly() {
    let status = build_and_initialize_contrib_range_model(
        DataType::F64,
        &scalar_input(0.0f64),
        &empty_input(),
        &scalar_input(1.0f64),
    );
    assert!(status.is_err(), "{status:?}");
}

// RangeTest.ContribOp_TruncatedDeltaRawData_FailsCleanly
#[test]
fn contrib_op_truncated_delta_raw_data_fails_cleanly() {
    let status = build_and_initialize_contrib_range_model(
        DataType::F64,
        &scalar_input(0.0f64),
        &scalar_input(5.0f64),
        &empty_input(),
    );
    assert!(status.is_err(), "{status:?}");
}

// RangeTest.ContribOp_TruncatedFloatRawData_FailsCleanly
#[test]
fn contrib_op_truncated_float_raw_data_fails_cleanly() {
    let status = build_and_initialize_contrib_range_model(
        DataType::F32,
        &empty_input(),
        &scalar_input(5.0f32),
        &scalar_input(1.0f32),
    );
    assert!(status.is_err(), "{status:?}");
}

// RangeTest.ContribOp_TruncatedInt64RawData_FailsCleanly
#[test]
fn contrib_op_truncated_int64_raw_data_fails_cleanly() {
    let status = build_and_initialize_contrib_range_model(
        DataType::I64,
        &empty_input(),
        &scalar_input(5i64),
        &scalar_input(1i64),
    );
    assert!(status.is_err(), "{status:?}");
}

// RangeTest.ContribOp_ZeroDelta_FailsCleanly
#[test]
fn contrib_op_zero_delta_fails_cleanly() {
    let status = build_and_initialize_contrib_range_model(
        DataType::F64,
        &scalar_input(0.0f64),
        &scalar_input(10.0f64),
        &scalar_input(0.0f64),
    );
    assert!(status.is_err(), "{status:?}");
}

// RangeTest.ContribOp_CountExceedsInt64Range_FailsCleanly
#[test]
fn contrib_op_count_exceeds_int64_range_fails_cleanly() {
    let status = build_and_initialize_contrib_range_model(
        DataType::F64,
        &scalar_input(0.0f64),
        &scalar_input(1e19f64),
        &scalar_input(1.0f64),
    );
    assert!(status.is_err(), "{status:?}");
}
