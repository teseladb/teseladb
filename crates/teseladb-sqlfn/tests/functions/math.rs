//! `round` and the other functions of numbers.

use std::rc::Rc;

use teseladb_columns::buffer::i256;
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sqlfn::scalar::math;
use teseladb_sqlfn::scalar::math::gcd::GcdFunc;
use teseladb_sqlfn::scalar::math::round::RoundFunc;
use teseladb_sqlfn::scalar::math::trunc::TruncFunc;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::sort_properties::{ExprProperties, SortProperties};
use teseladb_sqlplan::expr::{ColumnarValue, ReturnFieldArgs, ScalarUDFImpl};

use crate::{array, assert_error, call, invoke, rows, scalar};

/// The widths of the decimals and the largest precision of each.
const WIDTHS: [(u16, u8); 4] = [(32, 9), (64, 18), (128, 38), (256, 76)];

fn decimal(width: u16, value: Option<i128>, precision: u8, scale: i8) -> ScalarValue {
    match width {
        32 => ScalarValue::Decimal32(
            value.map(|v| i32::try_from(v).expect("a 32-bit decimal")),
            precision,
            scale,
        ),
        64 => ScalarValue::Decimal64(
            value.map(|v| i64::try_from(v).expect("a 64-bit decimal")),
            precision,
            scale,
        ),
        128 => ScalarValue::Decimal128(value, precision, scale),
        _ => ScalarValue::Decimal256(value.map(i256::from_i128), precision, scale),
    }
}

fn places(dp: i32) -> ColumnarValue {
    scalar(ScalarValue::Int32(Some(dp)))
}

fn as_type(value: i64, kind: &DataType) -> ScalarValue {
    ScalarValue::Int64(Some(value)).cast_to(kind).expect("a value of the type")
}

fn round_scalar(value: ScalarValue, dp: i32) -> Result<ScalarValue> {
    match invoke(&math::round(), vec![scalar(value), places(dp)], 1)? {
        ColumnarValue::Scalar(value) => Ok(value),
        ColumnarValue::Array(array) => ScalarValue::try_from_array(array.as_ref(), 0),
    }
}

const INTEGERS: [DataType; 8] = [
    DataType::Int8,
    DataType::Int16,
    DataType::Int32,
    DataType::Int64,
    DataType::UInt8,
    DataType::UInt16,
    DataType::UInt32,
    DataType::UInt64,
];

#[test]
fn round_takes_integers_to_tens_half_away_from_zero() -> Result<()> {
    let round = math::round();
    for kind in &INTEGERS {
        let values = array(vec![
            as_type(15, kind),
            as_type(14, kind),
            as_type(0, kind),
            ScalarValue::try_from(kind)?,
        ]);
        let rounded = call(&round, vec![values, places(-1)], 4)?;
        assert_eq!(
            rows(&rounded),
            vec![
                as_type(20, kind),
                as_type(10, kind),
                as_type(0, kind),
                ScalarValue::try_from(kind)?
            ],
            "{kind}"
        );
        assert_eq!(round_scalar(as_type(15, kind), -1)?, as_type(20, kind), "{kind}");
        assert_eq!(round_scalar(as_type(0, kind), -1)?, as_type(0, kind), "{kind}");
        // Ten to the fifth does not fit in a byte: the value rounds to zero there.
        assert_eq!(round_scalar(as_type(100, kind), -5)?, as_type(0, kind), "{kind}");
        // Positive places leave integers as they are.
        let same = call(&round, vec![array(vec![as_type(15, kind)]), places(2)], 1)?;
        assert_eq!(rows(&same), vec![as_type(15, kind)], "{kind}");
    }
    let negatives = array(vec![as_type(-15, &DataType::Int64), as_type(-14, &DataType::Int64)]);
    let rounded = call(&round, vec![negatives, places(-1)], 2)?;
    assert_eq!(rows(&rounded), vec![ScalarValue::Int64(Some(-20)), ScalarValue::Int64(Some(-10))]);
    assert_eq!(round_scalar(ScalarValue::Int8(Some(-15)), -1)?, ScalarValue::Int8(Some(-20)));

    // Places in a column round each row to its own.
    let by_row = call(
        &round,
        vec![
            array(vec![ScalarValue::Int32(Some(15)), ScalarValue::Int32(Some(15))]),
            array(vec![ScalarValue::Int32(Some(-1)), ScalarValue::Int32(Some(0))]),
        ],
        2,
    )?;
    assert_eq!(rows(&by_row), vec![ScalarValue::Int32(Some(20)), ScalarValue::Int32(Some(15))]);
    Ok(())
}

#[test]
fn round_refuses_an_integer_that_leaves_its_type() {
    let round = math::round();
    assert_error(
        call(&round, vec![array(vec![ScalarValue::Int8(Some(127))]), places(-1)], 1),
        "Overflow while rounding Int8",
    );
    assert_error(
        call(&round, vec![array(vec![ScalarValue::UInt8(Some(255))]), places(-1)], 1),
        "Overflow while rounding UInt8",
    );
    assert_error(
        round_scalar(ScalarValue::Int16(Some(32_767)), -1),
        "Overflow while rounding Int16",
    );
}

#[test]
fn iszero_tells_zero_from_the_rest_for_every_kind_of_number() -> Result<()> {
    let iszero = math::iszero();
    let mut kinds: Vec<DataType> = INTEGERS.to_vec();
    kinds.extend([DataType::Float32, DataType::Float64]);
    let mut values: Vec<(ScalarValue, ScalarValue, ScalarValue)> = kinds
        .iter()
        .map(|kind| {
            (as_type(0, kind), as_type(7, kind), ScalarValue::try_from(kind).expect("a null"))
        })
        .collect();
    for (width, _) in WIDTHS {
        values.push((
            decimal(width, Some(0), 9, 2),
            decimal(width, Some(700), 9, 2),
            decimal(width, None, 9, 2),
        ));
    }
    for (zero, seven, null) in values {
        let what = format!("{:?}", zero.data_type());
        let column =
            call(&iszero, vec![array(vec![zero.clone(), seven.clone(), null.clone()])], 3)?;
        assert_eq!(
            rows(&column),
            vec![
                ScalarValue::Boolean(Some(true)),
                ScalarValue::Boolean(Some(false)),
                ScalarValue::Boolean(None)
            ],
            "{what}"
        );
        for (value, expected) in [(zero, Some(true)), (seven, Some(false)), (null, None)] {
            let one = invoke(&iszero, vec![scalar(value)], 1)?;
            let ColumnarValue::Scalar(one) = one else { panic!("a scalar") };
            assert_eq!(one, ScalarValue::Boolean(expected), "{what}");
        }
    }
    Ok(())
}

fn ints(values: &[Option<i64>]) -> ColumnarValue {
    array(values.iter().map(|value| ScalarValue::Int64(*value)).collect())
}

fn int_rows(values: &[Option<i64>]) -> Vec<ScalarValue> {
    values.iter().map(|value| ScalarValue::Int64(*value)).collect()
}

#[test]
fn gcd_of_integers_in_columns_and_constants() -> Result<()> {
    let gcd = math::gcd();
    let left = [Some(12), Some(-18), None, Some(0)];
    let found = call(&gcd, vec![ints(&left), ints(&[Some(8), Some(12), Some(5), Some(0)])], 4)?;
    assert_eq!(rows(&found), int_rows(&[Some(4), Some(6), None, Some(0)]));
    let six = scalar(ScalarValue::Int64(Some(6)));
    let found = call(&gcd, vec![ints(&left), six.clone()], 4)?;
    assert_eq!(rows(&found), int_rows(&[Some(6), Some(6), None, Some(6)]));
    let found = call(&gcd, vec![six, ints(&left)], 4)?;
    assert_eq!(rows(&found), int_rows(&[Some(6), Some(6), None, Some(6)]));
    // Zero and the least integer take the checked path.
    let found = call(&gcd, vec![ints(&left), scalar(ScalarValue::Int64(Some(0)))], 4)?;
    assert_eq!(rows(&found), int_rows(&[Some(12), Some(18), None, Some(0)]));
    assert!(
        call(&gcd, vec![ints(&[Some(i64::MIN)]), scalar(ScalarValue::Int64(Some(i64::MIN)))], 1)
            .is_err(),
        "the gcd of the least integer with itself does not fit"
    );
    let null = call(&gcd, vec![ints(&left), scalar(ScalarValue::Int64(None))], 4)?;
    assert_eq!(rows(&null)[0], ScalarValue::Int64(None));
    let two = invoke(
        &gcd,
        vec![scalar(ScalarValue::Int64(Some(12))), scalar(ScalarValue::Int64(Some(18)))],
        1,
    )?;
    let ColumnarValue::Scalar(two) = two else { panic!("a scalar") };
    assert_eq!(two, ScalarValue::Int64(Some(6)));
    let with_null = invoke(
        &gcd,
        vec![scalar(ScalarValue::Int64(Some(12))), scalar(ScalarValue::Int64(None))],
        1,
    )?;
    let ColumnarValue::Scalar(with_null) = with_null else { panic!("a scalar") };
    assert_eq!(with_null, ScalarValue::Int64(None));
    let three = vec![ints(&[Some(1)]), ints(&[Some(1)]), ints(&[Some(1)])];
    assert!(invoke(&gcd, three, 1).is_err());
    Ok(())
}

#[test]
fn gcd_of_decimals_of_every_width_keeps_their_scale() -> Result<()> {
    let gcd = math::gcd();
    for (width, _) in WIDTHS {
        let at = |value: Option<i128>| decimal(width, value, 9, 2);
        let left = array(vec![at(Some(1_200)), at(Some(-1_800)), at(None)]);
        let right = array(vec![at(Some(1_800)), at(Some(1_200)), at(Some(5))]);
        let found = call(&gcd, vec![left, right], 3)?;
        assert_eq!(rows(&found), vec![at(Some(600)), at(Some(600)), at(None)], "{width}");
        let other = array(vec![decimal(width, Some(1), 9, 3)]);
        assert!(call(&gcd, vec![array(vec![at(Some(1))]), other], 1).is_err(), "{width}");
    }
    let func = GcdFunc::new();
    assert!(func.coerce_types(&[DataType::Decimal128(10, 2), DataType::Int64]).is_ok());
    assert!(func.coerce_types(&[DataType::Decimal128(10, 2), DataType::Utf8]).is_err());
    assert!(func.coerce_types(&[DataType::Float64, DataType::Float64]).is_err());
    assert_eq!(
        func.coerce_types(&[DataType::Null, DataType::Int32])?,
        vec![DataType::Int64, DataType::Int64]
    );
    Ok(())
}

#[test]
fn logarithms_and_roots_keep_order_only_over_inputs_of_their_domain() -> Result<()> {
    use teseladb_sqlplan::expr::interval_arithmetic::Interval;
    let order = SortProperties::Ordered(SortOptions::default());
    let over = |low: f64| -> Result<ExprProperties> {
        Ok(ExprProperties::new_unknown().with_order(order).with_range(Interval::try_new(
            ScalarValue::Float64(Some(low)),
            ScalarValue::Float64(Some(10.0)),
        )?))
    };
    for function in [math::log2(), math::log10(), math::sqrt()] {
        let name = function.name().to_string();
        assert_eq!(function.inner().output_ordering(&[over(1.0)?])?, order, "{name}");
        assert!(function.inner().output_ordering(&[over(-1.0)?]).is_err(), "{name}");
    }
    Ok(())
}

#[test]
fn lcm_of_decimals_of_every_width_keeps_their_scale() -> Result<()> {
    let lcm = math::lcm();
    for (width, _) in WIDTHS {
        let at = |value: Option<i128>| decimal(width, value, 9, 2);
        let left = array(vec![at(Some(1_200)), at(Some(-1_800)), at(None)]);
        let right = array(vec![at(Some(1_800)), at(Some(1_200)), at(Some(5))]);
        let found = call(&lcm, vec![left, right], 3)?;
        assert_eq!(rows(&found), vec![at(Some(3_600)), at(Some(3_600)), at(None)], "{width}");
        let other = array(vec![decimal(width, Some(1), 9, 3)]);
        assert!(call(&lcm, vec![array(vec![at(Some(1))]), other], 1).is_err(), "{width}");
    }
    let func = math::lcm::LcmFunc::new();
    assert!(func.coerce_types(&[DataType::Decimal128(10, 2), DataType::Utf8]).is_err());
    Ok(())
}

fn one_scalar(result: ColumnarValue) -> ScalarValue {
    match result {
        ColumnarValue::Scalar(value) => value,
        ColumnarValue::Array(array) => {
            ScalarValue::try_from_array(array.as_ref(), 0).expect("one row")
        }
    }
}

#[test]
fn trunc_cuts_floats_and_decimals_to_their_places() -> Result<()> {
    let trunc = math::trunc();
    let p = |places: i64| scalar(ScalarValue::Int64(Some(places)));
    // Scalars.
    let f32_of = |v: f32| ScalarValue::Float32(Some(v));
    assert_eq!(one_scalar(invoke(&trunc, vec![scalar(f32_of(1.789)), p(0)], 1)?), f32_of(1.0));
    assert_eq!(one_scalar(invoke(&trunc, vec![scalar(f32_of(1.789)), p(1)], 1)?), f32_of(1.7));
    // Columns with constant places, with places per row and without places.
    let floats = array(vec![ScalarValue::Float64(Some(1.789)), ScalarValue::Float64(Some(-2.5))]);
    let found = call(&trunc, vec![floats.clone(), p(2)], 2)?;
    assert_eq!(
        rows(&found),
        vec![ScalarValue::Float64(Some(1.78)), ScalarValue::Float64(Some(-2.5))]
    );
    let per_row = array(vec![ScalarValue::Int64(Some(1)), ScalarValue::Int64(Some(0))]);
    let found = call(&trunc, vec![floats, per_row.clone()], 2)?;
    assert_eq!(
        rows(&found),
        vec![ScalarValue::Float64(Some(1.7)), ScalarValue::Float64(Some(-2.0))]
    );
    let floats32 = array(vec![f32_of(1.789), f32_of(-2.5)]);
    assert_eq!(
        rows(&call(&trunc, vec![floats32.clone(), p(1)], 2)?),
        vec![f32_of(1.7), f32_of(-2.5)]
    );
    assert_eq!(
        rows(&call(&trunc, vec![floats32.clone(), per_row], 2)?),
        vec![f32_of(1.7), f32_of(-2.0)]
    );
    assert_eq!(rows(&call(&trunc, vec![floats32], 2)?), vec![f32_of(1.0), f32_of(-2.0)]);
    // Decimals of every width: 12.345 to one place is 12.300.
    for (width, _) in WIDTHS {
        let value = decimal(width, Some(12_345), 9, 3);
        let one = one_scalar(invoke(&trunc, vec![scalar(value.clone()), p(1)], 1)?);
        assert_eq!(one, decimal(width, Some(12_300), 9, 3), "{width}");
        let column = call(
            &trunc,
            vec![array(vec![value.clone()]), array(vec![ScalarValue::Int64(Some(1))])],
            1,
        )?;
        assert_eq!(rows(&column), vec![decimal(width, Some(12_300), 9, 3)], "{width}");
        let whole = call(&trunc, vec![array(vec![value])], 1)?;
        assert_eq!(rows(&whole), vec![decimal(width, Some(12_000), 9, 3)], "{width}");
    }
    // Nulls give null; places of another type are refused.
    let null_places =
        invoke(&trunc, vec![scalar(f32_of(1.5)), scalar(ScalarValue::Int64(None))], 1)?;
    assert_eq!(one_scalar(null_places), ScalarValue::Float32(None));
    let null_value = invoke(&trunc, vec![scalar(ScalarValue::Float64(None)), p(1)], 1)?;
    assert_eq!(one_scalar(null_value), ScalarValue::Float64(None));
    assert_error(
        invoke(&trunc, vec![scalar(f32_of(1.5)), scalar(ScalarValue::Int32(Some(1)))], 1),
        "requires precision to be Int64",
    );
    assert!(TruncFunc::new().return_type(&[DataType::Utf8]).is_err());
    let ordered =
        ExprProperties::new_unknown().with_order(SortProperties::Ordered(SortOptions::default()));
    let unordered = ExprProperties::new_unknown();
    assert_eq!(
        TruncFunc::new().output_ordering(&[ordered.clone(), unordered])?,
        SortProperties::Unordered
    );
    assert_eq!(
        TruncFunc::new().output_ordering(std::slice::from_ref(&ordered))?,
        SortProperties::Ordered(SortOptions::default())
    );
    Ok(())
}

fn float_of(value: ScalarValue) -> f64 {
    match value {
        ScalarValue::Float64(Some(v)) => v,
        other => panic!("a double, not {other:?}"),
    }
}

#[test]
fn log_of_decimals_is_exact_for_whole_powers_of_a_whole_base() -> Result<()> {
    let log = math::log();
    let base = |b: f64| scalar(ScalarValue::Float64(Some(b)));
    for (width, _) in WIDTHS {
        let at = |value: i128, scale: i8| decimal(width, Some(value), 9, scale);
        let of = |b: f64, value: ScalarValue| -> Result<f64> {
            Ok(float_of(rows(&call(&log, vec![base(b), array(vec![value])], 1)?).remove(0)))
        };
        // 8 is 2³ exactly; 10 is not a power of 2 and takes the floating point path.
        assert_eq!(of(2.0, at(8, 0))?, 3.0, "{width}");
        assert_eq!(of(2.0, at(10, 0))?, 10_f64.log(2.0), "{width}");
        // A base that is not whole, a value with a scale, a negative value and zero.
        assert_eq!(of(2.5, at(8, 0))?, 8_f64.log(2.5), "{width}");
        assert_eq!(of(2.0, at(800, 2))?, 8_f64.log(2.0), "{width}");
        assert!(of(2.0, at(-8, 0))?.is_nan(), "{width}");
        assert_eq!(of(2.0, at(0, 0))?, f64::NEG_INFINITY, "{width}");
    }
    // A 256-bit value past the 128-bit range is read as a double.
    let huge = i256::from_i128(10_i128.pow(30)) * i256::from_i128(10_i128.pow(10));
    let value = ScalarValue::Decimal256(Some(huge), 76, 0);
    let found = float_of(rows(&call(&log, vec![base(10.0), array(vec![value])], 1)?).remove(0));
    assert!((found - 40.0).abs() < 1e-9, "{found}");
    Ok(())
}

#[test]
fn log_without_a_base_is_in_base_ten_and_null_with_a_null() -> Result<()> {
    let log = math::log();
    let found = call(&log, vec![array(vec![ScalarValue::Float32(Some(100.0))])], 1)?;
    assert_eq!(rows(&found), vec![ScalarValue::Float32(Some(100_f32.log(10.0)))]);
    let found = call(&log, vec![array(vec![ScalarValue::Float64(Some(1000.0))])], 1)?;
    assert_eq!(rows(&found), vec![ScalarValue::Float64(Some(1000_f64.log(10.0)))]);
    let null = invoke(&log, vec![scalar(ScalarValue::Null)], 1)?;
    let ColumnarValue::Scalar(null) = null else { panic!("a scalar") };
    assert!(null.is_null());
    assert!(call(&log, vec![array(vec![ScalarValue::Utf8(Some("x".to_string()))])], 1).is_err());
    Ok(())
}

#[test]
fn round_takes_floats_to_their_places() -> Result<()> {
    let round = math::round();
    assert_eq!(round_scalar(ScalarValue::Float32(Some(1.25)), 1)?, ScalarValue::Float32(Some(1.3)));
    assert_eq!(round_scalar(ScalarValue::Float64(Some(2.5)), 0)?, ScalarValue::Float64(Some(3.0)));
    let one_argument = invoke(&round, vec![scalar(ScalarValue::Float64(Some(-2.5)))], 1)?;
    let ColumnarValue::Scalar(one_argument) = one_argument else { panic!("a scalar") };
    assert_eq!(one_argument, ScalarValue::Float64(Some(-3.0)));
    let by_row = call(
        &round,
        vec![
            array(vec![ScalarValue::Float32(Some(1.5)), ScalarValue::Float32(Some(2.25))]),
            array(vec![ScalarValue::Int32(Some(0)), ScalarValue::Int32(Some(1))]),
        ],
        2,
    )?;
    assert_eq!(
        rows(&by_row),
        vec![ScalarValue::Float32(Some(2.0)), ScalarValue::Float32(Some(2.3))]
    );

    // A null value, null places or an argument of no type give a null of the type of the result.
    assert_eq!(round_scalar(ScalarValue::Float64(None), 1)?, ScalarValue::Float64(None));
    let null_places = invoke(
        &round,
        vec![scalar(ScalarValue::Float64(Some(1.5))), scalar(ScalarValue::Int32(None))],
        1,
    )?;
    let ColumnarValue::Scalar(null_places) = null_places else { panic!("a scalar") };
    assert_eq!(null_places, ScalarValue::Float64(None));
    let untyped = invoke(&round, vec![scalar(ScalarValue::Null)], 1)?;
    let ColumnarValue::Scalar(untyped) = untyped else { panic!("a scalar") };
    assert_eq!(untyped, ScalarValue::Float64(None));

    // Places that are not a 32-bit integer by the time of the call are refused.
    assert_error(
        invoke(
            &round,
            vec![scalar(ScalarValue::Float64(Some(1.5))), scalar(ScalarValue::Int64(Some(1)))],
            1,
        ),
        "Unexpected datatype for decimal_places",
    );
    Ok(())
}

#[test]
fn round_reads_literal_places_of_any_integer_type_that_fits() -> Result<()> {
    let round = RoundFunc::new();
    let field = Rc::new(Field::new("v", DataType::Decimal128(10, 3), true));
    let places_field = |value: &ScalarValue| Rc::new(Field::new("p", value.data_type(), false));
    let return_type = |value: ScalarValue| -> Result<DataType> {
        let fields = [Rc::clone(&field), places_field(&value)];
        let field = round.return_field_from_args(ReturnFieldArgs {
            arg_fields: &fields,
            scalar_arguments: &[None, Some(&value)],
        })?;
        Ok(field.data_type().clone())
    };
    for value in [
        ScalarValue::Int8(Some(2)),
        ScalarValue::Int16(Some(2)),
        ScalarValue::UInt8(Some(2)),
        ScalarValue::UInt16(Some(2)),
        ScalarValue::UInt32(Some(2)),
        ScalarValue::UInt64(Some(2)),
        ScalarValue::Int64(Some(2)),
    ] {
        assert_eq!(return_type(value)?, DataType::Decimal128(10, 2));
    }
    assert_error(return_type(ScalarValue::Int64(Some(i64::MAX))), "out of supported i32 range");
    assert_error(return_type(ScalarValue::UInt32(Some(u32::MAX))), "out of supported i32 range");
    assert_error(return_type(ScalarValue::UInt64(Some(u64::MAX))), "out of supported i32 range");
    assert_error(
        return_type(ScalarValue::Utf8(Some("2".to_string()))),
        "Unexpected datatype for decimal_places",
    );
    Ok(())
}

#[test]
fn round_keeps_the_order_of_its_value_only_under_constant_places() -> Result<()> {
    let round = RoundFunc::new();
    let ordered =
        ExprProperties::new_unknown().with_order(SortProperties::Ordered(SortOptions::default()));
    let constant = ExprProperties::new_unknown().with_order(SortProperties::Singleton);
    let unordered = ExprProperties::new_unknown();
    let order = SortProperties::Ordered(SortOptions::default());
    assert_eq!(round.output_ordering(std::slice::from_ref(&ordered))?, order);
    assert_eq!(round.output_ordering(&[ordered.clone(), constant])?, order);
    assert_eq!(round.output_ordering(&[ordered, unordered])?, SortProperties::Unordered);
    Ok(())
}

#[test]
fn round_takes_decimal_scalars_of_every_width_to_their_places() -> Result<()> {
    for (width, max) in WIDTHS {
        let at =
            |value: i128, precision: u8, scale: i8| decimal(width, Some(value), precision, scale);
        // 12.345 to two places is 12.35, and -12.345 is -12.35.
        assert_eq!(round_scalar(at(12_345, 9, 3), 2)?, at(1_235, 9, 2), "{width}");
        assert_eq!(round_scalar(at(-12_345, 9, 3), 2)?, at(-1_235, 9, 2), "{width}");
        // At the largest precision, 99 to tens carries into a digit that still fits.
        assert_eq!(round_scalar(at(99, max, 0), -1)?, at(100, max, 0), "{width}");
        // Positive places leave an integer decimal as it is.
        assert_eq!(round_scalar(at(15, max, 0), 1)?, at(15, max, 0), "{width}");
        // Below the largest precision the type grows by a digit.
        assert_eq!(round_scalar(at(15, 5, 0), -1)?, at(20, 6, 0), "{width}");
        // Rounding beyond every digit gives zero.
        assert_eq!(round_scalar(at(12_345, 5, 2), -4)?, at(0, 5, 0), "{width}");
        assert_eq!(round_scalar(at(12, 2, 2), -1)?, at(0, 2, 0), "{width}");
        // A negative scale rounds further left: 12300 to thousands is 12 thousands.
        assert_eq!(round_scalar(at(123, 5, -2), -3)?, at(12, 5, -3), "{width}");
        assert_eq!(round_scalar(decimal(width, None, 9, 3), 2)?, decimal(width, None, 9, 2));
    }
    for (width, max) in &WIDTHS[..3] {
        let nines = 10_i128.pow(u32::from(*max)) - 1;
        assert_error(round_scalar(decimal(*width, Some(nines), *max, 0), -1), "Decimal overflow");
    }
    Ok(())
}

#[test]
fn round_takes_decimal_columns_of_every_width_to_their_places() -> Result<()> {
    let round = math::round();
    for (width, max) in WIDTHS {
        let at =
            |value: Option<i128>, precision: u8, scale: i8| decimal(width, value, precision, scale);
        // Places in a column keep the scale and add a digit of precision, up to the largest.
        let grown = 10.min(max);
        let by_row = call(
            &round,
            vec![
                array(vec![at(Some(12_345), 9, 3), at(Some(-12_345), 9, 3), at(None, 9, 3)]),
                array(vec![
                    ScalarValue::Int32(Some(2)),
                    ScalarValue::Int32(Some(1)),
                    ScalarValue::Int32(Some(0)),
                ]),
            ],
            3,
        )?;
        assert_eq!(
            rows(&by_row),
            vec![at(Some(12_350), grown, 3), at(Some(-12_300), grown, 3), at(None, grown, 3)],
            "{width}"
        );
        let constant = call(&round, vec![array(vec![at(Some(12_345), 9, 3)]), places(2)], 1)?;
        assert_eq!(rows(&constant), vec![at(Some(1_235), 9, 2)], "{width}");
        let carried = call(&round, vec![array(vec![at(Some(99), max, 0)]), places(-1)], 1)?;
        assert_eq!(rows(&carried), vec![at(Some(100), max, 0)], "{width}");
        // At the largest precision, places in a column keep the type, and positive places keep an integer.
        let widest = call(
            &round,
            vec![array(vec![at(Some(12_345), max, 3)]), array(vec![ScalarValue::Int32(Some(2))])],
            1,
        )?;
        assert_eq!(rows(&widest), vec![at(Some(12_350), max, 3)], "{width}");
        let kept = call(&round, vec![array(vec![at(Some(15), max, 0)]), places(1)], 1)?;
        assert_eq!(rows(&kept), vec![at(Some(15), max, 0)], "{width}");
        // A fraction at the largest precision rounds to tens without growing.
        assert!(round_scalar(at(Some(12_345), max, 2), -1).is_ok(), "{width}");
    }
    for (width, max) in &WIDTHS[..3] {
        let nines = 10_i128.pow(u32::from(*max)) - 1;
        assert_error(
            call(&round, vec![array(vec![decimal(*width, Some(nines), *max, 0)]), places(-1)], 1),
            "Decimal overflow",
        );
    }
    Ok(())
}
