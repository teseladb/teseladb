//! Edges of the window and aggregate functions written in SQL (025 T043, T212): values picked with `IGNORE NULLS`
//! from frames with and without valid rows, empty frames, and aggregates whose other spelling gives the same answer
//! over the rows of the operator tables spread over three ranges.

mod sql;

use sql::Catalogue;

/// Six ordered rows, half of their values null.
const ROWS: &str = "(VALUES (1, 1), (2, NULL), (3, 3), (4, NULL), (5, NULL), (6, 6)) AS t(o, x)";

fn window(call: &str) -> Vec<String> {
    Catalogue::new().rows(&format!("SELECT o, {call} FROM {ROWS} ORDER BY o"))
}

fn column(call: &str) -> Vec<String> {
    window(call)
        .into_iter()
        .map(|row| row.split_once('|').expect("two values").1.to_owned())
        .collect()
}

#[test]
fn values_picked_ignoring_nulls_come_from_the_valid_rows_of_each_frame() {
    assert_eq!(
        column(
            "last_value(x) IGNORE NULLS OVER (ORDER BY o ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)"
        ),
        ["1", "1", "3", "3", "3", "6"]
    );
    assert_eq!(
        column(
            "first_value(x) IGNORE NULLS OVER (ORDER BY o ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)"
        ),
        ["1", "1", "3", "3", "6", "6"]
    );
    assert_eq!(
        column(
            "nth_value(x, 2) IGNORE NULLS OVER (ORDER BY o ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)"
        ),
        ["NULL", "NULL", "3", "3", "3", "3"]
    );
    assert_eq!(
        column("lag(x, 1) IGNORE NULLS OVER (ORDER BY o)"),
        ["NULL", "1", "1", "3", "3", "3"]
    );
    assert_eq!(
        column("lead(x, 1) IGNORE NULLS OVER (ORDER BY o)"),
        ["3", "3", "6", "6", "6", "NULL"]
    );
}

#[test]
fn values_picked_from_frames_that_may_be_empty() {
    assert_eq!(
        column("nth_value(x, 2) OVER (ORDER BY o ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)"),
        ["NULL", "NULL", "3", "NULL", "NULL", "6"]
    );
    assert_eq!(
        column("first_value(x) OVER (ORDER BY o ROWS BETWEEN 2 FOLLOWING AND 3 FOLLOWING)"),
        ["3", "NULL", "NULL", "6", "NULL", "NULL"]
    );
    assert_eq!(
        column(
            "last_value(x) IGNORE NULLS OVER (ORDER BY o ROWS BETWEEN 2 FOLLOWING AND UNBOUNDED FOLLOWING)"
        ),
        ["6", "6", "6", "6", "NULL", "NULL"]
    );
}

/// Asserts that two statements over the operator tables give the same rows.
fn same(left: &str, right: &str) {
    let catalogue = Catalogue::operators();
    assert_eq!(catalogue.rows(left), catalogue.rows(right), "{left} / {right}");
}

#[test]
fn a_percentile_of_zero_or_one_in_descending_order_is_the_greatest_or_least_value() {
    same(
        "SELECT percentile_cont(0.0) WITHIN GROUP (ORDER BY amount DESC), \
         percentile_cont(1.0) WITHIN GROUP (ORDER BY amount DESC) FROM events",
        "SELECT max(amount), min(amount) FROM events",
    );
}

#[test]
fn a_filtered_percentile_of_a_column_of_percentiles_leaves_out_the_filtered_rows() {
    same(
        "SELECT device, percentile_cont(amount, qty * 0 + 0.5) FILTER (WHERE qty > 3) FROM events \
         GROUP BY device ORDER BY device",
        "SELECT device, percentile_cont(amount, qty * 0 + 0.5) FROM events WHERE qty > 3 \
         GROUP BY device ORDER BY device",
    );
}

#[test]
fn first_and_last_values_over_ranges_are_those_of_the_whole_order() {
    same(
        "SELECT first_value(amount ORDER BY ts, _id), last_value(amount ORDER BY ts, _id) FROM events",
        "SELECT (SELECT amount FROM events ORDER BY ts, _id LIMIT 1) AS f, \
         (SELECT amount FROM events ORDER BY ts DESC, _id DESC LIMIT 1) AS l",
    );
    same(
        "SELECT device, first_value(amount ORDER BY ts, _id), last_value(amount ORDER BY ts, _id) \
         FROM events GROUP BY device ORDER BY device",
        "SELECT device, max(CASE WHEN f = 1 THEN amount END), max(CASE WHEN l = 1 THEN amount END) \
         FROM (SELECT device, amount, row_number() OVER (PARTITION BY device ORDER BY ts, _id) AS f, \
         row_number() OVER (PARTITION BY device ORDER BY ts DESC, _id DESC) AS l FROM events) \
         GROUP BY device ORDER BY device",
    );
    same(
        "SELECT nth_value(amount, 2 ORDER BY ts, _id) FROM events",
        "SELECT amount FROM events ORDER BY ts, _id LIMIT 1 OFFSET 1",
    );
}

#[test]
fn a_percentile_of_a_column_of_percentiles_is_that_of_its_value() {
    same(
        "SELECT percentile_cont(amount, qty * 0 + 0.5) FROM events",
        "SELECT percentile_cont(0.5) WITHIN GROUP (ORDER BY amount) FROM events",
    );
    same(
        "SELECT device, approx_distinct(qty) FROM events GROUP BY device ORDER BY device",
        "SELECT device, count(DISTINCT qty) FROM events GROUP BY device ORDER BY device",
    );
}

#[test]
fn moving_regressions_and_percentiles_retract_the_rows_that_leave_the_frame() {
    let rows = "(VALUES (1, 2.0, 5.0), (2, 4.0, 5.0), (3, 7.0, 6.0)) AS t(o, y, x)";
    assert_eq!(
        Catalogue::new().rows(&format!(
            "SELECT regr_slope(y, x) OVER (ORDER BY o ROWS BETWEEN CURRENT ROW AND CURRENT ROW), \
             regr_r2(y, x) OVER (ORDER BY o ROWS BETWEEN 1 PRECEDING AND CURRENT ROW), \
             percentile_cont(y, 0.5) OVER (ORDER BY o ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) \
             FROM {rows} ORDER BY o"
        )),
        ["NULL|NULL|2.0000", "NULL|NULL|3.0000", "NULL|1.0000|5.5000"]
    );
}

#[test]
fn array_agg_ignoring_nulls_of_a_column_without_nulls_keeps_every_value() {
    same(
        "SELECT array_length(array_agg(qty) IGNORE NULLS) FROM events",
        "SELECT count(qty) FROM events",
    );
    assert_eq!(
        Catalogue::operators()
            .rows("SELECT array_agg(qty ORDER BY qty) FILTER (WHERE qty > 100) FROM events"),
        ["NULL"]
    );
}

#[test]
fn bool_and_and_or_keep_their_value_over_batches_without_valid_values() {
    assert_eq!(
        Catalogue::operators().rows(
            "SELECT bool_and(CASE WHEN _id > 1500 THEN qty > 0 END), \
             bool_or(CASE WHEN _id > 1500 THEN qty > 100 END), \
             bool_and(CASE WHEN _id < 10 THEN qty > 0 END) FROM events"
        ),
        ["true|false|true"]
    );
}

#[test]
fn lag_and_lead_ignoring_nulls_from_a_null_first_row() {
    let rows = "(VALUES (1, NULL), (2, 5), (3, NULL), (4, 7)) AS t(o, x)";
    assert_eq!(
        Catalogue::new().rows(&format!(
            "SELECT lag(x) IGNORE NULLS OVER (ORDER BY o), lead(x) IGNORE NULLS OVER (ORDER BY o) \
             FROM {rows} ORDER BY o"
        )),
        ["NULL|5", "NULL|7", "5|7", "5|NULL"]
    );
}

#[test]
fn running_sums_leave_out_filtered_rows_and_give_peers_the_sum_up_to_their_last_peer() {
    // The default frame runs from the start of the partition to the last peer of the row.
    assert_eq!(
        column("sum(x) FILTER (WHERE o <> 3) OVER (ORDER BY o)"),
        ["1", "1", "1", "1", "1", "7"]
    );
    // Ordered by o / 2 the peers are {1}, {2, 3}, {4, 5} and {6}.
    assert_eq!(column("sum(x) OVER (ORDER BY o / 2)"), ["1", "4", "4", "4", "4", "10"]);
    assert_eq!(
        column("count(x) FILTER (WHERE x > 1) OVER (ORDER BY o / 2)"),
        ["0", "1", "1", "1", "1", "2"]
    );
}
