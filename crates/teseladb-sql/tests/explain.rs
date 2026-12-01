//! `EXPLAIN` (025 FR-039, T063): the logical plan and the physical one with its stages, exchanges and leaf fragments
//! by range, as text and as a document; `EXPLAIN ANALYZE` adds for each operator its rows, batches, steps, time,
//! bytes spilled and blocks ruled out by zone map, summed over the fragments and partitions that ran it.

use teseladb_bson::{Document, Value};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sql::catalog::{StatementCatalog, TableName};
use teseladb_sql::explain::{AnalyzeCounters, OperatorCounters, explain_document, explain_text};
use teseladb_sql::session::{Answer, Session};
use teseladb_sql::vars::Vars;
use teseladb_sqlexec::physical_planner::{OperatorSpec, create_physical_plan};
use teseladb_sqlexec::stage::{Cluster, RangeInfo, StageKind, StagedPlan, cut, explain};
use teseladb_sqlplan::common::TableReference;
use teseladb_sqlplan::expr::LogicalPlan;

fn logical() -> LogicalPlan {
    logical_of("SELECT country, count(*) FROM orders WHERE total > 5 GROUP BY country")
}

fn logical_of(sql: &str) -> LogicalPlan {
    let schema = Schema::new(vec![
        Field::new("_id", DataType::FixedSizeBinary(12), false),
        Field::new("total", DataType::Int64, true),
        Field::new("country", DataType::Utf8, true),
    ]);
    let catalog =
        StatementCatalog::new("shop").with_table(TableName::new("shop", "orders"), &schema);
    let mut session = Session::new(Vars::default());
    let statement = session.analyse(sql).unwrap().remove(0);
    match session.run(&statement, &catalog, &[]).unwrap() {
        Answer::Plan(plan) => plan,
        other => panic!("a plan expected, got {other:?}"),
    }
}

/// The staged physical plan the execution's planner makes of the statement, `shop.orders` over two ranges.
fn physical() -> StagedPlan {
    physical_of(&logical())
}

fn physical_of(logical: &LogicalPlan) -> StagedPlan {
    let ranges = |_: &TableReference| {
        vec![RangeInfo { id: 1, node: 0, rows: 600 }, RangeInfo { id: 2, node: 1, rows: 400 }]
    };
    let plan = create_physical_plan(logical, &ranges).expect("a physical plan");
    cut(&plan, &Cluster::new(vec![2, 2])).expect("a staged plan")
}

#[test]
fn a_count_without_a_filter_shows_that_its_fragments_answer_from_the_counts_of_their_ranges() {
    // 025, the original's `AggregateStatistics`: the leaf's fragments send each range's count at the statement's mark.
    let line = teseladb_sqlexec::statistics::EXPLAIN_LINE;
    let logical = logical_of("SELECT count(*) FROM orders");
    let physical = physical_of(&logical);
    let text = explain_text(&logical, &physical, None);
    assert!(text.contains(line), "{text}");
    let doc = explain_document(&logical, &physical, None);
    let leaf = array(&doc, "stages")
        .iter()
        .map(document)
        .find(|stage| stage.get("runs") == Some(&Value::String("leaf".into())))
        .expect("a leaf stage");
    assert_eq!(leaf.get("statistics"), Some(&Value::String("count".into())));
    // A filter: the fragments read their rows.
    let (logical, physical) = (crate::logical(), crate::physical());
    assert!(!explain_text(&logical, &physical, None).contains(line));
    let doc = explain_document(&logical, &physical, None);
    assert!(array(&doc, "stages").iter().all(|stage| document(stage).get("statistics").is_none()));
}

#[test]
fn the_leaves_over_a_collection_with_released_windows_show_what_they_read_of_its_files() {
    use teseladb_sql::explain::{
        EXPLAIN_ARCHIVE_LINE, EXPLAIN_ARCHIVE_STATISTICS_LINE, explain_document_with,
        explain_text_with,
    };
    let archived = |table: &str| table == "orders";
    let logical = logical_of("SELECT count(*) FROM orders");
    let physical = physical_of(&logical);
    let text = explain_text_with(&logical, &physical, None, &archived);
    assert!(text.contains(EXPLAIN_ARCHIVE_LINE), "{text}");
    // The files' row groups answer, not the counts of the ranges, which leave the released documents out.
    assert!(text.contains(EXPLAIN_ARCHIVE_STATISTICS_LINE), "{text}");
    assert!(!text.contains(teseladb_sqlexec::statistics::EXPLAIN_LINE), "{text}");
    let doc = explain_document_with(&logical, &physical, None, &archived);
    let leaf = array(&doc, "stages")
        .iter()
        .map(document)
        .find(|stage| stage.get("runs") == Some(&Value::String("leaf".into())))
        .expect("a leaf stage");
    assert_eq!(leaf.get("archive"), Some(&Value::Boolean(true)));
    assert_eq!(leaf.get("statistics"), Some(&Value::String("archive".into())));
    let indented = teseladb_sqlexec::stage::explain_with(&physical, &archived);
    assert!(indented.contains(teseladb_sqlexec::stage::EXPLAIN_ARCHIVE_LINE), "{indented}");
    // Another collection's leaves read their ranges only; the plain functions show no archive.
    let other = |table: &str| table == "customers";
    assert!(!explain_text_with(&logical, &physical, None, &other).contains(EXPLAIN_ARCHIVE_LINE));
    assert!(!explain_text(&logical, &physical, None).contains(EXPLAIN_ARCHIVE_LINE));
    assert!(!explain(&physical).contains(teseladb_sqlexec::stage::EXPLAIN_ARCHIVE_LINE));
}

#[test]
fn a_count_whose_coordinator_lets_no_range_answer_from_its_counts_shows_no_statistics() {
    // A statement that reads replicas, at a client's mark or under `linearizable`: its coordinator sends the leaf's
    // fragments without `statistics`, and every range is scanned.
    let line = teseladb_sqlexec::statistics::EXPLAIN_LINE;
    let logical = logical_of("SELECT count(*) FROM orders");
    let mut physical = physical_of(&logical);
    for stage in &mut physical.stages {
        if let StageKind::Leaf { statistics, .. } = &mut stage.kind {
            *statistics = false;
        }
    }
    let text = explain_text(&logical, &physical, None);
    assert!(!text.contains(line), "{text}");
    assert!(!explain(&physical).contains(line));
    let doc = explain_document(&logical, &physical, None);
    assert!(array(&doc, "stages").iter().all(|stage| document(stage).get("statistics").is_none()));
}

#[test]
fn a_plan_run_whole_on_one_shard_is_one_coordinator_stage_with_every_operator() {
    use teseladb_sql::explain::{local_counters, local_stages};
    let logical = logical();
    let ranges = |_: &TableReference| vec![RangeInfo { id: 1, node: 0, rows: 10 }];
    let plan = create_physical_plan(&logical, &ranges).expect("a physical plan");
    let staged = local_stages(&plan);
    assert!(staged.exchanges.is_empty());
    assert_eq!(staged.stages.len(), 1);
    let stage = &staged.stages[0];
    assert_eq!((stage.id, &stage.kind), (0, &StageKind::Coordinator));
    let names: Vec<&str> = stage.operators.iter().map(OperatorSpec::name).collect();
    let expected: Vec<&str> = plan.operators().into_iter().map(OperatorSpec::name).collect();
    assert_eq!(names, expected);
    assert!(stage.operators.iter().any(is_filter));
    // A plan that ran nothing counts nothing.
    let counters = local_counters(&teseladb_sqlexec::driver::PlanStats::default());
    assert_eq!(counters, AnalyzeCounters::default());
    assert_eq!(counters.get(0, 0), None);
}

fn is_filter(operator: &OperatorSpec) -> bool {
    operator.name() == "Filter"
}

#[test]
fn the_text_has_the_logical_plan_then_the_stages_with_their_exchanges_and_fragments() {
    let (logical, physical) = (logical(), physical());
    let text = explain_text(&logical, &physical, None);
    let indented: String =
        logical.display_indent().to_string().lines().map(|line| format!("  {line}\n")).collect();
    assert_eq!(text, format!("Logical plan:\n{indented}Physical plan:\n{}", explain(&physical)));
    assert!(text.contains("fragment: range 2 on node 1 (400 rows)"), "{text}");
    assert!(text.contains("<- exchange hash [country]"), "{text}");
}

fn counters(rows: u64) -> OperatorCounters {
    OperatorCounters {
        rows,
        batches: 2,
        steps: 3,
        time_micros: 10,
        spilled_bytes: 0,
        blocks_pruned: 4,
        files_pruned: 0,
    }
}

/// The stage of the leaf fragments and the number of its first operator.
fn leaf(physical: &StagedPlan) -> usize {
    physical.stages.iter().position(|s| s.operators.iter().any(is_filter)).unwrap()
}

#[test]
fn explain_analyze_adds_the_counters_of_each_operator_summed_over_its_fragments() {
    let (logical, physical) = (logical(), physical());
    let stage = leaf(&physical);
    let operator = physical.stages[stage].operators.iter().position(is_filter).unwrap();
    let mut analyzed = AnalyzeCounters::default();
    analyzed.record(stage, operator, &counters(100));
    analyzed.record(stage, operator, &counters(50));
    let sum = analyzed.get(stage, operator).expect("recorded");
    assert_eq!((sum.rows, sum.batches, sum.steps, sum.blocks_pruned), (150, 4, 6, 8));
    let text = explain_text(&logical, &physical, Some(&analyzed));
    let (_, stages) = text.split_once("Physical plan:\n").expect("the physical plan");
    let line = stages.lines().find(|line| line.contains("Filter")).expect("the filter's line");
    assert!(
        line.ends_with("[rows=150 batches=4 steps=6 time=20us spilled=0B pruned blocks=8]"),
        "{line}"
    );
    // An operator that did not run shows zeros rather than nothing, so a reader sees it ran no rows.
    let deliver = stages.lines().find(|line| line.trim_start().starts_with("Deliver")).unwrap();
    assert!(deliver.ends_with("[rows=0 batches=0 steps=0 time=0us spilled=0B pruned blocks=0]"));
}

fn array<'a>(doc: &'a Document, key: &str) -> &'a [Value] {
    match doc.get(key) {
        Some(Value::Array(values)) => values,
        other => panic!("{key}: an array expected, got {other:?}"),
    }
}

fn document(value: &Value) -> &Document {
    match value {
        Value::Document(doc) => doc,
        other => panic!("a document expected, got {other:?}"),
    }
}

#[test]
fn the_document_has_the_same_stages_and_the_counters_only_when_analyzed() {
    let (logical, physical) = (logical(), physical());
    let plain = explain_document(&logical, &physical, None);
    assert_eq!(plain.get("logical"), Some(&Value::String(logical.display_indent().to_string())));
    let stages = array(&plain, "stages");
    assert_eq!(stages.len(), physical.stages.len());
    let leaf_stage = document(&stages[leaf(&physical)]);
    assert_eq!(leaf_stage.get("runs"), Some(&Value::String("leaf".into())));
    // The table as the statement names it; the reader resolves it against the session's database.
    assert_eq!(leaf_stage.get("collection"), Some(&Value::String("orders".into())));
    let fragments = array(leaf_stage, "fragments");
    assert_eq!(
        document(&fragments[1]),
        &Document::new().with("range", 2_i64).with("node", 1_i64).with("rows", 400_i64)
    );
    let coordinator = document(stages.last().unwrap());
    assert_eq!(coordinator.get("runs"), Some(&Value::String("coordinator".into())));
    let inputs = array(coordinator, "inputs");
    assert_eq!(document(&inputs[0]).get("kind"), Some(&Value::String("gather".into())));
    let operators = array(leaf_stage, "operators");
    assert!(document(&operators[0]).get("rows").is_none(), "no counters without ANALYZE");

    let mut analyzed = AnalyzeCounters::default();
    analyzed.record(leaf(&physical), 0, &counters(7));
    let with = explain_document(&logical, &physical, Some(&analyzed));
    let operators = array(document(&array(&with, "stages")[leaf(&physical)]), "operators");
    let first = document(&operators[0]);
    assert_eq!(first.get("rows"), Some(&Value::Int64(7)));
    assert_eq!(first.get("blocksPruned"), Some(&Value::Int64(4)));
    assert_eq!(first.get("timeMicros"), Some(&Value::Int64(10)));
}

#[test]
fn a_keyed_stage_shows_where_its_partitions_run_and_analyze_shows_each_stages_peak_of_memory() {
    let (logical, physical) = (logical(), physical());
    let keyed = physical
        .stages
        .iter()
        .find(|stage| matches!(stage.kind, StageKind::Partitioned { .. }))
        .expect("the final aggregation by country is a keyed stage");
    let StageKind::Partitioned { partitions } = &keyed.kind else { unreachable!() };
    let text = explain_text(&logical, &physical, None);
    for (node, core) in partitions {
        assert!(text.contains(&format!("  partition: node {node} core {core}\n")), "{text}");
    }
    assert!(!text.contains("peak memory"), "no peak without ANALYZE: {text}");
    let plain = explain_document(&logical, &physical, None);
    let stage = document(&array(&plain, "stages")[keyed.id]);
    assert_eq!(stage.get("partitions"), Some(&Value::Int64(partitions.len() as i64)));
    let cores = array(stage, "cores");
    assert_eq!(cores.len(), partitions.len());
    let (node, core) = partitions[0];
    assert_eq!(
        document(&cores[0]),
        &Document::new().with("node", i64::from(node)).with("core", i64::from(core))
    );
    assert!(stage.get("memoryPeakBytes").is_none());

    // The highest of what the partitions told, not their sum.
    let mut analyzed = AnalyzeCounters::default();
    analyzed.record_peak(keyed.id, 4_096);
    analyzed.record_peak(keyed.id, 1_024);
    assert_eq!(analyzed.peak(keyed.id), Some(4_096));
    assert_eq!(analyzed.peak(leaf(&physical)), None);
    let text = explain_text(&logical, &physical, Some(&analyzed));
    let header = format!("Stage {}: ", keyed.id);
    let after: Vec<&str> =
        text.lines().skip_while(|line| !line.starts_with(&header)).skip(1).collect();
    assert!(after.contains(&"  peak memory: 4096B"), "{text}");
    let with = explain_document(&logical, &physical, Some(&analyzed));
    let stage = document(&array(&with, "stages")[keyed.id]);
    assert_eq!(stage.get("memoryPeakBytes"), Some(&Value::Int64(4_096)));
}
