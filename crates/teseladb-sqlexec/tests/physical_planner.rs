//! The physical planner (025 FR-027, FR-043): each node of the optimized logical plan of the operator queries of the
//! corpus becomes its operator with its physical expressions, the plan runs on one shard and gives what an oracle
//! computes row by row, the stages are cut from the physical plan, and a node without an operator gives its error.

mod sql;

use std::collections::{BTreeMap, BTreeSet};

use sql::tables::{self, Event};
use sql::{Catalogue, sorted, text, text_rows};
use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan, TOP_K_MAX_ROWS};
use teseladb_sqlexec::stage::{Cluster, ExchangeKind, StageKind, cut, explain};
use teseladb_sqlplan::common::ScalarValue;

/// The operator queries of the corpus (`teseladb-compat/sql/reference/queries/operators/`); the full sort reads the
/// last row of this scale instead of the 10,000,000th.
const SCAN_FILTER: &str = "SELECT count(*) FROM events WHERE amount > 990 AND country = 'ES'";
const PROJECTION: &str =
    "SELECT sum(amount * qty), sum(amount + 1), max(length(device)) FROM events";
const AGGREGATE_FEW_GROUPS: &str =
    "SELECT country, count(*), sum(amount), avg(qty) FROM events GROUP BY country";
const AGGREGATE_MANY_GROUPS: &str = "SELECT count(*), sum(s) FROM (SELECT user_id, sum(amount) AS s FROM events GROUP BY user_id) AS g";
const CORRELATED_SUBQUERY: &str = "SELECT count(*) FROM users AS u WHERE u.score > (SELECT avg(e.amount) FROM events AS e WHERE e.user_id = u._id)";
const DISTINCT: &str = "SELECT count(*) FROM (SELECT DISTINCT user_id, device FROM events) AS d";
const FULL_SORT: &str =
    "SELECT amount, ts FROM events ORDER BY amount, ts, _id LIMIT 1 OFFSET 2999";
const HASH_JOIN_LARGE_LARGE: &str =
    "SELECT count(*), sum(s.pages) FROM events AS e JOIN sessions AS s ON e.session_id = s._id";
const HASH_JOIN_SMALL_LARGE: &str = "SELECT u.segment, count(*), sum(e.amount) FROM events AS e JOIN users AS u ON e.user_id = u._id GROUP BY u.segment";
const JOIN_WITHOUT_EQUALITY: &str = "SELECT g.name, count(*) FROM users AS u JOIN segments AS g ON u.score >= g.lo AND u.score < g.hi GROUP BY g.name";
const TOP_K: &str = "SELECT _id, amount FROM events ORDER BY amount DESC, _id LIMIT 100";
const UNION: &str = "SELECT count(*) FROM (SELECT user_id FROM events WHERE country = 'ES' UNION SELECT _id FROM users WHERE segment = 'a') AS u";
const WINDOW: &str = "SELECT sum(r) FROM (SELECT rank() OVER (PARTITION BY country ORDER BY amount DESC, _id) AS r FROM events) AS w";

/// The names of the operators of a plan, from its root down, depth first.
fn operators(plan: &PhysicalPlan) -> Vec<&'static str> {
    let mut out = vec![plan.op.name()];
    for input in &plan.inputs {
        out.extend(operators(input));
    }
    out
}

fn has(plan: &PhysicalPlan, name: &str) -> bool {
    operators(plan).contains(&name)
}

fn float(value: f64) -> String {
    text(&ScalarValue::Float64(Some(value)))
}

fn sum_f64(values: impl Iterator<Item = f64>) -> f64 {
    values.sum()
}

#[test]
fn every_operator_query_of_the_corpus_plans_to_the_operators_of_its_nodes() {
    let catalogue = Catalogue::operators();
    for (sql, expected) in [
        (SCAN_FILTER, &["Aggregate", "Scan"][..]),
        // The aggregation evaluates the expressions of its arguments itself.
        (PROJECTION, &["Aggregate", "Scan"]),
        (AGGREGATE_FEW_GROUPS, &["Projection", "Aggregate", "Scan"]),
        (AGGREGATE_MANY_GROUPS, &["Aggregate", "Scan"]),
        // The comparison with the subquery is the condition of the semi join the optimizer made of it.
        (CORRELATED_SUBQUERY, &["HashJoin", "Aggregate"]),
        (DISTINCT, &["Aggregate", "Scan"]),
        (FULL_SORT, &["Sort", "Scan"]),
        (HASH_JOIN_LARGE_LARGE, &["HashJoin", "Scan"]),
        (HASH_JOIN_SMALL_LARGE, &["HashJoin", "Aggregate"]),
        (JOIN_WITHOUT_EQUALITY, &["NestedLoopJoin", "Aggregate"]),
        (TOP_K, &["Sort", "Scan"]),
        (UNION, &["Union", "Aggregate"]),
        (WINDOW, &["Window", "Sort"]),
    ] {
        let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        for name in expected {
            assert!(has(&plan, name), "{sql} lacks {name}:\n{plan}");
        }
        // The physical plan gives the columns of the logical one.
        let logical = catalogue.optimized(sql).expect("optimized");
        assert_eq!(plan.schema.fields().len(), logical.schema().fields().len(), "{sql}");
    }
}

#[test]
fn a_filter_and_an_aggregation_give_what_the_oracle_counts() {
    let catalogue = Catalogue::operators();
    let events = tables::events();
    let kept = events.iter().filter(|e| e.amount > 990.0 && e.country == "ES").count();
    assert_eq!(catalogue.rows(SCAN_FILTER), vec![kept.to_string()]);
    let lower = "SELECT count(*) FROM events WHERE amount > 500 AND country = 'ES'";
    let kept = events.iter().filter(|e| e.amount > 500.0 && e.country == "ES").count();
    assert!(kept > 50, "the oracle keeps {kept}");
    assert_eq!(catalogue.rows(lower), vec![kept.to_string()]);
}

#[test]
fn a_projection_gives_its_expressions_over_every_row() {
    let catalogue = Catalogue::operators();
    let events = tables::events();
    let expected = format!(
        "{}|{}|{}",
        float(sum_f64(events.iter().map(|e| e.amount * e.qty as f64))),
        float(sum_f64(events.iter().map(|e| e.amount + 1.0))),
        events.iter().map(|e| e.device.len()).max().unwrap_or(0)
    );
    assert_eq!(catalogue.rows(PROJECTION), vec![expected]);
}

#[test]
fn an_aggregation_by_key_gives_one_row_per_group() {
    let catalogue = Catalogue::operators();
    let mut groups: BTreeMap<&str, (i64, f64, i64)> = BTreeMap::new();
    for e in tables::events() {
        let group = groups.entry(e.country).or_default();
        *group = (group.0 + 1, group.1 + e.amount, group.2 + e.qty);
    }
    let expected: Vec<String> = groups
        .iter()
        .map(|(country, (count, sum, qty))| {
            format!("{country}|{count}|{}|{}", float(*sum), float(*qty as f64 / *count as f64))
        })
        .collect();
    assert_eq!(sorted(catalogue.rows(AGGREGATE_FEW_GROUPS)), expected);

    let mut by_user: BTreeMap<i64, f64> = BTreeMap::new();
    for e in tables::events() {
        *by_user.entry(e.user_id).or_default() += e.amount;
    }
    let expected = format!("{}|{}", by_user.len(), float(by_user.values().sum()));
    assert_eq!(catalogue.rows(AGGREGATE_MANY_GROUPS), vec![expected]);
}

#[test]
fn distinct_and_union_remove_their_duplicates() {
    let catalogue = Catalogue::operators();
    let events = tables::events();
    let pairs: BTreeSet<(i64, &str)> = events.iter().map(|e| (e.user_id, e.device)).collect();
    assert_eq!(catalogue.rows(DISTINCT), vec![pairs.len().to_string()]);
    let mut ids: BTreeSet<i64> =
        events.iter().filter(|e| e.country == "ES").map(|e| e.user_id).collect();
    ids.extend(tables::users().iter().filter(|u| u.segment == "a").map(|u| u.id));
    assert_eq!(catalogue.rows(UNION), vec![ids.len().to_string()]);
}

#[test]
fn a_correlated_subquery_runs_as_the_join_the_optimizer_made_of_it() {
    let catalogue = Catalogue::operators();
    let events = tables::events();
    let mut by_user: BTreeMap<i64, (f64, i64)> = BTreeMap::new();
    for e in &events {
        let entry = by_user.entry(e.user_id).or_default();
        *entry = (entry.0 + e.amount, entry.1 + 1);
    }
    let count = tables::users()
        .iter()
        .filter(|u| by_user.get(&u.id).is_some_and(|(sum, n)| u.score > sum / *n as f64))
        .count();
    assert_eq!(catalogue.rows(CORRELATED_SUBQUERY), vec![count.to_string()]);
}

#[test]
fn an_in_or_a_not_in_beside_an_or_runs_as_a_mark_join_and_counts_as_the_oracle() {
    let catalogue = Catalogue::operators();
    let buyers: BTreeSet<i64> =
        tables::events().iter().filter(|e| e.amount > 900.0).map(|e| e.user_id).collect();
    let users = tables::users();
    let with = users.iter().filter(|u| buyers.contains(&u.id) || u.score > 90.0).count();
    let without = users.iter().filter(|u| !buyers.contains(&u.id) || u.score > 90.0).count();
    let in_or = "SELECT count(*) FROM users WHERE _id IN (SELECT user_id FROM events WHERE amount > 900) \
                 OR score > 90";
    let not_in_or = "SELECT count(*) FROM users WHERE _id NOT IN (SELECT user_id FROM events WHERE amount > 900) \
                     OR score > 90";
    assert_eq!(catalogue.rows(in_or), vec![with.to_string()]);
    assert_eq!(catalogue.rows(not_in_or), vec![without.to_string()]);
    // The mark is the left join of the left side with the right side's distinct keys.
    let plan = catalogue.physical(in_or).expect("planned");
    assert!(operators(&plan).contains(&"HashJoin"), "{plan}");
}

#[test]
fn a_mark_join_with_a_condition_beside_its_equalities_or_null_aware_over_several_keys_decides_each_row_as_sql_says()
 {
    let catalogue = Catalogue::operators();
    let outer = "(VALUES (1, 1, 'a'), (3, 1, 'b'), (1, 2, 'c'), (NULL, 1, 'd'), (5, 3, 'e'), (2, 1, 'f'), \
                 (NULL, 2, 'g'), (7, NULL, 'z')) AS o(id, grp, v)";
    let inner = "(VALUES (2, 1), (NULL, 1), (1, 2)) AS i(id, grp)";
    let query = |condition: &str| {
        sorted(catalogue.rows(&format!("SELECT v FROM {outer} WHERE {condition} OR v = 'none'")))
    };
    // Null-aware over two keys: the value and the correlated scope. A null value, or a null among the values of
    // the same scope, leaves the mark unknown; an empty scope makes NOT IN true.
    let correlated = format!("id NOT IN (SELECT i.id FROM {inner} WHERE i.grp = o.grp)");
    assert_eq!(query(&format!("({correlated}) IS NULL")), vec!["a", "b", "d", "g"]);
    assert_eq!(query(&format!("({correlated}) IS TRUE")), vec!["e", "z"]);
    assert_eq!(query(&format!("({correlated}) IS FALSE")), vec!["c", "f"]);
    // A correlation that is not an equality stays beside the equality of the value, and only the rows it admits
    // decide the mark.
    let beside = format!("id IN (SELECT i.id FROM {inner} WHERE i.grp > o.grp)");
    assert_eq!(query(&beside), vec!["a"]);
    let not_beside = format!("id NOT IN (SELECT i.id FROM {inner} WHERE i.grp >= o.grp)");
    assert_eq!(query(&format!("({not_beside}) IS NULL")), vec!["b", "d", "g"]);
    assert_eq!(query(&format!("({not_beside}) IS TRUE")), vec!["e", "z"]);
    // The same NOT IN alone in the filter is a null-aware anti join, which keeps the rows whose NOT IN is true.
    let anti = |condition: &str| {
        sorted(catalogue.rows(&format!("SELECT v FROM {outer} WHERE {condition}")))
    };
    assert_eq!(anti(&correlated), vec!["e", "z"]);
    assert_eq!(anti(&not_beside), vec!["e", "z"]);
    let tuple =
        "(id, grp) NOT IN (SELECT i.id, i.grp FROM (VALUES (1, 1), (2, NULL)) AS i(id, grp))";
    // A tuple is unknown only when no pair of its values tells it apart from a row and one of them is null: (1, 1)
    // matches a, (NULL, 1) is unknown against (1, 1), and (2, 1) and (NULL, 2) against (2, NULL).
    assert_eq!(anti(tuple), vec!["b", "c", "e", "z"]);
}

#[test]
fn a_correlated_subquery_over_common_table_expressions_of_projected_tables_is_decorrelated() {
    let catalogue = Catalogue::operators();
    let direct = catalogue.rows(CORRELATED_SUBQUERY);
    let over_ctes = "WITH u AS (SELECT _id, score FROM users), e AS (SELECT user_id, amount FROM events) \
                     SELECT count(*) FROM u WHERE u.score > (SELECT avg(e.amount) FROM e WHERE e.user_id = u._id)";
    assert_eq!(catalogue.rows(over_ctes), direct);
    let exists = "WITH u AS (SELECT _id, score FROM users), e AS (SELECT user_id, amount FROM events) \
                  SELECT count(*) FROM u WHERE EXISTS (SELECT 1 FROM e WHERE e.user_id = u._id AND e.amount > 900)";
    let plain = "SELECT count(*) FROM users AS u WHERE EXISTS \
                 (SELECT 1 FROM events AS e WHERE e.user_id = u._id AND e.amount > 900)";
    assert_eq!(catalogue.rows(exists), catalogue.rows(plain));
    // Columns cast to themselves, and a correlation that is not an equality, which stays correlated.
    let cast = "WITH u AS (SELECT CAST(\"_id\" AS BIGINT) AS \"_id\" FROM \"users\"), \
                e AS (SELECT CAST(\"user_id\" AS BIGINT) AS \"user_id\", CAST(\"amount\" AS DOUBLE) AS \"amount\" \
                FROM \"events\") SELECT _id, (SELECT sum(amount) FROM e WHERE e.user_id < u._id) AS s FROM u";
    let error = catalogue
        .physical(cast)
        .expect_err("a correlation that is not an equality stays correlated");
    assert!(error.to_string().contains("Physical plan does not support"), "{error}");
}

#[test]
fn a_dictionary_column_is_grouped_filtered_and_given_as_its_values() {
    let catalogue = Catalogue::operators();
    // The cast by a type's name takes its name from `teseladb_names` (D-170).
    let cast = teseladb_names::SQL_FN_CAST_BY_TYPE_NAME;
    let m = format!(
        "(SELECT {cast}(c, 'Dictionary(Int32, Utf8)') AS t, f FROM \
         (VALUES ('a', 1.0), ('b', 2.0), ('a', 3.0)) AS v(c, f)) AS m"
    );
    assert_eq!(
        sorted(catalogue.rows(&format!("SELECT t, min(f), max(f) FROM {m} GROUP BY t"))),
        vec!["a|1.0000|3.0000", "b|2.0000|2.0000"]
    );
    assert_eq!(catalogue.rows(&format!("SELECT count(*) FROM {m} WHERE t = 'a'")), vec!["2"]);
    assert_eq!(sorted(catalogue.rows(&format!("SELECT DISTINCT t FROM {m}"))), vec!["a", "b"]);
    // The groups an ordered limit keeps of a grouped max.
    let top = format!("SELECT t, max(f) FROM {m} GROUP BY t ORDER BY max(f) DESC LIMIT 1");
    assert_eq!(catalogue.rows(&top), vec!["a|3.0000"]);
}

#[test]
fn the_empty_grouping_set_gives_its_row_even_without_input_rows() {
    let catalogue = Catalogue::operators();
    let t = "(VALUES (1), (2), (2)) AS t(x)";
    let empty = |grouping: &str| {
        sorted(catalogue.rows(&format!(
            "SELECT sum(x), count(*), count(x) FROM {t} WHERE x > 5 GROUP BY {grouping}"
        )))
    };
    assert_eq!(empty("GROUPING SETS (())"), vec!["NULL|0|0"]);
    assert_eq!(empty("ROLLUP(x)"), vec!["NULL|0|0"]);
    assert_eq!(empty("GROUPING SETS ((x), (), ())"), vec!["NULL|0|0", "NULL|0|0"]);
    assert_eq!(empty("GROUPING SETS ((x))"), Vec::<String>::new());
    // With rows, the empty set's row counts them all, and no other row is added.
    let rollup = format!("SELECT x, count(*), sum(x) FROM {t} GROUP BY ROLLUP(x)");
    assert_eq!(sorted(catalogue.rows(&rollup)), vec!["1|1|1", "2|2|4", "NULL|3|5"]);
}

#[test]
fn two_mark_joins_one_over_the_other_each_keep_their_own_mark() {
    let catalogue = Catalogue::operators();
    let vals = "(SELECT * FROM (VALUES (1), (2), (NULL)) AS t(x))";
    let sql = format!(
        "SELECT 1 IN (SELECT x FROM {vals} AS a) AS found, 3 IN (SELECT x FROM {vals} AS b) AS unknown, \
         3 NOT IN (SELECT x FROM {vals} AS c) AS not_unknown"
    );
    assert_eq!(catalogue.rows(&sql), vec!["true|NULL|NULL"]);
}

#[test]
fn a_subquery_the_optimizer_left_correlated_fails_on_the_first_expression_its_inputs_cannot_plan() {
    let catalogue = Catalogue::operators();
    // The outer reference in the lateral subquery's projection is planned before the subquery itself.
    let error = catalogue
        .physical("SELECT * FROM (VALUES (42), (84)) AS t(a), LATERAL (SELECT t.a + 1) AS t2(b)")
        .expect_err("an outer reference in a projection is not decorrelated");
    assert!(
        error
            .to_string()
            .contains("Physical plan does not support logical expression OuterReferenceColumn"),
        "{error}"
    );
}

fn by_order(a: &Event, b: &Event) -> std::cmp::Ordering {
    a.amount.total_cmp(&b.amount).then(a.ts.cmp(&b.ts)).then(a.id.cmp(&b.id))
}

#[test]
fn a_full_sort_and_a_top_k_give_their_rows_in_order() {
    let catalogue = Catalogue::operators();
    let mut events = tables::events();
    events.sort_by(by_order);
    let last = events.last().expect("a row");
    assert_eq!(catalogue.rows(FULL_SORT), vec![format!("{}|{}", float(last.amount), last.ts)]);
    events.sort_by(|a, b| b.amount.total_cmp(&a.amount).then(a.id.cmp(&b.id)));
    let expected: Vec<String> =
        events.iter().take(100).map(|e| format!("{}|{}", e.id, float(e.amount))).collect();
    assert_eq!(catalogue.rows(TOP_K), expected);
}

#[test]
fn joins_with_and_without_equality_give_their_pairs() {
    let catalogue = Catalogue::operators();
    let events = tables::events();
    let sessions: BTreeMap<i64, i64> = tables::sessions().iter().map(|s| (s.id, s.pages)).collect();
    let matched: Vec<i64> =
        events.iter().filter_map(|e| sessions.get(&e.session_id).copied()).collect();
    assert_eq!(
        catalogue.rows(HASH_JOIN_LARGE_LARGE),
        vec![format!("{}|{}", matched.len(), matched.iter().sum::<i64>())]
    );

    let users: BTreeMap<i64, &str> = tables::users().iter().map(|u| (u.id, u.segment)).collect();
    let mut by_segment: BTreeMap<&str, (i64, f64)> = BTreeMap::new();
    for e in &events {
        if let Some(segment) = users.get(&e.user_id) {
            let entry = by_segment.entry(segment).or_default();
            *entry = (entry.0 + 1, entry.1 + e.amount);
        }
    }
    let expected: Vec<String> = by_segment
        .iter()
        .map(|(segment, (count, sum))| format!("{segment}|{count}|{}", float(*sum)))
        .collect();
    assert_eq!(sorted(catalogue.rows(HASH_JOIN_SMALL_LARGE)), expected);

    let mut by_name: BTreeMap<String, i64> = BTreeMap::new();
    for u in tables::users() {
        for g in tables::segments() {
            if u.score >= g.lo && u.score < g.hi {
                *by_name.entry(g.name.clone()).or_default() += 1;
            }
        }
    }
    let expected: Vec<String> = by_name.iter().map(|(name, n)| format!("{name}|{n}")).collect();
    assert_eq!(sorted(catalogue.rows(JOIN_WITHOUT_EQUALITY)), expected);
}

#[test]
fn outer_semi_and_anti_joins_keep_the_rows_their_kind_keeps() {
    let catalogue = Catalogue::operators();
    let events = tables::events();
    let users: BTreeSet<i64> = tables::users().iter().map(|u| u.id).collect();
    let with_user: BTreeSet<i64> = events.iter().map(|e| e.user_id).collect();
    let orphans = events.iter().filter(|e| !users.contains(&e.user_id)).count();
    let lonely = users.iter().filter(|id| !with_user.contains(id)).count();
    assert!(orphans > 0 && lonely > 0, "the tables have rows without a match");
    let left = "SELECT count(*) FROM events AS e LEFT JOIN users AS u ON e.user_id = u._id WHERE u._id IS NULL";
    assert_eq!(catalogue.rows(left), vec![orphans.to_string()]);
    let right = "SELECT count(*) FROM events AS e RIGHT JOIN users AS u ON e.user_id = u._id WHERE e._id IS NULL";
    assert_eq!(catalogue.rows(right), vec![lonely.to_string()]);
    let full = "SELECT count(*) FROM events AS e FULL JOIN users AS u ON e.user_id = u._id WHERE e._id IS NULL OR u._id IS NULL";
    assert_eq!(catalogue.rows(full), vec![(orphans + lonely).to_string()]);
    let semi = "SELECT count(*) FROM users AS u WHERE EXISTS (SELECT 1 FROM events AS e WHERE e.user_id = u._id)";
    assert_eq!(catalogue.rows(semi), vec![(users.len() - lonely).to_string()]);
    let anti = "SELECT count(*) FROM users AS u WHERE NOT EXISTS (SELECT 1 FROM events AS e WHERE e.user_id = u._id)";
    assert_eq!(catalogue.rows(anti), vec![lonely.to_string()]);
    // A join on keys with a condition that is not an equality keeps the pairs the condition admits, and the outer
    // rows whose pairs it all refused.
    let filtered = "SELECT count(*), count(s._id) FROM events AS e LEFT JOIN sessions AS s ON e.session_id = s._id AND s.pages > 25";
    let sessions: BTreeMap<i64, i64> = tables::sessions().iter().map(|s| (s.id, s.pages)).collect();
    let kept = events
        .iter()
        .filter(|e| sessions.get(&e.session_id).is_some_and(|pages| *pages > 25))
        .count();
    assert_eq!(catalogue.rows(filtered), vec![format!("{}|{kept}", events.len())]);
}

#[test]
fn not_in_intersect_and_except_treat_nulls_as_sql_says() {
    let catalogue = Catalogue::operators();
    let left = "(VALUES (1), (2), (NULL)) AS a(x)";
    // A null on the right side of NOT IN leaves no row; without it, the null on the left is not kept either.
    let with_null = format!(
        "SELECT count(*) FROM {left} WHERE x NOT IN (SELECT y FROM (VALUES (1), (NULL)) AS b(y))"
    );
    assert_eq!(catalogue.rows(&with_null), vec!["0"]);
    let without =
        format!("SELECT count(*) FROM {left} WHERE x NOT IN (SELECT y FROM (VALUES (1)) AS b(y))");
    assert_eq!(catalogue.rows(&without), vec!["1"]);
    let empty = format!(
        "SELECT count(*) FROM {left} WHERE x NOT IN (SELECT y FROM (VALUES (1)) AS b(y) WHERE y > 5)"
    );
    assert_eq!(catalogue.rows(&empty), vec!["3"]);
    // The set operations compare rows with nulls equal.
    let right = "SELECT y FROM (VALUES (NULL), (2), (2)) AS b(y)";
    let intersect = format!("SELECT x FROM {left} INTERSECT {right}");
    assert_eq!(sorted(catalogue.rows(&intersect)), vec!["2", "NULL"]);
    let except = format!("SELECT x FROM {left} EXCEPT {right}");
    assert_eq!(catalogue.rows(&except), vec!["1"]);
}

#[test]
fn aggregate_filters_and_joins_without_equality_of_every_kind_keep_their_rows() {
    let catalogue = Catalogue::operators();
    let events = tables::events();
    let high = events.iter().filter(|e| e.amount > 500.0).count();
    assert_eq!(
        catalogue.rows("SELECT count(*) FILTER (WHERE amount > 500), count(*) FROM events"),
        vec![format!("{high}|{}", events.len())]
    );
    let users = tables::users().len();
    let segments = tables::segments().len();
    // Every score falls in one segment: the right join keeps each user once.
    let right = "SELECT count(*), count(g.name) FROM segments AS g RIGHT JOIN users AS u ON u.score >= g.lo AND u.score < g.hi";
    assert_eq!(catalogue.rows(right), vec![format!("{users}|{users}")]);
    // No pair meets the condition: the full join keeps every row of both sides alone.
    let full = "SELECT count(*) FROM users AS u FULL JOIN segments AS g ON u.score < g.lo - 2000";
    assert_eq!(catalogue.rows(full), vec![(users + segments).to_string()]);
    // Some pairs meet it: each user with its matches or alone, then each segment no user falls in, alone.
    let low = "SELECT count(*), count(u._id), count(g.name) FROM users AS u FULL JOIN segments AS g ON u.score >= g.lo AND u.score < g.hi AND g.lo < 3000";
    let (all_users, all_segments) = (tables::users(), tables::segments());
    let meets =
        |u: &tables::User, g: &tables::Segment| u.score >= g.lo && u.score < g.hi && g.lo < 3000.0;
    let pairs: usize =
        all_users.iter().map(|u| all_segments.iter().filter(|g| meets(u, g)).count()).sum();
    let lonely_users =
        all_users.iter().filter(|u| !all_segments.iter().any(|g| meets(u, g))).count();
    let lonely_segments =
        all_segments.iter().filter(|g| !all_users.iter().any(|u| meets(u, g))).count();
    assert_eq!(
        catalogue.rows(low),
        vec![format!(
            "{}|{}|{}",
            pairs + lonely_users + lonely_segments,
            pairs + lonely_users,
            pairs + lonely_segments
        )]
    );
    let semi = "SELECT count(*) FROM segments AS g WHERE EXISTS (SELECT 1 FROM users AS u WHERE u.score > g.hi)";
    let kept = tables::segments()
        .iter()
        .filter(|g| tables::users().iter().any(|u| u.score > g.hi))
        .count();
    assert_eq!(catalogue.rows(semi), vec![kept.to_string()]);
}

#[test]
fn values_limits_and_scalar_subqueries_have_their_operators() {
    let catalogue = Catalogue::operators();
    assert_eq!(
        catalogue.rows("SELECT column1 + 1, column2 FROM (VALUES (1, 'a'), (2, 'b')) AS v"),
        vec!["2|a", "3|b"]
    );
    assert_eq!(catalogue.rows("SELECT 1 + 2"), vec!["3"]);
    let ids = catalogue.rows("SELECT _id FROM users LIMIT 3 OFFSET 2");
    assert_eq!(ids.len(), 3);
    let max = tables::events().iter().map(|e| e.amount).fold(f64::MIN, f64::max);
    let count = tables::events().iter().filter(|e| e.amount == max).count();
    let plan = catalogue
        .physical("SELECT count(*) FROM events WHERE amount = (SELECT max(amount) FROM events)")
        .expect("a plan");
    assert!(!operators(&plan).is_empty(), "{plan}");
    assert_eq!(
        catalogue
            .rows("SELECT count(*) FROM events WHERE amount = (SELECT max(amount) FROM events)"),
        vec![count.to_string()]
    );
}

#[test]
fn every_query_gives_the_same_rows_under_any_budget() {
    let catalogue = Catalogue::operators();
    for sql in [SCAN_FILTER, AGGREGATE_FEW_GROUPS, HASH_JOIN_SMALL_LARGE, TOP_K, UNION, FULL_SORT] {
        let (expected, _) = catalogue.run_with(sql, None).expect("a run");
        for units in [1u64, 7, 97] {
            let (out, stats) = catalogue.run_with(sql, Some(units)).expect("a run");
            assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)), "{sql} with {units}");
            assert_eq!(stats.over_budget, 0, "{sql} with {units}: {stats:?}");
        }
    }
}

fn cluster() -> Cluster {
    Cluster::new(vec![4, 4, 4])
}

#[test]
fn the_stages_are_cut_from_the_physical_plan() {
    let catalogue = Catalogue::operators();
    let plan = catalogue.physical(HASH_JOIN_SMALL_LARGE).expect("a plan");
    let staged = cut(&plan, &cluster()).expect("stages");
    let leaves: Vec<&str> = staged
        .stages
        .iter()
        .filter_map(|stage| match &stage.kind {
            StageKind::Leaf { collection, .. } => Some(collection.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(sorted(leaves.iter().map(|l| (*l).to_owned()).collect()), vec!["events", "users"]);
    let hashes = staged
        .exchanges
        .iter()
        .filter(|exchange| matches!(exchange.kind, ExchangeKind::Hash { .. }))
        .count();
    // Only the partial states by the segment: `users` (300 rows) is under the original's thresholds of a collected
    // build side and goes whole to every partition of the join, and `events` is not repartitioned, each fragment
    // sending to the partition on its own core.
    assert_eq!(hashes, 1, "{}", explain(&staged));
    let count = |kind: ExchangeKind| staged.exchanges.iter().filter(|e| e.kind == kind).count();
    assert_eq!(count(ExchangeKind::Broadcast), 1, "{}", explain(&staged));
    assert_eq!(count(ExchangeKind::Local), 1, "{}", explain(&staged));
    let join = staged
        .stages
        .iter()
        .find(|stage| stage.operators.iter().any(|op| op.name() == "HashJoin"))
        .expect("a join stage");
    assert!(
        staged
            .exchanges
            .iter()
            .filter(|e| e.to == join.id)
            .all(|e| !matches!(e.kind, ExchangeKind::Hash { .. })),
        "no hash exchange feeds the join:\n{}",
        explain(&staged)
    );
    let text = explain(&staged);
    for expected in ["HashJoin", "PartialAggregate", "FinalAggregate", "Deliver"] {
        assert!(text.contains(expected), "EXPLAIN lacks {expected}:\n{text}");
    }
    // Every operator of every stage is one of the physical plan's, cut where a frontier needs it.
    for stage in &staged.stages {
        for op in &stage.operators {
            assert!(!matches!(op, OperatorSpec::Values { .. }), "{op}");
        }
    }
}

#[test]
fn limits_windows_and_unions_are_cut_where_their_rows_meet() {
    let catalogue = Catalogue::operators();
    for (sql, expected) in [
        // A limit over a scan keeps its rows in each fragment too, then once more at the coordinator.
        ("SELECT _id FROM events LIMIT 5 OFFSET 2", 2),
        ("SELECT _id FROM events OFFSET 2990", 1),
        // A top-k is a sort that keeps its rows; a limit over the coordinator's aggregation runs there.
        ("SELECT _id FROM events ORDER BY amount, _id LIMIT 5", 0),
        ("SELECT country, count(*) FROM events GROUP BY country LIMIT 2", 1),
        // A window over the whole input merges the sorted fragments at the coordinator.
        ("SELECT _id, row_number() OVER (ORDER BY _id) FROM events", 0),
        ("SELECT _id, count(*) OVER () FROM events", 0),
        ("SELECT _id FROM events UNION ALL SELECT _id FROM users LIMIT 3", 1),
    ] {
        let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let staged = cut(&plan, &cluster()).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let limits = staged
            .stages
            .iter()
            .flat_map(|stage| &stage.operators)
            .filter(|op| matches!(op, OperatorSpec::Limit { .. }))
            .count();
        assert!(limits >= expected, "{sql}: {limits} limits\n{}", explain(&staged));
        assert!(!staged.stages.is_empty(), "{sql}");
    }
}

/// TPC-H query 4 over text dates of the same width, which compare as the dates do.
const TPCH_Q4: &str = "SELECT o_orderpriority, count(*) AS order_count FROM orders \
    WHERE o_orderdate >= '1993-07-01' AND o_orderdate < '1993-10-01' \
    AND EXISTS (SELECT * FROM lineitem WHERE l_orderkey = o_orderkey AND l_commitdate < l_receiptdate) \
    GROUP BY o_orderpriority ORDER BY o_orderpriority";

const Q4_ORDERS: i64 = 1_500;
const Q4_LINEITEMS: i64 = 6_000;

fn q4_order(i: i64) -> (String, String) {
    (format!("1993-{:02}-15", i % 9 + 1), format!("{}-P", i % 5))
}

fn q4_lineitem(j: i64) -> (i64, String, String) {
    (
        (j * 7) % (2 * Q4_ORDERS),
        format!("1993-01-{:02}", j % 20 + 1),
        format!("1993-01-{:02}", j % 13 + 1),
    )
}

/// The orders and line items of query 4, each table on one range whose statistics give `rows` rows.
fn q4_catalogue(order_rows: u64, lineitem_rows: u64) -> Catalogue {
    use std::rc::Rc;
    use teseladb_columns::array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_sqlexec::stage::RangeInfo;
    let text = |values: Vec<String>| -> ArrayRef { Rc::new(StringArray::from(values)) };
    let orders = RecordBatch::try_new(
        Rc::new(Schema::new(vec![
            Field::new("o_orderkey", DataType::Int64, false),
            Field::new("o_orderdate", DataType::Utf8, false),
            Field::new("o_orderpriority", DataType::Utf8, false),
        ])),
        vec![
            Rc::new(Int64Array::from_iter_values(0..Q4_ORDERS)),
            text((0..Q4_ORDERS).map(|i| q4_order(i).0).collect()),
            text((0..Q4_ORDERS).map(|i| q4_order(i).1).collect()),
        ],
    )
    .expect("the orders");
    let lineitem = RecordBatch::try_new(
        Rc::new(Schema::new(vec![
            Field::new("l_orderkey", DataType::Int64, false),
            Field::new("l_commitdate", DataType::Utf8, false),
            Field::new("l_receiptdate", DataType::Utf8, false),
        ])),
        vec![
            Rc::new(Int64Array::from_iter_values((0..Q4_LINEITEMS).map(|j| q4_lineitem(j).0))),
            text((0..Q4_LINEITEMS).map(|j| q4_lineitem(j).1).collect()),
            text((0..Q4_LINEITEMS).map(|j| q4_lineitem(j).2).collect()),
        ],
    )
    .expect("the line items");
    let range = |rows: u64| vec![RangeInfo { id: 1, node: 0, rows }];
    Catalogue::new().with_table("orders", vec![orders], range(order_rows)).with_table(
        "lineitem",
        vec![lineitem],
        range(lineitem_rows),
    )
}

/// The hash joins of a plan, from its root down.
fn hash_joins(plan: &PhysicalPlan) -> Vec<&teseladb_sqlexec::physical_planner::HashJoinSpec> {
    let mut out = Vec::new();
    if let OperatorSpec::HashJoin(spec) = &plan.op {
        out.push(spec);
    }
    for input in &plan.inputs {
        out.extend(hash_joins(input));
    }
    out
}

#[test]
fn a_semi_join_builds_the_side_the_statistics_say_is_smaller_as_the_original_join_selection_does() {
    use teseladb_sqlexec::join::{BuildSide, JoinType};
    // The original swaps the semi join of query 4 so that the filtered orders build and the line items probe; the
    // planner did not, and built the hash table of the line items, four times the rows.
    let catalogue = q4_catalogue(Q4_ORDERS as u64, Q4_LINEITEMS as u64);
    let plan = catalogue.physical(TPCH_Q4).unwrap_or_else(|e| panic!("{TPCH_Q4}: {e}"));
    let joins = hash_joins(&plan);
    assert_eq!(joins.len(), 1, "{plan}");
    assert_eq!(joins[0].kind, JoinType::Semi, "{plan}");
    assert_eq!(joins[0].build, BuildSide::Left, "{plan}");
    assert!(plan.to_string().contains("build left"), "{plan}");
    // With few line items, they build.
    let small = q4_catalogue(Q4_ORDERS as u64, 10);
    let plan = small.physical(TPCH_Q4).expect("a plan");
    assert_eq!(hash_joins(&plan)[0].build, BuildSide::Right, "{plan}");
    // Both give the rows of the oracle.
    let late: BTreeSet<i64> = (0..Q4_LINEITEMS)
        .map(q4_lineitem)
        .filter(|(_, commit, receipt)| commit < receipt)
        .map(|(key, _, _)| key)
        .collect();
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    for i in 0..Q4_ORDERS {
        let (date, priority) = q4_order(i);
        if date.as_str() >= "1993-07-01" && date.as_str() < "1993-10-01" && late.contains(&i) {
            *counts.entry(priority).or_default() += 1;
        }
    }
    let expected: Vec<String> =
        counts.iter().map(|(priority, count)| format!("{priority}|{count}")).collect();
    assert!(!expected.is_empty());
    assert_eq!(catalogue.rows(TPCH_Q4), expected);
    assert_eq!(small.rows(TPCH_Q4), expected);
}

/// The rows of the `hits` table of the ClickBench shape these tests use.
const HITS: i64 = 5_000;

/// A row of `hits`: `UserID`, `SearchPhrase`, `EventTime` (a different one per row) and `ResolutionWidth`.
fn hit(i: i64) -> (i64, String, i64, i64) {
    ((i * 37) % 700, format!("p{}", (i * 13) % 400), (i * 7_919) % 100_003, i % 1_000)
}

/// A catalogue with the table `hits` of `HITS` rows on one range.
fn hits_catalogue() -> Catalogue {
    use std::rc::Rc;
    use teseladb_columns::array::{Int64Array, RecordBatch, StringArray};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_sqlexec::stage::RangeInfo;
    let rows: Vec<(i64, String, i64, i64)> = (0..HITS).map(hit).collect();
    let batch = RecordBatch::try_new(
        Rc::new(Schema::new(vec![
            Field::new("UserID", DataType::Int64, false),
            Field::new("SearchPhrase", DataType::Utf8, false),
            Field::new("EventTime", DataType::Int64, false),
            Field::new("ResolutionWidth", DataType::Int64, false),
        ])),
        vec![
            Rc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.0))),
            Rc::new(StringArray::from(rows.iter().map(|r| r.1.clone()).collect::<Vec<_>>())),
            Rc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.2))),
            Rc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.3))),
        ],
    )
    .expect("hits");
    Catalogue::new().with_table(
        "hits",
        vec![batch],
        vec![RangeInfo { id: 1, node: 0, rows: 5_000 }],
    )
}

/// The aggregations of a plan, from its root down.
fn aggregates(plan: &PhysicalPlan) -> Vec<&teseladb_sqlexec::physical_planner::AggregateSpec> {
    let mut out = Vec::new();
    if let OperatorSpec::Aggregate(spec) = &plan.op {
        out.push(spec);
    }
    for input in &plan.inputs {
        out.extend(aggregates(input));
    }
    out
}

/// The rows each sort of a plan keeps, from its root down.
fn sort_fetches(plan: &PhysicalPlan) -> Vec<Option<usize>> {
    let mut out = Vec::new();
    if let OperatorSpec::Sort { fetch, .. } = &plan.op {
        out.push(*fetch);
    }
    for input in &plan.inputs {
        out.extend(sort_fetches(input));
    }
    out
}

#[test]
fn groups_without_aggregates_under_a_limit_stop_at_the_limit_as_the_original_limited_distinct_aggregation()
 {
    use teseladb_sqlexec::physical_planner::AggregateLimit;
    let catalogue = hits_catalogue();
    let phrases: BTreeSet<String> = (0..HITS).map(|i| hit(i).1).collect();
    for (sql, wanted, given) in [
        ("SELECT DISTINCT SearchPhrase FROM hits LIMIT 10", 10, 10),
        ("SELECT SearchPhrase FROM hits GROUP BY SearchPhrase LIMIT 5 OFFSET 3", 8, 5),
    ] {
        let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let limits: Vec<_> = aggregates(&plan).iter().map(|spec| spec.limit).collect();
        assert_eq!(limits, vec![Some(AggregateLimit::Distinct(wanted))], "{sql}:\n{plan}");
        assert!(plan.to_string().contains(&format!("distinct limit {wanted}")), "{plan}");
        let rows = catalogue.rows(sql);
        assert_eq!(rows.len(), given, "{sql}");
        let unique: BTreeSet<&String> = rows.iter().collect();
        assert_eq!(unique.len(), given, "{sql}: a group came twice");
        assert!(rows.iter().all(|row| phrases.contains(row)), "{sql}: {rows:?}");
    }
    // With an aggregate the limit does not bound the groups.
    let plan = catalogue
        .physical("SELECT SearchPhrase, count(*) FROM hits GROUP BY SearchPhrase LIMIT 10")
        .expect("a plan");
    assert!(aggregates(&plan).iter().all(|spec| spec.limit.is_none()), "{plan}");
}

#[test]
fn a_grouped_max_ordered_and_limited_keeps_only_its_first_groups_as_the_original_topk_aggregation()
{
    use teseladb_sqlexec::physical_planner::AggregateLimit;
    let catalogue = hits_catalogue();
    let mut latest: BTreeMap<i64, i64> = BTreeMap::new();
    let mut earliest: BTreeMap<i64, i64> = BTreeMap::new();
    for i in 0..HITS {
        let (user, _, time, _) = hit(i);
        let max = latest.entry(user).or_insert(time);
        *max = (*max).max(time);
        let min = earliest.entry(user).or_insert(time);
        *min = (*min).min(time);
    }
    let mut by_max: Vec<(i64, i64)> = latest.into_iter().collect();
    by_max.sort_by_key(|row| std::cmp::Reverse(row.1));
    let mut by_min: Vec<(i64, i64)> = earliest.into_iter().collect();
    by_min.sort_by_key(|row| row.1);
    let first = |rows: &[(i64, i64)], k: usize| -> Vec<String> {
        rows.iter().take(k).map(|(user, time)| format!("{user}|{time}")).collect()
    };
    let cases = [
        (
            "SELECT UserID, max(EventTime) AS t FROM hits GROUP BY UserID ORDER BY t DESC LIMIT 10",
            first(&by_max, 10),
            true,
        ),
        (
            "SELECT UserID, min(EventTime) FROM hits GROUP BY UserID ORDER BY min(EventTime) LIMIT 7",
            first(&by_min, 7),
            false,
        ),
    ];
    for (sql, expected, descending) in cases {
        let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let limits: Vec<_> = aggregates(&plan).iter().map(|spec| spec.limit).collect();
        assert!(
            matches!(
                limits.as_slice(),
                [Some(AggregateLimit::TopK { options, .. })] if options.descending == descending
            ),
            "{sql}:\n{plan}"
        );
        assert!(plan.to_string().contains(" top "), "{plan}");
        assert_eq!(catalogue.rows(sql), expected, "{sql}");
    }
    // The order of the key alone, with no aggregate, keeps its first keys too.
    let sql = "SELECT SearchPhrase FROM hits GROUP BY SearchPhrase ORDER BY SearchPhrase LIMIT 5";
    let plan = catalogue.physical(sql).expect("a plan");
    assert!(plan.to_string().contains("top 5"), "{plan}");
    let phrases: BTreeSet<String> = (0..HITS).map(|i| hit(i).1).collect();
    assert_eq!(catalogue.rows(sql), phrases.into_iter().take(5).collect::<Vec<_>>());
    // A sum, or a max in ascending order, is not bounded.
    for sql in [
        "SELECT UserID, sum(EventTime) AS t FROM hits GROUP BY UserID ORDER BY t DESC LIMIT 10",
        "SELECT UserID, max(EventTime) AS t FROM hits GROUP BY UserID ORDER BY t LIMIT 10",
    ] {
        let plan = catalogue.physical(sql).expect("a plan");
        assert!(aggregates(&plan).iter().all(|spec| spec.limit.is_none()), "{sql}:\n{plan}");
    }
}

#[test]
fn a_limit_over_a_window_sorts_only_the_rows_it_reads_as_the_original_limit_push_past_windows() {
    let catalogue = hits_catalogue();
    let sql = "SELECT UserID, EventTime, sum(ResolutionWidth) OVER (ORDER BY EventTime ROWS BETWEEN 1 PRECEDING AND 2 FOLLOWING) AS s FROM hits LIMIT 10";
    let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    // Ten rows, and the two each reads past them.
    assert_eq!(sort_fetches(&plan), vec![Some(12)], "{plan}");
    let mut rows: Vec<(i64, String, i64, i64)> = (0..HITS).map(hit).collect();
    rows.sort_by_key(|row| row.2);
    let expected: Vec<String> = (0..10_usize)
        .map(|i| {
            let from = i.saturating_sub(1);
            let sum: i64 = rows[from..=i + 2].iter().map(|row| row.3).sum();
            format!("{}|{}|{sum}", rows[i].0, rows[i].2)
        })
        .collect();
    assert_eq!(sorted(catalogue.rows(sql)), sorted(expected));
    // A `RANGE` frame does not bound what a row reads ahead before running: the sort keeps every row.
    let range = "SELECT sum(ResolutionWidth) OVER (ORDER BY EventTime) FROM hits LIMIT 10";
    let plan = catalogue.physical(range).expect("a plan");
    assert_eq!(sort_fetches(&plan), vec![None], "{plan}");
}

#[test]
fn a_top_k_that_is_not_one_group_s_min_or_max_leaves_the_aggregation_unbounded() {
    let catalogue = hits_catalogue();
    for sql in [
        // Two sort keys.
        "SELECT UserID, max(EventTime) AS t FROM hits GROUP BY UserID ORDER BY t DESC, UserID LIMIT 10",
        // A sort by a computed value of the aggregate.
        "SELECT UserID, max(EventTime) + 1 AS t FROM hits GROUP BY UserID ORDER BY t DESC LIMIT 10",
        // An aggregate with a filter.
        "SELECT UserID, max(EventTime) FILTER (WHERE ResolutionWidth > 5) AS t FROM hits GROUP BY UserID \
         ORDER BY t DESC LIMIT 10",
        // Two groups.
        "SELECT UserID, SearchPhrase, max(EventTime) AS t FROM hits GROUP BY UserID, SearchPhrase \
         ORDER BY t DESC LIMIT 10",
        // Two aggregates.
        "SELECT UserID, max(EventTime) AS t, count(*) FROM hits GROUP BY UserID ORDER BY t DESC LIMIT 10",
        // A sort by the group in a top-k of the group's maximum.
        "SELECT UserID, max(EventTime) AS t FROM hits GROUP BY UserID ORDER BY UserID DESC LIMIT 10",
    ] {
        let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert!(aggregates(&plan).iter().all(|spec| spec.limit.is_none()), "{sql}:\n{plan}");
        assert_eq!(catalogue.rows(sql).len(), 10, "{sql}");
    }
    // The top-k of a grouped maximum gives what a sort of every group gives, cut.
    let bounded =
        "SELECT UserID, max(EventTime) AS t FROM hits GROUP BY UserID ORDER BY t DESC LIMIT 10";
    let whole = "SELECT UserID, max(EventTime) AS t FROM hits GROUP BY UserID ORDER BY t DESC";
    let all = catalogue.rows(whole);
    assert_eq!(catalogue.rows(bounded), all[..10].to_vec());
}

#[test]
fn bounds_reach_an_aggregation_through_projections_and_stop_past_the_top_k_rows() {
    use teseladb_sqlexec::physical_planner::AggregateLimit;
    let catalogue = hits_catalogue();
    // A DISTINCT under a projection is still bounded by the limit above it.
    let sql = "SELECT p FROM (SELECT DISTINCT SearchPhrase AS p FROM hits) LIMIT 4";
    let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let limits: Vec<_> = aggregates(&plan).iter().map(|spec| spec.limit).collect();
    assert_eq!(limits, vec![Some(AggregateLimit::Distinct(4))], "{plan}");
    assert_eq!(catalogue.rows(sql).len(), 4);
    // A top-k of a grouped maximum read through a projection that reorders the columns.
    let sql = "SELECT t, UserID FROM (SELECT UserID, max(EventTime) AS t FROM hits GROUP BY UserID) \
               ORDER BY t DESC LIMIT 4";
    let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert_eq!(catalogue.rows(sql).len(), 4, "{plan}");
    // More rows than a top-k keeps leave the aggregation unbounded.
    let many = TOP_K_MAX_ROWS + 1;
    let sql = format!(
        "SELECT UserID, max(EventTime) AS t FROM hits GROUP BY UserID ORDER BY t DESC LIMIT {many}"
    );
    let plan = catalogue.physical(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(aggregates(&plan).iter().all(|spec| spec.limit.is_none()), "{plan}");
    assert_eq!(catalogue.rows(&sql).len(), 700);
    // A limit over a projection of a window keeps the rows the frame reads past it.
    let sql = "SELECT s + 1 FROM (SELECT sum(ResolutionWidth) OVER (ORDER BY EventTime \
               ROWS BETWEEN 1 PRECEDING AND 2 FOLLOWING) AS s FROM hits) LIMIT 5";
    let plan = catalogue.physical(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert_eq!(catalogue.rows(sql).len(), 5, "{plan}");
}

#[test]
fn a_limit_of_no_rows_bounds_no_distinct_aggregation_and_gives_no_rows() {
    let catalogue = hits_catalogue();
    let sql = "SELECT DISTINCT SearchPhrase FROM hits LIMIT 0";
    let plan = catalogue.physical(sql).expect("a plan");
    assert!(aggregates(&plan).iter().all(|spec| spec.limit.is_none()), "{plan}");
    assert!(catalogue.rows(sql).is_empty());
}

#[test]
fn a_limit_over_windows_keeps_the_rows_their_functions_read_past_it_or_every_row() {
    let catalogue = hits_catalogue();
    let frame = "ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW";
    let cases = [
        // `lead` by 3 reads three rows past the limit.
        (
            format!(
                "SELECT EventTime, lead(UserID, 3) OVER (ORDER BY EventTime {frame}), \
                 row_number() OVER (ORDER BY EventTime {frame}) FROM hits LIMIT 10"
            ),
            Some(13),
        ),
        // `ntile` needs the whole partition.
        (format!("SELECT EventTime, ntile(4) OVER (ORDER BY EventTime {frame}) FROM hits LIMIT 10"), None),
        // A frame to the end of the partition.
        (
            "SELECT EventTime, sum(UserID) OVER (ORDER BY EventTime ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) \
             FROM hits LIMIT 10"
                .to_owned(),
            None,
        ),
        // A `GROUPS` frame.
        (
            "SELECT EventTime, count(*) OVER (ORDER BY EventTime GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW) \
             FROM hits LIMIT 10"
                .to_owned(),
            None,
        ),
        // A limit under a projection over the windows.
        (
            format!(
                "SELECT t, s + 1 FROM (SELECT EventTime AS t, sum(UserID) OVER (ORDER BY EventTime {frame}) AS s \
                 FROM hits) AS w LIMIT 5"
            ),
            Some(5),
        ),
    ];
    for (sql, fetch) in cases {
        let plan = catalogue.physical(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert_eq!(sort_fetches(&plan), vec![fetch], "{sql}:\n{plan}");
        // The rows are those of the statement without the limit, cut.
        let whole = sql.replace(" LIMIT 10", " ORDER BY 1").replace(" LIMIT 5", " ORDER BY 1");
        let limit = if sql.ends_with("LIMIT 5") { 5 } else { 10 };
        let rows = catalogue.rows(&sql);
        assert_eq!(rows.len(), limit, "{sql}");
        let all = catalogue.rows(&whole);
        assert!(rows.iter().all(|row| all.contains(row)), "{sql}: {rows:?}");
    }
}

#[test]
fn frames_of_two_preceding_or_two_following_bounds_read_the_rows_between_them() {
    let catalogue = hits_catalogue();
    let mut rows: Vec<(i64, String, i64, i64)> = (0..HITS).map(hit).collect();
    rows.sort_by_key(|row| row.2);
    let sum = |from: usize, to: usize| -> String {
        if from >= to {
            "NULL".to_owned()
        } else {
            rows[from..to].iter().map(|row| row.3).sum::<i64>().to_string()
        }
    };
    type Expected<'a> = Box<dyn Fn(usize) -> String + 'a>;
    let cases: [(&str, Expected); 3] = [
        ("UNBOUNDED PRECEDING AND 1 PRECEDING", Box::new(|i| sum(0, i))),
        ("3 PRECEDING AND 1 PRECEDING", Box::new(|i| sum(i.saturating_sub(3), i))),
        ("1 FOLLOWING AND UNBOUNDED FOLLOWING", Box::new(|i| sum(i + 1, rows.len()))),
    ];
    for (frame, expected) in cases {
        let sql = format!(
            "SELECT EventTime, sum(ResolutionWidth) OVER (ORDER BY EventTime ROWS BETWEEN {frame}) FROM hits \
             ORDER BY EventTime LIMIT 6"
        );
        let wanted: Vec<String> =
            (0..6).map(|i| format!("{}|{}", rows[i].2, expected(i))).collect();
        assert_eq!(catalogue.rows(&sql), wanted, "{sql}");
    }
    // A frame whose start comes after its end is refused.
    for frame in ["1 PRECEDING AND 3 PRECEDING", "3 FOLLOWING AND 1 FOLLOWING"] {
        let sql = format!(
            "SELECT sum(ResolutionWidth) OVER (ORDER BY EventTime ROWS BETWEEN {frame}) FROM hits"
        );
        assert!(catalogue.physical(&sql).is_err(), "{sql}");
    }
}

/// The rows of `plan` over the tables of `catalogue`, as text.
fn plan_rows(catalogue: &Catalogue, plan: &PhysicalPlan) -> Vec<String> {
    use teseladb_sqlexec::driver::Driver;
    let mut root = plan.instantiate(&mut sql::Scans(catalogue)).expect("operators");
    text_rows(&Driver::with_units(&sql::env(), 97).run(&mut root).expect("rows"))
}

#[test]
fn a_plan_counted_numbers_its_operators_inputs_first_and_its_root_gives_the_rows() {
    use teseladb_sqlexec::driver::Driver;
    let catalogue = Catalogue::operators();
    let plan = catalogue.physical(AGGREGATE_FEW_GROUPS).expect("a plan");
    let (mut root, stats) =
        plan.instantiate_counted(&mut sql::Scans(&catalogue)).expect("operators");
    let rows = Driver::with_units(&sql::env(), 97).run(&mut root).expect("rows");
    let operators = plan.operators();
    assert_eq!(operators.last().map(|op| op.name()), Some(plan.op.name()));
    assert_eq!(operators.len(), stats.all().len(), "{plan}");
    let given: usize = rows.iter().map(|batch| batch.num_rows()).sum();
    assert_eq!(stats.get(operators.len() - 1).rows, given as u64);
    assert_eq!(sorted(text_rows(&rows)), sorted(catalogue.rows(AGGREGATE_FEW_GROUPS)));
}

#[test]
fn an_operator_whose_plan_lacks_its_input_is_an_internal_error() {
    let catalogue = Catalogue::operators();
    let plan = catalogue.physical("SELECT qty + 1 FROM events").expect("a plan");
    let mut projection = &plan;
    while !matches!(projection.op, OperatorSpec::Projection { .. }) {
        projection = projection.inputs.first().unwrap_or_else(|| panic!("a projection in\n{plan}"));
    }
    let alone = PhysicalPlan { inputs: Vec::new(), ..projection.clone() };
    let lacks = |error: &teseladb_sqlplan::common::SqlError| matches!(error, teseladb_sqlplan::common::SqlError::Internal(m) if m == "Projection lacks its input 0");
    let error =
        alone.instantiate_over(Vec::new(), &mut sql::Scans(&catalogue)).expect_err("no input");
    assert!(lacks(&error), "{error}");
    // The cut into stages refuses it the same.
    let error = cut(&alone, &cluster()).expect_err("no input");
    assert!(lacks(&error), "{error}");
}

#[test]
fn a_bound_that_does_not_apply_to_an_aggregation_leaves_it_whole() {
    use teseladb_sqlexec::aggregate::AggregateMode;
    use teseladb_sqlexec::physical_planner::AggregateLimit;
    let catalogue = hits_catalogue();
    let sql = "SELECT UserID, count(*) FROM hits GROUP BY UserID";
    let plan = catalogue.physical(sql).expect("a plan");
    let all = sorted(catalogue.rows(sql));
    let top = AggregateLimit::TopK {
        limit: 3,
        options: teseladb_columns::compute::SortOptions { descending: true, nulls_first: false },
    };
    // A distinct limit over an aggregation with aggregates does not bound it: every group comes out.
    let mut bounded = plan.clone();
    let spec = aggregate_mut(&mut bounded);
    spec.limit = Some(AggregateLimit::Distinct(3));
    assert_eq!(sorted(plan_rows(&catalogue, &bounded)), all, "{bounded}");
    // A top-k bounds an aggregation and its partial half, not its final half, which merges the candidates whole.
    let mut final_half = plan.clone();
    let spec = aggregate_mut(&mut final_half);
    spec.limit = Some(top);
    spec.mode = AggregateMode::Final;
    let node = aggregate_mut_plan(&mut final_half).clone();
    let built = node
        .instantiate_over(vec![empty_node(&node)], &mut sql::Scans(&catalogue))
        .expect("an operator");
    assert_eq!(built.op().name(), "FinalAggregate", "{node}");
}

/// The first aggregation of `plan` from its root down.
fn aggregate_mut_plan(plan: &mut PhysicalPlan) -> &mut PhysicalPlan {
    if matches!(plan.op, OperatorSpec::Aggregate(_)) {
        return plan;
    }
    aggregate_mut_plan(plan.inputs.first_mut().expect("an aggregation below"))
}

/// The specification of the first aggregation of `plan` from its root down.
fn aggregate_mut(
    plan: &mut PhysicalPlan,
) -> &mut teseladb_sqlexec::physical_planner::AggregateSpec {
    match &mut aggregate_mut_plan(plan).op {
        OperatorSpec::Aggregate(spec) => spec,
        _ => unreachable!("an aggregation"),
    }
}

/// A node of no rows with the schema of the input of `plan`.
fn empty_node(plan: &PhysicalPlan) -> teseladb_sqlexec::driver::Node {
    let schema = std::rc::Rc::clone(&plan.inputs[0].schema);
    teseladb_sqlexec::driver::Node::leaf(Box::new(teseladb_sqlexec::source::BatchSource::new(
        schema,
        Vec::new(),
    )))
}

#[test]
fn a_node_without_an_operator_gives_its_error() {
    let catalogue = Catalogue::operators();
    let recursive = "WITH RECURSIVE t(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM t WHERE n < 3) SELECT n FROM t";
    let error = match catalogue.optimized(recursive) {
        Ok(_) => catalogue.physical(recursive).expect_err("no operator for a recursive query"),
        Err(error) => error,
    };
    assert!(error.to_string().to_lowercase().contains("recursive"), "{error}");
    let explain = catalogue.optimized("EXPLAIN SELECT 1").expect("a plan");
    let error =
        teseladb_sqlexec::physical_planner::create_physical_plan(&explain, &|_: &_| Vec::new())
            .expect_err("EXPLAIN is the statement's, not an operator");
    assert!(error.to_string().contains("Explain"), "{error}");
}

#[test]
fn an_empty_relation_of_one_row_gives_one_row_of_nulls_of_its_columns() {
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_sqlexec::physical_planner::create_physical_plan_without_ranges;
    use teseladb_sqlplan::common::DFSchema;
    use teseladb_sqlplan::expr::{EmptyRelation, LogicalPlan};
    let catalogue = Catalogue::operators();
    // Through SQL the placeholder row has no column.
    assert_eq!(catalogue.rows("SELECT 1"), vec!["1"]);
    assert_eq!(catalogue.rows("SELECT 1 WHERE true"), vec!["1"]);
    assert!(catalogue.rows("SELECT 1 WHERE false").is_empty());
    // A placeholder row with columns gives a null in each.
    let schema = Schema::new(vec![
        Field::new("a", DataType::Int64, true),
        Field::new("b", DataType::Utf8, true),
    ]);
    let empty = |produce_one_row: bool| {
        let schema = std::rc::Rc::new(DFSchema::try_from(schema.clone()).expect("a schema"));
        LogicalPlan::EmptyRelation(EmptyRelation { produce_one_row, schema })
    };
    let plan = create_physical_plan_without_ranges(&empty(true)).expect("a plan");
    assert_eq!(plan.rows, 1);
    assert_eq!(plan_rows(&catalogue, &plan), vec!["NULL|NULL"]);
    let plan = create_physical_plan_without_ranges(&empty(false)).expect("a plan");
    assert_eq!(plan.rows, 0);
    assert!(plan_rows(&catalogue, &plan).is_empty());
}

#[test]
fn an_empty_list_cast_to_a_list_type_has_that_type() {
    // The original's array_reverse.slt: `[]::text[]` is a list of texts, as `['a']::text[]` is.
    let catalogue = Catalogue::new();
    assert_eq!(
        catalogue.rows(
            "SELECT arrow_typeof([]::text[]), arrow_typeof(['a']::text[]), arrow_typeof(CAST([] AS INT[])) AS i"
        ),
        vec!["List(Utf8View)|List(Utf8View)|List(Int32)"]
    );
    assert_eq!(catalogue.rows("SELECT [1,2,3]::int[], [['1']]::int[][]"), vec!["[1, 2, 3]|[[1]]"]);
}

#[test]
fn a_scalar_subquery_written_twice_runs_once_and_one_of_two_columns_is_refused() {
    use teseladb_sqlexec::physical_planner::create_physical_plan_without_ranges;
    use teseladb_sqlplan::common::Spans;
    use teseladb_sqlplan::expr::logical_plan::Subquery;
    use teseladb_sqlplan::expr::{Expr, LogicalPlanBuilder};
    let catalogue = Catalogue::operators();
    let max = tables::events().iter().map(|e| e.qty).max().expect("events");
    let sql = "SELECT (SELECT max(qty) FROM events) AS a, (SELECT max(qty) FROM events) + 1 AS b";
    assert_eq!(catalogue.rows(sql), vec![format!("{max}|{}", max + 1)]);

    // The optimizer refuses a scalar subquery of two columns; a plan handed to the physical planner without it is
    // refused there too.
    let pair = catalogue.optimized("SELECT _id, qty FROM events LIMIT 1").expect("a plan");
    let subquery = Expr::ScalarSubquery(Subquery {
        subquery: std::rc::Rc::new(pair),
        outer_ref_columns: Vec::new(),
        spans: Spans::new(),
    });
    let outer = catalogue.optimized("SELECT 1").expect("a plan");
    let plan = LogicalPlanBuilder::from(outer)
        .project(vec![subquery])
        .and_then(LogicalPlanBuilder::build)
        .expect("a projection");
    let error = create_physical_plan_without_ranges(&plan).expect_err("refused");
    assert!(error.to_string().contains("a scalar subquery gives one column, not 2"), "{error}");
}

#[test]
fn a_full_join_without_equality_over_a_volatile_side_keeps_one_join_with_the_same_rows() {
    // A side with a volatile expression is read once: the full join stays one join with no key, and gives the rows
    // of the same join over a side without it.
    let catalogue = Catalogue::operators();
    let join = |side: &str| {
        format!(
            "SELECT u._id, s._id FROM (SELECT _id FROM users WHERE _id < 40) AS u \
             FULL JOIN (SELECT _id, {side} AS r FROM sessions WHERE _id < 60) AS s ON u._id * 2 < s.r"
        )
    };
    let volatile = join("_id + 0 * random()");
    let plain = join("_id + 0.0");
    assert_eq!(sorted(catalogue.rows(&volatile)), sorted(catalogue.rows(&plain)));
    let plan = catalogue.physical(&volatile).expect("a plan");
    assert!(!has(&plan, "NestedLoopJoin"), "{plan}");
    let plan = catalogue.physical(&plain).expect("a plan");
    assert!(has(&plan, "NestedLoopJoin"), "{plan}");
}

#[test]
fn a_mark_join_by_parts_over_a_volatile_left_side_is_refused() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT u._id FROM (SELECT _id, random() AS r FROM users) AS u \
               WHERE u._id IN (SELECT user_id FROM events AS e WHERE e.qty > u.r) OR u.r > 2";
    let error = catalogue.physical(sql).expect_err("refused");
    assert!(error.to_string().contains("has no operator"), "{error}");
}

#[test]
fn the_text_of_a_plan_names_null_safe_keys_join_conditions_and_the_limit_of_a_sorted_merge() {
    let catalogue = Catalogue::operators();
    let text = |sql: &str| catalogue.physical(sql).expect("a plan").to_string();
    // INTERSECT matches nulls as equal.
    let intersect = text("SELECT user_id FROM events INTERSECT SELECT _id FROM users");
    assert!(intersect.contains("null-safe"), "{intersect}");
    let joined = text(
        "SELECT e._id FROM events AS e JOIN sessions AS s ON e.session_id = s._id AND e.qty > s.pages",
    );
    assert!(joined.contains(" if "), "{joined}");
    // The coordinator merges the fragments' sorted rows and keeps the first ones.
    let plan =
        catalogue.physical("SELECT _id FROM events ORDER BY amount, _id LIMIT 5").expect("a plan");
    let staged = explain(&cut(&plan, &cluster()).expect("stages"));
    assert!(
        staged.lines().any(|line| line.contains("SortedMerge(") && line.contains(" limit 5)")),
        "{staged}"
    );
}

#[test]
fn an_order_inside_max_is_dropped_and_the_top_k_bounds_it_as_without() {
    // `max` does not depend on the order of its values: its ORDER BY is dropped when it is built, as the original
    // drops it, so the top-k above the aggregation bounds it as it bounds a plain `max`.
    let catalogue = Catalogue::operators();
    let query = |aggregate: &str| {
        format!(
            "SELECT country, {aggregate} AS m FROM events GROUP BY country ORDER BY m DESC LIMIT 2"
        )
    };
    let text = |sql: &str| catalogue.physical(sql).expect("a plan").to_string();
    let maxima = |sql: &str| -> Vec<String> {
        let rows = catalogue.rows(sql);
        rows.iter().map(|row| row.rsplit('|').next().unwrap_or_default().to_owned()).collect()
    };
    let bounded = query("max(qty)");
    for ordered in [query("max(qty ORDER BY _id)"), query("max(qty ORDER BY _id DESC)")] {
        assert!(text(&ordered).contains(" top 2 DESC"), "{}", text(&ordered));
        assert_eq!(maxima(&ordered), maxima(&bounded));
    }
}
