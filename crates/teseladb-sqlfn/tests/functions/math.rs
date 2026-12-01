//! `round` and the other functions of numbers.

use std::rc::Rc;

use teseladb_columns::buffer::i256;
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sqlfn::scalar::math;
use teseladb_sqlfn::scalar::math::round::RoundFunc;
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
