//! The statistics of a field built from the values of a large range give what the sort that
//! serialized both values at each comparison gave, and pause while they build (010 FR-029).
//! Their time is measured by the sustained load with its profile, not by a test.

use teseladb_bson::Value;
use teseladb_plan::logical::compare_values;
use teseladb_plan::stats::FieldStats;

/// The values of a field of `n` documents: numbers in index order or shuffled, and strings.
fn values(n: i64, shuffled: bool, strings: bool) -> Vec<Value> {
    (0..n)
        .map(|i| {
            let k = if shuffled { (i * 7919 + 13) % n } else { i };
            if strings { Value::String(format!("user-{:08}", k / 3)) } else { Value::Int64(k / 3) }
        })
        .collect()
}

/// The old way: a stable sort by [`compare_values`] and the runs of equal values.
fn old_runs(mut v: Vec<Value>) -> usize {
    v.sort_by(compare_values);
    let mut runs = 0;
    let mut last: Option<Value> = None;
    for x in v {
        if last.as_ref().is_none_or(|l| !compare_values(l, &x).is_eq()) {
            runs += 1;
            last = Some(x);
        }
    }
    runs
}

#[test]
fn a_large_field_counts_the_distinct_values_the_sort_counted_and_pauses_while_it_builds() {
    for (n, shuffled, strings) in
        [(200_000, false, false), (200_000, true, false), (200_000, true, true)]
    {
        let v = values(n, shuffled, strings);
        let old = old_runs(v.clone());
        let mut pauses = 0u64;
        let new = FieldStats::build_pausing(v, &mut || pauses += 1);
        assert_eq!(new.distinct as usize, old, "n={n} shuffled={shuffled} strings={strings}");
        assert!(pauses > 0, "n={n} shuffled={shuffled} strings={strings}: no pause");
    }
}
