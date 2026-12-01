//! The types of a binary expression for every operator over a wide set of types (025 T043, T212): the coercion
//! never panics, an arithmetic result is the type the kernels give for the coerced inputs, a comparison gives a
//! boolean, the operators the engine lacks are refused by name, and the special rules (dates, times with
//! intervals, mixed zones, nulls) give what the original gives.

use std::rc::Rc;

use teseladb_columns::array::new_empty_array;
use teseladb_columns::compute::kernels::numeric::{
    add_wrapping, div, mul_wrapping, rem, sub_wrapping,
};
use teseladb_columns::datatypes::{DataType, Field, IntervalUnit, TimeUnit};
use teseladb_sqlplan::expr::Operator;
use teseladb_sqlplan::expr_common::type_coercion::binary::BinaryTypeCoercer;

const OPERATORS: [Operator; 43] = [
    Operator::Eq,
    Operator::NotEq,
    Operator::Lt,
    Operator::LtEq,
    Operator::Gt,
    Operator::GtEq,
    Operator::Plus,
    Operator::Minus,
    Operator::Multiply,
    Operator::Divide,
    Operator::Modulo,
    Operator::And,
    Operator::Or,
    Operator::IsDistinctFrom,
    Operator::IsNotDistinctFrom,
    Operator::RegexMatch,
    Operator::RegexIMatch,
    Operator::RegexNotMatch,
    Operator::RegexNotIMatch,
    Operator::LikeMatch,
    Operator::ILikeMatch,
    Operator::NotLikeMatch,
    Operator::NotILikeMatch,
    Operator::BitwiseAnd,
    Operator::BitwiseOr,
    Operator::BitwiseXor,
    Operator::BitwiseShiftRight,
    Operator::BitwiseShiftLeft,
    Operator::StringConcat,
    Operator::AtArrow,
    Operator::ArrowAt,
    Operator::Arrow,
    Operator::LongArrow,
    Operator::HashArrow,
    Operator::HashLongArrow,
    Operator::AtAt,
    Operator::IntegerDivide,
    Operator::HashMinus,
    Operator::AtQuestion,
    Operator::Question,
    Operator::QuestionAnd,
    Operator::QuestionPipe,
    Operator::Colon,
];

fn types() -> Vec<DataType> {
    vec![
        DataType::Null,
        DataType::Boolean,
        DataType::Int8,
        DataType::Int32,
        DataType::Int64,
        DataType::UInt16,
        DataType::UInt64,
        DataType::Float32,
        DataType::Float64,
        DataType::Decimal32(9, 2),
        DataType::Decimal128(20, 4),
        DataType::Decimal256(50, 2),
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Binary,
        DataType::Date32,
        DataType::Date64,
        DataType::Time32(TimeUnit::Second),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Timestamp(TimeUnit::Second, None),
        DataType::Timestamp(TimeUnit::Nanosecond, Some("+02:00".into())),
        DataType::Duration(TimeUnit::Millisecond),
        DataType::Interval(IntervalUnit::MonthDayNano),
        DataType::Interval(IntervalUnit::YearMonth),
        DataType::List(Rc::new(Field::new_list_field(DataType::Int32, true))),
        DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8)),
    ]
}

fn kernel(op: Operator, lhs: &DataType, rhs: &DataType) -> Option<DataType> {
    let (l, r) = (new_empty_array(lhs), new_empty_array(rhs));
    let result = match op {
        Operator::Plus => add_wrapping(&l, &r),
        Operator::Minus => sub_wrapping(&l, &r),
        Operator::Multiply => mul_wrapping(&l, &r),
        Operator::Divide => div(&l, &r),
        Operator::Modulo => rem(&l, &r),
        _ => return None,
    };
    result.ok().map(|a| a.data_type().clone())
}

#[test]
fn every_operator_over_every_pair_of_types_is_typed_or_refused() {
    let all = types();
    let mut typed = 0;
    for op in OPERATORS {
        for lhs in &all {
            for rhs in &all {
                for zone in [None, Some("+01:00")] {
                    let coercer =
                        BinaryTypeCoercer::new(lhs, &op, rhs).with_session_time_zone(zone);
                    let (Ok(ret), Ok((l, r))) =
                        (coercer.get_result_type(), coercer.get_input_types())
                    else {
                        continue;
                    };
                    typed += 1;
                    // Comparisons, distinctness, regular expressions and LIKE are conditions.
                    if op.supports_propagation() {
                        assert_eq!(ret, DataType::Boolean, "{lhs} {op} {rhs}");
                    }
                    // Over equal inputs, the result is the kernels' (decimals widen at run time and dates
                    // subtract to days by their own rule).
                    if l == r
                        && !l.is_decimal()
                        && !matches!(
                            (&l, &r),
                            (DataType::Date32, DataType::Date32)
                                | (DataType::Date64, DataType::Date64)
                        )
                        && let Some(from_kernel) = kernel(op, &l, &r)
                    {
                        assert_eq!(ret, from_kernel, "{lhs} {op} {rhs} as {l}");
                    }
                }
            }
        }
    }
    assert!(typed > 1000, "{typed} expressions typed");
}

fn result(lhs: &DataType, op: Operator, rhs: &DataType) -> Result<DataType, String> {
    BinaryTypeCoercer::new(lhs, &op, rhs).get_result_type().map_err(|e| e.to_string())
}

#[test]
fn the_special_rules_give_what_the_original_gives() {
    let time = DataType::Time64(TimeUnit::Microsecond);
    let interval = DataType::Interval(IntervalUnit::DayTime);
    assert_eq!(result(&time, Operator::Plus, &interval), Ok(time.clone()));
    assert_eq!(result(&interval, Operator::Plus, &time), Ok(time.clone()));
    assert_eq!(result(&time, Operator::Minus, &interval), Ok(time.clone()));
    assert_eq!(result(&DataType::Date32, Operator::Minus, &DataType::Date32), Ok(DataType::Int64));
    assert_eq!(result(&DataType::Null, Operator::Plus, &DataType::Null), Ok(DataType::Int64));
    assert_eq!(result(&DataType::Null, Operator::Multiply, &DataType::Int16), Ok(DataType::Int16));
    assert_eq!(result(&DataType::Int8, Operator::Colon, &DataType::Utf8), Ok(DataType::Int8));
    for op in
        [Operator::IntegerDivide, Operator::Arrow, Operator::HashMinus, Operator::QuestionPipe]
    {
        let error = result(&DataType::Int32, op, &DataType::Int32).expect_err("not supported");
        assert!(error.contains(&format!("Operator {op} is not yet supported")), "{error}");
    }
    let and = result(&DataType::Int32, Operator::And, &DataType::Boolean).expect_err("not logical");
    assert!(
        and.contains("Cannot infer common argument type for logical boolean operation"),
        "{and}"
    );
    let concat =
        result(&DataType::Boolean, Operator::StringConcat, &DataType::Date32).expect_err("no text");
    assert!(
        concat.contains("Cannot infer common string type for string concat operation"),
        "{concat}"
    );
    let shift = result(&DataType::Float64, Operator::BitwiseShiftLeft, &DataType::Utf8)
        .expect_err("no bits");
    assert!(shift.contains("Cannot infer common type for bitwise operation"), "{shift}");
    let regex =
        result(&DataType::Int32, Operator::RegexMatch, &DataType::Boolean).expect_err("no text");
    assert!(regex.contains("Cannot infer common argument type for regex operation"), "{regex}");
    let at_at = result(&DataType::Int32, Operator::AtAt, &DataType::Int32).expect_err("no text");
    assert!(at_at.contains("Cannot infer common argument type for AtAt operation"), "{at_at}");

    // A naive and an aware timestamp subtract in the session zone, at the finer unit.
    let naive = DataType::Timestamp(TimeUnit::Second, None);
    let aware = DataType::Timestamp(TimeUnit::Millisecond, Some("+02:00".into()));
    let coercer = BinaryTypeCoercer::new(&naive, &Operator::Minus, &aware)
        .with_session_time_zone(Some("+01:00"));
    let (l, r) = coercer.get_input_types().expect("typed");
    assert_eq!(l, DataType::Timestamp(TimeUnit::Millisecond, Some("+01:00".into())));
    assert_eq!(l, r);
    assert_eq!(
        coercer.get_result_type().expect("typed"),
        DataType::Duration(TimeUnit::Millisecond)
    );
}
