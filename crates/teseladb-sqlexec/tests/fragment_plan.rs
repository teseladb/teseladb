//! Leaf fragments from a plan (025 FR-039, FR-044): a leaf stage of a statement becomes the specification of its
//! fragments, which, read back on the node of each range over the rows of that range, give together the rows the
//! statement gives on one shard; what a fragment cannot carry is refused, so it stays at the coordinator.

mod sql;

use std::rc::Rc;

use sql::{Catalogue, env, sorted, tables, text_rows};
use teseladb_columns::array::RecordBatch;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::error::{COMMAND_NOT_SUPPORTED, code_of};
use teseladb_sqlexec::fragment::{FragmentSpec, OutKind};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, leaf_spec, read_schema, scan_fragment};
use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::stage::{Cluster, StageKind, cut};
use teseladb_sqlplan::common::config::ConfigOptions;

const STATEMENT: &str = "SELECT _id, amount * qty AS v, upper(country) AS c FROM events WHERE qty > 3 AND country <> 'FR'";

/// The rows of the events table cut in `parts` ranges, each with the columns `spec` reads.
fn ranges_of(spec: &FragmentSpec, parts: usize) -> Vec<RecordBatch> {
    let schema = read_schema(spec).expect("a schema");
    let (_, batches) =
        tables::all().into_iter().find(|(name, _)| *name == "events").expect("events");
    let all = teseladb_columns::compute::concat_batches(&batches[0].schema(), &batches)
        .expect("one batch");
    let rows = all.num_rows();
    (0..parts)
        .map(|part| {
            let (from, to) = (rows * part / parts, rows * (part + 1) / parts);
            let columns = schema
                .fields()
                .iter()
                .map(|field| {
                    all.column_by_name(field.name()).expect("a column").slice(from, to - from)
                })
                .collect();
            RecordBatch::try_new(Rc::clone(&schema), columns).expect("a range")
        })
        .collect()
}

/// What the fragment `spec` gives over the rows of one range.
fn run_fragment(spec: &FragmentSpec, range: RecordBatch) -> Vec<RecordBatch> {
    let reader = Node::leaf(Box::new(BatchSource::new(range.schema(), vec![range])));
    let config = Rc::new(ConfigOptions::default());
    let (mut root, _) =
        fragment_operators(spec, reader, &node_functions(), &config).expect("operators");
    Driver::with_units(&env(), 97).run(&mut root).expect("rows")
}

fn leaf_of(plan: &PhysicalPlan, cores: Vec<u32>) -> (teseladb_sqlexec::stage::StagedPlan, usize) {
    let staged = cut(plan, &Cluster::new(cores)).expect("cut");
    let leaf = staged
        .stages
        .iter()
        .position(|stage| matches!(stage.kind, StageKind::Leaf { .. }))
        .expect("a leaf stage");
    (staged, leaf)
}

#[test]
fn a_leaf_stage_runs_as_fragments_that_together_give_the_rows_of_the_statement() {
    let catalogue = Catalogue::operators();
    let plan = catalogue.physical(STATEMENT).expect("planned");
    let (staged, leaf) = leaf_of(&plan, vec![4, 4, 4]);
    let spec = leaf_spec(&staged, &staged.stages[leaf], "db.events", 3, 512).expect("a fragment");
    assert_eq!(spec.out.kind, OutKind::Gather);
    assert!(spec.filter.is_some() && !spec.project.is_empty(), "{spec:?}");
    let spec = FragmentSpec::decode(&spec.encode().expect("encoded")).expect("decoded");
    let mut rows = Vec::new();
    for range in ranges_of(&spec, 3) {
        rows.extend(text_rows(&run_fragment(&spec, range)));
    }
    assert!(!rows.is_empty());
    assert_eq!(sorted(rows), sorted(catalogue.rows(STATEMENT)));
}

#[test]
fn a_scan_read_by_fragments_gives_the_rows_the_coordinator_filters_again() {
    let catalogue = Catalogue::operators();
    let plan = catalogue.physical("SELECT _id, qty FROM events WHERE qty > 6").expect("planned");
    let mut scans = Vec::new();
    find_scans(&plan, &mut scans);
    let [scan] = scans.as_slice() else { panic!("one scan in\n{plan}") };
    let spec = scan_fragment(scan, "db.events", 1, 1024).expect("a fragment");
    assert!(spec.filter.is_some(), "{spec:?}");
    let mut rows = Vec::new();
    for range in ranges_of(&spec, 4) {
        rows.extend(text_rows(&run_fragment(&spec, range)));
    }
    let want = catalogue.rows("SELECT _id, qty FROM events WHERE qty > 6");
    assert_eq!(sorted(rows), sorted(want));
}

fn find_scans(plan: &PhysicalPlan, out: &mut Vec<teseladb_sqlexec::physical_planner::ScanSpec>) {
    if let OperatorSpec::Scan(scan) = &plan.op {
        out.push(scan.clone());
    }
    plan.inputs.iter().for_each(|input| find_scans(input, out));
}

#[test]
fn a_filter_a_fragment_cannot_carry_stays_at_the_coordinator() {
    let catalogue = Catalogue::operators();
    let plan = catalogue.physical("SELECT _id FROM events WHERE random() < 2").expect("planned");
    let mut scans = Vec::new();
    find_scans(&plan, &mut scans);
    for scan in &scans {
        let spec = scan_fragment(scan, "db.events", 1, 1024).expect("a fragment");
        assert!(spec.filter.is_none(), "{spec:?}");
    }
}

#[test]
fn a_leaf_stage_with_a_partial_aggregation_is_refused_as_not_supported() {
    let catalogue = Catalogue::operators();
    let plan = catalogue
        .physical("SELECT country, count(*), sum(amount) FROM events GROUP BY country")
        .expect("planned");
    let (staged, leaf) = leaf_of(&plan, vec![2, 2]);
    let e = leaf_spec(&staged, &staged.stages[leaf], "db.events", 1, 1024).expect_err("refused");
    assert_eq!(code_of(&e), Some(COMMAND_NOT_SUPPORTED), "{e}");
    let spec = scan_fragment(
        match &staged.stages[leaf].operators[0] {
            OperatorSpec::Scan(scan) => scan,
            other => panic!("{other}"),
        },
        "db.events",
        1,
        1024,
    )
    .expect("a fragment");
    let mut with_partial = spec.clone();
    with_partial.partial =
        Some(teseladb_sqlexec::fragment::PartialSpec::TopK { order: Vec::new(), limit: 1 });
    let reader =
        Node::leaf(Box::new(BatchSource::new(read_schema(&spec).expect("schema"), Vec::new())));
    let config = Rc::new(ConfigOptions::default());
    let e =
        fragment_operators(&with_partial, reader, &node_functions(), &config).expect_err("refused");
    assert_eq!(code_of(&e), Some(COMMAND_NOT_SUPPORTED), "{e}");
}
