//! The statistics of a table, made of those of its ranges (025 FR-049, 010 FR-029): what the planner chooses the
//! build side and the order of joins with.

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::stats::Precision;
use teseladb_sqlplan::stats::{FieldStatistics, RangeStatistics, table_statistics};

fn schema() -> Schema {
    Schema::new(vec![
        Field::new("_id", DataType::Int64, false),
        Field::new("city", DataType::Utf8, true),
        Field::new("total", DataType::Float64, true),
    ])
}

fn range(documents: u64, city: Option<FieldStatistics>) -> RangeStatistics {
    let mut range = RangeStatistics::new(documents);
    if let Some(city) = city {
        range = range.with_field("city", city);
    }
    range
}

fn city(distinct: u64, nulls: u64, min: &str, max: &str) -> FieldStatistics {
    FieldStatistics {
        distinct: Some(distinct),
        nulls: Some(nulls),
        min: Some(ScalarValue::from(min)),
        max: Some(ScalarValue::from(max)),
    }
}

#[test]
fn the_rows_of_a_table_are_those_of_its_ranges_as_an_estimate() {
    let stats = table_statistics(&schema(), &[range(1_000, None), range(250, None)]);
    assert_eq!(stats.num_rows, Precision::Inexact(1_250));
    assert_eq!(stats.column_statistics.len(), 3, "one for each column, in the order of the schema");
    // A table with no range yet has no rows to count.
    assert_eq!(table_statistics(&schema(), &[]).num_rows, Precision::Inexact(0));
}

#[test]
fn a_field_known_in_every_range_has_its_nulls_bounds_and_distinct_values() {
    let stats = table_statistics(
        &schema(),
        &[
            range(100, Some(city(10, 5, "Bilbao", "Madrid"))),
            range(50, Some(city(20, 1, "Avila", "Lugo"))),
        ],
    );
    let city = &stats.column_statistics[1];
    assert_eq!(city.null_count, Precision::Inexact(6));
    assert_eq!(city.min_value, Precision::Inexact(ScalarValue::from("Avila")));
    assert_eq!(city.max_value, Precision::Inexact(ScalarValue::from("Madrid")));
    // The distinct values of the table are at least those of its largest range and at most their sum.
    assert_eq!(city.distinct_count, Precision::Inexact(20));
}

#[test]
fn a_field_a_range_does_not_know_is_unknown_for_the_table() {
    let stats = table_statistics(
        &schema(),
        &[range(100, Some(city(10, 5, "Bilbao", "Madrid"))), range(50, None)],
    );
    let city = &stats.column_statistics[1];
    assert_eq!(city.null_count, Precision::Absent);
    assert_eq!(city.min_value, Precision::Absent);
    assert_eq!(city.max_value, Precision::Absent);
    assert_eq!(city.distinct_count, Precision::Absent);
    // A column no range has statistics for is unknown too.
    assert_eq!(stats.column_statistics[2].distinct_count, Precision::Absent);
}

#[test]
fn a_figure_one_range_lacks_is_unknown_while_the_others_stay() {
    let partial = FieldStatistics {
        distinct: None,
        nulls: Some(2),
        min: None,
        max: Some(ScalarValue::from("Zamora")),
    };
    let stats = table_statistics(
        &schema(),
        &[range(100, Some(city(10, 5, "Bilbao", "Madrid"))), range(50, Some(partial))],
    );
    let city = &stats.column_statistics[1];
    assert_eq!(city.null_count, Precision::Inexact(7));
    assert_eq!(city.min_value, Precision::Absent, "one range has no least value");
    assert_eq!(city.max_value, Precision::Inexact(ScalarValue::from("Zamora")));
    assert_eq!(city.distinct_count, Precision::Absent);
}

#[test]
fn bounds_that_do_not_compare_give_no_bound() {
    let numbers = FieldStatistics {
        distinct: Some(1),
        nulls: Some(0),
        min: Some(ScalarValue::Int64(Some(1))),
        max: Some(ScalarValue::Int64(Some(9))),
    };
    let stats = table_statistics(
        &schema(),
        &[range(10, Some(city(1, 0, "A", "B"))), range(10, Some(numbers))],
    );
    let city = &stats.column_statistics[1];
    assert_eq!(city.min_value, Precision::Absent);
    assert_eq!(city.max_value, Precision::Absent);
    assert_eq!(city.null_count, Precision::Inexact(0));
}

#[test]
fn one_range_gives_its_own_figures_as_estimates() {
    let stats = table_statistics(&schema(), &[range(7, Some(city(3, 1, "Leon", "Soria")))]);
    let city = &stats.column_statistics[1];
    assert_eq!(stats.num_rows, Precision::Inexact(7));
    assert_eq!(city.distinct_count, Precision::Inexact(3));
    assert_eq!(city.null_count, Precision::Inexact(1));
    assert_eq!(city.min_value, Precision::Inexact(ScalarValue::from("Leon")));
    assert_eq!(city.sum_value, Precision::Absent);
}
