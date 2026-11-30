//! Leaf fragments from a plan (025 FR-039, FR-044): a leaf stage of a statement becomes the specification of its
//! fragments, which, read back on the node of each range over the rows of that range, give together the rows the
//! statement gives on one shard; what a fragment cannot carry is refused, so it stays at the coordinator.

mod sql;

use std::rc::Rc;

use sql::{Catalogue, env, sorted, tables, text_rows};
use teseladb_columns::array::{RecordBatch, RecordBatchOptions};
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::error::{COMMAND_NOT_SUPPORTED, code_of};
use teseladb_sqlexec::fragment::{FragmentSpec, OutKind, PartialSpec};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, leaf_spec, read_schema, scan_fragment};
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread};
use teseladb_sqlexec::operator::Operator;
use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan, ScanFactory, ScanSpec};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::stage::{Cluster, StageKind, cut};
use teseladb_sqlplan::common::config::ConfigOptions;

const STATEMENT: &str = "SELECT _id, amount * qty AS v, upper(country) AS c FROM events WHERE qty > 3 AND country <> 'FR'";

/// The rows of the events table cut in `parts` ranges, each with the columns `spec` reads.
fn ranges_of(spec: &FragmentSpec, parts: usize) -> Vec<RecordBatch> {
    table_ranges(spec, "events", parts)
}

/// The rows of table `table` cut in `parts` ranges, each with the columns `spec` reads.
fn table_ranges(spec: &FragmentSpec, table: &str, parts: usize) -> Vec<RecordBatch> {
    let schema = read_schema(spec).expect("a schema");
    let (_, batches) =
        tables::all().into_iter().find(|(name, _)| *name == table).expect("the table");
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
            // A fragment of `count(*)` reads no column: the range is its rows.
            let options = RecordBatchOptions::new().with_row_count(Some(to - from));
            RecordBatch::try_new_with_options(Rc::clone(&schema), columns, &options)
                .expect("a range")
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
fn a_leaf_stage_with_a_partial_aggregation_is_refused_by_the_stage_seam() {
    let catalogue = Catalogue::operators();
    let plan = catalogue
        .physical("SELECT country, count(*), sum(amount) FROM events GROUP BY country")
        .expect("planned");
    let (staged, leaf) = leaf_of(&plan, vec![2, 2]);
    let e = leaf_spec(&staged, &staged.stages[leaf], "db.events", 1, 1024).expect_err("refused");
    assert_eq!(code_of(&e), Some(COMMAND_NOT_SUPPORTED), "{e}");
}

/// The fragments of a test: each leaf's fragments run here over `parts` ranges of their table, and what they send
/// is gathered whole.
struct InProcess<'a> {
    catalogue: &'a Catalogue,
    parts: usize,
    /// The rows that crossed the exchanges to the coordinator.
    gathered: usize,
    /// The leaves cut, as their fragments ran them.
    cuts: Vec<FragmentSpec>,
}

impl ScanFactory for InProcess<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> teseladb_sqlplan::common::Result<Box<dyn Operator>> {
        sql::Scans(self.catalogue).scan(spec)
    }
}

impl LeafFactory for InProcess<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        Some((format!("db.{}", scan.table.table()), 1))
    }

    fn gather(&mut self, cut: &LeafCut) -> teseladb_sqlplan::common::Result<Box<dyn Operator>> {
        // As it travels.
        let spec = FragmentSpec::decode(&cut.spec.encode()?)?;
        let mut batches = Vec::new();
        for range in table_ranges(&spec, cut.scan.table.table(), self.parts) {
            for batch in run_fragment(&spec, range) {
                self.gathered += batch.num_rows();
                // What a fragment sends has the schema the coordinator receives with.
                let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
                batches.push(RecordBatch::try_new_with_options(
                    Rc::clone(&cut.schema),
                    batch.columns().to_vec(),
                    &options,
                )?);
            }
        }
        self.cuts.push(spec);
        Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), batches)))
    }
}

/// The rows of `sql` with its leaves run as fragments over `parts` ranges, with the fragments' leaves and the rows
/// they sent.
fn spread_rows<'a>(
    catalogue: &'a Catalogue,
    sql: &str,
    parts: usize,
) -> (Vec<String>, InProcess<'a>) {
    let plan = catalogue.physical(sql).expect("planned");
    let mut leaves = InProcess { catalogue, parts, gathered: 0, cuts: Vec::new() };
    let mut root =
        instantiate_spread(&plan, &mut leaves, 512).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows = Driver::with_units(&env(), 97).run(&mut root).expect("rows");
    (text_rows(&rows), leaves)
}

#[test]
fn a_partial_aggregation_runs_in_the_fragments_and_the_coordinator_merges_their_states() {
    let catalogue = Catalogue::operators();
    let statements = [
        "SELECT country, count(*) AS n, sum(amount) AS s, min(qty), max(qty), avg(amount) FROM events WHERE qty > 2 GROUP BY country",
        "SELECT count(*), sum(qty), count(DISTINCT country) FROM events",
        "SELECT device, upper(country) AS c, count(*) FILTER (WHERE qty > 5) FROM events GROUP BY device, upper(country)",
        "SELECT qty % 3 AS k, sum(amount * qty) FROM events GROUP BY qty % 3",
    ];
    let events = tables::all()
        .into_iter()
        .find(|(name, _)| *name == "events")
        .map(|(_, batches)| batches.iter().map(RecordBatch::num_rows).sum::<usize>())
        .expect("events");
    for sql in statements {
        let (rows, leaves) = spread_rows(&catalogue, sql, 4);
        assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
        assert!(
            leaves
                .cuts
                .iter()
                .all(|spec| matches!(spec.partial, Some(PartialSpec::Aggregate { .. }))),
            "{sql}: {:?}",
            leaves.cuts
        );
        // The states of the groups cross, not the rows.
        assert!(
            leaves.gathered < events / 4,
            "{sql}: {} rows of {events} crossed",
            leaves.gathered
        );
    }
}

#[test]
fn an_order_with_a_limit_and_a_limit_run_in_the_fragments() {
    let catalogue = Catalogue::operators();
    let statements = [
        ("SELECT _id, amount FROM events WHERE qty > 1 ORDER BY amount DESC, _id LIMIT 7", 7),
        ("SELECT _id, lower(device) AS d FROM events ORDER BY _id LIMIT 5 OFFSET 3", 8),
    ];
    for (sql, each) in statements {
        let (rows, leaves) = spread_rows(&catalogue, sql, 4);
        assert_eq!(rows, catalogue.rows(sql), "{sql}");
        assert!(
            leaves.cuts.iter().all(|spec| matches!(spec.partial, Some(PartialSpec::TopK { .. }))),
            "{sql}: {:?}",
            leaves.cuts
        );
        assert!(leaves.gathered <= 4 * each, "{sql}: {} rows crossed", leaves.gathered);
    }
    // A limit without an order: each fragment gives its first rows.
    let sql = "SELECT _id FROM events WHERE qty > 3 LIMIT 6";
    let (rows, leaves) = spread_rows(&catalogue, sql, 4);
    assert_eq!(rows.len(), 6, "{sql}");
    assert!(leaves.cuts.iter().all(|spec| spec.scan.limit == Some(6)), "{:?}", leaves.cuts);
    assert!(leaves.gathered <= 24, "{} rows crossed", leaves.gathered);
}

#[test]
fn a_projection_and_its_filters_run_in_the_fragments_and_a_volatile_one_stays_at_the_coordinator() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT _id, amount * qty AS v FROM events WHERE country <> 'FR' AND qty > 3";
    let (rows, leaves) = spread_rows(&catalogue, sql, 3);
    assert_eq!(sorted(rows), sorted(catalogue.rows(sql)));
    assert!(leaves.cuts.iter().all(|spec| !spec.project.is_empty()), "{:?}", leaves.cuts);
    // `random()` does not travel (each fragment would draw other values): the coordinator filters.
    let sql = "SELECT _id, qty FROM events WHERE random() < 2 AND qty > 6";
    let (rows, leaves) = spread_rows(&catalogue, sql, 3);
    assert_eq!(sorted(rows), sorted(catalogue.rows(sql)));
    assert!(
        leaves.cuts.iter().all(|spec| !spec.functions().contains(&"random")),
        "{:?}",
        leaves.cuts
    );
}
