//! An aggregation read by an index whose documents lie together (010 FR-034): the entries of
//! the index are read alone, and the span of their document keys in each partition is folded
//! where its documents are stored. The answer is the one of the same pipeline read by the index
//! in one place (a command with `let` variables never splits). A span that holds much else
//! passes its cap: the aggregation is then read by its index plan, and the next ones by that
//! index do not try the spans.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_wire::commands::{Ctx, RunsOutcome, Shared, index_runs, run};
use teseladb_wire::ops::{Guarded, Op, op_type};

const DB: &str = "db";
const DOCS: i32 = 4000;
/// The values of `k`: each is of one document in forty, all over the collection.
const KINDS: i32 = 40;

/// Runs `cmd` as the node runs a client's command, through the operation's guard, with the
/// node's `shared` state, which remembers the indexes whose documents lie apart.
fn guarded(m: &mut Mem, shared: &Shared, cmd: Document) -> Document {
    let op = Op {
        conn: 1,
        client: None,
        metadata: None,
        app_name: None,
        op: op_type("command"),
        ns: "db.c".to_owned(),
        command: Document::new(),
        started_ms: 0,
        deadline_ms: None,
        killed: false,
        interrupt: None,
        user: None,
        tenant: 0,
        privileges: None,
        roles: None,
        desc: None,
        progress: None,
        metrics: None,
    };
    let id = teseladb_wire::commands::hot::of(shared).ops.begin(op);
    let mut g = Guarded::new(m, shared, id);
    let r = run(&mut Ctx { backend: &mut g, shared, db: DB, cmd: &cmd })
        .expect("a command of the module");
    match r {
        Ok(d) => d,
        Err(e) => e.to_document(),
    }
}

fn s(x: &str) -> Value {
    Value::from(x)
}

fn d(pairs: &[(&str, Value)]) -> Value {
    Value::Document(doc(pairs))
}

/// Collection `c` over four partitions, with `{_id: i, v: 10 i, k: i mod 40}` for 4,000 values
/// of `i` and an index on `v` and another on `k`. The documents of a range of `v` have their
/// keys together in each partition; those of a value of `k` lie all over it.
fn loaded(shared: &Shared) -> Mem {
    loaded_over(shared, 4)
}

/// [`loaded`] over `partitions` partitions; with one, the collection's document keys carry the
/// hash bucket of their `_id`.
fn loaded_over(shared: &Shared, partitions: u8) -> Mem {
    let mut m = Mem::new();
    m.partitions = partitions;
    let r = guarded(&mut m, shared, doc(&[("create", s("c"))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m.partitions = 1;
    let indexes = vec![
        d(&[("key", d(&[("v", 1.into())])), ("name", s("v_1"))]),
        d(&[("key", d(&[("k", 1.into())])), ("name", s("k_1"))]),
    ];
    // A catalog change, which does not read the partitions: as the module runs it alone.
    let r = m.run(DB, doc(&[("createIndexes", s("c")), ("indexes", Value::Array(indexes))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let docs: Vec<Value> = (0..DOCS)
        .map(|i| {
            let quarters = Value::Double(f64::from(i) / 4.0);
            let fields = [
                ("_id", i.into()),
                ("v", (i * 10).into()),
                ("k", (i % KINDS).into()),
                ("x", quarters),
            ];
            d(&fields)
        })
        .collect();
    let r = guarded(&mut m, shared, doc(&[("insert", s("c")), ("documents", Value::Array(docs))]));
    assert_eq!(field(&r, "n"), &Value::Int32(DOCS), "{r:?}");
    m.folds_runs = true;
    m
}

/// How many documents `filter` keeps and the sum of their `v`, by an aggregation that can
/// split; with `let` variables it never does, and reads by its index in one place.
fn sums(m: &mut Mem, shared: &Shared, filter: Value, with_let: bool) -> Vec<Value> {
    let group =
        d(&[("_id", Value::Null), ("n", d(&[("$sum", 1.into())])), ("s", d(&[("$sum", s("$v"))]))]);
    grouped(m, shared, (filter, group), with_let)
}

/// The output of `[{$match: filter}, {$group: group}]`, which splits unless `with_let`.
fn grouped(
    m: &mut Mem,
    shared: &Shared,
    (filter, group): (Value, Value),
    with_let: bool,
) -> Vec<Value> {
    let pipeline = vec![d(&[("$match", filter)]), d(&[("$group", group)])];
    let mut cmd =
        doc(&[("aggregate", s("c")), ("pipeline", Value::Array(pipeline)), ("cursor", d(&[]))]);
    if with_let {
        cmd.insert("let", doc(&[("unused", 1.into())]));
    }
    let r = guarded(m, shared, cmd);
    match field(&r, "cursor.firstBatch") {
        Value::Array(a) => a.clone(),
        other => panic!("no batch in {r:?}: {other:?}"),
    }
}

fn outcome(of: RunsOutcome) -> u64 {
    let at = RunsOutcome::ALL.iter().position(|o| *o == of).expect("an outcome");
    index_runs()[at]
}

#[test]
fn an_aggregation_by_an_index_whose_documents_lie_together_folds_their_spans() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    // The last 200 documents: the end of each partition.
    let from = DOCS - 200;
    let filter = || d(&[("v", d(&[("$gte", (from * 10).into())]))]);
    let one_place = sums(&mut m, &shared, filter(), true);
    let want: i32 = (from..DOCS).map(|i| i * 10).sum();
    assert_eq!(one_place, vec![d(&[("_id", Value::Null), ("n", 200.into()), ("s", want.into())])]);
    assert_eq!(m.runs_asked, 0, "a command with variables never splits");

    let folded = outcome(RunsOutcome::Folded);
    let split = sums(&mut m, &shared, filter(), false);
    assert_eq!(split, one_place);
    assert_eq!((m.runs_asked, m.runs_folded, m.runs_left), (1, 1, 0));
    // Only the documents of the entries were examined: each partition's span holds no other.
    assert_eq!(m.runs_examined, 200);
    assert!(outcome(RunsOutcome::Folded) > folded);
}

/// The entries of the index scan are read in one trip to each partition (010 FR-034): the fold
/// wants them all, and in chunks of 256 each chunk was a trip over every partition, half the
/// time of the aggregation (002 run n2i). A scan of 2,000 entries takes the reads of one of 200,
/// which fits in a chunk: the planner's own reads and one of the entries in each partition.
#[test]
fn the_entries_of_an_index_scan_whose_spans_are_folded_are_read_in_one_trip() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    let mut reads_of = |from: i32| {
        let filter = d(&[("v", d(&[("$gte", (from * 10).into())]))]);
        let (scans, folded) = (m.scans, m.runs_folded);
        let split = sums(&mut m, &shared, filter, false);
        let want: i32 = (from..DOCS).map(|i| i * 10).sum();
        let n = DOCS - from;
        assert_eq!(split, vec![d(&[("_id", Value::Null), ("n", n.into()), ("s", want.into())])]);
        assert_eq!(m.runs_folded, folded + 1);
        m.scans - scans
    };
    let few = reads_of(DOCS - 200);
    let many = reads_of(DOCS / 2);
    assert_eq!(many, few, "the reads of a scan of 2,000 entries and of one of 200");
}

#[test]
fn a_span_that_holds_much_else_leaves_the_aggregation_to_its_index_plan() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    // One document in forty, all over each partition: 25 keys in a span of a thousand.
    let filter = || d(&[("k", 3.into())]);
    let one_place = sums(&mut m, &shared, filter(), true);
    let hundred: Vec<i32> = (0..DOCS).filter(|i| i % KINDS == 3).collect();
    let want: i32 = hundred.iter().map(|i| i * 10).sum();
    assert_eq!(one_place, vec![d(&[("_id", Value::Null), ("n", 100.into()), ("s", want.into())])]);

    let (spread, skipped) = (outcome(RunsOutcome::Spread), outcome(RunsOutcome::Skipped));
    let split = sums(&mut m, &shared, filter(), false);
    assert_eq!(split, one_place);
    assert_eq!((m.runs_asked, m.runs_folded, m.runs_left), (1, 0, 1));
    assert!(outcome(RunsOutcome::Spread) > spread);

    // The next ones by that index do not try its spans; another index still does.
    for _ in 0..3 {
        assert_eq!(sums(&mut m, &shared, filter(), false), one_place);
    }
    assert_eq!(m.runs_asked, 1);
    assert!(outcome(RunsOutcome::Skipped) >= skipped + 3);
    let together = d(&[("v", d(&[("$gte", ((DOCS - 200) * 10).into())]))]);
    assert_eq!(
        sums(&mut m, &shared, together.clone(), false),
        sums(&mut m, &shared, together, true)
    );
    assert_eq!((m.runs_asked, m.runs_folded), (2, 1));
}

#[test]
fn an_index_scan_of_few_entries_brings_its_documents() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    let filter = || d(&[("v", d(&[("$gte", ((DOCS - 10) * 10).into())]))]);
    assert_eq!(sums(&mut m, &shared, filter(), false), sums(&mut m, &shared, filter(), true));
    assert_eq!(m.runs_asked, 0);
}

#[test]
fn a_backend_that_folds_no_span_answers_by_the_index_plan() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    m.folds_runs = false;
    let filter = || d(&[("v", d(&[("$gte", ((DOCS - 200) * 10).into())]))]);
    let one_place = sums(&mut m, &shared, filter(), true);
    assert_eq!(sums(&mut m, &shared, filter(), false), one_place);
    // It is asked before any entry is read: the entries are read once, by the index plan.
    assert_eq!(m.runs_asked, 0);
}

/// The spans give the documents in key order and the index in its own: an output that follows
/// the order of its input (the groups of a key, `$first`, `$last`, `$min`, `$max`) is read by
/// the index plan, with its entries read once.
#[test]
fn an_output_that_follows_the_order_of_its_input_is_read_by_the_index_plan() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    let filter = || d(&[("v", d(&[("$gte", ((DOCS - 200) * 10).into())]))]);
    let one = |name: &str| d(&[("_id", Value::Null), ("x", d(&[(name, s("$_id"))]))]);
    let by_key = d(&[("_id", s("$k")), ("n", d(&[("$sum", 1.into())]))]);
    for group in [one("$first"), one("$last"), one("$min"), one("$max"), by_key] {
        let one_place = grouped(&mut m, &shared, (filter(), group.clone()), true);
        assert_eq!(
            grouped(&mut m, &shared, (filter(), group.clone()), false),
            one_place,
            "{group:?}"
        );
    }
    assert_eq!(m.runs_asked, 0);
}

/// A sum of fractions depends on the order they are added in: its spans are folded once, their
/// groups do not merge, the index plan answers and the next ones by that index do not fold.
#[test]
fn a_sum_that_depends_on_the_order_is_folded_once_and_left_to_the_index_plan() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    let filter = || d(&[("v", d(&[("$gte", ((DOCS - 200) * 10).into())]))]);
    let group = || d(&[("_id", Value::Null), ("s", d(&[("$sum", s("$x"))]))]);
    let one_place = grouped(&mut m, &shared, (filter(), group()), true);
    let want: f64 = (DOCS - 200..DOCS).map(|i| f64::from(i) / 4.0).sum();
    assert_eq!(one_place, vec![d(&[("_id", Value::Null), ("s", Value::Double(want))])]);
    let declined = outcome(RunsOutcome::Declined);
    for _ in 0..3 {
        assert_eq!(grouped(&mut m, &shared, (filter(), group()), false), one_place);
    }
    assert_eq!((m.runs_asked, m.runs_folded), (1, 1));
    assert!(outcome(RunsOutcome::Declined) > declined);
}

/// Under a hash bucket the documents of neighbouring entries lie apart, whatever the index: no
/// span is tried, and the entries are read once.
#[test]
fn a_collection_under_hash_buckets_is_read_by_the_index_plan() {
    let shared = Shared::default();
    let mut m = loaded_over(&shared, 1);
    let filter = || d(&[("v", d(&[("$gte", ((DOCS - 200) * 10).into())]))]);
    assert_eq!(sums(&mut m, &shared, filter(), false), sums(&mut m, &shared, filter(), true));
    assert_eq!(m.runs_asked, 0);
}

/// The cores read the entries of the index themselves (010 FR-034): the aggregation asks each
/// partition's core for the entries of its interval and the fold of their documents in one
/// trip, and reads no entry here. Before, it read every entry of the scan first, 1,934 of them
/// in 1.05 ms of the 2.81 ms of an aggregation of the one-node load, and then made the trip
/// that folds (002 run n11).
#[test]
fn an_aggregation_by_an_index_leaves_its_entries_to_the_cores() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    let from = DOCS - 200;
    let filter = || d(&[("v", d(&[("$gte", (from * 10).into())]))]);
    let one_place = sums(&mut m, &shared, filter(), true);
    // Read here first, as before: the reads the entries cost.
    let scans = m.scans;
    assert_eq!(sums(&mut m, &shared, filter(), false), one_place);
    let read_here = m.scans - scans;
    assert_eq!((m.runs_asked, m.index_asked), (1, 0));

    m.folds_index = true;
    let (scans, folded) = (m.scans, outcome(RunsOutcome::Folded));
    assert_eq!(sums(&mut m, &shared, filter(), false), one_place);
    assert_eq!((m.index_asked, m.index_folded, m.runs_asked), (1, 1, 1), "the cores read them");
    assert!(m.scans - scans < read_here, "{} reads here, {read_here} before", m.scans - scans);
    assert!(outcome(RunsOutcome::Folded) > folded);
    // Only the documents of the entries were examined, twice by now.
    assert_eq!(m.runs_examined, 400);
    // An interval without entries has no documents: the answer of the read in one place.
    let none = || d(&[("v", d(&[("$gte", (DOCS * 10 + 1).into())]))]);
    assert_eq!(sums(&mut m, &shared, none(), false), sums(&mut m, &shared, none(), true));
    // A scan of few entries goes to the cores too, where it brought its documents before.
    let few = || d(&[("v", d(&[("$gte", ((DOCS - 10) * 10).into())]))]);
    let asked = m.index_asked;
    assert_eq!(sums(&mut m, &shared, few(), false), sums(&mut m, &shared, few(), true));
    assert_eq!(m.index_asked, asked + 1);
}

/// A span the cores find with much else in it is left as before, and its index skips the spans
/// for a while: the cores are not asked for its entries again either.
#[test]
fn the_cores_leave_a_span_of_entries_that_holds_much_else() {
    let shared = Shared::default();
    let mut m = loaded(&shared);
    m.folds_index = true;
    let filter = || d(&[("k", 3.into())]);
    let one_place = sums(&mut m, &shared, filter(), true);
    let (spread, skipped) = (outcome(RunsOutcome::Spread), outcome(RunsOutcome::Skipped));
    assert_eq!(sums(&mut m, &shared, filter(), false), one_place);
    assert_eq!((m.index_asked, m.index_folded, m.runs_left, m.runs_asked), (1, 0, 1, 0));
    assert!(outcome(RunsOutcome::Spread) > spread);
    for _ in 0..3 {
        assert_eq!(sums(&mut m, &shared, filter(), false), one_place);
    }
    assert_eq!(m.index_asked, 1);
    assert!(outcome(RunsOutcome::Skipped) >= skipped + 3);
}
