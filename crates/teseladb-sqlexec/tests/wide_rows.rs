//! Rows wider than a step pays for, and empty batches between the others (025 FR-031, T212): every operator gives
//! the rows it gives with no limit on its steps when each step pays for a row at most, and skips the batches of no
//! rows its input hands it.

mod sql;

use std::rc::Rc;

use sql::{Catalogue, sorted, text_rows};
use teseladb_columns::array::{ArrayRef, Int64Array, RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlexec::stage::RangeInfo;

/// Rows in the table.
const ROWS: i64 = 60;

/// The table `wide` (`k`, `g`, `v` with nulls, `s` of 4 KiB in every fifth row) in batches of 20 rows with empty batches between them,
/// and the table `narrow` (`k`, `g`) of 12 rows.
fn catalogue() -> Catalogue {
    let schema = Rc::new(Schema::new(vec![
        Field::new("k", DataType::Int64, false),
        Field::new("g", DataType::Int64, false),
        Field::new("v", DataType::Int64, true),
        Field::new("s", DataType::Utf8, false),
    ]));
    let batch = |range: std::ops::Range<i64>| {
        let k: ArrayRef = Rc::new(Int64Array::from_iter_values(range.clone()));
        let g: ArrayRef = Rc::new(Int64Array::from_iter_values(range.clone().map(|i| i % 4)));
        let v: ArrayRef = Rc::new(Int64Array::from_iter(
            range.clone().map(|i| (i % 3 != 0).then_some(i * 7 % 50)),
        ));
        // Every fifth row is 4 KiB wide, the others a few bytes: a step pays for narrow rows and then stops before a
        // wide one.
        let s: ArrayRef = Rc::new(StringArray::from_iter_values(
            range.map(|i| format!("{:04}", i).repeat(if i % 5 == 2 { 1024 } else { 1 })),
        ));
        RecordBatch::try_new(Rc::clone(&schema), vec![k, g, v, s]).expect("a batch")
    };
    let empty = RecordBatch::new_empty(Rc::clone(&schema));
    let batches =
        vec![empty.clone(), batch(0..20), empty.clone(), batch(20..40), batch(40..ROWS), empty];
    let narrow_schema = Rc::new(Schema::new(vec![
        Field::new("k", DataType::Int64, false),
        Field::new("g", DataType::Int64, false),
    ]));
    let narrow = RecordBatch::try_new(
        Rc::clone(&narrow_schema),
        vec![
            Rc::new(Int64Array::from_iter_values((0..12).map(|i| i * 5))) as ArrayRef,
            Rc::new(Int64Array::from_iter_values((0..12).map(|i| i % 4))) as ArrayRef,
        ],
    )
    .expect("a batch");
    Catalogue::new()
        .with_table("wide", batches, vec![RangeInfo { id: 1, node: 0, rows: ROWS as u64 }])
        .with_table("narrow", vec![narrow], vec![RangeInfo { id: 2, node: 0, rows: 12 }])
}

/// Statements over the wide rows, one or more operators each.
const STATEMENTS: [&str; 37] = [
    "SELECT DISTINCT g, s FROM wide LIMIT 3",
    "SELECT g, max(s) AS m FROM wide GROUP BY g ORDER BY m DESC LIMIT 2",
    "SELECT s, unnest(make_array(k, v)) FROM wide",
    "SELECT g, s, count(*) FROM wide GROUP BY ROLLUP (g, s)",
    "SELECT k, s, sum(v) OVER (ORDER BY k ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM wide",
    "SELECT k, s, sum(v) OVER (PARTITION BY g ORDER BY k ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM wide",
    "SELECT k, s FROM wide WHERE v > 10",
    "SELECT s, k FROM wide ORDER BY k LIMIT 7",
    "SELECT g, s, count(*) FROM wide GROUP BY g, s",
    "SELECT w.k, n.k FROM wide AS w JOIN narrow AS n ON w.g = n.g AND w.v > n.k",
    "SELECT k, s FROM wide OFFSET 50",
    "SELECT k, sum(v) FILTER (WHERE v > 10) OVER (PARTITION BY g), count(*) FILTER (WHERE v > 20) OVER () FROM wide",
    "SELECT k, first_value(v) OVER (PARTITION BY g ORDER BY k ROWS BETWEEN 2 PRECEDING AND 1 FOLLOWING), \
     last_value(v) OVER (PARTITION BY g ORDER BY k ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING), \
     nth_value(v, 2) OVER (ORDER BY k ROWS BETWEEN 3 PRECEDING AND CURRENT ROW) FROM wide",
    "SELECT k, lead(v, 2) OVER (PARTITION BY g ORDER BY k), row_number() OVER (PARTITION BY g ORDER BY k), \
     dense_rank() OVER (ORDER BY g) FROM wide",
    "SELECT (SELECT max(k) FROM narrow) AS a, (SELECT max(k) FROM narrow) AS b, k FROM wide WHERE k < 3",
    "SELECT unnest(named_struct('a', k, 'b', v)), g FROM wide",
    "SELECT g, unnest(make_array(k, v)), unnest(named_struct('a', k, 'b', s)) FROM wide",
    "SELECT k, length(s) FROM wide WHERE v > 10",
    "SELECT k + 1, substr(s, 1, 8) FROM wide",
    "SELECT DISTINCT g FROM wide LIMIT 2",
    "SELECT g, max(v) AS m FROM wide GROUP BY g ORDER BY m DESC LIMIT 2",
    "SELECT g, min(k) AS m FROM wide GROUP BY g ORDER BY m LIMIT 3",
    "SELECT k, s FROM wide ORDER BY v, k LIMIT 5",
    "SELECT k FROM wide ORDER BY s DESC, k",
    "SELECT g, count(*), sum(v), max(s) FROM wide GROUP BY g",
    "SELECT k, sum(v) OVER (ORDER BY k ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM wide",
    "SELECT k, sum(v) OVER (PARTITION BY g ORDER BY k ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM wide",
    "SELECT k, rank() OVER (PARTITION BY g ORDER BY v) FROM wide",
    "SELECT k, unnest(make_array(k, v)) FROM wide",
    "SELECT g, v, count(*) FROM wide GROUP BY ROLLUP (g, v)",
    "SELECT w.k, n.k FROM wide AS w JOIN narrow AS n ON w.k = n.k",
    "SELECT w.k, n.k FROM wide AS w JOIN narrow AS n ON w.k < n.k AND n.k < 10",
    "SELECT k FROM wide UNION ALL SELECT k FROM narrow",
    "SELECT k FROM wide WHERE k IN (SELECT k FROM narrow)",
    "SELECT k FROM wide WHERE k NOT IN (SELECT k FROM narrow)",
    "SELECT k, s FROM wide LIMIT 3 OFFSET 41",
    "SELECT count(*), max(length(s)) FROM (SELECT DISTINCT s FROM wide) AS d",
];

#[test]
fn every_operator_gives_the_same_rows_when_a_step_pays_for_one_wide_row_at_most() {
    let catalogue = catalogue();
    for sql in STATEMENTS {
        let (whole, _) = catalogue.run_with(sql, None).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let whole = sorted(text_rows(&whole));
        assert!(!whole.is_empty(), "{sql}");
        for units in [1, 3, 13] {
            let (out, stats) = catalogue
                .run_with(sql, Some(units))
                .unwrap_or_else(|e| panic!("{sql} {units}: {e}"));
            assert_eq!(sorted(text_rows(&out)), whole, "{sql} {units}");
            assert_eq!(stats.over_budget, 0, "{sql} {units}: {stats:?}");
        }
    }
}
