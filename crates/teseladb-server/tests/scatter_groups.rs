//! An aggregation over a collection split in several ranges on several cores (010 FR-034): its
//! `$match`es and partial `$group` run on the cores that own the ranges, and the coordinator
//! merges their partial groups. The answer is the one of the same pipeline read and run in one
//! place (a command with `let` variables never splits), the order of the groups, `$first` and
//! `$last` included, and a pipeline whose sums do not merge exactly still answers the same.
//! An aggregation read by an index whose documents lie together folds on the cores too, over the
//! spans of its entries' document keys.
#![cfg(target_os = "linux")]

mod common;

use common::{Client, DataDir, READY, batch, docs, ok, until};
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::backend::{scattered_groups, scattered_parts_outside, scattered_parts_pool};
use teseladb_server::data::{fold_documents, folds_gone_on, folds_left};
use teseladb_server::node::{Node, NodeConfig, lock_dir};
use teseladb_stages::Stage;
use teseladb_wire::commands::{RunsOutcome, index_runs};

const DOCS: i32 = 3000;

fn op(name: &str, arg: impl Into<Value>) -> Value {
    Value::Document(Document::new().with(name, arg.into()))
}

fn group(id: Value) -> Document {
    let spec = Document::new()
        .with("_id", id)
        .with("s", op("$sum", "$v"))
        .with("one", op("$sum", 1))
        .with("a", op("$avg", "$v"))
        .with("mn", op("$min", "$v"))
        .with("mx", op("$max", "$v"))
        .with("f", op("$first", "$_id"))
        .with("l", op("$last", "$x"))
        .with("c", op("$count", Document::new()));
    Document::new().with("$group", spec)
}

fn aggregate(c: &mut Client, pipeline: &[Document], with_let: bool) -> Vec<Value> {
    let stages: Vec<Value> = pipeline.iter().cloned().map(Value::Document).collect();
    let mut cmd = Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(stages))
        .with("cursor", Document::new().with("batchSize", 10_000));
    if with_let {
        cmd.insert("let", Document::new().with("unused", 1));
    }
    let r = c.run("app", cmd);
    assert!(ok(&r), "{r:?}");
    batch(&r, "firstBatch")
}

#[test]
fn an_aggregation_over_ranges_on_several_cores_merges_into_the_answer_in_one_place() {
    let config = NodeConfig {
        cores: Some(4),
        fold_threads: Some(0),
        fold_pieces: Some(0),
        ..common::config(Vec::new())
    };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    // A fraction and a key of seven values on every document.
    let set = Document::new()
        .with("x", op("$divide", Value::Array(vec!["$_id".into(), 4.into()])))
        .with("k", op("$mod", Value::Array(vec!["$_id".into(), 7.into()])));
    let all = Document::new()
        .with("q", Document::new())
        .with("u", Value::Array(vec![Value::Document(Document::new().with("$set", set))]))
        .with("multi", true);
    let update =
        Document::new().with("update", "c").with("updates", Value::Array(vec![all.into()]));
    assert!(ok(&c.run("app", update)));
    let shard = Document::new()
        .with("shardCollection", "app.c")
        .with("key", Document::new().with("_id", 1));
    assert!(ok(&c.run("admin", shard)));
    for at in [400, 1100, 1700, 2300] {
        let split =
            Document::new().with("split", "app.c").with("middle", Document::new().with("_id", at));
        until("the split", || ok(&c.run("admin", split.clone())).then_some(()));
    }
    let ranges = |c: &mut Client| {
        let r = c.run("config", Document::new().with("find", "chunks").with("batchSize", 100));
        batch(&r, "firstBatch").len()
    };
    until("five ranges", || (ranges(&mut c) >= 5).then_some(()));
    let by_mod = op("$mod", Value::Array(vec!["$_id".into(), 7.into()]));
    let matches = Document::new().with("$match", Document::new().with("v", op("$gte", 9_000)));
    let sort = Document::new().with("$sort", Document::new().with("s", -1));
    let fractions = Document::new().with(
        "$group",
        Document::new().with("_id", "$k").with("s", op("$sum", "$x")).with("a", op("$avg", "$x")),
    );
    let pipelines = vec![
        vec![group(by_mod)],
        vec![matches.clone(), group("$k".into()), sort],
        vec![matches, group(Value::Null)],
        vec![fractions],
    ];
    // The ranges are on four cores: the parts go to their cores all at once (010 FR-034), and
    // each core goes on with its range's parts itself, answering once.
    let gone_on = folds_gone_on();
    let ranges_folded = teseladb_stages::count(Stage::FoldRangeCore);
    for pipeline in &pipelines {
        let one_place = aggregate(&mut c, pipeline, true);
        // Ranges that just split may still be moving: the answer is the same in any case, and
        // the split run happens once they settle.
        let split = until("a split run", || {
            let before = scattered_groups();
            let out = aggregate(&mut c, pipeline, false);
            assert_eq!(out, one_place, "{pipeline:?}");
            (scattered_groups() > before).then_some(out)
        });
        assert_eq!(split, one_place, "{pipeline:?}");
    }
    assert!(folds_gone_on() > gone_on, "no core went on with a range's parts itself");
    // What each range took in its core is recorded (012 FR-015).
    assert!(
        teseladb_stages::count(Stage::FoldRangeCore) > ranges_folded,
        "the fold of a range in its core recorded nothing"
    );
    // The sum is the one of the values the `$match` keeps.
    let scattered = teseladb_stages::count(teseladb_stages::Stage::AggScattered);
    let whole = aggregate(&mut c, &pipelines[2], false);
    let Some(Value::Document(d)) = whole.first() else { panic!("{whole:?}") };
    let want: i32 = (900..DOCS).map(|i| i * 10).sum();
    assert_eq!(d.get("s"), Some(&Value::Int32(want)));
    // Each way of a scatterable aggregation is timed (012 FR-015): split, and by an index.
    assert!(teseladb_stages::count(teseladb_stages::Stage::AggScattered) > scattered);
    let index = Document::new().with("createIndexes", "c").with(
        "indexes",
        Value::Array(vec![
            Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1").into(),
        ]),
    );
    assert!(ok(&c.run("app", index)));
    // A `$match` that keeps ten documents: the index, whatever the statistics say by then (a
    // read that would bring most of the collection goes through the ranges, FR-034).
    let few =
        Document::new().with("$match", Document::new().with("v", op("$gte", (DOCS - 10) * 10)));
    let by_few = vec![few, group(Value::Null)];
    let one_place = aggregate(&mut c, &by_few, true);
    let by_index = teseladb_stages::count(teseladb_stages::Stage::AggByIndex);
    let again = aggregate(&mut c, &by_few, false);
    assert_eq!(again, one_place);
    assert!(teseladb_stages::count(teseladb_stages::Stage::AggByIndex) > by_index);
    node.stop();
}

/// The ranges of a collection on one core, all led here: each part is read from its range's
/// view and folded on the client's thread, not on the core (005 FR-028), and the answer is the
/// one read in one place. The node keeps its data on disk: a view reads the blocks its memtables
/// flushed from their files, which a node in memory has none of.
#[test]
fn an_aggregation_over_ranges_led_here_on_one_core_folds_them_from_their_views() {
    let dir = DataDir::new("scatter-views");
    // Without pieces: a node told nothing folds this aggregation in pieces on its reactors.
    let config = NodeConfig {
        cores: Some(1),
        data_dir: Some(dir.0.clone()),
        fold_pieces: Some(0),
        ..common::config(Vec::new())
    };
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let node = Node::start(config, DiskPlace::Files(dir.0.clone()), Some(lock)).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let shard = Document::new()
        .with("shardCollection", "app.c")
        .with("key", Document::new().with("_id", 1));
    assert!(ok(&c.run("admin", shard)));
    for at in [1000, 2000] {
        let split =
            Document::new().with("split", "app.c").with("middle", Document::new().with("_id", at));
        until("the split", || ok(&c.run("admin", split.clone())).then_some(()));
    }
    let matches = Document::new().with("$match", Document::new().with("v", op("$gte", 9_000)));
    let pipeline = vec![matches, group(Value::Null)];
    let one_place = aggregate(&mut c, &pipeline, true);
    let outside = scattered_parts_outside();
    let split = until("a run from the views", || {
        let out = aggregate(&mut c, &pipeline, false);
        assert_eq!(out, one_place);
        (scattered_parts_outside() > outside).then_some(out)
    });
    let Some(Value::Document(d)) = split.first() else { panic!("{split:?}") };
    let want: i32 = (900..DOCS).map(|i| i * 10).sum();
    assert_eq!(d.get("s"), Some(&Value::Int32(want)));
    node.stop();
}

/// The `$group` of one group whose output is the same whatever the order of its input: sums,
/// an average and a count.
fn totals() -> Document {
    let spec = Document::new()
        .with("_id", Value::Null)
        .with("s", op("$sum", "$v"))
        .with("one", op("$sum", 1))
        .with("a", op("$avg", "$v"))
        .with("c", op("$count", Document::new()));
    Document::new().with("$group", spec)
}

/// The aggregations by an index that could fold the spans of its keys, by this outcome.
fn runs(outcome: RunsOutcome) -> u64 {
    let at = RunsOutcome::ALL.iter().position(|o| *o == outcome).expect("an outcome");
    index_runs()[at]
}

/// A collection over the partitions of a node of four cores (D-186), read by an index (010
/// FR-034). The documents of a range of `v` have their keys together in each partition: each
/// core reads the entries of its partition and folds the span of their documents' keys, and
/// the cores examine those documents and no other. The documents of a value of `k` lie all
/// over each partition: a core leaves its span at its cap, the answer comes from the index plan
/// and the next aggregation by that index does not try the spans. Each answer is the one read
/// by the index in one place. A `$group` whose output follows the order of its input (`$first`)
/// is read by the index, whose order the spans do not keep.
#[test]
fn an_aggregation_by_an_index_folds_on_the_cores_the_spans_of_its_documents() {
    /// The documents the range of `v` keeps: the last of the collection.
    const TOGETHER: i32 = 200;
    /// The values of `k`: one document in forty holds each.
    const KINDS: i32 = 40;
    let config = NodeConfig {
        cores: Some(4),
        fold_threads: Some(0),
        fold_pieces: Some(0),
        ..common::config(Vec::new())
    };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let kind = op("$mod", Value::Array(vec!["$_id".into(), KINDS.into()]));
    let set = Document::new().with("$set", Document::new().with("k", kind));
    let all = Document::new()
        .with("q", Document::new())
        .with("u", Value::Array(vec![Value::Document(set)]))
        .with("multi", true);
    let update =
        Document::new().with("update", "c").with("updates", Value::Array(vec![all.into()]));
    assert!(ok(&c.run("app", update)));
    let index = |field: &str| -> Value {
        let name = format!("{field}_1");
        Document::new().with("key", Document::new().with(field, 1)).with("name", name).into()
    };
    let indexes = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![index("v"), index("k")]));
    assert!(ok(&c.run("app", indexes)));

    let from = (DOCS - TOGETHER) * 10;
    let together =
        vec![Document::new().with("$match", Document::new().with("v", op("$gte", from))), totals()];
    let one_place = aggregate(&mut c, &together, true);
    let by_runs = teseladb_stages::count(Stage::AggIndexRuns);
    // The parts of a run over spans (012 FR-015): the wait for its spans and each span in its
    // core, which reads the entries of the index too.
    let parts = [Stage::AggRunsFold, Stage::FoldSpanCore];
    let recorded = parts.map(teseladb_stages::count);
    // The partitions of a new collection may still be on their way to their cores: a run a
    // core declines reads by the index, and the next one tries again.
    let examined = until("a run over the spans of the index's documents", || {
        let (folded, read) = (runs(RunsOutcome::Folded), fold_documents());
        assert_eq!(aggregate(&mut c, &together, false), one_place);
        (runs(RunsOutcome::Folded) > folded).then(|| fold_documents() - read)
    });
    assert_eq!(examined, TOGETHER as u64, "the cores examined documents of no entry");
    assert!(teseladb_stages::count(Stage::AggIndexRuns) > by_runs);
    let silent: Vec<&str> = parts
        .iter()
        .zip(recorded)
        .filter(|(stage, before)| teseladb_stages::count(**stage) == *before)
        .map(|(stage, _)| stage.label())
        .collect();
    assert!(silent.is_empty(), "parts of a run over spans that recorded nothing: {silent:?}");

    let apart = vec![Document::new().with("$match", Document::new().with("k", 3)), totals()];
    let one_place = aggregate(&mut c, &apart, true);
    let left = folds_left();
    until("a span left at its cap", || {
        let spread = runs(RunsOutcome::Spread);
        assert_eq!(aggregate(&mut c, &apart, false), one_place);
        (runs(RunsOutcome::Spread) > spread).then_some(())
    });
    assert!(folds_left() > left, "no core left a span");
    let (skipped, by_index) =
        (runs(RunsOutcome::Skipped), teseladb_stages::count(Stage::AggByIndex));
    assert_eq!(aggregate(&mut c, &apart, false), one_place);
    assert_eq!(runs(RunsOutcome::Skipped), skipped + 1);
    assert!(teseladb_stages::count(Stage::AggByIndex) > by_index);
    // The other index of the collection still folds its spans.
    let folded = runs(RunsOutcome::Folded);
    assert_eq!(aggregate(&mut c, &together, false), aggregate(&mut c, &together, true));
    assert!(runs(RunsOutcome::Folded) > folded);
    // With `$first` and `$last` the output follows the order of the index: no span is tried.
    let ordered = vec![together[0].clone(), group(Value::Null)];
    let tried: u64 = index_runs().iter().sum();
    assert_eq!(aggregate(&mut c, &ordered, false), aggregate(&mut c, &ordered, true));
    assert_eq!(index_runs().iter().sum::<u64>(), tried);
    node.stop();
}

/// A span longer than one part (010 FR-034). On a node of two cores each partition holds some
/// 1,500 documents and a third of them have each value of `k`, all over the partition: the cap
/// of the span, twice its 500 keys and 256, is over the 1,024 documents of a part and under the
/// partition's. The core stops at the cap and not at the end of the part that passes it, which
/// here is the end of the span, and the answer comes from the index plan.
#[test]
fn a_core_leaves_at_its_cap_a_span_longer_than_one_part() {
    /// The values of `k`: one document in three holds each.
    const KINDS: i32 = 3;
    let config = NodeConfig {
        cores: Some(2),
        fold_threads: Some(0),
        fold_pieces: Some(0),
        ..common::config(Vec::new())
    };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let kind = op("$mod", Value::Array(vec!["$_id".into(), KINDS.into()]));
    let set = Document::new().with("$set", Document::new().with("k", kind));
    let all = Document::new()
        .with("q", Document::new())
        .with("u", Value::Array(vec![Value::Document(set)]))
        .with("multi", true);
    let update =
        Document::new().with("update", "c").with("updates", Value::Array(vec![all.into()]));
    assert!(ok(&c.run("app", update)));
    let index = Document::new().with("key", Document::new().with("k", 1)).with("name", "k_1");
    let indexes = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![index.into()]));
    assert!(ok(&c.run("app", indexes)));

    let apart = vec![Document::new().with("$match", Document::new().with("k", 1)), totals()];
    let one_place = aggregate(&mut c, &apart, true);
    let (left, folded) = (folds_left(), runs(RunsOutcome::Folded));
    // A core that declines while the partitions settle reads by the index, and the next
    // aggregation tries again.
    until("a span left at its cap", || {
        let spread = runs(RunsOutcome::Spread);
        assert_eq!(aggregate(&mut c, &apart, false), one_place);
        assert_eq!(runs(RunsOutcome::Folded), folded, "a core folded a span past its cap");
        (runs(RunsOutcome::Spread) > spread).then_some(())
    });
    assert!(folds_left() > left, "no core left a span");
    node.stop();
}

/// 012 FR-037: the ranges of an aggregation this node leads are folded on its fold threads, from
/// the views their cores published, each range whole and answered once. The answer is the one
/// read in one place. What a fold thread does with a range its view does not serve is in the
/// backend's own tests (`a_fold_thread_sends_to_its_core_the_range_no_view_serves`).
/// 012 FR-039: a node told nothing folds the ranges of an aggregation with a filter in pieces on
/// its reactors, two for each reactor, and no range folds on its own core's turn.
#[test]
fn a_node_told_nothing_folds_an_aggregation_with_a_filter_in_pieces_on_its_reactors() {
    let config = NodeConfig { cores: Some(4), ..common::config(Vec::new()) };
    assert_eq!((config.fold_pieces, config.fold_threads), (None, None));
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let matches = Document::new().with("$match", Document::new().with("v", op("$gte", 9_000)));
    let pipeline = vec![matches, totals()];
    let one_place = aggregate(&mut c, &pipeline, true);
    until("a run folded on the reactors alone", || {
        let (before, pooled) = (scattered_groups(), scattered_parts_pool());
        let on_cores = teseladb_stages::count(Stage::FoldRangeCore);
        assert_eq!(aggregate(&mut c, &pipeline, false), one_place);
        let folded = scattered_groups() > before && scattered_parts_pool() > pooled;
        (folded && teseladb_stages::count(Stage::FoldRangeCore) == on_cores).then_some(())
    });
    node.stop();
}

#[test]
fn an_aggregation_with_a_filter_folds_its_ranges_on_the_fold_threads() {
    // A node starts no fold threads unless it is told how many.
    let config = NodeConfig { cores: Some(4), fold_threads: Some(4), ..common::config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    // A collection over the partitions of the node's cores (D-186).
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let matches = Document::new().with("$match", Document::new().with("v", op("$gte", 9_000)));
    let pipeline = vec![matches, totals()];
    let one_place = aggregate(&mut c, &pipeline, true);
    let Some(Value::Document(d)) = one_place.first() else { panic!("{one_place:?}") };
    let want: i32 = (900..DOCS).map(|i| i * 10).sum();
    assert_eq!(d.get("s"), Some(&Value::Int32(want)));
    let (pooled, ranges) = (scattered_parts_pool(), teseladb_stages::count(Stage::FoldRangePool));
    until("a run on the fold threads", || {
        let before = scattered_groups();
        assert_eq!(aggregate(&mut c, &pipeline, false), one_place);
        (scattered_groups() > before && scattered_parts_pool() > pooled).then_some(())
    });
    // What each range took on its fold thread is recorded (012 FR-015).
    assert!(
        teseladb_stages::count(Stage::FoldRangePool) > ranges,
        "the fold of a range on a fold thread recorded nothing"
    );
    node.stop();
}

/// 012 FR-039: on a node told to fold in pieces, the ranges of an aggregation with a filter are
/// folded as tasks of its reactors, from the views their cores published, and no range folds
/// on its own core's turn. The answer is the one read in one place.
#[test]
fn an_aggregation_with_a_filter_folds_its_ranges_in_pieces_on_the_reactors() {
    let config = NodeConfig {
        cores: Some(4),
        fold_threads: Some(0),
        fold_pieces: Some(8),
        ..common::config(Vec::new())
    };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let matches = Document::new().with("$match", Document::new().with("v", op("$gte", 9_000)));
    let pipeline = vec![matches, totals()];
    let one_place = aggregate(&mut c, &pipeline, true);
    let Some(Value::Document(d)) = one_place.first() else { panic!("{one_place:?}") };
    let want: i32 = (900..DOCS).map(|i| i * 10).sum();
    assert_eq!(d.get("s"), Some(&Value::Int32(want)));
    // The partitions of a new collection may still be on their way to their cores: a run a
    // view does not serve goes to the cores, and the next one tries again.
    until("a run folded on the reactors alone", || {
        let (before, pooled) = (scattered_groups(), scattered_parts_pool());
        let on_cores = teseladb_stages::count(Stage::FoldRangeCore);
        assert_eq!(aggregate(&mut c, &pipeline, false), one_place);
        let folded = scattered_groups() > before && scattered_parts_pool() > pooled;
        (folded && teseladb_stages::count(Stage::FoldRangeCore) == on_cores).then_some(())
    });
    node.stop();
}

/// 012 FR-039: on a node told to fold in pieces, the aggregation with a filter over a collection
/// of one range is cut and folded by the reactors too. It went whole to the core of its range,
/// as a span of one range does on a node without pieces: with each collection in one range the
/// one-node load folded 3,745 ranges whole on their cores, 97 ms each (run n10p1).
#[test]
fn an_aggregation_over_one_range_folds_in_pieces_on_the_reactors() {
    let config = NodeConfig {
        cores: Some(1),
        fold_threads: Some(0),
        fold_pieces: Some(8),
        ..common::config(Vec::new())
    };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let matches = Document::new().with("$match", Document::new().with("v", op("$gte", 9_000)));
    let pipeline = vec![matches, totals()];
    let one_place = aggregate(&mut c, &pipeline, true);
    let Some(Value::Document(d)) = one_place.first() else { panic!("{one_place:?}") };
    let want: i32 = (900..DOCS).map(|i| i * 10).sum();
    assert_eq!(d.get("s"), Some(&Value::Int32(want)));
    until("a run folded on the reactors alone", || {
        let (before, pooled) = (scattered_groups(), scattered_parts_pool());
        let on_cores = teseladb_stages::count(Stage::FoldRangeCore);
        assert_eq!(aggregate(&mut c, &pipeline, false), one_place);
        let folded = scattered_groups() > before && scattered_parts_pool() > pooled;
        (folded && teseladb_stages::count(Stage::FoldRangeCore) == on_cores).then_some(())
    });
    node.stop();
}

/// 012 FR-037: on a node with fold threads the span of an index scan's keys (010 FR-034) is
/// still folded on its core, where it runs among the document operations: no part of the run
/// goes to a fold thread, behind the whole ranges of other aggregations.
#[test]
fn the_spans_of_an_index_scan_fold_on_their_cores_on_a_node_with_fold_threads() {
    /// The documents the range of `v` keeps: the last of the collection.
    const TOGETHER: i32 = 200;
    let config = NodeConfig { cores: Some(4), fold_threads: Some(4), ..common::config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let index = Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1");
    let indexes = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![index.into()]));
    assert!(ok(&c.run("app", indexes)));
    let from = (DOCS - TOGETHER) * 10;
    let together =
        vec![Document::new().with("$match", Document::new().with("v", op("$gte", from))), totals()];
    let one_place = aggregate(&mut c, &together, true);
    // The partitions of a new collection may still be on their way to their cores: a run a
    // core declines reads by the index, and the next one tries again.
    let (pooled, on_cores) = until("a run over the spans of the index's documents", || {
        let folded = runs(RunsOutcome::Folded);
        let (pooled, spans) = (scattered_parts_pool(), teseladb_stages::count(Stage::FoldSpanCore));
        assert_eq!(aggregate(&mut c, &together, false), one_place);
        (runs(RunsOutcome::Folded) > folded).then(|| {
            (scattered_parts_pool() - pooled, teseladb_stages::count(Stage::FoldSpanCore) - spans)
        })
    });
    assert_eq!(pooled, 0, "a span of an index scan went to a fold thread");
    assert!(on_cores > 0, "no core folded a span");
    node.stop();
}

/// 012 FR-039: on a node that folds in pieces and is told to, the spans of an index scan's
/// documents fold on the reactors too, from the views, and none on its core. A span stays whole
/// on its core otherwise: over two partitions a core took 2.3 ms for each, and the document
/// operations of that core waited behind it (run n10p2).
#[test]
fn the_spans_of_an_index_scan_fold_on_the_reactors_when_the_node_is_told() {
    const TOGETHER: i32 = 200;
    let config = NodeConfig {
        cores: Some(4),
        fold_threads: Some(0),
        fold_pieces: Some(8),
        fold_spans: Some(true),
        ..common::config(Vec::new())
    };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let index = Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1");
    let indexes = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![index.into()]));
    assert!(ok(&c.run("app", indexes)));
    let from = (DOCS - TOGETHER) * 10;
    let together =
        vec![Document::new().with("$match", Document::new().with("v", op("$gte", from))), totals()];
    let one_place = aggregate(&mut c, &together, true);
    // The partitions of a new collection may still be on their way to their cores, and a span a
    // view does not serve goes to its core: the next run tries again.
    until("a run whose spans fold on the reactors alone", || {
        let folded = runs(RunsOutcome::Folded);
        let (pooled, spans) = (scattered_parts_pool(), teseladb_stages::count(Stage::FoldSpanCore));
        assert_eq!(aggregate(&mut c, &together, false), one_place);
        let on_reactors = scattered_parts_pool() > pooled;
        let on_cores = teseladb_stages::count(Stage::FoldSpanCore) > spans;
        (runs(RunsOutcome::Folded) > folded && on_reactors && !on_cores).then_some(())
    });
    node.stop();
}

/// 010 FR-034: the cores read the entries of the index of an aggregation themselves. The
/// connection's thread asks each partition's core for the entries of its interval and the fold
/// of their documents in one trip, and reads no entry itself: before, it read them all first
/// (1.05 ms of the 2.81 ms of such an aggregation on the one-node load, run n11) and then made
/// the trip that folds.
#[test]
fn an_aggregation_by_an_index_leaves_the_entries_of_the_index_to_the_cores() {
    /// The documents the range of `v` keeps: the last of the collection.
    const TOGETHER: i32 = 200;
    let config = NodeConfig {
        cores: Some(4),
        fold_threads: Some(0),
        fold_pieces: Some(0),
        ..common::config(Vec::new())
    };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    assert!(ok(&c.run("app", Document::new().with("create", "c"))));
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let index = Document::new().with("key", Document::new().with("v", 1)).with("name", "v_1");
    let indexes = Document::new()
        .with("createIndexes", "c")
        .with("indexes", Value::Array(vec![index.into()]));
    assert!(ok(&c.run("app", indexes)));
    let from = (DOCS - TOGETHER) * 10;
    let together =
        vec![Document::new().with("$match", Document::new().with("v", op("$gte", from))), totals()];
    let one_place = aggregate(&mut c, &together, true);
    // The partitions of a new collection may still be on their way to their cores: a core that
    // declines leaves the entries to the connection's thread, and the next run tries again.
    until("a run whose entries the cores read", || {
        let folded = runs(RunsOutcome::Folded);
        let entries = teseladb_stages::count(Stage::AggRunsEntries);
        let spans = teseladb_stages::count(Stage::FoldSpanCore);
        assert_eq!(aggregate(&mut c, &together, false), one_place);
        let here = teseladb_stages::count(Stage::AggRunsEntries) > entries;
        let on_cores = teseladb_stages::count(Stage::FoldSpanCore) > spans;
        (runs(RunsOutcome::Folded) > folded && on_cores && !here).then_some(())
    });
    // A value past every entry: no core finds an entry, and the answer is the one in one place.
    let past = (DOCS + 1) * 10;
    let none =
        vec![Document::new().with("$match", Document::new().with("v", op("$gte", past))), totals()];
    assert_eq!(aggregate(&mut c, &none, false), aggregate(&mut c, &none, true));
    // A few entries, which the cores fold too.
    let last = (DOCS - 5) * 10;
    let few =
        vec![Document::new().with("$match", Document::new().with("v", op("$gte", last))), totals()];
    assert_eq!(aggregate(&mut c, &few, false), aggregate(&mut c, &few, true));
    node.stop();
}
