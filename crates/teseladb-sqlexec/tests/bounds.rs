//! No step works on all the accumulated input (025 FR-027): a probe row of a hash join with more matches than its
//! budget gives them over several steps, and the result is the same under any budget; an aggregation whose states
//! grow with the strings it takes in spills before it holds more than the operator's limit; an aggregation without
//! keys, which cannot spill, fails with 146 only past the limit of its statement.

mod sql;

use sql::{Catalogue, sorted, tables, text_rows};
use teseladb_columns::account::MemoryAccount;
use teseladb_sqlexec::error::{EXCEEDED_MEMORY_LIMIT, code_of};
use teseladb_sqlexec::operator::StatementEnv;

#[test]
fn a_probe_row_with_many_matches_gives_them_over_several_steps() {
    let catalogue = Catalogue::operators();
    // Each row of one side matches every row of its country on the other: hundreds of matches per probe row.
    let sql = "SELECT a._id, b._id FROM events AS a JOIN events AS b ON a.country = b.country WHERE a._id < 40";
    let (expected, _) = catalogue.run_with(sql, None).expect("a run");
    let events = tables::events();
    let pairs: usize = events
        .iter()
        .filter(|a| a.id < 40)
        .map(|a| events.iter().filter(|b| b.country == a.country).count())
        .sum();
    assert_eq!(text_rows(&expected).len(), pairs);
    for units in [7u64, 97] {
        let (out, stats) = catalogue.run_with(sql, Some(units)).expect("a run");
        assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)), "{units}");
        assert_eq!(stats.over_budget, 0, "{units}: {stats:?}");
        assert!(stats.most_units <= units + 1, "{units}: {stats:?}");
    }
}

/// Aggregations whose states grow with the strings they take in: a list per group (`array_agg`) and one long string
/// per group (`max`).
const VARIABLE_STATES: [&str; 2] = [
    "SELECT user_id, cardinality(array_agg(concat(repeat(device, 300), _id))) FROM events GROUP BY user_id",
    "SELECT user_id, max(concat(repeat(country, 300), _id)) FROM events GROUP BY user_id",
];

#[test]
fn an_aggregation_whose_states_grow_with_long_strings_spills_before_passing_the_operator_limit() {
    // Some 1.8 MB of strings go into 300 groups; their states were weighed at a few dozen bytes per group, so the
    // aggregation held them all under a limit of 64 KiB. Weighed by the strings taken in, it spills.
    let catalogue = Catalogue::operators();
    for sql in VARIABLE_STATES {
        let unlimited_account = MemoryAccount::new(1 << 34);
        let unlimited = StatementEnv::new(1_700_000_000_000_000, 42, unlimited_account.clone());
        let (expected, _) = catalogue.run_in(sql, Some(97), &unlimited).expect("a run");
        for units in [None, Some(7u64), Some(97)] {
            let account = MemoryAccount::new(1 << 34);
            let limited = StatementEnv::new(1_700_000_000_000_000, 42, account.clone())
                .with_operator_memory_limit(64 << 10);
            let (out, stats) = catalogue
                .run_in(sql, units, &limited)
                .unwrap_or_else(|e| panic!("{sql} at {units:?}: {e}"));
            assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)), "{sql} {units:?}");
            assert!(stats.io_requests > 0, "{sql} {units:?}: the states spill");
            if units == Some(97) {
                assert!(
                    account.peak() < unlimited_account.peak(),
                    "{sql}: {} vs {}",
                    account.peak(),
                    unlimited_account.peak()
                );
            }
        }
    }
}

/// An aggregation without keys whose one list state grows with the strings it takes in: some 1.8 MB of them.
const KEYLESS_LIST: &str =
    "SELECT cardinality(array_agg(concat(repeat(device, 300), _id))) FROM events";

#[test]
fn an_aggregation_without_keys_past_the_operator_limit_is_bound_only_by_the_statement_limit() {
    // Decision of the main session on C6's question: one group cannot spill, so the operator's limit does not end
    // it with 146; it holds its state up to the statement's limit.
    let catalogue = Catalogue::operators();
    let (expected, _) = catalogue.run_in(KEYLESS_LIST, Some(97), &sql::env()).expect("a run");
    assert_eq!(text_rows(&expected).len(), 1);
    for units in [None, Some(7u64), Some(97)] {
        let account = MemoryAccount::new(1 << 34);
        let limited = StatementEnv::new(1_700_000_000_000_000, 42, account.clone())
            .with_operator_memory_limit(64 << 10);
        let (out, _) = catalogue
            .run_in(KEYLESS_LIST, units, &limited)
            .unwrap_or_else(|e| panic!("{units:?}: the operator limit alone ended it: {e}"));
        assert_eq!(text_rows(&out), text_rows(&expected), "{units:?}");
        assert!(account.peak() > 64 << 10, "{units:?}: the state was held past the operator limit");
    }
}

#[test]
fn an_aggregation_without_keys_past_the_statement_limit_fails_with_exceeded_memory_limit() {
    let catalogue = Catalogue::operators();
    let small = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(256 << 10))
        .with_operator_memory_limit(64 << 10);
    let error = catalogue
        .run_in(KEYLESS_LIST, Some(97), &small)
        .expect_err("1.8 MB of strings do not fit in a statement of 256 KiB");
    assert_eq!(code_of(&error), Some(EXCEEDED_MEMORY_LIMIT), "{error}");
}

#[test]
fn an_aggregation_without_keys_fails_with_146_only_past_the_limit_of_its_statement() {
    // One group cannot spill: some 1.8 MB of strings in it pass an operator limit of 64 KiB, and the aggregation
    // goes on; only the statement's limit stops it (FR-034), as the original stops when its pool is full.
    let catalogue = Catalogue::operators();
    let sql = "SELECT cardinality(array_agg(concat(repeat(device, 300), _id))) FROM events";
    for units in [None, Some(97u64)] {
        let roomy = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34))
            .with_operator_memory_limit(64 << 10);
        let (out, _) = catalogue
            .run_in(sql, units, &roomy)
            .unwrap_or_else(|e| panic!("only the statement's limit stops it ({units:?}): {e}"));
        assert_eq!(text_rows(&out), vec![tables::events().len().to_string()]);
        let tight = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(256 << 10))
            .with_operator_memory_limit(64 << 10);
        let error = catalogue.run_in(sql, units, &tight).expect_err("past the statement's limit");
        assert_eq!(teseladb_sqlexec::error::code_of(&error), Some(146), "{error}");
    }
}

#[test]
fn a_group_that_cannot_be_split_is_bounded_by_the_statement_limit_only() {
    // One group's list is larger than the operator's limit of 64 KiB: a spilled partition merged back cannot split
    // it, so it may pass that limit, like the one group of an aggregation without keys. Under a statement limit of
    // 10 MiB the statement ends; under 6 MiB it fails with 146 for the statement's limit, not the operator's. (It
    // ends from 8 MiB up and fails from 7.5 MiB down: the keys, one number each, are kept as their values.)
    let catalogue = Catalogue::operators();
    let sql = VARIABLE_STATES[0];
    let run = |statement_mib: usize| {
        let env =
            StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(statement_mib << 20))
                .with_operator_memory_limit(64 << 10);
        catalogue.run_in(sql, None, &env)
    };
    let (out, stats) = run(10).unwrap_or_else(|e| panic!("{sql}: {e}"));
    assert!(stats.io_requests > 0, "the states spill");
    let (expected, _) = catalogue.run_with(sql, None).expect("a run");
    assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)));
    let error = run(6).expect_err("past the statement's limit");
    assert_eq!(teseladb_sqlexec::error::code_of(&error), Some(146), "{error}");
    assert!(error.to_string().contains("the statement holds"), "{error}");
}

#[test]
fn a_partition_of_an_aggregation_is_given_by_stretches_within_the_budget() {
    let catalogue = Catalogue::operators();
    // One group per event: each of the 16 partitions holds about 190 groups to give.
    let sql = "SELECT _id, sum(amount), count(*) FROM events GROUP BY _id";
    let (expected, _) = catalogue.run_with(sql, None).expect("a run");
    assert_eq!(text_rows(&expected).len(), tables::events().len());
    for units in [7u64, 97] {
        let (out, stats) = catalogue.run_with(sql, Some(units)).expect("a run");
        assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)), "{units}");
        assert!(stats.most_units <= units + 1, "{units}: {stats:?}");
    }
}

#[test]
fn a_row_whose_list_is_longer_than_the_budget_is_unnested_over_several_steps() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT k, unnest(l) FROM (SELECT 1 AS k, range(0, 3000) AS l) AS t";
    let (expected, _) = catalogue.run_with(sql, None).expect("a run");
    assert_eq!(text_rows(&expected).len(), 3000);
    for units in [1u64, 7, 97] {
        let (out, stats) = catalogue.run_with(sql, Some(units)).expect("a run");
        assert_eq!(out, expected, "{units}: the batches do not depend on the budget");
        assert_eq!(stats.over_budget, 0, "{units}: {stats:?}");
        // The one row with the list of 3,000 values costs some 376 units where it is built (one row is always let
        // through); its 3,000 output rows must not go out in one step.
        assert!(stats.most_units <= units + 400, "{units}: {stats:?}");
    }
}

#[test]
fn an_outer_probe_row_resumed_across_steps_is_given_alone_only_without_a_match() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT a._id, count(b._id) FROM events AS a LEFT JOIN events AS b ON a.country = b.country AND b.amount > a.amount * 10 WHERE a._id < 60 GROUP BY a._id";
    let events = tables::events();
    let expected: Vec<String> = events
        .iter()
        .filter(|a| a.id < 60)
        .map(|a| {
            let n = events
                .iter()
                .filter(|b| b.country == a.country && b.amount > a.amount * 10.0)
                .count();
            format!("{}|{n}", a.id)
        })
        .collect();
    for units in [3u64, 7, 97] {
        let (out, stats) = catalogue.run_with(sql, Some(units)).expect("a run");
        assert_eq!(sorted(text_rows(&out)), sorted(expected.clone()), "{units}");
        assert_eq!(stats.over_budget, 0, "{units}: {stats:?}");
    }
}
