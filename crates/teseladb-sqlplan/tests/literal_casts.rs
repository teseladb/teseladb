//! Literals moved across a cast (025 T043, T212), as the original moves them: decimals widen or narrow by their
//! scale only when no digit is lost, a dictionary literal unwraps only to its own value type, and a timestamp
//! literal moves to the source unit only when it is in the target's unit and zone.

use teseladb_columns::datatypes::{DataType, TimeUnit};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::Operator;
use teseladb_sqlplan::expr_common::casts::{
    CastPredicatePreimage, cast_predicate_preimage, exact_preimage_cast, try_cast_literal_to_type,
};

#[test]
fn a_decimal_literal_widens_its_scale_and_narrows_only_without_losing_digits() {
    assert_eq!(
        try_cast_literal_to_type(
            &ScalarValue::Decimal32(Some(123), 5, 2),
            &DataType::Decimal32(7, 3)
        ),
        Some(ScalarValue::Decimal32(Some(1230), 7, 3))
    );
    assert_eq!(
        try_cast_literal_to_type(
            &ScalarValue::Decimal64(Some(123), 5, 2),
            &DataType::Decimal64(9, 4)
        ),
        Some(ScalarValue::Decimal64(Some(12300), 9, 4))
    );
    assert_eq!(
        try_cast_literal_to_type(&ScalarValue::Decimal32(Some(12345), 7, 3), &DataType::Int32),
        None
    );
    assert_eq!(
        try_cast_literal_to_type(&ScalarValue::Decimal32(Some(12000), 7, 3), &DataType::Int32),
        Some(ScalarValue::Int32(Some(12)))
    );
}

#[test]
fn a_dictionary_literal_unwraps_only_to_its_own_value_type() {
    let dict =
        ScalarValue::Dictionary(Box::new(DataType::Int8), Box::new(ScalarValue::Int32(Some(4))));
    assert_eq!(
        try_cast_literal_to_type(&dict, &DataType::Int32),
        Some(ScalarValue::Int32(Some(4)))
    );
    assert_eq!(try_cast_literal_to_type(&dict, &DataType::Utf8), None);
}

#[test]
fn only_a_decimal_or_an_integer_source_moves_into_a_decimal_target() {
    let literal = ScalarValue::Decimal128(Some(100), 10, 2);
    assert_eq!(exact_preimage_cast(&DataType::Utf8, &DataType::Decimal128(10, 2), &literal), None);
    assert_eq!(
        exact_preimage_cast(&DataType::Int32, &DataType::Decimal128(10, 2), &literal),
        Some(ScalarValue::Int32(Some(1)))
    );
}

#[test]
fn a_timestamp_literal_moves_only_from_the_unit_and_zone_of_the_target() {
    let seconds = DataType::Timestamp(TimeUnit::Second, None);
    let millis = DataType::Timestamp(TimeUnit::Millisecond, None);
    let preimage = |literal: ScalarValue| {
        cast_predicate_preimage(&seconds, &millis, Operator::Eq, &literal).expect("no error")
    };
    assert_eq!(
        preimage(ScalarValue::TimestampMillisecond(Some(2000), None)),
        Some(CastPredicatePreimage::Exact(ScalarValue::TimestampSecond(Some(2), None)))
    );
    assert_eq!(preimage(ScalarValue::TimestampSecond(Some(2), None)), None);
    assert_eq!(preimage(ScalarValue::TimestampMillisecond(Some(2000), Some("UTC".into()))), None);
    assert_eq!(preimage(ScalarValue::Int64(Some(2000))), None);
    assert_eq!(
        exact_preimage_cast(
            &seconds,
            &millis,
            &ScalarValue::TimestampMillisecond(Some(2500), None)
        ),
        None
    );
}
