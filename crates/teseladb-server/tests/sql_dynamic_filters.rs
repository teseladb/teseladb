//! 025 T110 (FR-052, frame `SqlFilter`): the bounds of a join's build side and the threshold of a top-k reach the
//! fragments that still read; the rows outside them are not sent, and the pieces planned after the filter carry it
//! to the scan, which may rule out blocks with it.

mod sql_frag_host;

use std::rc::Rc;

use sql_frag_host::*;
use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_io::peer::SqlFrame;
use teseladb_server::sql_filters::DynamicFilter;
use teseladb_server::sql_fragments::{FragmentRun, Outcome, Progress};
use teseladb_sqlexec::fragment::{Literal, OutKind};

fn batch() -> RecordBatch {
    let schema = Rc::new(Schema::new(vec![
        Field::new("n", DataType::Int64, false),
        Field::new("s", DataType::Utf8, false),
    ]));
    let n: ArrayRef = Rc::new(Int64Array::from_iter_values(0..10));
    let s: ArrayRef = Rc::new(StringArray::from_iter_values((0..10).map(|v| format!("k{v}"))));
    RecordBatch::try_new(schema, vec![n, s]).expect("a batch")
}

fn ints(batch: &RecordBatch) -> Vec<i64> {
    batch.column(0).as_any().downcast_ref::<Int64Array>().expect("ints").values().to_vec()
}

fn filter(column: &str, low: Option<Literal>, high: Option<Literal>) -> DynamicFilter {
    DynamicFilter { column: column.into(), low, high, values: None }
}

#[test]
fn a_filter_reads_back_as_it_was_written() {
    let written = DynamicFilter {
        column: "o_custkey".into(),
        low: Some(Literal::Int64(-3)),
        high: Some(Literal::Float64(9.5)),
        values: Some(vec![Literal::Utf8("a".into()), Literal::Null, Literal::Boolean(true)]),
    };
    let bytes = written.encode().expect("encoded");
    assert_eq!(DynamicFilter::decode("o_custkey", &bytes).expect("decoded"), written);
    DynamicFilter::decode("c", &[1, 2, 3]).expect_err("not a filter");
}

#[test]
fn the_bounds_of_a_join_keep_the_rows_between_them() {
    let kept = filter("n", Some(Literal::Int64(3)), Some(Literal::Int64(6))).apply(&batch());
    assert_eq!(ints(&kept.expect("applied")), vec![3, 4, 5, 6]);
    let listed = DynamicFilter {
        column: "s".into(),
        low: None,
        high: None,
        values: Some(vec![Literal::Utf8("k2".into()), Literal::Utf8("k7".into())]),
    };
    assert_eq!(ints(&listed.apply(&batch()).expect("applied")), vec![2, 7]);
}

#[test]
fn the_threshold_of_a_top_k_keeps_the_rows_that_may_still_enter() {
    let top = filter("n", None, Some(Literal::Int64(1))).apply(&batch()).expect("applied");
    assert_eq!(ints(&top), vec![0, 1]);
    // A bound of another numeric type is cast to the column's.
    let cast = filter("n", Some(Literal::Float64(8.0)), None).apply(&batch()).expect("applied");
    assert_eq!(ints(&cast), vec![8, 9]);
}

#[test]
fn a_filter_on_a_column_the_batch_lacks_keeps_every_row() {
    let kept = filter("missing", Some(Literal::Int64(3)), None).apply(&batch()).expect("applied");
    assert_eq!(kept.num_rows(), 10);
}

#[test]
fn a_filter_that_reaches_a_fragment_drops_the_rows_it_still_reads_and_goes_to_its_scan() {
    let mut host = Host::new(10_000, 1_000);
    let mut fragment =
        FragmentRun::open(COORDINATOR, frame(&spec(OutKind::Gather, 1), 0), &mut host)
            .expect("opened");
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    assert_eq!(run(&mut fragment, &mut host, &mut exchange, 30), None);
    let before = exchange.numbers();
    let bound = filter("n", None, Some(Literal::Int64(4_999)));
    let frame = SqlFrame::Filter {
        statement: STATEMENT,
        fragment: 0,
        column: "n".into(),
        filter: bound.encode().expect("encoded"),
    };
    fragment.on_frame(&frame).expect("taken");
    assert_eq!(fragment.filters(), std::slice::from_ref(&bound));
    let progress = run(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    let after = exchange.numbers();
    assert!(after.iter().all(|&n| n <= 4_999), "nothing over the bound after it came");
    let mut all = before;
    all.extend(after);
    all.sort_unstable();
    assert_eq!(all, (0..5_000).collect::<Vec<_>>());
    let planned = host.planned.borrow();
    assert!(planned.first().is_some_and(Vec::is_empty), "the first piece came before the filter");
    assert_eq!(planned.last(), Some(&vec![bound]), "the last piece's scan has it");
}

/// FR-039, FR-052: under `EXPLAIN ANALYZE`, the rows of a fragment's top operator are those it sent: what a dynamic
/// filter that came while a piece was read drops after the operators does not count.
#[test]
fn the_rows_a_fragment_counts_are_those_its_dynamic_filters_let_through() {
    let mut host = Host::new(10_000, 1_000);
    let mut analyzed = spec(OutKind::Gather, 1);
    analyzed.statement.analyze = true;
    let mut fragment =
        FragmentRun::open(COORDINATOR, frame(&analyzed, 0), &mut host).expect("opened");
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    assert_eq!(run(&mut fragment, &mut host, &mut exchange, 30), None);
    let bound = filter("n", None, Some(Literal::Int64(4_999)));
    let frame = SqlFrame::Filter {
        statement: STATEMENT,
        fragment: 0,
        column: "n".into(),
        filter: bound.encode().expect("encoded"),
    };
    fragment.on_frame(&frame).expect("taken");
    let progress = run(&mut fragment, &mut host, &mut exchange, 100_000);
    assert_eq!(progress, Some(Progress::Ended(Outcome::Done)));
    let sent = exchange.numbers().len() as u64;
    assert_eq!(sent, 5_000);
    let top = fragment.counters().operators.last().copied().expect("a top operator");
    assert_eq!(top.rows, sent, "{:?}", fragment.counters());
}
