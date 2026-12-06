// Origin: a64908e69ade1d076eaf55267221907ccdb884b1c284c798062d329794879ffe
//! The tests of the original for ConstantOfShape (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`test/providers/cpu/generator/constant_of_shape_test.cc`): the values of 16-bit floats stay out with their type.
//! After them, one test runs every kernel of `import/runtime-ops.tsv` of the operator, each version range at its
//! first and last opset and each element type.

use teseladb_infer::model::{AttrValue, TensorValue};
use teseladb_infer::tensor::{DataType, Element};

use crate::tests::miri_sample::sample;
use crate::tests::support::{LATEST_OPSET, OpTester};

/// ConstantOfShape at `opset` of `shape` with `value` (its type and its bytes) when given, against `fill`.
fn constant_of_shape<T: Element>(
    opset: i64,
    value: Option<(DataType, Vec<u8>)>,
    shape: &[i64],
    fill: T,
) -> OpTester {
    let mut test = OpTester::with_opset("ConstantOfShape", opset);
    if let Some((dtype, data)) = value {
        test.add_attribute(
            "value",
            AttrValue::Tensor(TensorValue::Inline { dtype, dims: vec![1], data }),
        );
    }
    test.add_input::<i64>(&[shape.len()], shape);
    let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
    test.add_output::<T>(&dims, &vec![fill; dims.iter().product()]);
    test
}

#[test]
fn float_ones_int32_zeros_and_default_value() {
    let one = Some((DataType::F32, 1f32.to_le_bytes().to_vec()));
    constant_of_shape(9, one, &[4, 3, 2], 1.0f32).run();
    constant_of_shape(9, Some((DataType::I32, 0i32.to_le_bytes().to_vec())), &[10, 6], 0i32).run();
    constant_of_shape(9, None, &[2, 6], 0.0f32).run();
}

macro_rules! typed {
    ($opset:expr, $($dtype:ident $value:expr),*) => {$(
        constant_of_shape($opset, Some((DataType::$dtype, $value.to_le_bytes().to_vec())), &[2, 6], $value).run();
    )*};
}

#[test]
fn type_tests() {
    for opset in [9, 20, 21] {
        typed!(opset, I8 8i8, I16 16i16, F32 1f32, F64 1f64, I32 32i32, I64 64i64, U8 8u8, U16 6u16, U32 32u32,
            U64 64u64);
    }
}

// Not in the original's kernel tests: the checks of its preparation, through the kernel.
#[test]
fn constant_of_shape_refuses_a_scalar_shape_and_a_value_of_several_elements() {
    let mut test = OpTester::with_opset("ConstantOfShape", 9);
    test.add_input::<i64>(&[], &[2]).add_output::<f32>(&[2], &[0.0; 2]);
    test.run_expect_failure("Must have a valid input shape.");
    let mut test = OpTester::with_opset("ConstantOfShape", 9);
    let data = [1f32.to_le_bytes(), 2f32.to_le_bytes()].concat();
    test.add_attribute(
        "value",
        AttrValue::Tensor(TensorValue::Inline { dtype: DataType::F32, dims: vec![2], data }),
    );
    test.add_input::<i64>(&[1], &[2]).add_output::<f32>(&[2], &[1.0; 2]);
    test.run_expect_failure(
        "The value attribute of ConstantOfShape must be a single-element tensor",
    );
}

// Every kernel of the operator in import/runtime-ops.tsv, each version range at its first and last opset and each
// element type of contracts/graph-runtime.md.

const RANGES: &[(i64, Option<i64>)] =
    &[(9, Some(19)), (20, Some(20)), (21, Some(22)), (23, Some(23)), (24, Some(24)), (25, None)];

/// Under Miri, every this many opsets of the sweep run their kernels.
const SWEEP_MIRI_STRIDE: usize = 6;

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let opsets = RANGES.iter().flat_map(|&(since, until)| [since, until.unwrap_or(LATEST_OPSET)]);
    for opset in sample(opsets, SWEEP_MIRI_STRIDE) {
        typed!(opset, I8 3i8, I16 3i16, F32 3f32, F64 3f64, I32 3i32, I64 3i64, U8 3u8, U16 3u16, U32 3u32,
            U64 3u64);
        constant_of_shape(opset, Some((DataType::Bool, vec![1])), &[2, 3], true).run();
    }
}
