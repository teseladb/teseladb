// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, AsArray, PrimitiveArray};
use teseladb_columns::buffer::ArrowNativeType;
use teseladb_columns::datatypes::{
    ArrowNativeTypeOp, DECIMAL32_MAX_PRECISION, DECIMAL64_MAX_PRECISION, DECIMAL128_MAX_PRECISION,
    DECIMAL256_MAX_PRECISION, DataType, DecimalType,
};
use teseladb_columns::error::ArrowError;
use teseladb_sqlplan::common::{Result, SqlError};

pub(super) fn apply_decimal_op<T, F>(
    array: &ArrayRef,
    precision: u8,
    scale: i8,
    output_scale: i8,
    fn_name: &str,
    op: F,
) -> Result<ArrayRef>
where
    T: DecimalType,
    T::Native: ArrowNativeType + ArrowNativeTypeOp,
    F: Fn(T::Native, T::Native) -> T::Native,
{
    if scale <= 0 {
        return Ok(Rc::clone(array));
    }

    let factor = decimal_scale_factor::<T>(scale, fn_name)?;
    let decimal = array.as_primitive::<T>();
    let data_type = T::TYPE_CONSTRUCTOR(precision, output_scale);

    let result: PrimitiveArray<T> = decimal.try_unary(|value| {
        let new_value = op(value, factor);
        T::validate_decimal_precision(new_value, precision, output_scale).map_err(|_| {
            ArrowError::ComputeError(format!("Decimal overflow while applying {fn_name}"))
        })?;
        Ok::<_, ArrowError>(new_value)
    })?;

    let result = result.with_data_type(data_type);

    Ok(Rc::new(result))
}

fn decimal_scale_factor<T>(scale: i8, fn_name: &str) -> Result<T::Native>
where
    T: DecimalType,
    T::Native: ArrowNativeType + ArrowNativeTypeOp,
{
    let base = <T::Native as ArrowNativeType>::from_usize(10).ok_or_else(|| {
        SqlError::Execution(format!(
            "Cannot get 10_{} from usize: {:?}",
            std::any::type_name::<T::Native>(),
            10_usize
        ))
    })?;

    base.pow_checked(scale as u32)
        .map_err(|_| SqlError::Execution(format!("Decimal overflow while applying {fn_name}")))
}

/// Compute the return precision for floor/ceil result to accommodate the result
pub(super) fn decimal_floor_ceil_precision(precision: u8, scale: i8, max_precision: u8) -> u8 {
    ((precision as i64) - (scale as i64) + 1).clamp(1, max_precision as i64) as u8
}

pub(super) fn decimal_floor_ceil_return_type(arg_type: &DataType) -> DataType {
    match arg_type {
        DataType::Null => DataType::Float64,
        DataType::Decimal32(precision, scale) if *scale > 0 => DataType::Decimal32(
            decimal_floor_ceil_precision(*precision, *scale, DECIMAL32_MAX_PRECISION),
            0,
        ),
        DataType::Decimal64(precision, scale) if *scale > 0 => DataType::Decimal64(
            decimal_floor_ceil_precision(*precision, *scale, DECIMAL64_MAX_PRECISION),
            0,
        ),
        DataType::Decimal128(precision, scale) if *scale > 0 => DataType::Decimal128(
            decimal_floor_ceil_precision(*precision, *scale, DECIMAL128_MAX_PRECISION),
            0,
        ),
        DataType::Decimal256(precision, scale) if *scale > 0 => DataType::Decimal256(
            decimal_floor_ceil_precision(*precision, *scale, DECIMAL256_MAX_PRECISION),
            0,
        ),
        other => other.clone(),
    }
}

/// Computes `ceil(value / factor)` as an integer at scale 0,
/// avoiding overflow with carrying to next decimal points (999 -> 1000)
pub(super) fn ceil_decimal_value<T>(value: T, factor: T) -> T
where
    T: ArrowNativeTypeOp + std::ops::Rem<Output = T>,
{
    let quotient = value.div_wrapping(factor);
    let remainder = value % factor;

    if remainder != T::ZERO && value > T::ZERO { quotient.add_wrapping(T::ONE) } else { quotient }
}

/// Computes `floor(value / factor)` as an integer at scale 0,
/// avoiding overflow with carrying to next decimal points (-999 -> -1000)
pub(super) fn floor_decimal_value<T>(value: T, factor: T) -> T
where
    T: ArrowNativeTypeOp + std::ops::Rem<Output = T>,
{
    let quotient = value.div_wrapping(factor);
    let remainder = value % factor;

    if remainder != T::ZERO && value < T::ZERO { quotient.sub_wrapping(T::ONE) } else { quotient }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_columns::array::Decimal64Array;
    use teseladb_columns::datatypes::Decimal64Type;

    #[test]
    fn floor_and_ceil_of_a_decimal_with_a_fraction_drop_the_fraction() {
        use DataType::*;
        assert_eq!(decimal_floor_ceil_return_type(&Null), Float64);
        assert_eq!(decimal_floor_ceil_return_type(&Decimal32(5, 2)), Decimal32(4, 0));
        assert_eq!(decimal_floor_ceil_return_type(&Decimal64(10, 3)), Decimal64(8, 0));
        assert_eq!(decimal_floor_ceil_return_type(&Decimal128(38, 1)), Decimal128(38, 0));
        assert_eq!(decimal_floor_ceil_return_type(&Decimal256(20, 4)), Decimal256(17, 0));
        // Without a fraction the type stays.
        for kind in [Decimal32(5, 0), Decimal64(5, -1), Decimal128(5, 0), Decimal256(5, 0), Int32] {
            assert_eq!(decimal_floor_ceil_return_type(&kind), kind);
        }
    }

    #[test]
    fn a_decimal_without_a_fraction_is_left_as_it_is() -> Result<()> {
        let array: ArrayRef =
            Rc::new(Decimal64Array::from(vec![12, -7]).with_precision_and_scale(5, 0)?);
        let same =
            apply_decimal_op::<Decimal64Type, _>(&array, 5, 0, 0, "floor", floor_decimal_value)?;
        assert!(Rc::ptr_eq(&same, &array));
        let fraction: ArrayRef =
            Rc::new(Decimal64Array::from(vec![125, -125]).with_precision_and_scale(5, 2)?);
        let floored =
            apply_decimal_op::<Decimal64Type, _>(&fraction, 4, 2, 0, "floor", floor_decimal_value)?;
        assert_eq!(floored.as_primitive::<Decimal64Type>().values().to_vec(), vec![1, -2]);
        Ok(())
    }
}
