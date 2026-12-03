//! Leaf fragments from a plan (025 FR-039, FR-044): a leaf stage of a statement becomes the specification of its
//! fragments, which, read back on the node of each range over the rows of that range, give together the rows the
//! statement gives on one shard; what a fragment cannot carry is refused, so it stays at the coordinator.

mod sql;

use std::rc::Rc;

use sql::{Catalogue, env, sorted, tables, text_rows};
use teseladb_columns::array::{RecordBatch, RecordBatchOptions};
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::error::{COMMAND_NOT_SUPPORTED, code_of};
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec, OutKind, PartialSpec};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, leaf_spec, read_schema, scan_fragment};
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread, leaf_cut};
use teseladb_sqlexec::operator::Operator;
use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan, ScanFactory, ScanSpec};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::stage::{Cluster, StageKind, cut, explain};
use teseladb_sqlexec::statistics::{
    Bound, EXPLAIN_BOUNDS_LINE, EXPLAIN_LINE, bound_states, bounds_only, count_states, counts_only,
    from_statistics, leaf_bounds_only, leaf_counts_only,
};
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

/// The least or greatest value of column `b.column` of `range`, as an array of one row.
fn range_bound(range: &RecordBatch, b: &Bound) -> teseladb_columns::array::ArrayRef {
    use teseladb_columns::array::{Float64Array, Int64Array, StringArray};
    use teseladb_columns::compute::{max, max_string, min, min_string};
    let column = range.column_by_name(&b.column).expect("the column");
    let any = column.as_any();
    if let Some(a) = any.downcast_ref::<Int64Array>() {
        let v = if b.greatest { max(a) } else { min(a) };
        return Rc::new(Int64Array::from(vec![v]));
    }
    if let Some(a) = any.downcast_ref::<Float64Array>() {
        let v = if b.greatest { max(a) } else { min(a) };
        return Rc::new(Float64Array::from(vec![v]));
    }
    let a = any.downcast_ref::<StringArray>().expect("a column of integers, doubles or text");
    let v = if b.greatest { max_string(a) } else { min_string(a) };
    Rc::new(StringArray::from(vec![v]))
}

/// The schema of what the fragment `spec` gives.
fn fragment_schema(spec: &FragmentSpec) -> teseladb_columns::datatypes::SchemaRef {
    let empty =
        Node::leaf(Box::new(BatchSource::new(read_schema(spec).expect("a schema"), Vec::new())));
    let config = Rc::new(ConfigOptions::default());
    fragment_operators(spec, empty, &node_functions(), &config).expect("operators").1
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
fn the_operators_of_a_scan_s_fragments_are_its_reader_and_the_filter_they_carry() {
    use teseladb_sqlexec::leaf::scan_operators;
    let catalogue = Catalogue::operators();
    for (sql, filtered) in [
        ("SELECT _id, qty FROM events WHERE qty > 6", true),
        ("SELECT _id FROM events WHERE random() < 2", false),
    ] {
        let plan = catalogue.physical(sql).expect("planned");
        let mut scans = Vec::new();
        find_scans(&plan, &mut scans);
        let [scan] = scans.as_slice() else { panic!("one scan in\n{plan}") };
        let spec = scan_fragment(scan, "db.events", 1, 1024).expect("a fragment");
        let operators = scan_operators(scan, &spec);
        let names: Vec<&str> = operators.iter().map(OperatorSpec::name).collect();
        let want: &[&str] = if filtered { &["Scan", "Filter"] } else { &["Scan"] };
        assert_eq!(names, want, "{sql}");
        // The reader does not filter: its filter is the next operator.
        let OperatorSpec::Scan(reader) = &operators[0] else { panic!("{sql}") };
        assert!(reader.filters.is_empty(), "{sql}");
    }
}

/// The conditions `filter` is the `AND` of.
fn conditions(filter: &ExprSpec, out: &mut Vec<ExprSpec>) {
    match filter {
        ExprSpec::Call { name, args } if name == "$AND" => {
            args.iter().for_each(|arg| conditions(arg, out));
        }
        other => out.push(other.clone()),
    }
}

/// The scan of a plan that is a chain over one.
fn scan_of(plan: &PhysicalPlan) -> &PhysicalPlan {
    match &plan.op {
        OperatorSpec::Scan(_) => plan,
        _ => scan_of(plan.inputs.first().expect("a chain over a scan")),
    }
}

/// The plan of a node's table pushes the conditions of a `WHERE` into its scan, which may let through more than
/// they do, and keeps the filter over it; the fragment took the two, each condition twice in the filter its operator
/// evaluates (025 campaign, profiled pass t2-all: `Filter(amount > 990 AND country = ES AND amount > 990 AND
/// country = ES)`, 7.4 % of the node's CPU in a query that keeps 471 rows of ten million).
#[test]
fn a_fragment_carries_each_condition_of_its_filter_once() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT amount, country FROM events WHERE amount > 990 AND country = 'ES'";
    let plan = catalogue.physical(sql).expect("planned");
    // The tables of these tests filter as their scans say, so their plans keep no filter: the one a node's table
    // keeps is put over the scan here, a condition a filter.
    let scan = scan_of(&plan).clone();
    let OperatorSpec::Scan(spec) = &scan.op else { unreachable!("a scan") };
    assert_eq!(spec.filters.len(), 2, "{plan}");
    let filtered = spec.filters.iter().fold(scan.clone(), |below, predicate| PhysicalPlan {
        op: OperatorSpec::Filter { predicate: Rc::clone(predicate) },
        schema: Rc::clone(&below.schema),
        rows: below.rows,
        inputs: vec![below],
    });
    let once = |spec: &FragmentSpec, how: &str| {
        let mut all = Vec::new();
        conditions(spec.filter.as_ref().expect("a filter"), &mut all);
        assert_eq!(all.len(), 2, "{how}: {all:?}");
        assert_ne!(all[0], all[1], "{how}: {all:?}");
    };
    let leaves = InProcess {
        catalogue: &catalogue,
        parts: 4,
        gathered: 0,
        cuts: Vec::new(),
        statistics: false,
        from_statistics: 0,
    };
    let cut = leaf_cut(&filtered, &leaves, 512).expect("a leaf");
    once(&cut.spec, "the leaf cut");
    let (staged, leaf) = leaf_of(&filtered, vec![4, 4, 4]);
    let spec = leaf_spec(&staged, &staged.stages[leaf], "db.events", 3, 512).expect("a fragment");
    once(&spec, "the leaf stage");
    // And the fragment gives the rows of the statement, with the scan's columns in the scan's order.
    let spec = FragmentSpec::decode(&spec.encode().expect("encoded")).expect("decoded");
    let mut rows = Vec::new();
    for range in ranges_of(&spec, 3) {
        rows.extend(text_rows(&run_fragment(&spec, range)));
    }
    let names: Vec<&str> = scan.schema.fields().iter().map(|f| f.name().as_str()).collect();
    let same =
        format!("SELECT {} FROM events WHERE amount > 990 AND country = 'ES'", names.join(", "));
    assert!(!rows.is_empty());
    assert_eq!(sorted(rows), sorted(catalogue.rows(&same)));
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
    /// Each fragment that only counts its rows answers from the count of its range, as a node whose range gives it
    /// exactly does (`teseladb_sqlexec::statistics`), instead of reading the rows.
    statistics: bool,
    /// The fragments that answered so.
    from_statistics: usize,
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
            let bounds = bounds_only(&spec).filter(|_| self.statistics);
            let sent = match (self.statistics && counts_only(&spec), bounds) {
                (true, _) => {
                    self.from_statistics += 1;
                    let rows = u64::try_from(range.num_rows()).expect("rows");
                    vec![count_states(&fragment_schema(&spec), rows)?]
                }
                (false, Some(bounds)) => {
                    // As a node whose blocks keep the bounds of the range's columns: each least or greatest value
                    // as the bounds give it, here from the range's column itself.
                    self.from_statistics += 1;
                    let values = bounds.iter().map(|b| range_bound(&range, b)).collect();
                    vec![bound_states(&fragment_schema(&spec), values)?]
                }
                (false, None) => run_fragment(&spec, range),
            };
            for batch in sent {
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
    spread_rows_with(catalogue, sql, parts, false)
}

/// [`spread_rows`], with the fragments that only count their rows answering from their range's count when
/// `statistics`.
fn spread_rows_with<'a>(
    catalogue: &'a Catalogue,
    sql: &str,
    parts: usize,
    statistics: bool,
) -> (Vec<String>, InProcess<'a>) {
    let plan = catalogue.physical(sql).expect("planned");
    let mut leaves = InProcess {
        catalogue,
        parts,
        gathered: 0,
        cuts: Vec::new(),
        statistics,
        from_statistics: 0,
    };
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

/// Counts of rows only: each fragment may send the count of its range in place of its rows.
const COUNTS: [&str; 2] =
    ["SELECT count(*) FROM events", "SELECT count(*) AS n, count(1) AS m FROM events"];

/// Statements that read their rows: a filter, a count of a column (its nulls are not counted), a distinct count, a
/// `FILTER`, another aggregate beside the count, groups.
const READ: [&str; 6] = [
    "SELECT count(*) FROM events WHERE qty > 3",
    "SELECT count(qty) FROM events",
    "SELECT count(DISTINCT country) FROM events",
    "SELECT count(*) FILTER (WHERE qty > 5) FROM events",
    "SELECT count(*), sum(qty) FROM events",
    "SELECT country, count(*) FROM events GROUP BY country",
];

#[test]
fn a_count_answered_from_the_count_of_each_range_gives_what_the_scan_gives() {
    // 025, the original's `AggregateStatistics`: the oracle is the same statement with every fragment reading its
    // rows, and the statement run whole on one shard.
    let catalogue = Catalogue::operators();
    for parts in [1, 4, 7] {
        for sql in COUNTS {
            let (scanned, _) = spread_rows(&catalogue, sql, parts);
            let (counted, leaves) = spread_rows_with(&catalogue, sql, parts, true);
            assert_eq!(counted, scanned, "{sql}, {parts} ranges");
            assert_eq!(sorted(counted), sorted(catalogue.rows(sql)), "{sql}");
            assert_eq!(leaves.from_statistics, parts, "{sql}: every range answered from its count");
            // One state per range crossed, not the rows.
            assert_eq!(leaves.gathered, parts, "{sql}");
        }
        for sql in READ {
            let (counted, leaves) = spread_rows_with(&catalogue, sql, parts, true);
            assert_eq!(sorted(counted), sorted(catalogue.rows(sql)), "{sql}");
            assert_eq!(leaves.from_statistics, 0, "{sql}: {:?}", leaves.cuts);
        }
    }
}

#[test]
fn a_fragment_answers_from_statistics_only_when_its_coordinator_lets_it() {
    let catalogue = Catalogue::operators();
    let (_, leaves) = spread_rows(&catalogue, COUNTS[0], 2);
    let mut spec = leaves.cuts[0].clone();
    assert!(counts_only(&spec), "{spec:?}");
    assert!(!from_statistics(&spec), "the planner leaves it to the coordinator of the cluster");
    spec.statistics = true;
    assert!(from_statistics(&spec));
    let (_, leaves) = spread_rows(&catalogue, READ[0], 2);
    let mut filtered = leaves.cuts[0].clone();
    filtered.statistics = true;
    assert!(!from_statistics(&filtered), "{filtered:?}");
    // The state of a count is one Int64 per aggregate; a schema of anything else is refused, and the fragment reads.
    let schema = fragment_schema(&spec);
    let states = count_states(&schema, 12).expect("the states");
    assert_eq!(states.num_rows(), 1);
    let other = Rc::new(teseladb_columns::datatypes::Schema::new(vec![
        teseladb_columns::datatypes::Field::new(
            "c",
            teseladb_columns::datatypes::DataType::Utf8,
            true,
        ),
    ]));
    assert!(count_states(&other, 12).is_err());
}

#[test]
fn explain_shows_the_leaves_that_answer_from_the_statistics_of_their_ranges() {
    let catalogue = Catalogue::operators();
    for sql in COUNTS {
        let plan = catalogue.physical(sql).expect("planned");
        let (staged, leaf) = leaf_of(&plan, vec![2, 2]);
        assert!(leaf_counts_only(&staged.stages[leaf].operators), "{sql}\n{}", explain(&staged));
        assert!(explain(&staged).contains(EXPLAIN_LINE), "{sql}\n{}", explain(&staged));
    }
    for sql in READ {
        let plan = catalogue.physical(sql).expect("planned");
        let staged = cut(&plan, &Cluster::new(vec![2, 2])).expect("cut");
        assert!(!explain(&staged).contains(EXPLAIN_LINE), "{sql}\n{}", explain(&staged));
    }
}

/// `min` and `max` of columns only: each fragment may send the bounds of its range's blocks in place of its rows.
const BOUNDS: [&str; 3] = [
    "SELECT min(qty), max(qty) FROM events",
    "SELECT max(amount) AS top, min(country) FROM events",
    "SELECT min(ts), max(ts), max(qty) FROM events",
];

/// Statements with `min` or `max` that read their rows: a filter, an expression, another aggregate, groups.
const BOUNDS_READ: [&str; 4] = [
    "SELECT min(qty) FROM events WHERE country = 'ES'",
    "SELECT max(qty + 1) FROM events",
    "SELECT min(qty), count(*) FROM events",
    "SELECT country, max(qty) FROM events GROUP BY country",
];

#[test]
fn min_and_max_answered_from_the_bounds_of_each_range_give_what_the_scan_gives() {
    // 025, the original's `AggregateStatistics` for `min` and `max`: the oracle is the statement with every fragment
    // reading its rows, and the statement run whole on one shard.
    let catalogue = Catalogue::operators();
    for parts in [1, 4, 7] {
        for sql in BOUNDS {
            let (scanned, _) = spread_rows(&catalogue, sql, parts);
            let (bounded, leaves) = spread_rows_with(&catalogue, sql, parts, true);
            assert_eq!(bounded, scanned, "{sql}, {parts} ranges");
            assert_eq!(sorted(bounded), sorted(catalogue.rows(sql)), "{sql}");
            assert_eq!(
                leaves.from_statistics, parts,
                "{sql}: every range answered from its bounds"
            );
            assert_eq!(leaves.gathered, parts, "{sql}: one state per range crossed");
            assert!(leaves.cuts.iter().all(|spec| bounds_only(spec).is_some()), "{sql}");
        }
        for sql in BOUNDS_READ {
            let (bounded, leaves) = spread_rows_with(&catalogue, sql, parts, true);
            assert_eq!(sorted(bounded), sorted(catalogue.rows(sql)), "{sql}");
            assert_eq!(leaves.from_statistics, 0, "{sql}: {:?}", leaves.cuts);
        }
    }
}

#[test]
fn the_bounds_a_fragment_sends_are_its_states_and_explain_shows_the_leaves_that_send_them() {
    let catalogue = Catalogue::operators();
    let (_, leaves) = spread_rows(&catalogue, BOUNDS[0], 2);
    let mut spec = leaves.cuts[0].clone();
    let bounds = bounds_only(&spec).expect("min and max of a column");
    assert_eq!(
        bounds,
        vec![
            Bound { column: "qty".into(), greatest: false },
            Bound { column: "qty".into(), greatest: true }
        ]
    );
    assert!(!from_statistics(&spec), "the planner leaves it to the coordinator of the cluster");
    spec.statistics = true;
    assert!(from_statistics(&spec));
    // A value of another type than the state's, or one too few: refused, and the fragment reads.
    let schema = fragment_schema(&spec);
    let ints = || -> teseladb_columns::array::ArrayRef {
        Rc::new(teseladb_columns::array::Int64Array::from(vec![Some(3)]))
    };
    assert!(bound_states(&schema, vec![ints(), ints()]).is_ok());
    assert!(bound_states(&schema, vec![ints()]).is_err());
    let text: teseladb_columns::array::ArrayRef =
        Rc::new(teseladb_columns::array::StringArray::from(vec![Some("x")]));
    assert!(bound_states(&schema, vec![ints(), text]).is_err());
    for sql in BOUNDS {
        let plan = catalogue.physical(sql).expect("planned");
        let (staged, leaf) = leaf_of(&plan, vec![2, 2]);
        assert!(leaf_bounds_only(&staged.stages[leaf].operators), "{sql}\n{}", explain(&staged));
        assert!(explain(&staged).contains(EXPLAIN_BOUNDS_LINE), "{sql}\n{}", explain(&staged));
    }
    for sql in BOUNDS_READ {
        let plan = catalogue.physical(sql).expect("planned");
        let staged = cut(&plan, &Cluster::new(vec![2, 2])).expect("cut");
        assert!(!explain(&staged).contains(EXPLAIN_BOUNDS_LINE), "{sql}\n{}", explain(&staged));
    }
}

/// The error of the operators of `spec` over an empty reader of its columns.
fn operators_error(spec: &FragmentSpec) -> teseladb_sqlplan::common::SqlError {
    let config = Rc::new(ConfigOptions::default());
    let reader = match read_schema(spec) {
        Ok(schema) => Node::leaf(Box::new(BatchSource::new(schema, Vec::new()))),
        Err(error) => return error,
    };
    match fragment_operators(spec, reader, &node_functions(), &config) {
        Ok(_) => panic!("{spec:?} built"),
        Err(error) => error,
    }
}

#[test]
fn a_fragment_from_another_node_with_what_its_operators_cannot_take_is_refused() {
    use teseladb_sqlplan::common::SqlError;
    let catalogue = Catalogue::operators();
    let (_, grouped) =
        spread_rows(&catalogue, "SELECT country, sum(qty) FROM events GROUP BY country", 2);
    let (_, ordered) = spread_rows(&catalogue, "SELECT _id FROM events ORDER BY _id LIMIT 3", 2);
    let (_, limited) = spread_rows(&catalogue, "SELECT _id FROM events LIMIT 3", 2);
    let plan_error = |error: SqlError, message: &str| {
        assert!(matches!(&error, SqlError::Plan(m) if m == message), "{error}");
    };
    let mut spec = grouped.cuts[0].clone();
    spec.scan.types.pop();
    plan_error(operators_error(&spec), "a fragment without the types of its columns");
    let mut spec = grouped.cuts[0].clone();
    spec.scan.types[0] = "NoSuchType".into();
    plan_error(operators_error(&spec), "a fragment with a column of an unknown type NoSuchType");
    let mut spec = limited.cuts[0].clone();
    spec.scan.limit = Some(-1);
    plan_error(operators_error(&spec), "a fragment with a negative limit");
    let mut spec = ordered.cuts[0].clone();
    let Some(PartialSpec::TopK { limit, .. }) = &mut spec.partial else { panic!("{spec:?}") };
    *limit = -1;
    plan_error(operators_error(&spec), "a fragment's top-k with a negative limit");
    let mut spec = grouped.cuts[0].clone();
    let Some(PartialSpec::Aggregate { aggregates, .. }) = &mut spec.partial else {
        panic!("{spec:?}")
    };
    aggregates[0].function = "no_such_aggregate".into();
    let error = operators_error(&spec);
    assert_eq!(code_of(&error), Some(COMMAND_NOT_SUPPORTED), "{error}");
}

#[test]
fn a_stage_that_is_not_a_leaf_has_no_fragment() {
    let catalogue = Catalogue::operators();
    let plan = catalogue.physical(STATEMENT).expect("planned");
    let (staged, leaf) = leaf_of(&plan, vec![4, 4]);
    let other = staged.stages.iter().position(|stage| stage.id != staged.stages[leaf].id);
    let other = other.expect("a stage beside the leaf");
    let error =
        leaf_spec(&staged, &staged.stages[other], "db.events", 1, 512).expect_err("no leaf");
    assert!(
        matches!(&error, teseladb_sqlplan::common::SqlError::Internal(m) if m.ends_with("is not a leaf")),
        "{error}"
    );
}

#[test]
fn a_partial_top_of_no_groups_keeps_every_group_of_its_range() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT country, max(qty) AS m FROM events GROUP BY country ORDER BY m DESC LIMIT 2";
    let (rows, leaves) = spread_rows(&catalogue, sql, 2);
    // Countries tied on the maximum may come in either order: the maxima must be the statement's, and each row a
    // group of the table.
    let maxima = |rows: &[String]| -> Vec<String> {
        rows.iter().map(|row| row.rsplit('|').next().unwrap_or_default().to_owned()).collect()
    };
    assert_eq!(maxima(&rows), maxima(&catalogue.rows(sql)));
    let groups = catalogue.rows("SELECT country, max(qty) AS m FROM events GROUP BY country");
    assert!(rows.iter().all(|row| groups.contains(row)), "{rows:?}");
    let bounded = leaves.cuts[0].clone();
    let mut unbounded = bounded.clone();
    let Some(PartialSpec::Aggregate { top: Some(top), .. }) = &mut unbounded.partial else {
        panic!("a bounded partial aggregation: {bounded:?}")
    };
    top.limit = 0;
    let countries = catalogue.rows("SELECT DISTINCT country FROM events").len();
    for range in ranges_of(&bounded, 1) {
        let some: usize =
            run_fragment(&bounded, range.clone()).iter().map(RecordBatch::num_rows).sum();
        let every: usize = run_fragment(&unbounded, range).iter().map(RecordBatch::num_rows).sum();
        assert!(some <= 2, "{some} groups kept");
        assert_eq!(every, countries);
    }
}

#[test]
fn a_leaf_stage_joins_the_filters_before_its_projection_and_refuses_what_comes_after_it() {
    use teseladb_sqlexec::fragment::ExprSpec;
    use teseladb_sqlexec::physical_expr::expressions::lit;
    use teseladb_sqlplan::common::SqlError;
    let catalogue = Catalogue::operators();
    let plan = catalogue.physical(STATEMENT).expect("planned");
    let (staged, leaf) = leaf_of(&plan, vec![4, 4]);
    let stage = &staged.stages[leaf];
    let names: Vec<&str> = stage.operators.iter().map(OperatorSpec::name).collect();
    assert_eq!(names, ["Scan", "Projection"], "{stage:?}");
    let filter = || OperatorSpec::Filter { predicate: lit(true) };
    let refused = |operators: Vec<OperatorSpec>| {
        let mut other = stage.clone();
        other.operators = operators;
        leaf_spec(&staged, &other, "db.events", 1, 512).expect_err("refused")
    };

    // A filter between the scan and the projection is carried with the scan's own, which it joins.
    let mut before = stage.clone();
    before.operators.insert(1, filter());
    let spec = leaf_spec(&staged, &before, "db.events", 1, 512).expect("a fragment");
    assert!(
        matches!(&spec.filter, Some(ExprSpec::Call { name, args }) if name == "$AND" && args.len() == 2),
        "{spec:?}"
    );
    let mut rows = Vec::new();
    for range in ranges_of(&spec, 2) {
        rows.extend(text_rows(&run_fragment(&spec, range)));
    }
    assert_eq!(sorted(rows), sorted(catalogue.rows(STATEMENT)));

    // A filter or a second projection over the projection is not the fragment's.
    let scan = stage.operators[0].clone();
    let projection = stage.operators[1].clone();
    for operators in [
        vec![scan.clone(), projection.clone(), filter()],
        vec![scan.clone(), projection.clone(), projection.clone()],
    ] {
        let error = refused(operators);
        assert_eq!(code_of(&error), Some(COMMAND_NOT_SUPPORTED), "{error}");
    }
    // A leaf stage starts by its scan.
    let error = refused(vec![projection]);
    assert!(
        matches!(&error, SqlError::Internal(m) if m.ends_with("does not start by a scan")),
        "{error}"
    );

    // A scan whose filter cannot travel is not a fragment's.
    let plan = catalogue.physical("SELECT _id FROM events WHERE random() < 2").expect("planned");
    let (staged, leaf) = leaf_of(&plan, vec![4, 4]);
    let error = leaf_spec(&staged, &staged.stages[leaf], "db.events", 1, 512).expect_err("refused");
    assert_eq!(code_of(&error), Some(COMMAND_NOT_SUPPORTED), "{error}");
}

#[test]
fn a_partial_top_from_another_node_whose_aggregate_has_a_filter_or_two_states_keeps_every_group() {
    // The coordinator bounds only a single `min` or `max` without a filter; a specification that comes with a
    // filter or with an aggregate of two states gets the unbounded partial half, which gives the same rows.
    use teseladb_sqlexec::fragment::ExprSpec;
    let catalogue = Catalogue::operators();
    let sql = "SELECT country, max(qty) AS m FROM events GROUP BY country ORDER BY m DESC LIMIT 2";
    let (_, leaves) = spread_rows(&catalogue, sql, 2);
    let bounded = leaves.cuts[0].clone();
    let (_, filtered) = spread_rows(
        &catalogue,
        "SELECT country, max(qty) FILTER (WHERE qty < 9) FROM events GROUP BY country",
        2,
    );
    let Some(PartialSpec::Aggregate { aggregates, top: None, .. }) = &filtered.cuts[0].partial
    else {
        panic!("an unbounded partial aggregation: {:?}", filtered.cuts[0])
    };
    let filter: ExprSpec = aggregates[0].filter.clone().expect("a filter");
    let (_, averaged) =
        spread_rows(&catalogue, "SELECT country, avg(qty) FROM events GROUP BY country", 2);
    let Some(PartialSpec::Aggregate { aggregates, .. }) = &averaged.cuts[0].partial else {
        panic!("a partial aggregation: {:?}", averaged.cuts[0])
    };
    let average = aggregates[0].clone();
    let countries = catalogue.rows("SELECT DISTINCT country FROM events").len();
    let with = |change: &dyn Fn(&mut teseladb_sqlexec::fragment::AggregateSpec)| {
        let mut spec = bounded.clone();
        let Some(PartialSpec::Aggregate { aggregates, top: Some(_), .. }) = &mut spec.partial
        else {
            panic!("a bounded partial aggregation: {bounded:?}")
        };
        change(&mut aggregates[0]);
        spec
    };
    let groups_of = |spec: &FragmentSpec| -> Vec<usize> {
        ranges_of(spec, 1)
            .into_iter()
            .map(|range| run_fragment(spec, range).iter().map(RecordBatch::num_rows).sum())
            .collect()
    };
    assert!(groups_of(&bounded).iter().all(|&groups| groups <= 2));
    let with_filter = with(&|aggregate| aggregate.filter = Some(filter.clone()));
    let averaged = with(&|aggregate| *aggregate = average.clone());
    for spec in [with_filter, averaged] {
        assert_eq!(groups_of(&spec), vec![countries], "{spec:?}");
    }
}

#[test]
fn a_filter_over_a_projection_of_a_scan_is_not_a_fragment_s() {
    // The filter on a volatile column stays over the projection that computes it: a fragment filters the scan's
    // columns only, and the volatile projection does not travel either, so the fragments read the scan and the
    // coordinator runs the rest.
    let catalogue = Catalogue::operators();
    let sql = "SELECT _id FROM (SELECT _id, qty + random() AS r FROM events) AS t WHERE r > 0";
    let (rows, leaves) = spread_rows(&catalogue, sql, 2);
    assert_eq!(sorted(rows), sorted(catalogue.rows("SELECT _id FROM events")));
    let spec = leaves.cuts.first().expect("a leaf");
    assert!(spec.filter.is_none() && spec.project.is_empty(), "{spec:?}");
}
