//! 025 T110 (FR-052, frame `SqlFilter`): the bounds of a join's build side and the threshold of a top-k reach the
//! fragments that still read; the rows outside them are not sent, and the pieces planned after the filter carry it
//! to the scan, which may rule out blocks with it.
#![cfg(target_os = "linux")]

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

/// 025 FR-052: a fragment whose range is one piece plans it as it opens, before any bound can come (sql_join_filters
/// on a node: every fragment's filter came with no piece left to plan). The piece being read takes a filter that comes
/// after its planning at its next step, so its scan rules out the blocks it has left; the rows it still sends are
/// those the filter keeps.
#[test]
fn a_piece_planned_before_a_filter_takes_it_at_its_next_step() {
    let mut host = Host::new(10_000, 10_000);
    let mut fragment =
        FragmentRun::open(COORDINATOR, frame(&spec(OutKind::Gather, 1), 0), &mut host)
            .expect("opened");
    assert_eq!(fragment.pieces().len(), 1, "the range is one piece");
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    assert_eq!(run(&mut fragment, &mut host, &mut exchange, 10), None);
    let planned = host.planned.borrow().clone();
    assert_eq!(planned, vec![Vec::<DynamicFilter>::new()], "planned before the filter");
    let steps_before = host.live_steps.borrow().len();
    assert!(steps_before > 0 && host.live_steps.borrow().iter().all(|&n| n == 0));
    let before = exchange.numbers();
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
    // No piece was planned again: the one being read saw the filter from its next step on.
    assert_eq!(host.planned.borrow().len(), 1);
    let steps = host.live_steps.borrow();
    assert!(steps.len() > steps_before, "the piece went on after the filter");
    assert!(steps[steps_before..].iter().all(|&n| n == 1), "{steps:?}");
    let after = exchange.numbers();
    assert!(after.iter().all(|&n| n <= 4_999), "nothing over the bound after it came");
    let mut all = before;
    all.extend(after);
    all.sort_unstable();
    assert_eq!(all, (0..5_000).collect::<Vec<_>>());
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

/// The rows of a batch whose one column `c` is `data` that `filter` keeps.
fn kept(filter: &DynamicFilter, data: ArrayRef) -> usize {
    let schema = Rc::new(Schema::new(vec![Field::new("c", data.data_type().clone(), true)]));
    let batch = RecordBatch::try_new(schema, vec![data]).expect("a batch");
    filter.apply(&batch).expect("applied").num_rows()
}

/// 025 FR-052: a filter never drops a row a join could match. Its NULL bounds, NaNs and bounds of a type the column's
/// values are not compared with as the join compared them are left out; a bound of another numeric type is cast
/// without losing a row; an empty list (a build side without keys) keeps none; NULL keys never match.
#[test]
fn a_filter_never_drops_a_row_its_join_could_match() {
    let ints: ArrayRef = Rc::new(Int64Array::from(vec![Some(1), Some(2), Some(3), None, Some(7)]));
    let on = |low: Option<Literal>, high: Option<Literal>, values: Option<Vec<Literal>>| {
        DynamicFilter { column: "c".into(), low, high, values }
    };
    // NULL bounds: nothing is known.
    assert_eq!(kept(&on(Some(Literal::Null), Some(Literal::Null), None), Rc::clone(&ints)), 5);
    // A NaN bound is no bound.
    assert_eq!(kept(&on(Some(Literal::Float64(f64::NAN)), None, None), Rc::clone(&ints)), 5);
    // Doubles over integers: the cast loses the fraction toward zero, so 1.5 ..= 3.5 keeps 1, 2 and 3 (more than the
    // bounds, never less), and the NULL key goes.
    let between = on(Some(Literal::Float64(1.5)), Some(Literal::Float64(3.5)), None);
    assert_eq!(kept(&between, Rc::clone(&ints)), 3);
    let negative = on(Some(Literal::Float64(-0.5)), Some(Literal::Float64(1.0)), None);
    assert_eq!(kept(&negative, Rc::clone(&ints)), 1);
    // Text bounds over numbers, numbers over text: the join compared them after a cast the filter does not know.
    assert_eq!(kept(&on(Some(Literal::Utf8("5".into())), None, None), Rc::clone(&ints)), 5);
    let texts: ArrayRef = Rc::new(StringArray::from(vec![Some("07"), Some("10"), None]));
    assert_eq!(kept(&on(None, Some(Literal::Int64(8)), None), Rc::clone(&texts)), 3);
    // A list with one value of another kind travels whole or not at all.
    let mixed = on(None, None, Some(vec![Literal::Int64(2), Literal::Utf8("x".into())]));
    assert_eq!(kept(&mixed, Rc::clone(&ints)), 5);
    assert_eq!(
        kept(&on(None, None, Some(vec![Literal::Int64(2), Literal::Int64(7)])), Rc::clone(&ints)),
        2
    );
    // A build side without keys: no probe row matches.
    assert_eq!(kept(&on(None, None, Some(Vec::new())), ints), 0);
}

/// The bounds of a build side travel as a filter on the probe side's column; a NaN or NULL bound does not travel,
/// and the bounds of an empty build side keep no row.
#[test]
fn the_bounds_of_a_build_side_become_the_filter_of_its_probe_column() {
    use teseladb_sqlexec::join::KeyBounds;
    use teseladb_sqlplan::common::ScalarValue;
    let bounds = KeyBounds {
        column: "o_custkey".into(),
        low: Some(ScalarValue::Int64(Some(4))),
        high: Some(ScalarValue::Int64(Some(9))),
        values: Some(vec![ScalarValue::Int64(Some(4)), ScalarValue::Int64(Some(9))]),
    };
    let filter = DynamicFilter::of_bounds(&bounds).expect("a filter");
    assert_eq!(filter.column, "o_custkey");
    assert_eq!((filter.low, filter.high), (Some(Literal::Int64(4)), Some(Literal::Int64(9))));
    assert_eq!(filter.values, Some(vec![Literal::Int64(4), Literal::Int64(9)]));
    let nan = KeyBounds {
        column: "x".into(),
        low: Some(ScalarValue::Float64(Some(f64::NAN))),
        high: Some(ScalarValue::Float64(Some(f64::NAN))),
        values: None,
    };
    assert_eq!(DynamicFilter::of_bounds(&nan), None);
    let empty = KeyBounds { column: "x".into(), low: None, high: None, values: Some(Vec::new()) };
    let none = DynamicFilter::of_bounds(&empty).expect("a filter that keeps none");
    assert_eq!(none.apply(&batch_of("x", 10)).expect("applied").num_rows(), 0);
}

fn batch_of(column: &str, rows: i64) -> RecordBatch {
    let schema = Rc::new(Schema::new(vec![Field::new(column, DataType::Int64, false)]));
    let values: ArrayRef = Rc::new(Int64Array::from_iter_values(0..rows));
    RecordBatch::try_new(schema, vec![values]).expect("a batch")
}

/// The partitions of a keyed stage each send the bounds of their part of the build side; the coordinator's union
/// keeps every row any of them keeps, and a partition without keys adds nothing.
#[test]
fn the_union_of_the_partitions_bounds_keeps_what_each_keeps() {
    let part = |low: i64, high: i64| DynamicFilter {
        column: "k".into(),
        low: Some(Literal::Int64(low)),
        high: Some(Literal::Int64(high)),
        values: Some(vec![Literal::Int64(low), Literal::Int64(high)]),
    };
    let empty =
        DynamicFilter { column: "k".into(), low: None, high: None, values: Some(Vec::new()) };
    let joined = part(10, 20).union(&part(3, 12)).union(&empty);
    assert_eq!(
        (joined.low.clone(), joined.high.clone()),
        (Some(Literal::Int64(3)), Some(Literal::Int64(20)))
    );
    assert_eq!(
        joined.values,
        Some(vec![Literal::Int64(10), Literal::Int64(20), Literal::Int64(3), Literal::Int64(12)])
    );
    assert_eq!(empty.union(&part(1, 2)), part(1, 2));
    // A partition whose bounds could not travel widens the union to every row.
    let wide = DynamicFilter { column: "k".into(), low: None, high: None, values: None };
    let all = part(1, 2).union(&wide);
    assert_eq!((all.low, all.high, all.values), (None, None, None));
    // What a partition sends names it; a filter of the coordinator names none.
    let bytes = part(1, 2).encode_from(7).expect("encoded");
    assert_eq!(DynamicFilter::part_of(&bytes), Some(7));
    assert_eq!(DynamicFilter::decode("k", &bytes).expect("decoded"), part(1, 2));
    assert_eq!(DynamicFilter::part_of(&part(1, 2).encode().expect("encoded")), None);
}

/// A fragment drops the rows a filter rules out where its scan reads them when the filter's column is a column of
/// its scan, by its name or through a projection that only names it; never under a partial half or a limit, whose
/// rows are not the scan's.
#[test]
fn a_filter_goes_down_to_the_scan_only_on_a_column_the_scan_reads() {
    use teseladb_sqlexec::fragment::{ExprSpec, PartialSpec};
    let bound = filter("n", Some(Literal::Int64(3)), None);
    let plain = spec(OutKind::Gather, 1);
    assert_eq!(bound.on_scan(&plain), Some(bound.clone()));
    let mut renamed = plain.clone();
    renamed.project = vec![("m".into(), ExprSpec::Column("n".into()))];
    let on_m = DynamicFilter { column: "m".into(), ..bound.clone() };
    assert_eq!(on_m.on_scan(&renamed), Some(bound.clone()));
    let mut computed = plain.clone();
    computed.project = vec![(
        "m".into(),
        ExprSpec::Call {
            name: "+".into(),
            args: vec![ExprSpec::Column("n".into()), ExprSpec::Literal(Literal::Int64(1))],
        },
    )];
    assert_eq!(on_m.on_scan(&computed), None);
    let mut limited = plain.clone();
    limited.scan.limit = Some(10);
    assert_eq!(bound.on_scan(&limited), None);
    let mut partial = plain.clone();
    partial.partial = Some(PartialSpec::TopK { order: Vec::new(), limit: 3 });
    assert_eq!(bound.on_scan(&partial), None);
    assert_eq!(filter("other", Some(Literal::Int64(3)), None).on_scan(&plain), None);
}

/// The bounds of a filter become the query filter of the scan, whose zone maps rule out blocks; a bound of a type
/// the column is not compared with gives none.
#[test]
fn the_bounds_of_a_filter_become_the_query_filter_of_its_scan() {
    use teseladb_bson::{Document, Value};
    let schema = Schema::new(vec![
        Field::new("n", DataType::Int64, true),
        Field::new("s", DataType::Utf8, true),
    ]);
    let bounded = filter("n", Some(Literal::Int64(3)), Some(Literal::Int64(9)));
    let want = Document::new().with(
        "$and",
        vec![
            Value::from(Document::new().with("n", Document::new().with("$gte", 3_i64))),
            Value::from(Document::new().with("n", Document::new().with("$lte", 9_i64))),
        ],
    );
    assert_eq!(bounded.prefilter(&schema), Some(want));
    let low = filter("n", Some(Literal::Int64(3)), None);
    assert_eq!(
        low.prefilter(&schema),
        Some(Document::new().with("n", Document::new().with("$gte", 3_i64)))
    );
    assert_eq!(filter("s", Some(Literal::Int64(3)), None).prefilter(&schema), None);
    assert_eq!(filter("missing", Some(Literal::Int64(3)), None).prefilter(&schema), None);
}

/// FR-052: a filter that comes while the first pieces of a fragment are away (FR-045) goes with every piece that
/// leaves after it, and those pieces send no row outside it; the pieces that left before it are read without it, and
/// the fragment loses no row the filter keeps.
#[test]
fn the_pieces_that_leave_after_a_filter_carry_it_and_send_only_what_it_keeps() {
    let mut host = Host::new(10_000, 1_000).with_queue(usize::MAX);
    let mut fragment =
        FragmentRun::open(COORDINATOR, frame(&spec(OutKind::Gather, 1), 0), &mut host)
            .expect("opened");
    let mut exchange = Exchange::new(1, 1);
    exchange.open(&mut fragment);
    let env = sql_frag_host::env();
    let step = |fragment: &mut FragmentRun, host: &mut Host, exchange: &mut Exchange| {
        let mut out = Vec::new();
        let progress = fragment.step(host, &env, 1_000, &mut out);
        exchange.carry(fragment, out).expect("carried");
        progress
    };
    // The first pieces leave before the filter.
    let mut early = Vec::new();
    while early.is_empty() {
        step(&mut fragment, &mut host, &mut exchange);
        early = host.take_queued();
    }
    assert!(early.iter().all(|piece| piece.filters.is_empty()));
    let bound = filter("n", None, Some(Literal::Int64(4_999)));
    let frame = SqlFrame::Filter {
        statement: STATEMENT,
        fragment: 0,
        column: "n".into(),
        filter: bound.encode().expect("encoded"),
    };
    fragment.on_frame(&frame).expect("taken");
    let mut ended = None;
    let mut after = 0;
    for piece in early {
        for out in host.read_away(&piece) {
            fragment.on_piece(out);
        }
    }
    for _ in 0..100_000 {
        if let Progress::Ended(outcome) = step(&mut fragment, &mut host, &mut exchange) {
            ended = Some(outcome);
            break;
        }
        for piece in host.take_queued() {
            assert_eq!(piece.filters, vec![bound.clone()], "a piece that left after the filter");
            after += 1;
            for out in host.read_away(&piece) {
                fragment.on_piece(out);
            }
        }
    }
    assert_eq!(ended, Some(Outcome::Done));
    assert!(after >= 8, "{after} pieces left after the filter");
    // The pieces that left before it hold numbers under the bound: every number sent is one the filter keeps, once.
    assert_eq!(exchange.numbers(), (0..5_000).collect::<Vec<_>>());
}

/// 025 FR-052: the threshold of a top-k comes again each time it tightens; the fragment keeps the newest one on that
/// side of that column, and keeps a join's bounds beside it.
#[test]
fn a_tighter_threshold_of_a_top_k_takes_the_place_of_the_one_before() {
    let mut host = Host::new(10_000, 1_000);
    let mut fragment =
        FragmentRun::open(COORDINATOR, frame(&spec(OutKind::Gather, 1), 0), &mut host)
            .expect("opened");
    let send = |fragment: &mut FragmentRun, filter: &DynamicFilter| {
        let frame = SqlFrame::Filter {
            statement: STATEMENT,
            fragment: 0,
            column: filter.column.clone(),
            filter: filter.encode().expect("encoded"),
        };
        fragment.on_frame(&frame).expect("taken");
    };
    let join = filter("n", Some(Literal::Int64(10)), Some(Literal::Int64(9_000)));
    let first = filter("n", None, Some(Literal::Int64(700)));
    let tighter = filter("n", None, Some(Literal::Int64(40)));
    let least = filter("n", Some(Literal::Int64(3)), None);
    send(&mut fragment, &join);
    send(&mut fragment, &first);
    send(&mut fragment, &tighter);
    send(&mut fragment, &least);
    assert_eq!(fragment.filters(), &[join, tighter, least]);
    assert!(filter("n", None, Some(Literal::Int64(1))).supersedes(&first));
    assert!(!filter("m", None, Some(Literal::Int64(1))).supersedes(&first));
    assert!(!filter("n", Some(Literal::Int64(1)), None).supersedes(&first));
}

/// 025 FR-052: the top-k of the coordinator and that of each piece send their thresholds to the same set of a
/// fragment. One looser than the threshold the set has changes nothing, so that the tightest of them stands; the
/// threshold a piece's top-k sends becomes a filter of the set by its column.
#[test]
fn a_looser_threshold_does_not_take_the_place_of_a_tighter_one() {
    use std::cell::RefCell;

    use teseladb_server::sql_filters::{LiveFilters, SharedFilters, threshold_sink};
    use teseladb_sqlexec::join::KeyBounds;
    use teseladb_sqlplan::common::ScalarValue;

    let most = |n: i64| filter("n", None, Some(Literal::Int64(n)));
    let least = |n: i64| filter("n", Some(Literal::Int64(n)), None);
    let mut live = LiveFilters::default();
    live.take(most(40));
    live.take(least(3));
    let seen = live.generation();
    // Looser on either side: the set and what its pieces saw of it stay.
    live.take(most(700));
    live.take(least(1));
    assert_eq!(live.filters(), &[most(40), least(3)]);
    assert_eq!(live.generation(), seen);
    // Tighter: each takes the place of the one of its side.
    live.take(most(7));
    live.take(least(5));
    assert_eq!(live.filters(), &[most(7), least(5)]);
    assert_eq!(live.generation(), seen + 2);
    assert!(most(700).looser_than(&most(40)) && !most(40).looser_than(&most(700)));
    assert!(least(1).looser_than(&least(3)) && !least(3).looser_than(&least(1)));
    assert!(!most(40).looser_than(&most(40)), "the same bound again is no looser");
    // Bounds of two types do not compare: the newer stands, as before.
    assert!(!filter("n", None, Some(Literal::Float64(9.5))).looser_than(&most(40)));

    // A set that starts with the filters a piece left its fragment with, and the sink of the piece's top-k.
    let shared: SharedFilters = Rc::new(RefCell::new(LiveFilters::with(&[most(40)])));
    let sink = threshold_sink(&shared);
    let bound = |n: i64| KeyBounds {
        column: "n".into(),
        low: None,
        high: Some(ScalarValue::Int64(Some(n))),
        values: None,
    };
    (sink.0)(&[bound(90)]);
    assert_eq!(shared.borrow().filters(), &[most(40)], "looser than the one it left with");
    (sink.0)(&[bound(9)]);
    assert_eq!(shared.borrow().filters(), &[most(9)]);
    assert_eq!(shared.borrow().generation(), 1);
}

/// 025 FR-052: under a partial half, a filter reaches the scan only where what it drops changes nothing the
/// coordinator gives: on a key of the groups of a partial aggregation, and on the first key of a partial top-k that
/// puts nulls last (where a top-k's threshold comes); never under a limit.
#[test]
fn a_filter_reaches_the_scan_under_a_partial_half_only_where_it_drops_whole_groups_or_rows_past_a_top_k()
 {
    use teseladb_sqlexec::fragment::{ExprSpec, OrderSpec, PartialSpec};
    let bound = filter("n", None, Some(Literal::Int64(40)));
    let order = |nulls_first, column: &str| PartialSpec::TopK {
        order: vec![OrderSpec {
            expr: ExprSpec::Column(column.into()),
            descending: false,
            nulls_first,
        }],
        limit: 5,
    };
    let mut top = spec(OutKind::Gather, 1);
    top.partial = Some(order(false, "n"));
    assert_eq!(bound.on_scan(&top), Some(bound.clone()));
    top.partial = Some(order(true, "n"));
    assert_eq!(bound.on_scan(&top), None);
    let mut grouped = spec(OutKind::Gather, 1);
    grouped.partial = Some(PartialSpec::Aggregate {
        group_by: vec![("g".into(), ExprSpec::Column("n".into()))],
        aggregates: Vec::new(),
        top: None,
    });
    let on_group = filter("g", Some(Literal::Int64(1)), None);
    assert_eq!(on_group.on_scan(&grouped).map(|f| f.column), Some("n".to_owned()));
    assert_eq!(bound.on_scan(&grouped), None, "n is no key of the groups it sends");
    let mut limited = spec(OutKind::Gather, 1);
    limited.scan.limit = Some(10);
    assert_eq!(bound.on_scan(&limited), None);
}

fn bytes_of(doc: teseladb_bson::Document) -> Vec<u8> {
    doc.to_bytes().expect("a document")
}

#[test]
fn bytes_and_typed_values_read_back_as_they_were_written() {
    let written = DynamicFilter {
        column: "b".into(),
        low: Some(Literal::Binary(vec![0, 1, 2])),
        high: Some(Literal::Typed { data_type: "Date32".into(), row: vec![9, 8, 7] }),
        values: None,
    };
    let bytes = written.encode().expect("encoded");
    assert_eq!(DynamicFilter::decode("b", &bytes).expect("decoded"), written);
}

#[test]
fn a_filter_with_a_32_bit_integer_reads_as_a_64_bit_one() {
    use teseladb_bson::{Document, Value};
    let bytes = bytes_of(Document::new().with("lo", Value::Int32(5)));
    let filter = DynamicFilter::decode("n", &bytes).expect("decoded");
    assert_eq!(filter.low, Some(Literal::Int64(5)));
    assert_eq!((filter.high, filter.values), (None, None));
}

#[test]
fn a_filter_whose_list_is_not_an_array_is_refused() {
    use teseladb_bson::{Document, Value};
    let bytes = bytes_of(Document::new().with("in", Value::Int64(1)));
    DynamicFilter::decode("n", &bytes).expect_err("a list that is no array");
}

#[test]
fn a_filter_with_a_value_of_a_kind_no_literal_has_is_refused() {
    use teseladb_bson::{Document, Value};
    let date = bytes_of(Document::new().with("hi", Value::DateTime(0)));
    DynamicFilter::decode("n", &date).expect_err("a date is no literal");
    let listed = bytes_of(Document::new().with("in", vec![Value::Int64(1), Value::DateTime(0)]));
    DynamicFilter::decode("n", &listed).expect_err("one bad value spoils the list");
}

#[test]
fn a_typed_value_without_its_type_or_its_row_is_refused() {
    use teseladb_bson::{Document, Value};
    let no_row = Document::new().with("t", "Date32");
    DynamicFilter::decode("n", &bytes_of(Document::new().with("lo", no_row))).expect_err("no row");
    let no_type = Document::new().with("row", Value::Binary { subtype: 0, bytes: vec![1] });
    DynamicFilter::decode("n", &bytes_of(Document::new().with("lo", no_type)))
        .expect_err("no type");
    let text_row = Document::new().with("t", "Date32").with("row", "x");
    DynamicFilter::decode("n", &bytes_of(Document::new().with("lo", text_row)))
        .expect_err("a row that is no bytes");
}

#[test]
fn an_empty_filter_document_has_no_bound_and_keeps_every_row() {
    let filter =
        DynamicFilter::decode("n", &bytes_of(teseladb_bson::Document::new())).expect("decoded");
    assert_eq!(filter, DynamicFilter { column: "n".into(), low: None, high: None, values: None });
    assert_eq!(ints(&filter.apply(&batch()).expect("applied")), (0..10).collect::<Vec<_>>());
}

#[test]
fn a_filter_with_both_bounds_on_a_column_the_batch_lacks_keeps_every_row() {
    let filter = filter("absent", Some(Literal::Int64(3)), Some(Literal::Int64(4)));
    assert_eq!(ints(&filter.apply(&batch()).expect("applied")), (0..10).collect::<Vec<_>>());
}

#[test]
fn a_bound_of_another_kind_or_null_or_nan_is_left_out_and_keeps_its_rows() {
    // A text bound on a number column: SQL would cast the key, so the bound keeps every row.
    let text = filter("n", Some(Literal::Utf8("5".into())), Some(Literal::Int64(6)));
    assert_eq!(ints(&text.apply(&batch()).expect("applied")), (0..=6).collect::<Vec<_>>());
    let null = filter("n", Some(Literal::Null), None);
    assert_eq!(ints(&null.apply(&batch()).expect("applied")).len(), 10);
    let nan = filter("n", None, Some(Literal::Float64(f64::NAN)));
    assert_eq!(ints(&nan.apply(&batch()).expect("applied")).len(), 10);
}

#[test]
fn a_fractional_bound_on_an_integer_column_keeps_every_integer_it_keeps() {
    let kept = filter("n", Some(Literal::Float64(2.0)), Some(Literal::Float64(4.9)));
    assert_eq!(ints(&kept.apply(&batch()).expect("applied")), vec![2, 3, 4]);
}

#[test]
fn a_list_with_a_value_that_does_not_cast_keeps_every_row() {
    let listed = DynamicFilter {
        column: "n".into(),
        low: None,
        high: None,
        values: Some(vec![Literal::Int64(2), Literal::Utf8("x".into())]),
    };
    assert_eq!(ints(&listed.apply(&batch()).expect("applied")).len(), 10, "all or none");
}

#[test]
fn a_filter_with_bounds_and_a_list_keeps_the_rows_inside_both() {
    let both = DynamicFilter {
        column: "n".into(),
        low: Some(Literal::Int64(3)),
        high: Some(Literal::Int64(8)),
        values: Some(vec![Literal::Int64(1), Literal::Int64(4), Literal::Int64(8)]),
    };
    assert_eq!(ints(&both.apply(&batch()).expect("applied")), vec![4, 8]);
}

#[test]
fn the_part_of_a_filter_that_is_not_bson_or_names_no_partition_is_none() {
    use teseladb_bson::{Document, Value};
    assert_eq!(DynamicFilter::part_of(&[1, 2, 3]), None);
    let negative = bytes_of(Document::new().with("part", Value::Int64(-1)));
    assert_eq!(DynamicFilter::part_of(&negative), None);
    let text = bytes_of(Document::new().with("part", "3"));
    assert_eq!(DynamicFilter::part_of(&text), None);
    let small = bytes_of(Document::new().with("part", Value::Int32(4)));
    assert_eq!(DynamicFilter::part_of(&small), Some(4));
}

#[test]
fn the_union_of_bounds_that_do_not_compare_has_no_such_bound() {
    let number = filter("k", Some(Literal::Int64(1)), Some(Literal::Int64(5)));
    let text = filter("k", Some(Literal::Utf8("a".into())), Some(Literal::Utf8("z".into())));
    let joined = number.union(&text);
    assert_eq!((joined.low, joined.high, joined.values), (None, None, None));
    // One side without a bound leaves the union without it.
    let low_only = filter("k", Some(Literal::Int64(1)), None);
    let joined = low_only.union(&number);
    assert_eq!((joined.low, joined.high), (Some(Literal::Int64(1)), None));
}

#[test]
fn the_union_of_lists_past_the_most_values_has_no_list() {
    use teseladb_sqlexec::join::MOST_IN_VALUES;
    let most = i64::try_from(MOST_IN_VALUES).expect("a small limit");
    let list = |from: i64| DynamicFilter {
        column: "k".into(),
        low: None,
        high: None,
        values: Some((from..from + most).map(Literal::Int64).collect()),
    };
    let joined = list(0).union(&list(1));
    assert_eq!(joined.values, None, "a list past the limit keeps every row");
    let same = list(0).union(&list(0));
    assert_eq!(same.values.map(|v| v.len()), Some(MOST_IN_VALUES), "a value is listed once");
}

#[test]
fn a_filter_with_both_bounds_or_a_list_supersedes_nothing() {
    let both = filter("n", Some(Literal::Int64(1)), Some(Literal::Int64(2)));
    let high = filter("n", None, Some(Literal::Int64(3)));
    assert!(!both.supersedes(&high));
    assert!(!high.supersedes(&both));
    let listed =
        DynamicFilter { column: "n".into(), low: None, high: None, values: Some(Vec::new()) };
    assert!(!listed.supersedes(&listed));
}
