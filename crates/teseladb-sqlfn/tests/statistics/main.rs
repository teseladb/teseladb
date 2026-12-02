//! What the aggregates answer from the statistics of their input without reading it, and how they move as rows come
//! in (025 FR-012).

use std::rc::Rc;

use teseladb_columns::datatypes::DataType;
use teseladb_sqlfn::aggregate;
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::{Column, Literal};
use teseladb_sqlplan::common::stats::Precision;
use teseladb_sqlplan::common::{ColumnStatistics, ScalarValue, Statistics};
use teseladb_sqlplan::expr::{AggregateUDF, SetMonotonicity, StatisticsArgs};

/// Statistics of `rows` rows and one column with `column`.
fn statistics(rows: Precision<usize>, column: ColumnStatistics) -> Statistics {
    Statistics {
        num_rows: rows,
        total_byte_size: Precision::Absent,
        column_statistics: vec![column],
    }
}

/// What `function` answers over `exprs` with `statistics`.
fn from_stats(
    function: &AggregateUDF,
    statistics: &Statistics,
    exprs: &[Rc<dyn PhysicalExpr>],
    is_distinct: bool,
    return_type: &DataType,
) -> Option<ScalarValue> {
    function.value_from_stats(&StatisticsArgs { statistics, return_type, is_distinct, exprs })
}

fn column() -> Rc<dyn PhysicalExpr> {
    Rc::new(Column::new("a", 0))
}

#[test]
fn min_and_max_answer_from_exact_bounds_of_a_column_with_rows() {
    let int = DataType::Int64;
    let bounds = ColumnStatistics {
        min_value: Precision::Exact(ScalarValue::Int64(Some(-3))),
        max_value: Precision::Exact(ScalarValue::Int64(Some(9))),
        ..Default::default()
    };
    let (min, max) = (aggregate::min_max::min_udaf(), aggregate::min_max::max_udaf());
    let with_rows = statistics(Precision::Exact(4), bounds.clone());
    let exprs = [column()];
    assert_eq!(
        from_stats(&min, &with_rows, &exprs, false, &int),
        Some(ScalarValue::Int64(Some(-3)))
    );
    assert_eq!(
        from_stats(&max, &with_rows, &exprs, false, &int),
        Some(ScalarValue::Int64(Some(9)))
    );

    // No rows: the extreme of nothing is null.
    let empty = statistics(Precision::Exact(0), bounds.clone());
    assert_eq!(from_stats(&min, &empty, &exprs, false, &int), Some(ScalarValue::Int64(None)));
    assert_eq!(from_stats(&max, &empty, &exprs, false, &int), Some(ScalarValue::Int64(None)));

    // Rows not known exactly, a literal, two arguments, or bounds not exact or null: no answer.
    let inexact = statistics(Precision::Inexact(4), bounds.clone());
    let literal: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(ScalarValue::Int64(Some(1))));
    let loose = statistics(
        Precision::Exact(4),
        ColumnStatistics {
            min_value: Precision::Inexact(ScalarValue::Int64(Some(-3))),
            max_value: Precision::Exact(ScalarValue::Int64(None)),
            ..Default::default()
        },
    );
    for function in [&min, &max] {
        assert_eq!(from_stats(function, &inexact, &exprs, false, &int), None);
        assert_eq!(from_stats(function, &with_rows, &[Rc::clone(&literal)], false, &int), None);
        assert_eq!(from_stats(function, &with_rows, &[column(), column()], false, &int), None);
        assert_eq!(from_stats(function, &loose, &exprs, false, &int), None);
    }
}

#[test]
fn count_answers_from_the_rows_the_nulls_and_the_distinct_values() {
    let int = DataType::Int64;
    let count = aggregate::count::count_udaf();
    let known = statistics(
        Precision::Exact(10),
        ColumnStatistics {
            null_count: Precision::Exact(3),
            distinct_count: Precision::Exact(4),
            ..Default::default()
        },
    );
    let exprs = [column()];
    assert_eq!(from_stats(&count, &known, &exprs, false, &int), Some(ScalarValue::Int64(Some(7))));
    assert_eq!(from_stats(&count, &known, &exprs, true, &int), Some(ScalarValue::Int64(Some(4))));
    // `count(*)` counts a non-null literal once per row, a null literal never.
    let one: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(ScalarValue::Int64(Some(1))));
    let null: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(ScalarValue::Int64(None)));
    assert_eq!(from_stats(&count, &known, &[one], false, &int), Some(ScalarValue::Int64(Some(10))));
    assert_eq!(from_stats(&count, &known, &[null], false, &int), Some(ScalarValue::Int64(Some(0))));

    let unknown = statistics(Precision::Inexact(10), ColumnStatistics::default());
    assert_eq!(from_stats(&count, &unknown, &exprs, false, &int), None);
    assert_eq!(from_stats(&count, &unknown, &exprs, true, &int), None);
    let no_nulls = statistics(Precision::Exact(10), ColumnStatistics::default());
    assert_eq!(from_stats(&count, &no_nulls, &exprs, false, &int), None);
    assert_eq!(from_stats(&count, &known, &[column(), column()], false, &int), None);
    // An expression over the column is neither: its nulls are not in the statistics.
    let computed: Rc<dyn PhysicalExpr> = Rc::new(
        teseladb_sqlfn::physical::expressions::CastExpr::new(column(), DataType::Utf8, None),
    );
    assert_eq!(from_stats(&count, &known, &[computed], false, &int), None);
}

#[test]
fn sum_answers_from_an_exact_sum_of_its_column_or_of_its_widening_cast() {
    use teseladb_sqlfn::physical::expressions::CastExpr;
    let sum = aggregate::sum::sum_udaf();
    let int = DataType::Int64;
    let summed = |value: ScalarValue| {
        statistics(
            Precision::Exact(3),
            ColumnStatistics { sum_value: Precision::Exact(value), ..Default::default() },
        )
    };
    let exact = summed(ScalarValue::Int64(Some(12)));
    let exprs = [column()];
    assert_eq!(from_stats(&sum, &exact, &exprs, false, &int), Some(ScalarValue::Int64(Some(12))));
    // Distinct sums, two arguments, a null sum and expressions other than a cast of a column: no answer.
    assert_eq!(from_stats(&sum, &exact, &exprs, true, &int), None);
    assert_eq!(from_stats(&sum, &exact, &[column(), column()], false, &int), None);
    assert_eq!(from_stats(&sum, &summed(ScalarValue::Int64(None)), &exprs, false, &int), None);
    let literal: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(ScalarValue::Int64(Some(1))));
    assert_eq!(from_stats(&sum, &exact, &[literal], false, &int), None);

    // A cast of the column answers only when the cast, the sum and the statistics share a type.
    let cast =
        |to: DataType| -> Rc<dyn PhysicalExpr> { Rc::new(CastExpr::new(column(), to, None)) };
    assert_eq!(
        from_stats(&sum, &exact, &[cast(DataType::Int64)], false, &int),
        Some(ScalarValue::Int64(Some(12)))
    );
    assert_eq!(from_stats(&sum, &exact, &[cast(DataType::Float64)], false, &int), None);
    let float = DataType::Float64;
    assert_eq!(from_stats(&sum, &exact, &[cast(DataType::Float64)], false, &float), None);
    let of_cast_literal: Rc<dyn PhysicalExpr> = Rc::new(CastExpr::new(
        Rc::new(Literal::new(ScalarValue::Int64(Some(1)))),
        DataType::Int64,
        None,
    ));
    assert_eq!(from_stats(&sum, &exact, &[of_cast_literal], false, &int), None);
}

#[test]
fn counts_and_maxima_only_grow_minima_only_shrink_and_sums_grow_only_without_signs() {
    let count = aggregate::count::count_udaf();
    let max = aggregate::min_max::max_udaf();
    let min = aggregate::min_max::min_udaf();
    let sum = aggregate::sum::sum_udaf();
    assert_eq!(count.inner().set_monotonicity(&DataType::Int64), SetMonotonicity::Increasing);
    assert_eq!(max.inner().set_monotonicity(&DataType::Utf8), SetMonotonicity::Increasing);
    assert_eq!(min.inner().set_monotonicity(&DataType::Utf8), SetMonotonicity::Decreasing);
    for unsigned in [DataType::UInt8, DataType::UInt16, DataType::UInt32, DataType::UInt64] {
        assert_eq!(
            sum.inner().set_monotonicity(&unsigned),
            SetMonotonicity::Increasing,
            "{unsigned}"
        );
    }
    assert_eq!(sum.inner().set_monotonicity(&DataType::Int64), SetMonotonicity::NotMonotonic);
}
