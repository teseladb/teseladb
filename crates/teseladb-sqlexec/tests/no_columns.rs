//! Statements whose operators read or pass on no column, as `count(*)` asks: a scan, a cross join, a semi join and a
//! spill of such rows keep the rows by their count.

mod sql;

use sql::Catalogue;

/// The one value of `sql`, a count.
fn count(catalogue: &Catalogue, sql: &str) -> i64 {
    let rows = catalogue.rows(sql);
    assert_eq!(rows.len(), 1, "{sql}");
    rows[0].parse().unwrap_or_else(|e| panic!("{sql}: {e}"))
}

#[test]
fn a_count_of_a_table_reads_no_column_and_gives_its_rows() {
    let catalogue = Catalogue::operators();
    let all = count(&catalogue, "SELECT count(*) FROM events");
    assert!(all > 0);
    assert_eq!(count(&catalogue, "SELECT count(1) FROM events"), all);
    assert_eq!(count(&catalogue, "SELECT count(*) FROM (SELECT * FROM events) AS e"), all);
}

#[test]
fn a_count_of_a_cross_join_gives_the_product_of_the_rows_of_its_sides() {
    let catalogue = Catalogue::operators();
    let all = count(&catalogue, "SELECT count(*) FROM events");
    let three = "(VALUES (1), (2), (3)) AS v(x)";
    assert_eq!(count(&catalogue, &format!("SELECT count(*) FROM events, {three}")), all * 3);
    assert_eq!(count(&catalogue, &format!("SELECT count(*) FROM {three}, events")), all * 3);
    assert_eq!(
        count(
            &catalogue,
            "SELECT count(*) FROM (VALUES (1), (2)) AS a(x), (VALUES (1), (2), (3)) AS b(y)"
        ),
        6
    );
}

#[test]
fn a_count_of_rows_a_subquery_keeps_gives_the_rows_it_keeps() {
    let catalogue = Catalogue::operators();
    let a = "(VALUES (1), (2), (3), (NULL)) AS a(x)";
    let b = "(VALUES (1), (2), (5)) AS b(y)";
    assert_eq!(
        count(&catalogue, &format!("SELECT count(*) FROM {a} WHERE x IN (SELECT y FROM {b})")),
        2
    );
    assert_eq!(
        count(
            &catalogue,
            &format!("SELECT count(*) FROM {a} WHERE EXISTS (SELECT 1 FROM {b} WHERE y = x)")
        ),
        2
    );
    assert_eq!(
        count(
            &catalogue,
            &format!("SELECT count(*) FROM {a} WHERE NOT EXISTS (SELECT 1 FROM {b} WHERE y = x)")
        ),
        2
    );
}
