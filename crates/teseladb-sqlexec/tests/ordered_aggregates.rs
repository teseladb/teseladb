//! Aggregates that follow an order of their own or keep distinct values, run as statements (025 FR-012): with and
//! without groups, over input already in their order or not, ignoring nulls or not.

mod sql;

use sql::{Catalogue, sorted};

/// Six rows of a group `g`, a value `v` (with nulls) and an order `o`, in no order of `o`.
const ROWS: &str = "(VALUES (1, 10, 3), (1, NULL, 1), (2, 20, 2), (1, 30, 2), (2, NULL, 4), (2, 40, 1)) \
                    AS t(g, v, o)";

fn rows(sql: &str) -> Vec<String> {
    Catalogue::new().rows(sql)
}

#[test]
fn first_and_last_values_follow_their_order_with_and_without_nulls() {
    // By `o`: v is NULL, 30, 10 in group 1 and 40, 20, NULL in group 2.
    let sql = format!(
        "SELECT g, first_value(v ORDER BY o), last_value(v ORDER BY o), \
         first_value(v ORDER BY o) IGNORE NULLS, last_value(v ORDER BY o) IGNORE NULLS \
         FROM {ROWS} GROUP BY g"
    );
    assert_eq!(sorted(rows(&sql)), ["1|NULL|10|30|10", "2|40|NULL|40|20"]);

    // Without groups, over every row: by `o`, NULL (o 1) and 40 (o 1) come first, 10 (o 3) and NULL (o 4) last.
    let sql = format!(
        "SELECT first_value(v ORDER BY o DESC), last_value(v ORDER BY o DESC), \
         first_value(v ORDER BY o DESC) IGNORE NULLS, last_value(v ORDER BY o DESC) IGNORE NULLS FROM {ROWS}"
    );
    let found = rows(&sql);
    assert_eq!(found.len(), 1);
    let values: Vec<&str> = found[0].split('|').collect();
    assert_eq!(values[0], "NULL");
    assert_eq!(values[2], "10");
    // The two rows with `o` 1 tie: the last value is either of them, and ignoring nulls it is 40.
    assert!(["NULL", "40"].contains(&values[1]), "{found:?}");
    assert_eq!(values[3], "40");
}

#[test]
fn first_and_last_values_over_rows_already_in_their_order() {
    let ordered = format!("(SELECT * FROM {ROWS} ORDER BY o, v) AS s");
    let sql = format!(
        "SELECT first_value(v ORDER BY o, v), last_value(v ORDER BY o, v), \
         first_value(v ORDER BY o, v) IGNORE NULLS, last_value(v ORDER BY o, v) IGNORE NULLS FROM {ordered}"
    );
    // By (o, v) with nulls last: 40, NULL, 20, 30, 10, NULL.
    assert_eq!(rows(&sql), ["40|NULL|40|10"]);
    let sql = format!(
        "SELECT g, first_value(v ORDER BY o, v), last_value(v ORDER BY o, v) IGNORE NULLS FROM {ordered} GROUP BY g"
    );
    assert_eq!(sorted(rows(&sql)), ["1|NULL|10", "2|40|20"]);
}

#[test]
fn array_agg_keeps_its_order_or_its_distinct_values() {
    let sql = format!("SELECT g, array_agg(v ORDER BY o DESC) FROM {ROWS} GROUP BY g");
    // A null inside a list prints as nothing.
    assert_eq!(sorted(rows(&sql)), ["1|[10, 30, ]", "2|[, 20, 40]"]);
    let sql = format!("SELECT array_agg(v ORDER BY o, v) FROM {ROWS}");
    assert_eq!(rows(&sql), ["[40, , 20, 30, 10, ]"]);
    let sql = format!("SELECT array_agg(v ORDER BY o, v) FROM {ROWS} WHERE v IS NOT NULL");
    assert_eq!(rows(&sql), ["[40, 20, 30, 10]"]);

    let repeated = "(VALUES (1, 'a'), (1, 'b'), (1, 'a'), (2, 'c'), (2, 'c')) AS r(g, s)";
    let sql = format!("SELECT g, array_sort(array_agg(DISTINCT s)) FROM {repeated} GROUP BY g");
    assert_eq!(sorted(rows(&sql)), ["1|[a, b]", "2|[c]"]);
    let sql = format!("SELECT array_sort(array_agg(DISTINCT s)) FROM {repeated}");
    assert_eq!(rows(&sql), ["[a, b, c]"]);
    let sql = format!("SELECT array_agg(DISTINCT s ORDER BY s DESC) FROM {repeated}");
    assert_eq!(rows(&sql), ["[c, b, a]"]);
    // A group with no rows left by a filter has no array.
    let sql = format!("SELECT g, array_agg(s) FILTER (WHERE s = 'c') FROM {repeated} GROUP BY g");
    assert_eq!(sorted(rows(&sql)), ["1|NULL", "2|[c, c]"]);
}

#[test]
fn nth_value_and_string_agg_follow_their_order() {
    // The rows come in no order of `o`: the value is the second (or the last) by `o`, not by arrival.
    let sql = format!(
        "SELECT nth_value(v, 1 ORDER BY o), nth_value(o, 2 ORDER BY o) FROM {ROWS} WHERE g = 1"
    );
    assert_eq!(rows(&sql), ["NULL|2"]);
    let sql = format!(
        "SELECT g, nth_value(v, -1 ORDER BY o), nth_value(o, -2 ORDER BY o) FROM {ROWS} GROUP BY g"
    );
    assert_eq!(sorted(rows(&sql)), ["1|10|2", "2|NULL|2"]);
    let sql = format!("SELECT g, nth_value(v, 2 ORDER BY o) FROM {ROWS} GROUP BY g");
    assert_eq!(sorted(rows(&sql)), ["1|30", "2|20"]);
    let words = "(VALUES (1, 'b', 2), (1, 'a', 1), (2, 'c', 1)) AS w(g, s, o)";
    let sql = format!("SELECT g, string_agg(s, ',' ORDER BY o DESC) FROM {words} GROUP BY g");
    assert_eq!(sorted(rows(&sql)), ["1|b,a", "2|c"]);
}

#[test]
fn aggregates_that_need_orders_no_single_order_gives_are_refused_as_the_original_refuses_them() {
    // nth_value needs its order: one ordering of the input must serve every such aggregate, read forwards or
    // backwards. By `o` and by `v` no single ordering serves both, and the original refuses the statement.
    let sql = format!(
        "SELECT g, nth_value(v, 2 ORDER BY o ASC), nth_value(v, 1 ORDER BY v ASC) FROM {ROWS} GROUP BY g"
    );
    let error = Catalogue::new().run_with(&sql, None).map(|_| ()).expect_err("conflicting orders");
    assert_eq!(
        error.to_string(),
        "This feature is not implemented: Conflicting ordering requirements in aggregate functions is not supported"
    );
}

#[test]
fn aggregates_whose_orders_are_one_ordering_read_forwards_or_backwards_run() {
    // `o ASC` and `o DESC` are one ordering read both ways, and an order of a group key is no order inside its group.
    let sql = format!(
        "SELECT g, nth_value(v, 2 ORDER BY o ASC), nth_value(o, 1 ORDER BY o DESC), \
         nth_value(v, 1 ORDER BY g, o) FROM {ROWS} GROUP BY g"
    );
    assert_eq!(sorted(rows(&sql)), ["1|30|3|NULL", "2|20|4|40"]);
    // An aggregate that only runs faster in order (array_agg) does not conflict with one that needs its order.
    let sql = format!(
        "SELECT g, array_agg(v ORDER BY v DESC), nth_value(o, 1 ORDER BY o) FROM {ROWS} GROUP BY g"
    );
    assert_eq!(sorted(rows(&sql)), ["1|[, 30, 10]|1", "2|[, 40, 20]|1"]);
}
