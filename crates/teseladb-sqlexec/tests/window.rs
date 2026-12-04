//! The window functions (025 FR-051): the input sorted by the keys of the partitions and the order, each partition
//! evaluated with its frames `ROWS`, `RANGE` and `GROUPS`, a window without partition over the whole input, the same
//! rows under any budget, and a partition over the memory of the operator spilled and read twice, also for the values
//! picked with `IGNORE NULLS` or counted from the end of the frame: no window function of the node holds its
//! partition past the memory of the operator.

mod sql;

use std::collections::BTreeMap;

use sql::tables::{self, Event};
use sql::{Catalogue, env, sorted, text_rows};
use teseladb_columns::account::MemoryAccount;
use teseladb_sqlexec::operator::StatementEnv;

fn by_country() -> BTreeMap<&'static str, Vec<Event>> {
    let mut groups: BTreeMap<&str, Vec<Event>> = BTreeMap::new();
    for e in tables::events() {
        groups.entry(e.country).or_default().push(e);
    }
    groups
}

#[test]
fn rank_by_partition_numbers_the_rows_of_each_partition_in_their_order() {
    let catalogue = Catalogue::operators();
    let expected: usize = by_country().values().map(|rows| rows.len() * (rows.len() + 1) / 2).sum();
    let sql = "SELECT sum(r) FROM (SELECT rank() OVER (PARTITION BY country ORDER BY amount DESC, _id) AS r FROM events) AS w";
    assert_eq!(catalogue.rows(sql), vec![expected.to_string()]);
    let plan = catalogue.physical(sql).expect("a plan").to_string();
    assert!(plan.contains("Window") && plan.contains("Sort"), "{plan}");
}

#[test]
fn a_rows_frame_sums_the_rows_before_each_one() {
    let catalogue = Catalogue::operators();
    let mut expected: Vec<String> = Vec::new();
    for (country, mut rows) in by_country() {
        rows.sort_by_key(|e| e.id);
        for (i, e) in rows.iter().enumerate() {
            let sum: i64 = rows[i.saturating_sub(2)..=i].iter().map(|r| r.qty).sum();
            expected.push(format!("{country}|{}|{sum}", e.id));
        }
    }
    let sql = "SELECT country, _id, sum(qty) OVER (PARTITION BY country ORDER BY _id ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) FROM events";
    assert_eq!(sorted(catalogue.rows(sql)), sorted(expected));
}

#[test]
fn a_frame_between_two_preceding_or_two_following_rows_sums_them_and_one_whose_start_is_after_its_end_is_refused()
 {
    let catalogue = Catalogue::operators();
    let mut before: Vec<String> = Vec::new();
    let mut after: Vec<String> = Vec::new();
    for (country, mut rows) in by_country() {
        rows.sort_by_key(|e| e.id);
        let sum = |from: usize, to: usize| -> String {
            // The rows [from, to] of the partition, clipped to it; NULL when none is left.
            let to = to.min(rows.len().saturating_sub(1));
            if from > to || from >= rows.len() {
                return "NULL".to_owned();
            }
            rows[from..=to].iter().map(|r| r.qty).sum::<i64>().to_string()
        };
        for (i, e) in rows.iter().enumerate() {
            let back = if i >= 1 { sum(i.saturating_sub(3), i - 1) } else { "NULL".to_owned() };
            before.push(format!("{country}|{}|{back}", e.id));
            after.push(format!("{country}|{}|{}", e.id, sum(i + 1, i + 3)));
        }
    }
    let frame = |bounds: &str| {
        format!(
            "SELECT country, _id, sum(qty) OVER (PARTITION BY country ORDER BY _id ROWS BETWEEN {bounds}) FROM events"
        )
    };
    assert_eq!(sorted(catalogue.rows(&frame("3 PRECEDING AND 1 PRECEDING"))), sorted(before));
    assert_eq!(sorted(catalogue.rows(&frame("1 FOLLOWING AND 3 FOLLOWING"))), sorted(after));
    for bounds in [
        "1 PRECEDING AND 3 PRECEDING",
        "3 FOLLOWING AND 1 FOLLOWING",
        "1 FOLLOWING AND 1 PRECEDING",
        "1 FOLLOWING AND CURRENT ROW",
        "CURRENT ROW AND 1 PRECEDING",
    ] {
        let sql = frame(bounds);
        let error = catalogue.physical(&sql).expect_err("a start after the end");
        assert!(error.to_string().contains("Invalid window frame"), "{bounds}: {error}");
    }
}

#[test]
fn a_range_frame_sums_the_rows_whose_order_value_is_near() {
    let catalogue = Catalogue::operators();
    let mut expected: Vec<String> = Vec::new();
    for (country, rows) in by_country() {
        for e in &rows {
            let sum: i64 =
                rows.iter().filter(|r| r.ts >= e.ts - 100_000 && r.ts <= e.ts).map(|r| r.qty).sum();
            expected.push(format!("{country}|{}|{sum}", e.id));
        }
    }
    let sql = "SELECT country, _id, sum(qty) OVER (PARTITION BY country ORDER BY ts RANGE BETWEEN 100000 PRECEDING AND CURRENT ROW) FROM events";
    assert_eq!(sorted(catalogue.rows(sql)), sorted(expected));
}

#[test]
fn a_groups_frame_counts_the_rows_of_the_peer_groups_around_each_one() {
    let catalogue = Catalogue::operators();
    let mut by_device: BTreeMap<&str, Vec<Event>> = BTreeMap::new();
    for e in tables::events() {
        by_device.entry(e.device).or_default().push(e);
    }
    let mut expected: Vec<String> = Vec::new();
    for (device, rows) in by_device {
        for e in &rows {
            let count = rows.iter().filter(|r| r.qty == e.qty || r.qty == e.qty - 1).count();
            expected.push(format!("{device}|{}|{count}", e.id));
        }
    }
    // Every quantity from 1 to 9 is present in each device, so the previous group is the quantity minus one.
    let sql = "SELECT device, _id, count(*) OVER (PARTITION BY device ORDER BY qty GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM events";
    assert_eq!(sorted(catalogue.rows(sql)), sorted(expected));
}

#[test]
fn a_window_without_partition_runs_over_the_whole_input() {
    let catalogue = Catalogue::operators();
    let n = tables::events().len();
    let sql = "SELECT sum(r), count(l) FROM (SELECT row_number() OVER (ORDER BY amount, _id) AS r, lag(_id) OVER (ORDER BY amount, _id) AS l FROM events) AS w";
    assert_eq!(catalogue.rows(sql), vec![format!("{}|{}", n * (n + 1) / 2, n - 1)]);
}

#[test]
fn a_window_gives_the_same_rows_under_any_budget_without_overrunning_it() {
    let catalogue = Catalogue::operators();
    let sql =
        "SELECT country, _id, sum(amount) OVER (PARTITION BY country ORDER BY ts, _id) FROM events";
    let (expected, _) = catalogue.run_with(sql, None).expect("a run");
    for units in [1u64, 7, 97] {
        let (out, stats) = catalogue.run_with(sql, Some(units)).expect("a run");
        assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)), "{units}");
        assert_eq!(stats.over_budget, 0, "{units}: {stats:?}");
    }
}

#[test]
fn a_bounded_frame_streams_a_partition_larger_than_the_memory_of_the_operator() {
    let catalogue = Catalogue::operators();
    let small = env().with_operator_memory_limit(16 * 1024);
    let sql = "SELECT _id, sum(amount) OVER (ORDER BY _id ROWS BETWEEN 3 PRECEDING AND 2 FOLLOWING), row_number() OVER (ORDER BY _id), lag(_id, 2) OVER (ORDER BY _id) FROM events";
    let (expected, _) = catalogue.run_in(sql, None, &env()).expect("a run");
    let (out, stats) = catalogue.run_in(sql, Some(97), &small).expect("the frames are bounded");
    assert_eq!(text_rows(&out), text_rows(&expected));
    assert_eq!(stats.over_budget, 0, "{stats:?}");
}

#[test]
fn a_partition_is_evaluated_over_several_steps_within_the_budget() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT country, _id, sum(amount) OVER (PARTITION BY country ORDER BY ts, _id), rank() OVER (PARTITION BY country ORDER BY ts, _id) FROM events";
    let (expected, _) = catalogue.run_with(sql, None).expect("a run");
    for units in [7u64, 97] {
        let (out, stats) = catalogue.run_with(sql, Some(units)).expect("a run");
        assert_eq!(text_rows(&out), text_rows(&expected), "{units}");
        assert_eq!(stats.over_budget, 0, "{units}: {stats:?}");
        assert!(stats.most_units <= units + 1, "{units}: {stats:?}");
    }
}

/// Statements whose frames reach the end of the partition: aggregates over the whole partition, frames to its end
/// from a row before, at or after the current one, peers to the end, `ntile` and `percent_rank`, mixed with functions
/// of bounded frames.
const TO_THE_END: [&str; 4] = [
    "SELECT _id, sum(qty) OVER (ORDER BY _id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING), max(amount) OVER (), count(*) OVER () FROM events",
    "SELECT _id, sum(qty) OVER (ORDER BY _id ROWS BETWEEN 2 PRECEDING AND UNBOUNDED FOLLOWING), max(amount) OVER (ORDER BY _id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING), count(qty) OVER (ORDER BY _id ROWS BETWEEN 3 FOLLOWING AND UNBOUNDED FOLLOWING), ntile(7) OVER (ORDER BY _id), row_number() OVER (ORDER BY _id), lag(_id) OVER (ORDER BY _id) FROM events",
    "SELECT country, _id, sum(qty) OVER (PARTITION BY country ORDER BY qty RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING), percent_rank() OVER (PARTITION BY country ORDER BY qty), min(amount) OVER (PARTITION BY country), rank() OVER (PARTITION BY country ORDER BY qty) FROM events",
    "SELECT device, _id, sum(qty) FILTER (WHERE qty > 4) OVER (PARTITION BY device ORDER BY _id ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), ntile(1000) OVER (PARTITION BY device ORDER BY _id) FROM events",
];

#[test]
fn a_partition_whose_frames_reach_its_end_is_spilled_and_read_twice_with_the_same_rows() {
    let catalogue = Catalogue::operators();
    let small = env().with_operator_memory_limit(8 * 1024);
    for sql in TO_THE_END {
        let (expected, _) = catalogue.run_in(sql, None, &env()).expect("a run");
        for units in [None, Some(7u64), Some(97)] {
            let (out, stats) = catalogue
                .run_in(sql, units, &small)
                .unwrap_or_else(|e| panic!("{sql} at {units:?}: {e}"));
            assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)), "{sql} {units:?}");
            assert!(stats.io_requests > 0, "{sql}: the partitions are spilled");
            assert_eq!(stats.over_budget, 0, "{sql} {units:?}: {stats:?}");
        }
    }
}

#[test]
fn a_spilled_partition_holds_no_more_than_the_memory_of_the_operator() {
    let catalogue = Catalogue::operators();
    let sql = TO_THE_END[1];
    let account = teseladb_columns::account::MemoryAccount::new(1 << 34);
    // Batches of 1,024 rows: the limit of 8 KiB is that of one of them, and what the operator holds is measured
    // against it whatever the rows of a batch by default.
    let limited =
        teseladb_sqlexec::operator::StatementEnv::new(1_700_000_000_000_000, 42, account.clone())
            .with_batch_rows(1024)
            .with_operator_memory_limit(8 * 1024);
    catalogue.run_in(sql, Some(97), &limited).expect("a run");
    let peak = account.peak();
    let unlimited_account = teseladb_columns::account::MemoryAccount::new(1 << 34);
    let unlimited = teseladb_sqlexec::operator::StatementEnv::new(
        1_700_000_000_000_000,
        42,
        unlimited_account.clone(),
    )
    .with_batch_rows(1024);
    catalogue.run_in(sql, Some(97), &unlimited).expect("a run");
    assert!(peak < unlimited_account.peak(), "{peak} vs {}", unlimited_account.peak());
}

/// Statements whose frames reach the end of the partition and which held the partition before: `cume_dist` (peer
/// groups of ~330 rows and of over 1,000 rows, ascending and descending), `first_value`, `last_value` and `nth_value`
/// from a row, peers or groups to the end, and aggregates over `RANGE` and `GROUPS` frames starting at an offset
/// before or after the current row. The values picked are of the order column, or of `_id` ordered by `_id`, so ties
/// do not make them depend on the order of the peers.
const HELD_BEFORE: [&str; 4] = [
    "SELECT _id, cume_dist() OVER (ORDER BY qty / 5), cume_dist() OVER (ORDER BY qty), first_value(amount) OVER (ORDER BY _id ROWS BETWEEN 2 PRECEDING AND UNBOUNDED FOLLOWING), last_value(_id) OVER (ORDER BY _id ROWS BETWEEN 5 FOLLOWING AND UNBOUNDED FOLLOWING), nth_value(qty, 3) OVER (ORDER BY _id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT country, _id, first_value(qty) OVER (PARTITION BY country ORDER BY qty RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING), nth_value(qty, 100) OVER (PARTITION BY country ORDER BY qty GROUPS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), last_value(_id) OVER (PARTITION BY country ORDER BY _id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING), nth_value(_id, 2) OVER (PARTITION BY country ORDER BY _id ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT country, _id, sum(qty) OVER (PARTITION BY country ORDER BY ts RANGE BETWEEN 1000000 PRECEDING AND UNBOUNDED FOLLOWING), count(*) OVER (PARTITION BY country ORDER BY ts RANGE BETWEEN 500000 FOLLOWING AND UNBOUNDED FOLLOWING), max(amount) OVER (PARTITION BY country ORDER BY qty GROUPS BETWEEN 2 PRECEDING AND UNBOUNDED FOLLOWING), min(_id) OVER (PARTITION BY country ORDER BY qty GROUPS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT _id, sum(qty) OVER (ORDER BY ts DESC RANGE BETWEEN 2000000 PRECEDING AND UNBOUNDED FOLLOWING), avg(amount) OVER (ORDER BY qty DESC GROUPS BETWEEN 3 FOLLOWING AND UNBOUNDED FOLLOWING), cume_dist() OVER (ORDER BY qty DESC), first_value(qty) OVER (ORDER BY qty GROUPS BETWEEN 2 PRECEDING AND UNBOUNDED FOLLOWING), first_value(ts) OVER (ORDER BY ts RANGE BETWEEN 3000000 FOLLOWING AND UNBOUNDED FOLLOWING) FROM events",
];

#[test]
fn cume_dist_first_last_and_nth_value_and_offset_frames_to_the_end_are_spilled_with_the_same_rows()
{
    let catalogue = Catalogue::operators();
    let small = env().with_operator_memory_limit(8 * 1024);
    for sql in HELD_BEFORE {
        let (expected, _) = catalogue.run_in(sql, None, &env()).expect("a run");
        for units in [None, Some(7u64), Some(97)] {
            let (out, stats) = catalogue
                .run_in(sql, units, &small)
                .unwrap_or_else(|e| panic!("{sql} at {units:?}: {e}"));
            assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)), "{sql} {units:?}");
            assert!(stats.io_requests > 0, "{sql}: the partitions are spilled");
            assert_eq!(stats.over_budget, 0, "{sql} {units:?}: {stats:?}");
        }
    }
}

#[test]
fn cume_dist_over_spilled_peer_groups_is_the_share_of_rows_up_to_the_end_of_each_group() {
    let catalogue = Catalogue::operators();
    let small = env().with_operator_memory_limit(8 * 1024);
    let events = tables::events();
    let n = events.len() as f64;
    let mut expected: Vec<String> = Vec::new();
    for e in &events {
        let low = events.iter().filter(|r| r.qty / 5 <= e.qty / 5).count() as f64;
        let fine = events.iter().filter(|r| r.qty <= e.qty).count() as f64;
        expected.push(format!("{}|{:.4}|{:.4}", e.id, low / n, fine / n));
    }
    let sql = "SELECT _id, cume_dist() OVER (ORDER BY qty / 5), cume_dist() OVER (ORDER BY qty) FROM events";
    let (out, stats) = catalogue.run_in(sql, Some(97), &small).expect("spilled");
    assert!(stats.io_requests > 0, "the partition is spilled");
    assert_eq!(sorted(text_rows(&out)), sorted(expected));
}

/// Statements with `first_value`, `last_value` and `nth_value` with `IGNORE NULLS`, and `nth_value` counted from the
/// end of the frame (a negative `n`) or with `n` = 0, over frames to the end of the partition: the last ones that held
/// their partition. The first has runs of ~1,500 NULLs ordered by `_id`, longer than the groups the first pass notes;
/// the second has NULLs between most values; the third none.
const IGNORE_NULLS_AND_FROM_THE_END: [&str; 3] = [
    "SELECT _id, first_value(CASE WHEN _id % 1500 < 5 THEN _id END) IGNORE NULLS OVER (ORDER BY _id ROWS BETWEEN 2 PRECEDING AND UNBOUNDED FOLLOWING), nth_value(CASE WHEN _id % 1500 < 5 THEN _id END, 3) IGNORE NULLS OVER (ORDER BY _id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING), last_value(CASE WHEN _id % 1500 < 5 THEN _id END) IGNORE NULLS OVER (ORDER BY _id ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), nth_value(CASE WHEN _id % 1500 < 5 THEN _id END, -2) IGNORE NULLS OVER (ORDER BY _id ROWS BETWEEN 3 PRECEDING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT country, _id, first_value(CASE WHEN qty > 6 THEN _id END) IGNORE NULLS OVER (PARTITION BY country ORDER BY _id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING), nth_value(CASE WHEN qty > 6 THEN _id END, 2) IGNORE NULLS OVER (PARTITION BY country ORDER BY _id GROUPS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), last_value(CASE WHEN qty < 3 THEN _id END) IGNORE NULLS OVER (PARTITION BY country ORDER BY _id ROWS BETWEEN 10 FOLLOWING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT _id, nth_value(_id, -2) OVER (ORDER BY _id ROWS BETWEEN 2 PRECEDING AND UNBOUNDED FOLLOWING), nth_value(qty, -1) OVER (PARTITION BY country ORDER BY _id ROWS BETWEEN 5 FOLLOWING AND UNBOUNDED FOLLOWING), nth_value(_id, -40) OVER (PARTITION BY device ORDER BY _id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING), nth_value(_id, 0) OVER (ORDER BY _id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM events",
];

#[test]
fn values_picked_ignoring_nulls_or_counted_from_the_end_are_spilled_with_the_same_rows() {
    let catalogue = Catalogue::operators();
    let small = env().with_operator_memory_limit(8 * 1024);
    for sql in IGNORE_NULLS_AND_FROM_THE_END {
        let (expected, _) = catalogue.run_in(sql, None, &env()).expect("a run");
        for units in [None, Some(7u64), Some(97)] {
            let (out, stats) = catalogue
                .run_in(sql, units, &small)
                .unwrap_or_else(|e| panic!("{sql} at {units:?}: {e}"));
            assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)), "{sql} {units:?}");
            assert!(stats.io_requests > 0, "{sql}: the partitions are spilled");
            assert_eq!(stats.over_budget, 0, "{sql} {units:?}: {stats:?}");
        }
    }
}

#[test]
fn the_first_value_ignoring_nulls_is_the_first_value_that_is_not_null_from_the_frame_start() {
    // An oracle of its own, so a spilled run is not only compared with the run that holds the partition.
    let catalogue = Catalogue::operators();
    let small = env().with_operator_memory_limit(8 * 1024);
    let mut ids: Vec<i64> = tables::events().iter().map(|e| e.id).collect();
    ids.sort_unstable();
    let sparse = |id: i64| (id % 1500 < 5).then_some(id);
    let mut expected: Vec<String> = Vec::new();
    for (row, &id) in ids.iter().enumerate() {
        let first = ids[row.saturating_sub(2)..].iter().find_map(|&later| sparse(later));
        let last = ids[(row + 1).min(ids.len())..].iter().rev().find_map(|&later| sparse(later));
        let show = |value: Option<i64>| value.map_or_else(|| "NULL".to_owned(), |v| v.to_string());
        expected.push(format!("{id}|{}|{}", show(first), show(last)));
    }
    let sql = "SELECT _id, first_value(CASE WHEN _id % 1500 < 5 THEN _id END) IGNORE NULLS OVER (ORDER BY _id ROWS BETWEEN 2 PRECEDING AND UNBOUNDED FOLLOWING), last_value(CASE WHEN _id % 1500 < 5 THEN _id END) IGNORE NULLS OVER (ORDER BY _id ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING) FROM events";
    let (out, stats) = catalogue.run_in(sql, Some(97), &small).expect("spilled");
    assert!(stats.io_requests > 0, "the partition is spilled");
    assert_eq!(sorted(text_rows(&out)), sorted(expected));
}

#[test]
fn no_window_function_of_the_node_holds_its_partition_past_the_memory_of_the_operator() {
    // Every window function streams its bounded frames and spills a partition whose frames reach its end; the 146
    // of a held partition is left to a function the node does not have.
    let catalogue = Catalogue::operators();
    let small = env().with_operator_memory_limit(8 * 1024);
    let w = "OVER (ORDER BY _id ROWS BETWEEN 3 PRECEDING AND UNBOUNDED FOLLOWING)";
    let sql = format!(
        "SELECT _id, row_number() {w}, rank() {w}, dense_rank() {w}, percent_rank() {w}, cume_dist() {w}, ntile(3) {w}, lag(qty, 2) {w}, lead(qty) {w}, first_value(qty) IGNORE NULLS {w}, last_value(qty) {w}, nth_value(qty, 5) {w}, nth_value(qty, -5) IGNORE NULLS {w}, sum(qty) {w} FROM events"
    );
    let sql = sql.as_str();
    let (expected, _) = catalogue.run_in(sql, None, &env()).expect("a run");
    let (out, stats) = catalogue.run_in(sql, Some(97), &small).expect("no 146");
    assert!(stats.io_requests > 0, "the partition is spilled");
    assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)));
}

#[test]
fn spilled_partitions_read_back_in_batches_of_a_few_rows_give_the_rows_of_a_run_without_a_limit() {
    // One kilobyte of operator memory and batches of seven rows: every partition spills, comes back in many small
    // batches, and its values wait in queues sliced across them. Two peer groups of over a thousand rows (qty / 5)
    // follow each other, so the end of one large group leads to the end of the next; (qty + 3) / 5 has a small group
    // (qty 1) before a large one (2 to 6) that is not the last. `lead` by 20 rows streams beside the spilled
    // functions and has no value for rows read back a few at a time until 20 more come.
    let catalogue = Catalogue::operators();
    let tiny = env().with_operator_memory_limit(1024).with_batch_rows(7);
    let statements = [
        "SELECT _id, cume_dist() OVER (ORDER BY qty / 5), percent_rank() OVER (ORDER BY qty / 5), \
         sum(qty) OVER (ORDER BY qty / 5 RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM events",
        "SELECT _id, cume_dist() OVER (ORDER BY (qty + 3) / 5) FROM events",
        // Without an order every row of the partition is a peer of every other.
        "SELECT _id, cume_dist() OVER (), percent_rank() OVER (PARTITION BY country) FROM events",
        "SELECT _id, count(*) OVER (ORDER BY qty GROUPS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), \
         ntile(7) OVER (ORDER BY _id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING), \
         sum(qty) OVER (ORDER BY _id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING), \
         lead(_id, 20) OVER (ORDER BY _id) FROM events",
        "SELECT _id, first_value(_id) OVER (ORDER BY qty RANGE BETWEEN 1 PRECEDING AND UNBOUNDED FOLLOWING), \
         nth_value(_id, 3) OVER (ORDER BY _id ROWS BETWEEN 2 FOLLOWING AND UNBOUNDED FOLLOWING), \
         last_value(_id) OVER (PARTITION BY country ORDER BY _id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) \
         FROM events",
    ];
    for sql in statements {
        let (expected, _) = catalogue.run_in(sql, None, &env()).expect("a run without a limit");
        let expected = sorted(text_rows(&expected));
        for units in [Some(1), Some(13), None] {
            let (out, stats) = catalogue.run_in(sql, units, &tiny).expect("spilled");
            assert!(stats.io_requests > 0, "{sql}, {units:?}: the partitions are spilled");
            assert_eq!(sorted(text_rows(&out)), expected, "{sql}, {units:?}");
        }
    }
}

#[test]
fn partitions_of_one_row_spilled_give_their_empty_frames_and_their_ranks_as_held() {
    // An operator with no memory spills every partition, even of one row: a percent rank of zero, a frame that
    // starts past the only row (the aggregate's empty value, NULL for a pick), and the last value of the row itself.
    let catalogue = Catalogue::operators();
    let none = env().with_operator_memory_limit(1);
    let w = "OVER (PARTITION BY _id ORDER BY qty";
    let sql = format!(
        "SELECT _id, percent_rank() {w}), cume_dist() {w}), \
         sum(qty) {w} ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), \
         count(qty) {w} ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), \
         first_value(qty) {w} ROWS BETWEEN 1 FOLLOWING AND UNBOUNDED FOLLOWING), \
         last_value(qty) {w} ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) \
         FROM events WHERE _id <= 40"
    );
    let (expected, _) = catalogue.run_in(&sql, None, &env()).expect("a run");
    let (out, stats) = catalogue.run_in(&sql, Some(97), &none).expect("spilled");
    assert!(stats.io_requests > 0, "the partitions are spilled");
    assert_eq!(sorted(text_rows(&out)), sorted(text_rows(&expected)));
    let qty: BTreeMap<i64, i64> = tables::events().iter().map(|e| (e.id, e.qty)).collect();
    let one_row: Vec<String> =
        (1..=40).map(|id| format!("{id}|0.0000|1.0000|NULL|0|NULL|{}", qty[&id])).collect();
    assert_eq!(sorted(text_rows(&out)), sorted(one_row));
}

/// `RANGE` frames to the end of the partition whose start is an offset from an order value that is unsigned and
/// smaller than the offset, NULL, or so near the edge of its type that moving it by the offset overflows, ascending
/// and descending, before and after the current row.
const RANGE_EDGES: [&str; 6] = [
    "SELECT _id, sum(qty) OVER (ORDER BY CAST(qty AS BIGINT UNSIGNED) RANGE BETWEEN 5 PRECEDING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT _id, count(qty) OVER (ORDER BY CASE WHEN qty > 3 THEN ts END RANGE BETWEEN 1000 PRECEDING AND UNBOUNDED FOLLOWING), first_value(_id) OVER (ORDER BY CASE WHEN qty > 3 THEN ts END, _id ROWS BETWEEN 2 PRECEDING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT _id, sum(qty) OVER (ORDER BY 9223372036854775790 + qty RANGE BETWEEN 100 FOLLOWING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT _id, sum(qty) OVER (ORDER BY 9223372036854775790 + qty DESC RANGE BETWEEN 100 PRECEDING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT _id, sum(qty) OVER (ORDER BY -9223372036854775790 - qty RANGE BETWEEN 100 PRECEDING AND UNBOUNDED FOLLOWING) FROM events",
    "SELECT _id, sum(qty) OVER (ORDER BY -9223372036854775790 - qty DESC RANGE BETWEEN 100 FOLLOWING AND UNBOUNDED FOLLOWING) FROM events",
];

#[test]
fn range_starts_at_the_edges_of_their_types_are_spilled_with_the_rows_held_partitions_give() {
    let catalogue = Catalogue::operators();
    let tiny = env().with_operator_memory_limit(1024).with_batch_rows(7);
    for sql in RANGE_EDGES {
        let held = catalogue.run_in(sql, None, &env());
        for units in [Some(13), None] {
            let spilled = catalogue.run_in(sql, units, &tiny);
            match (&held, spilled) {
                (Ok((expected, _)), Ok((out, stats))) => {
                    assert!(stats.io_requests > 0, "{sql}: the partitions are spilled");
                    assert_eq!(
                        sorted(text_rows(&out)),
                        sorted(text_rows(expected)),
                        "{sql} {units:?}"
                    );
                }
                (held, spilled) => panic!("{sql} {units:?}: held {held:?}, spilled {spilled:?}"),
            }
        }
    }
}

#[test]
fn frames_the_second_pass_cannot_follow_are_refused_when_planned() {
    // A frame cannot start at the end of the partition, and a RANGE offset needs one order key: the two-pass
    // evaluation of a spilled partition never meets either.
    let catalogue = Catalogue::operators();
    for sql in [
        "SELECT sum(qty) OVER (ORDER BY _id ROWS BETWEEN UNBOUNDED FOLLOWING AND UNBOUNDED FOLLOWING) FROM events",
        "SELECT sum(qty) OVER (ORDER BY ts, _id RANGE BETWEEN 10 FOLLOWING AND UNBOUNDED FOLLOWING) FROM events",
    ] {
        assert!(catalogue.physical(sql).is_err(), "{sql}");
    }
    // Nor can a frame end before the start of the partition or start after its end.
    for bounds in ["3 PRECEDING AND UNBOUNDED PRECEDING", "UNBOUNDED FOLLOWING AND 3 FOLLOWING"] {
        let sql = format!("SELECT sum(qty) OVER (ORDER BY _id ROWS BETWEEN {bounds}) FROM events");
        assert!(catalogue.physical(&sql).is_err(), "{sql}");
    }
}

#[test]
fn nth_value_counted_far_from_the_end_ends_with_146_at_the_statement_limit_instead_of_growing() {
    // `nth_value(x, -n)` keeps the last `n` values of a spilled partition: with `n` past its rows, every value, some
    // 1.8 MB of long strings here. What a picker keeps counts in the statement's account, which ends it with 146.
    let catalogue = Catalogue::operators();
    let frame = "OVER (ORDER BY _id ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING)";
    let value = "concat(repeat(device, 300), _id)";
    let near = format!("SELECT _id, nth_value({value}, -2) {frame} FROM events");
    let far = format!("SELECT _id, nth_value({value}, -1000000) {frame} FROM events");
    let with_limit = |limit: usize| {
        let account = MemoryAccount::new(limit);
        // Batches of 1,024 rows, which the megabyte between the two peaks was measured with.
        let env = StatementEnv::new(1_700_000_000_000_000, 42, account.clone())
            .with_batch_rows(1024)
            .with_operator_memory_limit(8 * 1024);
        (account, env)
    };
    let peak = |sql: &str| {
        let (account, env) = with_limit(1 << 34);
        let (_, stats) = catalogue.run_in(sql, Some(97), &env).expect("a run without a limit");
        assert!(stats.io_requests > 0, "{sql}: the partition is spilled");
        account.peak()
    };
    let (near_peak, far_peak) = (peak(&near), peak(&far));
    assert!(
        far_peak > near_peak + (1 << 20),
        "the values kept are counted: {far_peak} vs {near_peak}"
    );
    let limit = near_peak + (far_peak - near_peak) / 2;
    let (_, env) = with_limit(limit);
    catalogue.run_in(&near, Some(97), &env).expect("two values fit");
    let (_, env) = with_limit(limit);
    let error = catalogue.run_in(&far, Some(97), &env).expect_err("past the statement's limit");
    assert_eq!(teseladb_sqlexec::error::code_of(&error), Some(146), "{error}");
}
