//! The plans of the statements of `plans/`, compared with those of the reference server: the nodes, their expressions, their
//! rows and their costs.

mod support;

use support::analyze::check_analyzed;
use support::commands;
use support::explain::check_explained;
use support::{
    check_all, check_helpers, check_methods, check_mutable, check_nodes, check_odd, check_placed,
    check_placed_texts, check_predicates, check_search, check_statistics,
};

#[test]
fn scans() {
    check_all(include_str!("plans/scans.txt"));
}

#[test]
fn bitmaps() {
    check_all(include_str!("plans/bitmaps.txt"));
}

#[test]
fn groups_before_the_joins() {
    check_all(include_str!("plans/eager.txt"));
}

#[test]
fn what_tells_equal_texts_apart_waits_for_the_groups() {
    check_all(include_str!("plans/collations.txt"));
}

#[test]
fn joins_by_partitions() {
    check_all(include_str!("plans/partition_joins.txt"));
}

#[test]
fn groups_by_partitions() {
    check_all(include_str!("plans/partition_groups.txt"));
}

#[test]
fn min_and_max() {
    check_all(include_str!("plans/minmax.txt"));
}

#[test]
fn the_other_methods() {
    check_all(include_str!("plans/methods.txt"));
}

#[test]
fn the_methods_by_distance() {
    check_methods(include_str!("plans/vectors.txt"));
}

#[test]
fn statistics_of_several_columns() {
    check_statistics(include_str!("plans/stats.txt"));
}

#[test]
fn a_search_is_of_its_index_and_comes_by_its_score() {
    check_search(include_str!("plans/search.txt"));
}

#[test]
fn columns_that_are_not_kept() {
    check_all(include_str!("plans/generated.txt"));
}

#[test]
fn some_of_the_rows_of_a_table() {
    check_all(include_str!("plans/samples.txt"));
}

#[test]
fn the_columns_of_a_group_that_others_settle() {
    check_all(include_str!("plans/settled.txt"));
}

#[test]
fn a_helper_of_a_user_is_called() {
    check_helpers(include_str!("plans/helpers.txt"));
}

#[test]
fn odd_statistics_are_read() {
    check_odd(include_str!("plans/odd.txt"));
}

#[test]
fn functions_written_in_sql_in_the_from() {
    check_all(include_str!("plans/routines.txt"));
}

#[test]
fn what_the_policies_of_a_table_let_see() {
    check_all(include_str!("plans/policies.txt"));
}

#[test]
fn functions_of_the_catalog_written_in_sql() {
    check_all(include_str!("plans/mutable.txt"));
    check_mutable(include_str!("plans/mutable.txt"));
}

#[test]
fn plans_that_the_regression_files_found_different() {
    check_all(include_str!("plans/found.txt"));
}

#[test]
fn conditions_that_an_index_is_of() {
    check_all(include_str!("plans/indexes.txt"));
}

#[test]
fn what_each_node_reads_of_the_others() {
    check_all(include_str!("plans/refs.txt"));
}

#[test]
fn joins() {
    check_all(include_str!("plans/joins.txt"));
}

#[test]
fn subqueries() {
    check_all(include_str!("plans/subqueries.txt"));
}

#[test]
fn estimates() {
    check_all(include_str!("plans/estimates.txt"));
}

#[test]
fn tids() {
    check_all(include_str!("plans/tids.txt"));
}

#[test]
fn predicates() {
    check_predicates(include_str!("plans/predicates.txt"));
}

#[test]
fn conflicts() {
    check_all(include_str!("plans/conflicts.txt"));
}

#[test]
fn ranges() {
    check_all(include_str!("plans/ranges.txt"));
}

#[test]
fn windows() {
    check_all(include_str!("plans/windows.txt"));
}

#[test]
fn orders() {
    check_all(include_str!("plans/orders.txt"));
}

#[test]
fn geqo() {
    check_all(include_str!("plans/geqo.txt"));
}

#[test]
fn functions() {
    check_all(include_str!("plans/functions.txt"));
}

#[test]
fn set_functions() {
    check_all(include_str!("plans/setfuncs.txt"));
}

#[test]
fn grouping_sets() {
    check_all(include_str!("plans/groupingsets.txt"));
}

#[test]
fn partitions() {
    check_all(include_str!("plans/partitions.txt"));
}

#[test]
fn merges() {
    check_all(include_str!("plans/merge.txt"));
}

#[test]
fn set_operations() {
    check_all(include_str!("plans/setops.txt"));
}

#[test]
fn parallel() {
    check_all(include_str!("plans/parallel.txt"));
}

#[test]
fn what_reads_enough_rows_works_on_columns() {
    check_nodes(
        include_str!("plans/columns.txt"),
        &[
            ("select a, count(*) from big group by a", "CUSTOMSCAN\n  AGG\n    SEQSCAN"),
            ("select a, count(*) from mid group by a", "AGG\n  SEQSCAN"),
            ("select id from big where b < 5", "CUSTOMSCAN\n  SEQSCAN"),
            ("select id from big where f < 500", "SEQSCAN"),
            ("select id from big where b < 5 limit 3", "LIMIT\n  SEQSCAN"),
            ("select id, n from big order by f, id", "CUSTOMSCAN\n  SORT\n    SEQSCAN"),
            (
                "select big.id, mid.id from big join mid on big.a = mid.a",
                "CUSTOMSCAN\n  HASHJOIN\n    SEQSCAN\n    HASH\n      SEQSCAN",
            ),
            (
                "select big.id, mid.id from big join mid on big.a = mid.a limit 5",
                "LIMIT\n  HASHJOIN\n    SEQSCAN\n    HASH\n      SEQSCAN",
            ),
            ("select a, id from big order by f for update", "LOCKROWS\n  SORT\n    SEQSCAN"),
            (
                "select id, (select sum(a) from big where c > 'c2') from small",
                "SEQSCAN\nSubPlan 1\n  CUSTOMSCAN\n    AGG\n      SEQSCAN",
            ),
            ("select a, string_agg(c, ',') from big group by a", "AGG\n  SEQSCAN"),
            (
                "select count(*) from (select a from big order by n limit 10) x",
                "AGG\n  LIMIT\n    CUSTOMSCAN\n      SORT\n        SEQSCAN",
            ),
            (
                "select a, count(*) from big group by a having count(*) > 3 order by 2",
                "SORT\n  CUSTOMSCAN\n    AGG\n      SEQSCAN",
            ),
            (
                "select x.id, y.id from big x join big y on x.a = y.a",
                "MERGEJOIN\n  CUSTOMSCAN\n    SORT\n      SEQSCAN\n  SORT\n    SEQSCAN",
            ),
        ],
    );
}

#[test]
fn the_tables_of_several_nodes_have_plans_of_their_own() {
    check_placed(
        include_str!("plans/distributed.txt"),
        &[
            ("select id, c from big where f < 300", "REMOTESCAN"),
            ("select id from big where f < 300 and lower(c) = 'x'", "REMOTESCAN"),
            ("select id from big where lower(c) = 'x'", "SEQSCAN"),
            ("select a, sum(b) from big group by a", "AGG\n  REMOTESCAN\n    AGG\n      SEQSCAN"),
            (
                "select a, count(*), avg(n) from big where b > 10 group by a having count(*) > 3 order by a",
                "SORT\n  AGG\n    REMOTESCAN\n      AGG\n        SEQSCAN",
            ),
            ("select count(*) from wide", "AGG\n  REMOTESCAN\n    AGG\n      SEQSCAN"),
            ("select a, string_agg(c, ',') from big group by a", "AGG\n  SEQSCAN"),
            ("select * from keyed where id = 7", "INDEXSCAN"),
            (
                "select tiny.y, keyed.b from tiny join keyed on keyed.id = tiny.x",
                "LOOKUPJOIN\n  SEQSCAN\n  INDEXSCAN",
            ),
            (
                "select tiny.y, keyed.b from tiny left join keyed on keyed.id = tiny.x",
                "LOOKUPJOIN\n  SEQSCAN\n  INDEXSCAN",
            ),
            (
                "select mid.t, keyed.b from mid join keyed on keyed.id = mid.big_id where keyed.a < 50",
                "LOOKUPJOIN\n  SEQSCAN\n  INDEXSCAN",
            ),
            (
                "select big.id, mid.t from big join mid on big.a = mid.a",
                "GATHER\n  HASHJOIN\n    EXCHANGE\n      SEQSCAN\n    HASH\n      EXCHANGE\n        SEQSCAN",
            ),
            (
                "select id, a from big where f < 300 order by a, id",
                "GATHERMERGE\n  SORT\n    REMOTESCAN",
            ),
        ],
    );
}

#[test]
fn the_nodes_of_several_nodes_are_explained() {
    check_placed_texts(
        include_str!("plans/distributed.txt"),
        &[
            (
                "select id from big where f < 300 and lower(c) = 'x'",
                "Remote Scan on big\n  Remote Filter: (f < '300'::double precision)\n  Filter: (lower(c) = 'x'::text)",
            ),
            (
                "select a, sum(b) from big group by a",
                "Finalize HashAggregate\n  Group Key: a\n  ->  Remote Scan on big\n        ->  Partial HashAggregate\n              Group Key: a\n              ->  Seq Scan on big",
            ),
            (
                "select tiny.y, keyed.b from tiny join keyed on keyed.id = tiny.x",
                "Lookup Join\n  ->  Seq Scan on tiny\n  ->  Index Scan using keyed_pkey on keyed\n        Index Cond: (id = tiny.x)",
            ),
            (
                "select tiny.y, keyed.b from tiny left join keyed on keyed.id = tiny.x",
                "Lookup Left Join\n  ->  Seq Scan on tiny\n  ->  Index Scan using keyed_pkey on keyed\n        Index Cond: (id = tiny.x)",
            ),
            (
                "select big.id, mid.t from big join mid on big.a = mid.a",
                "Gather\n  Workers Planned: 4\n  ->  Hash Join\n        Hash Cond: (big.a = mid.a)\n        ->  Exchange\n              Hash Key: big.a\n              ->  Parallel Seq Scan on big\n        ->  Hash\n              ->  Exchange\n                    Hash Key: mid.a\n                    ->  Parallel Seq Scan on mid",
            ),
        ],
    );
}

#[test]
fn the_plans_of_the_reference_are_explained_as_it_does() {
    check_explained(include_str!("plans/explain.txt"));
}

#[test]
fn what_the_plans_of_the_reference_did_is_told_as_it_does() {
    check_analyzed(include_str!("plans/analyze.txt"));
}

#[test]
fn the_plans_of_a_statement_go_one_after_another() {
    commands::check_several_plans();
}

#[test]
fn a_statement_without_a_plan_says_so() {
    commands::check_no_plan();
}

#[test]
fn the_query_inside_a_command_is_explained() {
    commands::check_commands();
}

#[test]
fn the_execution_is_told_what_it_is_for() {
    commands::check_purposes();
}

#[test]
fn the_options_are_checked() {
    commands::check_options();
}

#[test]
fn the_settings_the_memory_and_the_times_are_told() {
    commands::check_the_rest_of_a_plan();
}

#[test]
fn the_rows_that_were_there_are_counted() {
    commands::check_conflicts(include_str!("plans/explain.txt"));
}

#[test]
fn a_trigger_of_a_constraint_has_its_name() {
    commands::check_constraints(include_str!("plans/explain.txt"));
}

#[test]
fn what_a_merge_did_is_told() {
    commands::check_merge(include_str!("plans/explain.txt"));
}

#[test]
fn a_wrapper_says_what_it_reads() {
    commands::check_foreign();
}

#[test]
fn a_wrapper_says_how_it_changes_its_tables() {
    commands::check_foreign_changes();
}

#[test]
fn the_blocks_and_the_log_are_told() {
    commands::check_usage(include_str!("plans/explain.txt"));
}

#[test]
fn a_tablespace_has_its_own_costs_of_a_page() {
    support::check_tablespaces(include_str!("plans/methods.txt"));
}
