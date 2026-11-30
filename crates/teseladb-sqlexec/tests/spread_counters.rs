//! `EXPLAIN` and `EXPLAIN ANALYZE` of a statement spread over ranges (025 FR-039): the stages shown are the leaves
//! and keyed stages the statement opens, recorded as its factory opens them, and what each fragment counts of the
//! operators it builds goes, by their number, to the operators its stage shows; the rows the counters give add up to
//! the statement's.

mod sql;

use std::collections::BTreeMap;
use std::rc::Rc;

use sql::{Catalogue, env, sorted, tables, text_rows};
use teseladb_columns::array::{RecordBatch, RecordBatchOptions};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlexec::counters::RemoteCounters;
use teseladb_sqlexec::driver::{Driver, Node, PlanStats};
use teseladb_sqlexec::fragment::FragmentSpec;
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, read_schema};
use teseladb_sqlexec::keyed::{KeyedCut, KeyedInput, input_schema, stage_operators};
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread_counted};
use teseladb_sqlexec::operator::Operator;
use teseladb_sqlexec::physical_planner::{OperatorSpec, ScanFactory, ScanSpec};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::spread_stages::{
    LeafStage, SpreadStages, StageFeed, leaf_exchange, stage_exchange,
};
use teseladb_sqlexec::stage::{ExchangeKind, StageKind, StagedPlan};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::config::ConfigOptions;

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
            let options = RecordBatchOptions::new().with_row_count(Some(to - from));
            RecordBatch::try_new_with_options(Rc::clone(&schema), columns, &options)
                .expect("a range")
        })
        .collect()
}

/// The rows of table `table`.
fn table_rows(table: &str) -> u64 {
    let (_, batches) =
        tables::all().into_iter().find(|(name, _)| *name == table).expect("the table");
    batches.iter().map(|batch| batch.num_rows() as u64).sum()
}

/// `batch` with `schema`, as the receiver decodes it.
fn with_schema(batch: &RecordBatch, schema: &SchemaRef) -> RecordBatch {
    let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
    RecordBatch::try_new_with_options(Rc::clone(schema), batch.columns().to_vec(), &options)
        .expect("same columns")
}

/// What one fragment of `spec` gives over `range`, and what it counts, as a node's fragment does.
fn counted_fragment(spec: &FragmentSpec, range: RecordBatch) -> (Vec<RecordBatch>, RemoteCounters) {
    let reader = Node::leaf(Box::new(BatchSource::new(range.schema(), vec![range])));
    let config = Rc::new(ConfigOptions::default());
    let (root, _) =
        fragment_operators(spec, reader, &node_functions(), &config).expect("operators");
    let stats = Rc::new(PlanStats::default());
    let mut root = root.counted_each(&stats);
    let batches = Driver::with_units(&env(), 97).run(&mut root).expect("rows");
    let mut counters = RemoteCounters::default();
    counters.add(&stats.all());
    // As a node sends them.
    let counters = RemoteCounters::decode(&counters.encode()).expect("counters");
    (batches, counters)
}

/// The leaves and keyed stages of a statement run here, each fragment over one range of its table, the stages
/// recorded as they are opened and the counters of each fragment kept by its number.
struct Counted<'a> {
    catalogue: &'a Catalogue,
    partitions: Vec<(u32, u32)>,
    stages: SpreadStages,
    remote: BTreeMap<u32, RemoteCounters>,
    next_fragment: u32,
    next_exchange: u32,
    /// Whether every node reads chained stages.
    chains: bool,
}

impl Counted<'_> {
    fn exchange(&mut self) -> u32 {
        self.next_exchange += 1;
        self.next_exchange - 1
    }

    /// Runs the fragments of `leaf`, numbered from `first`, one per range of its scan: what they give.
    fn fragments(&mut self, leaf: &LeafCut, first: u32) -> Result<Vec<RecordBatch>> {
        let spec = FragmentSpec::decode(&leaf.spec.encode()?)?;
        let parts = leaf.scan.ranges.len();
        let mut out = Vec::new();
        for (index, range) in
            table_ranges(&spec, leaf.scan.table.table(), parts).into_iter().enumerate()
        {
            let (batches, counters) = counted_fragment(&spec, range);
            out.extend(batches.iter().map(|batch| with_schema(batch, &leaf.schema)));
            self.remote.insert(first + index as u32, counters);
        }
        Ok(out)
    }

    fn leaf_stage(leaf: &LeafCut, first_fragment: u32, exchange: u32) -> LeafStage {
        LeafStage {
            collection: format!("db.{}", leaf.scan.table.table()),
            ranges: leaf.scan.ranges.clone(),
            operators: leaf.operators.clone(),
            first_fragment,
            exchange,
            statistics: true,
        }
    }
}

impl ScanFactory for Counted<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        sql::Scans(self.catalogue).scan(spec)
    }
}

impl LeafFactory for Counted<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        Some((format!("db.{}", scan.table.table()), 1))
    }

    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>> {
        let first = self.next_fragment;
        let exchange = self.exchange();
        let batches = self.fragments(cut, first)?;
        self.next_fragment += cut.scan.ranges.len() as u32;
        self.stages.leaf(Self::leaf_stage(cut, first, exchange));
        Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), batches)))
    }

    fn partitions(&self, _scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        self.partitions.clone()
    }

    fn stage_chains(&self) -> bool {
        self.chains
    }

    /// One partition runs every key: the stage's other partitions, if any, count nothing, as those of a node that
    /// sends no counters.
    fn gather_keyed(&mut self, cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        let (out, _) = self.keyed(cut)?;
        let out = out.iter().map(|batch| with_schema(batch, &cut.schema)).collect();
        Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), out)))
    }
}

impl Counted<'_> {
    /// Runs the keyed stage `cut` on one partition, after the stages that feed it, recording each as the coordinator
    /// opens it: what it gives, and its number.
    fn keyed(&mut self, cut: &KeyedCut) -> Result<(Vec<RecordBatch>, usize)> {
        let config = Rc::new(ConfigOptions::default());
        let functions = node_functions();
        let mut feeds = Vec::new();
        let mut nodes = Vec::new();
        for (index, input) in cut.inputs.iter().enumerate() {
            let received = input_schema(&cut.stage.inputs[index], &functions, &config)?;
            let batches = match input {
                KeyedInput::Leaf(leaf) => {
                    let first = self.next_fragment;
                    let exchange = self.exchange();
                    let batches = self.fragments(leaf, first)?;
                    self.next_fragment += leaf.scan.ranges.len() as u32;
                    let feed = StageFeed::Leaf(Self::leaf_stage(leaf, first, exchange));
                    feeds.push((feed, leaf_exchange(leaf)));
                    batches
                }
                KeyedInput::Stage(below) => {
                    let (batches, id) = self.keyed(below)?;
                    feeds.push((StageFeed::Stage(id), stage_exchange(below)));
                    batches
                }
            };
            let batches = batches.iter().map(|batch| with_schema(batch, &received)).collect();
            nodes.push(Node::leaf(Box::new(BatchSource::new(received, batches))));
        }
        let first = self.next_fragment;
        let out_exchange = self.exchange();
        let (root, _) = stage_operators(&cut.stage, nodes, &functions, &config)?;
        let stats = Rc::new(PlanStats::default());
        let mut root = root.counted(&stats, 0);
        let out = Driver::with_units(&env(), 97).run(&mut root)?;
        let mut counters = RemoteCounters::default();
        counters.add(&stats.all());
        self.remote.insert(first, counters);
        self.next_fragment = first + cut.partitions.len() as u32;
        let id = self.stages.keyed(
            feeds,
            cut.partitions.clone(),
            (cut.operator.clone(), first, out_exchange),
        );
        Ok((out, id))
    }
}

/// What `sql` gives spread, its stages and, for each stage, the counters of each operator summed over its fragments
/// (the coordinator's from its own counts).
struct Analyzed {
    rows: Vec<String>,
    result_rows: u64,
    plan: StagedPlan,
    /// By stage, by operator: (rows, steps); and how many fragments of the stage sent counters.
    counters: BTreeMap<(usize, usize), (u64, u64)>,
    counted_fragments: BTreeMap<usize, usize>,
}

fn analyze(catalogue: &Catalogue, sql: &str, partitions: Vec<(u32, u32)>) -> Analyzed {
    analyze_with(catalogue, sql, partitions, false)
}

/// [`analyze`] with chained stages when `chains`.
fn analyze_with(
    catalogue: &Catalogue,
    sql: &str,
    partitions: Vec<(u32, u32)>,
    chains: bool,
) -> Analyzed {
    let plan = catalogue.physical(sql).expect("planned");
    let mut factory = Counted {
        catalogue,
        partitions,
        stages: SpreadStages::default(),
        remote: BTreeMap::new(),
        next_fragment: 0,
        next_exchange: 0,
        chains,
    };
    let mut spread = instantiate_spread_counted(&plan, &mut factory, 512)
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let batches = Driver::with_units(&env(), 97).run(&mut spread.root).expect("rows");
    let result_rows = batches.iter().map(|batch| batch.num_rows() as u64).sum();
    let coordinator = factory.stages.coordinator();
    let mut counters = BTreeMap::new();
    for (number, done) in spread.stats.all().iter().enumerate() {
        counters.insert((coordinator, number), (done.rows, done.steps));
    }
    let mut counted_fragments = BTreeMap::new();
    for (stage, numbers) in factory.stages.fragments() {
        for fragment in numbers {
            let Some(remote) = factory.remote.get(&fragment) else { continue };
            *counted_fragments.entry(stage).or_insert(0) += 1;
            for (number, done) in remote.operators.iter().enumerate() {
                let sum = counters.entry((stage, number)).or_insert((0, 0));
                sum.0 += done.rows;
                sum.1 += done.steps;
            }
        }
    }
    Analyzed {
        rows: text_rows(&batches),
        result_rows,
        plan: factory.stages.plan(spread.operators),
        counters,
        counted_fragments,
    }
}

#[test]
fn each_fragment_counts_one_operator_for_each_operator_its_leaf_shows() {
    let catalogue = Catalogue::operators();
    let statements = [
        ("SELECT _id, amount FROM events WHERE qty > 3", true),
        ("SELECT count(*), sum(amount) FROM events", true),
        ("SELECT _id FROM events WHERE country = 'ES' ORDER BY amount DESC LIMIT 5", true),
        ("SELECT _id FROM events LIMIT 7", false),
    ];
    for (sql, reads_all) in statements {
        let analyzed = analyze(&catalogue, sql, Vec::new());
        assert_eq!(sorted(analyzed.rows.clone()), sorted(catalogue.rows(sql)), "{sql}");
        let leaves: Vec<_> = analyzed
            .plan
            .stages
            .iter()
            .filter(|stage| matches!(stage.kind, StageKind::Leaf { .. }))
            .collect();
        assert_eq!(leaves.len(), 1, "{sql}: {:?}", analyzed.plan.stages);
        let leaf = leaves[0];
        let StageKind::Leaf { fragments, .. } = &leaf.kind else { unreachable!() };
        assert_eq!(analyzed.counted_fragments.get(&leaf.id), Some(&fragments.len()), "{sql}");
        assert!(matches!(leaf.operators.first(), Some(OperatorSpec::Scan(_))), "{sql}");
        // A counter for each operator the leaf shows, and none past them.
        for number in 0..leaf.operators.len() {
            let (_, steps) = analyzed.counters[&(leaf.id, number)];
            assert!(steps > 0, "{sql}: operator {number} of the leaf never stepped");
        }
        assert!(!analyzed.counters.contains_key(&(leaf.id, leaf.operators.len())), "{sql}");
        if reads_all {
            let (scanned, _) = analyzed.counters[&(leaf.id, 0)];
            assert_eq!(scanned, table_rows("events"), "{sql}: the readers read every row");
        }
    }
}

#[test]
fn the_rows_the_counters_give_add_up_to_the_statements() {
    let catalogue = Catalogue::operators();
    // The whole statement runs in the leaf: what its top operator gives is the result.
    let sql = "SELECT _id, amount FROM events WHERE qty > 3";
    let analyzed = analyze(&catalogue, sql, Vec::new());
    let leaf = &analyzed.plan.stages[0];
    let (given, _) = analyzed.counters[&(leaf.id, leaf.operators.len() - 1)];
    assert_eq!(given, analyzed.result_rows, "{sql}");
    assert!(analyzed.result_rows > 0, "{sql}");
    // A partial aggregation: one state per fragment crosses, one row comes out of the coordinator.
    let sql = "SELECT count(*), sum(amount) FROM events";
    let analyzed = analyze(&catalogue, sql, Vec::new());
    let leaf = &analyzed.plan.stages[0];
    let StageKind::Leaf { fragments, .. } = &leaf.kind else { panic!("{sql}: not a leaf") };
    let (states, _) = analyzed.counters[&(leaf.id, leaf.operators.len() - 1)];
    assert_eq!(states, fragments.len() as u64, "{sql}");
    let coordinator = analyzed.plan.stages.last().expect("the coordinator");
    assert!(matches!(coordinator.kind, StageKind::Coordinator));
    assert!(!coordinator.operators.is_empty(), "{sql}: the final half runs at the coordinator");
    let (given, _) = analyzed.counters[&(coordinator.id, coordinator.operators.len() - 1)];
    assert_eq!(given, 1, "{sql}");
    assert_eq!(analyzed.result_rows, 1, "{sql}");
}

#[test]
fn a_keyed_stage_shows_its_leaves_and_its_partitions_and_counts_where_they_run() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT user_id, count(*) AS n FROM events GROUP BY user_id";
    let analyzed = analyze(&catalogue, sql, vec![(0, 0), (0, 1)]);
    assert_eq!(sorted(analyzed.rows.clone()), sorted(catalogue.rows(sql)), "{sql}");
    let kinds: Vec<&StageKind> = analyzed.plan.stages.iter().map(|stage| &stage.kind).collect();
    assert!(
        matches!(
            kinds.as_slice(),
            [StageKind::Leaf { .. }, StageKind::Partitioned { .. }, StageKind::Coordinator]
        ),
        "{sql}: {kinds:?}"
    );
    let StageKind::Partitioned { partitions } = kinds[1] else { unreachable!() };
    assert_eq!(partitions.len(), 2, "{sql}");
    // The leaf sends to the partitions by the hash of the group's keys; the partitions gather to the coordinator.
    let into_stage = analyzed.plan.exchanges.iter().find(|exchange| exchange.to == 1).expect("in");
    assert_eq!(into_stage.from, 0);
    assert!(
        matches!(&into_stage.kind, ExchangeKind::Hash { keys, .. } if !keys.is_empty()),
        "{sql}: {:?}",
        into_stage.kind
    );
    let out = analyzed.plan.exchanges.iter().find(|exchange| exchange.from == 1).expect("out");
    assert_eq!((out.to, &out.kind), (2, &ExchangeKind::Gather));
    // The partition that ran gives every group; the other sent nothing and counts nothing.
    assert_eq!(analyzed.counted_fragments.get(&1), Some(&1), "{sql}");
    let (groups, _) = analyzed.counters[&(1, 0)];
    assert_eq!(groups, analyzed.result_rows, "{sql}");
    assert_eq!(analyzed.plan.stages[1].operators.len(), 1, "{sql}");
    // The leaf ran its partial half in its fragments.
    let leaf = &analyzed.plan.stages[0];
    assert!(
        matches!(leaf.operators.last(), Some(OperatorSpec::Aggregate(_))),
        "{sql}: {:?}",
        leaf.operators
    );
    let (scanned, _) = analyzed.counters[&(0, 0)];
    assert_eq!(scanned, table_rows("events"), "{sql}");
}

#[test]
fn a_fragment_number_belongs_to_the_stage_that_opened_it() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT user_id, count(*) AS n FROM events GROUP BY user_id";
    let plan = catalogue.physical(sql).expect("planned");
    let mut factory = Counted {
        catalogue: &catalogue,
        partitions: vec![(0, 0), (0, 1)],
        stages: SpreadStages::default(),
        remote: BTreeMap::new(),
        next_fragment: 0,
        next_exchange: 0,
        chains: false,
    };
    instantiate_spread_counted(&plan, &mut factory, 512).expect("built");
    // Three ranges of the leaf (0, 1, 2), then the two partitions (3, 4).
    let stages: Vec<Option<usize>> = (0..6).map(|n| factory.stages.stage_of(n)).collect();
    assert_eq!(stages, vec![Some(0), Some(0), Some(0), Some(1), Some(1), None]);
    assert_eq!(factory.stages.coordinator(), 2);
}

#[test]
fn explain_shows_stages_fed_by_stages_and_only_the_final_merge_at_the_coordinator() {
    // The shape of TPC-H Q3: two joins and the aggregation each run on the partitions, the second join and the
    // aggregation fed by the stage below them, and the coordinator only merges the partitions' top-k.
    let catalogue = Catalogue::operators();
    let sql = "SELECT s._id AS sid, s.pages, sum(e.qty) AS revenue FROM users AS u \
               JOIN sessions AS s ON s.user_id = u._id JOIN events AS e ON e.session_id = s._id \
               WHERE u.segment IN ('a', 'b', 'c') AND e.qty > 2 \
               GROUP BY s._id, s.pages ORDER BY revenue DESC, sid LIMIT 10";
    let partitions = vec![(0, 0), (0, 1)];
    let analyzed = analyze_with(&catalogue, sql, partitions.clone(), true);
    assert_eq!(sorted(analyzed.rows.clone()), sorted(catalogue.rows(sql)), "{sql}");
    let plan = &analyzed.plan;
    let partitioned: Vec<_> = plan
        .stages
        .iter()
        .filter(|stage| matches!(stage.kind, StageKind::Partitioned { .. }))
        .collect();
    assert!(partitioned.len() >= 3, "two joins and an aggregation: {:?}", plan.stages);
    for stage in &partitioned {
        let StageKind::Partitioned { partitions: cores } = &stage.kind else { unreachable!() };
        assert_eq!(cores, &partitions, "every stage of the cut runs on the same partitions");
        assert_eq!(stage.operators.len(), 1, "{:?}", stage.operators);
    }
    let leaves =
        plan.stages.iter().filter(|stage| matches!(stage.kind, StageKind::Leaf { .. })).count();
    assert_eq!(leaves, 3, "one leaf per table: {:?}", plan.stages);
    // Stages fed by stages: an exchange between two partitioned stages, and only the last one gathers.
    let is_partitioned = |id: usize| {
        plan.stages
            .iter()
            .any(|stage| stage.id == id && matches!(stage.kind, StageKind::Partitioned { .. }))
    };
    let between = plan
        .exchanges
        .iter()
        .filter(|exchange| is_partitioned(exchange.from) && is_partitioned(exchange.to))
        .count();
    assert!(between >= 2, "{:?}", plan.exchanges);
    let coordinator = plan.stages.last().expect("the coordinator");
    assert!(matches!(coordinator.kind, StageKind::Coordinator));
    let gathers: Vec<_> =
        plan.exchanges.iter().filter(|exchange| exchange.to == coordinator.id).collect();
    assert_eq!(gathers.len(), 1, "{:?}", plan.exchanges);
    assert_eq!(gathers[0].kind, ExchangeKind::Gather);
    // The coordinator runs no join and no aggregation, only the merge of the top-k.
    assert!(
        coordinator
            .operators
            .iter()
            .all(|op| !matches!(op, OperatorSpec::HashJoin(_) | OperatorSpec::Aggregate(_))),
        "{:?}",
        coordinator.operators
    );
    assert!(
        coordinator
            .operators
            .iter()
            .any(|op| matches!(op, OperatorSpec::Sort { fetch: Some(10), .. })),
        "{:?}",
        coordinator.operators
    );
    // Each partitioned stage counted where it ran.
    for stage in &partitioned {
        assert_eq!(analyzed.counted_fragments.get(&stage.id), Some(&1), "stage {}", stage.id);
    }
}
