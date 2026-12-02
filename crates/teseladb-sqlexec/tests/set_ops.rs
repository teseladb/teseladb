//! Set operations, DISTINCT, subqueries, CTE without recursion, GROUPING SETS, ROLLUP, CUBE and UNNEST (025 FR-054),
//! each against an oracle that computes its rows one by one, with nulls compared as SQL compares them.

mod sql;

use std::collections::{BTreeMap, BTreeSet};

use sql::{Catalogue, sorted, tables, text_rows};

#[test]
fn union_intersect_and_except_compare_nulls_as_equal() {
    let catalogue = Catalogue::operators();
    let a = "SELECT x FROM (VALUES (1), (1), (2), (NULL), (NULL)) AS a(x)";
    let b = "SELECT y FROM (VALUES (1), (3), (NULL)) AS b(y)";
    assert_eq!(sorted(catalogue.rows(&format!("{a} UNION {b}"))), vec!["1", "2", "3", "NULL"]);
    assert_eq!(
        catalogue.rows(&format!("SELECT count(*) FROM ({a} UNION ALL {b}) AS u")),
        vec!["8"]
    );
    assert_eq!(sorted(catalogue.rows(&format!("{a} INTERSECT {b}"))), vec!["1", "NULL"]);
    assert_eq!(catalogue.rows(&format!("{a} EXCEPT {b}")), vec!["2"]);
}

#[test]
fn positive_and_negative_zero_are_one_value_for_distinct_grouping_set_operations_and_joins() {
    let catalogue = Catalogue::operators();
    let zeros = "SELECT 0.0 AS a UNION ALL SELECT -0.0 UNION ALL SELECT 0.0";
    assert_eq!(
        catalogue.rows(&format!("SELECT count(*) FROM (SELECT DISTINCT a FROM ({zeros})) AS d")),
        vec!["1"]
    );
    assert_eq!(catalogue.rows(&format!("SELECT COUNT(DISTINCT a) FROM ({zeros}) AS z")), vec!["1"]);
    assert_eq!(
        catalogue.rows(&format!("SELECT 1.0 / a > 0, count(*) FROM ({zeros}) AS z GROUP BY a")),
        vec!["true|3"]
    );
    assert_eq!(
        catalogue.rows("SELECT count(*) FROM (SELECT 0.0 AS a UNION SELECT -0.0) AS u"),
        vec!["1"]
    );
    assert_eq!(
        catalogue.rows("SELECT count(*) FROM (SELECT 0.0 AS a INTERSECT SELECT -0.0) AS i"),
        vec!["1"]
    );
    assert_eq!(
        catalogue.rows("SELECT count(*) FROM (SELECT 0.0 AS a EXCEPT SELECT -0.0) AS e"),
        vec!["0"]
    );
    let join =
        "SELECT count(*) FROM (SELECT 0.0 AS a) t1 JOIN (SELECT -0.0 AS b) t2 ON t1.a = t2.b";
    assert_eq!(catalogue.rows(join), vec!["1"]);
}

#[test]
fn an_aggregate_filter_selects_its_rows_before_its_arguments_are_evaluated() {
    let catalogue = Catalogue::operators();
    let rows = "SELECT * FROM (VALUES (1, 0), (2, 2), (3, 0), (4, 5)) AS t(g, v)";
    let grouped = format!(
        "SELECT g, SUM(10 / v) FILTER (WHERE v <> 0), COUNT(*) FILTER (WHERE v <> 0) FROM ({rows}) AS r \
         GROUP BY g ORDER BY g"
    );
    assert_eq!(catalogue.rows(&grouped), vec!["1|NULL|0", "2|5|1", "3|NULL|0", "4|2|1"]);
    let single = format!("SELECT SUM(10 / v) FILTER (WHERE v <> 0) FROM ({rows}) AS r");
    assert_eq!(catalogue.rows(&single), vec!["7"]);
}

#[test]
fn an_aggregation_without_groups_checks_its_percentile_batch_by_batch_as_the_original() {
    let catalogue = Catalogue::operators();
    let error = |sql: &str| catalogue.run_with(sql, None).expect_err("an error").to_string();
    let differing = "SELECT percentile_cont(x, m) FROM (VALUES (10, 0.1), (20, 0.5), (30, 0.9), (40, 0.5)) AS t(x, m)";
    assert!(
        error(differing).contains("found differing values 0.1 and 0.9"),
        "{}",
        error(differing)
    );
    let nan = "SELECT percentile_cont(x, m) FROM (VALUES (10, 'NaN'::FLOAT), (20, 'NaN'::FLOAT)) AS t(x, m)";
    assert!(
        error(nan).contains(
            "Execution error: Percentile value must be between 0.0 and 1.0 inclusive, NaN"
        ),
        "{}",
        error(nan)
    );
    // The aggregates of one group still give their values, with a FILTER too.
    let sums =
        "SELECT sum(x), count(*) FILTER (WHERE x > 15), avg(x) FROM (VALUES (10), (20)) AS t(x)";
    assert_eq!(catalogue.rows(sums), vec!["30|1|15.0000"]);
}

#[test]
fn distinct_ctes_and_subqueries_in_from_give_the_rows_of_the_oracle() {
    let catalogue = Catalogue::operators();
    let countries: BTreeSet<&str> = tables::users().iter().map(|u| u.country).collect();
    let mut expected: Vec<String> = countries.iter().map(|c| (*c).to_owned()).collect();
    expected.sort();
    assert_eq!(sorted(catalogue.rows("SELECT DISTINCT country FROM users")), expected);
    let sql = "WITH big AS (SELECT _id, score FROM users WHERE score > 500) SELECT count(*) FROM big AS a JOIN big AS b ON a._id = b._id";
    let big = tables::users().iter().filter(|u| u.score > 500.0).count();
    assert_eq!(catalogue.rows(sql), vec![big.to_string()]);
}

fn amounts_by(
    key: impl Fn(&tables::Event) -> (Option<&'static str>, Option<&'static str>),
) -> BTreeMap<(Option<&'static str>, Option<&'static str>), i64> {
    let mut groups = BTreeMap::new();
    for e in tables::events() {
        *groups.entry(key(&e)).or_insert(0) += e.qty;
    }
    groups
}

fn render(groups: &BTreeMap<(Option<&str>, Option<&str>), i64>) -> Vec<String> {
    let text = |v: &Option<&str>| v.map_or("NULL".to_owned(), str::to_owned);
    sorted(groups.iter().map(|((a, b), sum)| format!("{}|{}|{sum}", text(a), text(b))).collect())
}

#[test]
fn grouping_sets_rollup_and_cube_give_one_row_per_group_of_each_set() {
    let catalogue = Catalogue::operators();
    let both = amounts_by(|e| (Some(e.country), Some(e.device)));
    let by_country = amounts_by(|e| (Some(e.country), None));
    let by_device = amounts_by(|e| (None, Some(e.device)));
    let all = amounts_by(|_| (None, None));
    let union = |parts: &[&BTreeMap<(Option<&'static str>, Option<&'static str>), i64>]| {
        let mut out = Vec::new();
        for part in parts {
            out.extend(render(part));
        }
        sorted(out)
    };
    let sets =
        "SELECT country, device, sum(qty) FROM events GROUP BY GROUPING SETS ((country), (device))";
    assert_eq!(sorted(catalogue.rows(sets)), union(&[&by_country, &by_device]));
    let rollup = "SELECT country, device, sum(qty) FROM events GROUP BY ROLLUP (country, device)";
    assert_eq!(sorted(catalogue.rows(rollup)), union(&[&both, &by_country, &all]));
    let cube = "SELECT country, device, sum(qty) FROM events GROUP BY CUBE (country, device)";
    assert_eq!(sorted(catalogue.rows(cube)), union(&[&both, &by_country, &by_device, &all]));
    let (expected, _) = catalogue.run_with(cube, None).expect("a run");
    for units in [1u64, 7] {
        let (out, stats) = catalogue.run_with(cube, Some(units)).expect("a run");
        assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)));
        assert_eq!(stats.over_budget, 0, "{units}: {stats:?}");
    }
}

#[test]
fn a_grouping_set_written_twice_gives_its_groups_twice() {
    let catalogue = Catalogue::operators();
    let by_country = amounts_by(|e| (Some(e.country), None));
    let mut expected = render(&by_country);
    expected.extend(render(&by_country));
    let sql = "SELECT country, NULL AS device, sum(qty) FROM events GROUP BY GROUPING SETS ((country), (country))";
    assert_eq!(sorted(catalogue.rows(sql)), sorted(expected));
}

#[test]
fn a_scalar_subquery_of_two_rows_fails_with_the_words_of_the_original() {
    let catalogue = Catalogue::operators();
    let error = catalogue
        .run_with("SELECT (SELECT x FROM (VALUES (1), (2)) AS t(x))", None)
        .expect_err("two rows");
    assert_eq!(error.to_string(), "Execution error: Scalar subquery returned more than one row");
}

#[test]
fn a_limit_or_an_offset_that_is_no_constant_is_refused_with_the_words_of_the_original() {
    let catalogue = Catalogue::operators();
    let limit = catalogue
        .run_with("SELECT * FROM (VALUES (1), (2)) AS t(x) LIMIT (SELECT 1)", None)
        .expect_err("a subquery as LIMIT");
    assert!(
        limit
            .to_string()
            .starts_with("This feature is not implemented: Unsupported LIMIT expression"),
        "{limit}"
    );
    let offset = catalogue
        .run_with("SELECT * FROM (VALUES (1), (2)) AS t(x) OFFSET (SELECT 1)", None)
        .expect_err("a subquery as OFFSET");
    assert!(
        offset
            .to_string()
            .starts_with("This feature is not implemented: Unsupported OFFSET expression"),
        "{offset}"
    );
}

#[test]
fn unnest_of_unnest_takes_apart_lists_of_lists_level_by_level() {
    let catalogue = Catalogue::operators();
    assert_eq!(catalogue.rows("SELECT unnest(unnest([[1, 2], [3]]))"), vec!["1", "2", "3"]);
    let sql = "SELECT k, unnest(unnest(l)) FROM (VALUES (1, [[1, 2], [3]]), (2, [[4], NULL, []])) AS t(k, l)";
    assert_eq!(catalogue.rows(sql), vec!["1|1", "1|2", "1|3", "2|4"]);
    let three = "SELECT unnest(unnest(unnest([[[1, 2], [3]], [[4]]])))";
    assert_eq!(catalogue.rows(three), vec!["1", "2", "3", "4"]);
    // The same column at two depths: the deeper one starts first and the shallower is repeated until its level.
    let both =
        "SELECT unnest(unnest(l)) AS a, unnest(l) AS b FROM (VALUES ([[1, 2], [3]])) AS t(l)";
    assert_eq!(catalogue.rows(both), vec!["1|[1, 2]", "2|[3]", "3|[1, 2]", "NULL|[3]"]);
    // A struct beside a list of lists is taken apart after the last level, in its place among the columns.
    let with_struct = "SELECT k, unnest(named_struct('a', k * 10, 'b', 'x')), unnest(unnest(l)) FROM (VALUES (1, [[1, 2], [3]]), (2, [[4]])) AS t(k, l)";
    assert_eq!(catalogue.rows(with_struct), vec!["1|10|x|1", "1|10|x|2", "1|10|x|3", "2|20|x|4"]);
    let (expected, _) = catalogue.run_with(sql, None).expect("a run");
    for units in [1u64, 7] {
        let (out, stats) = catalogue.run_with(sql, Some(units)).expect("a run");
        assert_eq!(text_rows(&out), text_rows(&expected));
        assert_eq!(stats.over_budget, 0, "{units}: {stats:?}");
    }
}

#[test]
fn unnest_gives_a_row_per_element_and_keeps_the_other_columns() {
    let catalogue = Catalogue::operators();
    assert_eq!(catalogue.rows("SELECT unnest([1, 2, 3])"), vec!["1", "2", "3"]);
    let sql = "SELECT k, unnest(l) FROM (VALUES (1, [10, 20]), (2, []), (3, [30])) AS t(k, l)";
    assert_eq!(catalogue.rows(sql), vec!["1|10", "1|20", "3|30"]);
    let lists = "SELECT k, unnest(a), unnest(b) FROM (VALUES (1, [1, 2], [7]), (2, NULL, [8, 9])) AS t(k, a, b)";
    assert_eq!(catalogue.rows(lists), vec!["1|1|7", "1|2|NULL", "2|NULL|8", "2|NULL|9"]);
    let fields = "SELECT unnest(named_struct('a', 1, 'b', 'x'))";
    assert_eq!(catalogue.rows(fields), vec!["1|x"]);
    let lists = "SELECT count(*), sum(v) FROM (SELECT unnest(make_array(_id, _id + 1)) AS v FROM users) AS u";
    let users = tables::users();
    let sum: i64 = users.iter().map(|u| 2 * u.id + 1).sum();
    assert_eq!(catalogue.rows(lists), vec![format!("{}|{sum}", 2 * users.len())]);
    let (expected, _) = catalogue.run_with(lists, None).expect("a run");
    for units in [1u64, 7] {
        let (out, stats) = catalogue.run_with(lists, Some(units)).expect("a run");
        assert_eq!(text_rows(&out), text_rows(&expected));
        assert_eq!(stats.over_budget, 0, "{units}: {stats:?}");
    }
}
