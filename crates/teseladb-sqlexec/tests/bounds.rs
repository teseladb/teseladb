//! No step works on all the accumulated input (025 FR-027): a probe row of a hash join with more matches than its
//! budget gives them over several steps, and the result is the same under any budget.

mod sql;

use sql::{Catalogue, sorted, tables, text_rows};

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
