//! Statistics and their precision (025 T043, T212), as the original answers them: the bounds of exact and inexact
//! values, arithmetic between estimates, limits that keep or drop every row, and the text of the statistics.

use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::common::stats::{ColumnStatistics, Precision, Statistics};

fn int(value: i64) -> ScalarValue {
    ScalarValue::Int64(Some(value))
}

#[test]
fn bounds_of_exact_and_inexact_values_keep_the_greater_or_the_lesser() {
    use Precision::{Exact, Inexact};
    assert_eq!(Exact(1_usize).max(&Exact(2)), Exact(2));
    assert_eq!(Exact(1_usize).min(&Exact(2)), Exact(1));
    assert_eq!(Inexact(1_usize).max(&Inexact(3)), Inexact(3));
    assert_eq!(Inexact(5_usize).sub(&Inexact(2)), Inexact(3));
    assert_eq!(Inexact(5_usize).multiply(&Inexact(2)), Inexact(10));
    assert_eq!(Inexact(int(5)).add(&Inexact(int(2))), Inexact(int(7)));
    assert_eq!(Inexact(int(5)).sub(&Inexact(int(2))), Inexact(int(3)));
    assert_eq!(Inexact(int(5)).multiply(&Inexact(int(2))), Inexact(int(10)));
    assert_eq!(
        Precision::<ScalarValue>::Absent
            .cast_to(&teseladb_columns::datatypes::DataType::Int32)
            .unwrap(),
        Precision::Absent
    );
}

#[test]
fn sums_are_widened_inexact_or_absent_as_they_come() {
    let inexact = ColumnStatistics::new_unknown()
        .with_sum_value(Precision::Inexact(ScalarValue::Int32(Some(5))));
    assert_eq!(inexact.sum_value, Precision::Inexact(int(5)));
    let absent = ColumnStatistics::new_unknown().with_sum_value(Precision::Absent);
    assert_eq!(absent.sum_value, Precision::Absent);
    let range = ColumnStatistics::new_unknown()
        .with_min_value(Precision::Exact(int(1)))
        .with_max_value(Precision::Exact(int(2)));
    assert!(!range.is_singleton());
}

fn one_column(rows: Precision<usize>) -> Statistics {
    Statistics::default().with_num_rows(rows).add_column_statistics(
        ColumnStatistics::new_unknown()
            .with_sum_value(Precision::Exact(int(5)))
            .with_distinct_count(Precision::Exact(3))
            .with_byte_size(Precision::Exact(10)),
    )
}

#[test]
fn a_limit_past_the_rows_keeps_them_and_skipping_all_of_none_gives_none() {
    let whole = one_column(Precision::Exact(5));
    assert_eq!(whole.clone().with_fetch(Some(10), 0, 1).unwrap(), whole);
    let empty = one_column(Precision::Exact(0)).with_fetch(None, 1, 1).unwrap();
    assert_eq!(empty.num_rows, Precision::Exact(0));
    assert_eq!(empty.column_statistics[0].byte_size, Precision::Inexact(0));
    let unknown = one_column(Precision::Absent).with_fetch(None, 1, 1).unwrap();
    assert_eq!(unknown.num_rows, Precision::Absent);
    assert_eq!(unknown.column_statistics[0].distinct_count, Precision::Inexact(3));
}

#[test]
fn statistics_print_only_the_values_they_know() {
    let text = one_column(Precision::Exact(4)).to_string();
    assert!(text.contains(" Sum=") && text.contains(" Distinct=") && text.contains(" ScanBytes="));
    assert!(!text.contains("Min=") && !text.contains("Max=") && !text.contains("Null="), "{text}");
}
