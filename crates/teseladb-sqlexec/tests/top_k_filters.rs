//! 025 FR-052 (T110): the threshold of a top-k at the coordinator reaches the fragments of the leaves its first key
//! comes from, each time it tightens: a top-k over a leaf, and a top-k over a join, whose key is followed down to the
//! side it comes from. The fragments drop the rows past it, whenever it comes (before they send anything, or after
//! some batches), and the statement gives the rows one core gives.

mod sql;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use sql::{Catalogue, env, sorted, tables, text_rows};
use teseladb_columns::array::{BooleanArray, RecordBatch, RecordBatchOptions};
use teseladb_columns::compute::select::filter::filter_record_batch;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::dynamic_targets::{Want, keyed_targets};
use teseladb_sqlexec::fragment::{FragmentSpec, PartialSpec};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators_sending, read_schema};
use teseladb_sqlexec::join::{BoundsSink, KeyBounds};
use teseladb_sqlexec::keyed::keyed_cut;
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread};
use teseladb_sqlexec::operator::{Inputs, Operator, StatementEnv, Step};
use teseladb_sqlexec::physical_planner::{ScanFactory, ScanSpec, TOP_K_MAX_ROWS};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue};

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

/// What the fragment `spec` gives over the rows of one range, with the schema of the leaf; the thresholds its own
/// top-k sends go to `own`.
fn run_fragment(
    spec: &FragmentSpec,
    range: RecordBatch,
    schema: &SchemaRef,
    own: &Rc<RefCell<Vec<KeyBounds>>>,
) -> Vec<RecordBatch> {
    let reader = Node::leaf(Box::new(BatchSource::new(range.schema(), vec![range])));
    let config = Rc::new(ConfigOptions::default());
    let heard = Rc::clone(own);
    let sink = BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        heard.borrow_mut().extend_from_slice(bounds);
    }));
    let (mut root, _) =
        fragment_operators_sending(spec, reader, &node_functions(), &config, Some(sink))
            .expect("operators");
    Driver::with_units(&env(), 97)
        .run(&mut root)
        .expect("rows")
        .into_iter()
        .map(|batch| {
            let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
            RecordBatch::try_new_with_options(Rc::clone(schema), batch.columns().to_vec(), &options)
                .expect("same columns")
        })
        .collect()
}

/// Whether `value` passes `bounds`, as a fragment's filter keeps it: a null never does.
fn passes(value: &ScalarValue, bounds: &KeyBounds) -> bool {
    if value.is_null() {
        return false;
    }
    let low =
        bounds.low.as_ref().is_none_or(|low| value.partial_cmp(low).is_some_and(|o| o.is_ge()));
    let high =
        bounds.high.as_ref().is_none_or(|high| value.partial_cmp(high).is_some_and(|o| o.is_le()));
    let listed = bounds.values.as_ref().is_none_or(|values| values.contains(value));
    low && high && listed
}

/// The filters the fragments of one leaf heard, as the coordinator sends them.
#[derive(Debug, Default)]
struct Heard {
    filters: RefCell<Vec<KeyBounds>>,
}

/// What the fragments of a leaf send, one batch a step, each through the filters heard by then, once `delay` batches
/// went out: a filter may come before the first batch or while they send.
#[derive(Debug)]
struct Fragments {
    schema: SchemaRef,
    batches: VecDeque<RecordBatch>,
    heard: Rc<Heard>,
    delay: usize,
    sent: usize,
    dropped: Rc<Cell<usize>>,
}

impl Fragments {
    fn filtered(&self, batch: RecordBatch) -> RecordBatch {
        if self.sent < self.delay {
            return batch;
        }
        let filters = self.heard.filters.borrow();
        let keep: BooleanArray = (0..batch.num_rows())
            .map(|row| {
                Some(filters.iter().all(|bounds| {
                    let Ok(column) = batch.schema().index_of(&bounds.column) else { return true };
                    let value = ScalarValue::try_from_array(batch.column(column).as_ref(), row)
                        .expect("a value");
                    passes(&value, bounds)
                }))
            })
            .collect();
        let kept = filter_record_batch(&batch, &keep).expect("filtered");
        self.dropped.set(self.dropped.get() + batch.num_rows() - kept.num_rows());
        kept
    }
}

impl Operator for Fragments {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        let Some(batch) = self.batches.pop_front() else { return Step::Done };
        budget.charge_units(1);
        let batch = self.filtered(batch);
        self.sent += 1;
        Step::Output(batch)
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "Fragments"
    }
}

/// The statement's leaves, each read by `parts` fragments that hear the coordinator's filters; no keyed stage.
struct Leaves<'a> {
    catalogue: &'a Catalogue,
    parts: usize,
    delay: usize,
    last: Option<Rc<Heard>>,
    /// The thresholds of top-k sent, one per leaf.
    sent: Rc<Cell<usize>>,
    /// The rows the filters dropped.
    dropped: Rc<Cell<usize>>,
    /// The leaves whose fragments keep the first rows of an order themselves.
    top_k: Rc<Cell<usize>>,
    /// The thresholds the fragments' own top-ks sent, in the order they sent them.
    own: Rc<RefCell<Vec<KeyBounds>>>,
}

impl ScanFactory for Leaves<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        sql::Scans(self.catalogue).scan(spec)
    }
}

impl LeafFactory for Leaves<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        Some((format!("db.{}", scan.table.table()), 1))
    }

    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>> {
        let spec = FragmentSpec::decode(&cut.spec.encode()?)?;
        if matches!(spec.partial, Some(PartialSpec::TopK { .. })) {
            self.top_k.set(self.top_k.get() + 1);
        }
        let batches = table_ranges(&spec, cut.scan.table.table(), self.parts)
            .into_iter()
            .flat_map(|range| run_fragment(&spec, range, &cut.schema, &self.own))
            .collect();
        let heard = Rc::new(Heard::default());
        self.last = Some(Rc::clone(&heard));
        Ok(Box::new(Fragments {
            schema: Rc::clone(&cut.schema),
            batches,
            heard,
            delay: self.delay,
            sent: 0,
            dropped: Rc::clone(&self.dropped),
        }))
    }

    fn last_gather_filters(&mut self) -> Option<BoundsSink> {
        let heard = Rc::clone(self.last.as_ref()?);
        let sent = Rc::clone(&self.sent);
        Some(BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
            // A top-k's threshold is one bound; a join's bounds are two (or a list).
            let thresholds = bounds
                .iter()
                .filter(|b| b.values.is_none() && b.low.is_some() != b.high.is_some())
                .count();
            sent.set(sent.get() + thresholds);
            heard.filters.borrow_mut().extend_from_slice(bounds);
        })))
    }
}

/// The rows of `sql` spread over leaves of `parts` fragments whose filters apply after `delay` batches, with the
/// filters sent and the rows they dropped.
fn spread(catalogue: &Catalogue, sql: &str, delay: usize) -> (Vec<String>, usize, usize) {
    let (rows, sent, dropped, _) = spread_counting(catalogue, sql, delay);
    (rows, sent, dropped)
}

/// [`spread`], and how many of its leaves gave their fragments a top-k of their own.
fn spread_counting(
    catalogue: &Catalogue,
    sql: &str,
    delay: usize,
) -> (Vec<String>, usize, usize, usize) {
    let plan = catalogue.physical(sql).expect("planned");
    let mut leaves = Leaves {
        catalogue,
        parts: 6,
        delay,
        last: None,
        sent: Rc::default(),
        dropped: Rc::default(),
        top_k: Rc::default(),
        own: Rc::default(),
    };
    let mut root =
        instantiate_spread(&plan, &mut leaves, 512).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows = Driver::with_units(&env(), 97).run(&mut root).expect("rows");
    (text_rows(&rows), leaves.sent.get(), leaves.dropped.get(), leaves.top_k.get())
}

/// The rows of `sql` spread over leaves of six fragments, and the thresholds the fragments' own top-ks sent.
fn spread_hearing(catalogue: &Catalogue, sql: &str) -> (Vec<String>, Vec<KeyBounds>) {
    let plan = catalogue.physical(sql).expect("planned");
    let mut leaves = Leaves {
        catalogue,
        parts: 6,
        delay: 0,
        last: None,
        sent: Rc::default(),
        dropped: Rc::default(),
        top_k: Rc::default(),
        own: Rc::default(),
    };
    let mut root =
        instantiate_spread(&plan, &mut leaves, 512).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows = Driver::with_units(&env(), 97).run(&mut root).expect("rows");
    let own = leaves.own.borrow().clone();
    (text_rows(&rows), own)
}

/// The threshold of the coordinator's top-k reaches a fragment when another has ended, and with one core none has
/// while the first reads: the scan of a piece made every row and the piece's own top-k told nearly all of them
/// out, 62 of the 89 ms of the first hundred rows of ten million (025 campaign, profiled pass `o9-all`). The top-k
/// of each fragment sends its own threshold where its host says, each time it tightens, by the column of its
/// first key; the rows of the statement are those of one core.
#[test]
fn the_top_k_of_a_fragment_sends_its_own_threshold_each_time_it_tightens() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT _id, amount FROM events ORDER BY amount, _id LIMIT 5";
    let (rows, own) = spread_hearing(&catalogue, sql);
    assert_eq!(rows, catalogue.rows(sql), "{sql}");
    assert!(own.len() >= 6, "{sql}: each of six fragments sent a threshold, {} in all", own.len());
    for bounds in &own {
        assert_eq!(bounds.column, "amount", "{sql}");
        // By an ascending key: a greatest bound alone.
        assert!(
            bounds.high.is_some() && bounds.low.is_none() && bounds.values.is_none(),
            "{bounds:?}"
        );
    }
    // By a key that puts nulls first a null row could still enter under any bound: no threshold is sent. Nor
    // without a top-k of the fragments.
    for sql in [
        "SELECT _id, amount FROM events ORDER BY amount DESC, _id LIMIT 5",
        "SELECT _id, amount FROM events WHERE amount > 990",
    ] {
        let (rows, own) = spread_hearing(&catalogue, sql);
        assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
        assert!(own.is_empty(), "{sql}: {own:?}");
    }
}

/// A fragment keeps the first rows of an order in a heap, and a heap pays while those rows are few: past
/// `TOP_K_MAX_ROWS` the plan itself sorts in runs. A limit past it still gave every fragment a heap as large as the
/// limit, which held every row the fragment read and cut none (025 campaign, profiled pass t2-all: with
/// `ORDER BY ... LIMIT 1 OFFSET 9999999` the fragments' heaps took 3.56 s of the statement's 7.5 s, and the
/// coordinator sorted the same rows again).
#[test]
fn a_limit_past_what_a_heap_pays_for_leaves_the_fragments_without_a_top_k() {
    let catalogue = Catalogue::operators();
    let few = "SELECT _id, amount FROM events ORDER BY amount, _id LIMIT 5".to_owned();
    let (rows, _, _, with_top_k) = spread_counting(&catalogue, &few, 0);
    assert_eq!(rows, catalogue.rows(&few), "{few}");
    assert_eq!(with_top_k, 1, "{few}: its fragments keep their first five rows");
    let past = TOP_K_MAX_ROWS + 1;
    let many = format!("SELECT _id, amount FROM events ORDER BY amount, _id LIMIT {past}");
    let (rows, _, _, with_top_k) = spread_counting(&catalogue, &many, 0);
    assert!(!rows.is_empty(), "{many}");
    assert_eq!(rows, catalogue.rows(&many), "{many}");
    assert_eq!(with_top_k, 0, "{many}: its fragments keep a heap of {past} rows");
}

#[test]
fn a_top_k_over_a_leaf_sends_its_threshold_to_its_fragments_and_gives_the_rows_of_one_core() {
    let catalogue = Catalogue::operators();
    let statements = [
        "SELECT _id, amount FROM events ORDER BY amount, _id LIMIT 5",
        "SELECT _id, qty, ts FROM events WHERE country <> 'US' ORDER BY ts DESC NULLS LAST, _id LIMIT 9",
    ];
    for sql in statements {
        for delay in [0, 2] {
            let (rows, sent, dropped) = spread(&catalogue, sql, delay);
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}, after {delay} batches");
            assert!(sent > 0, "{sql}: the threshold reached the fragments");
            assert!(dropped > 0, "{sql}: the fragments dropped rows past it");
        }
    }
}

#[test]
fn a_top_k_over_a_join_sends_its_threshold_to_the_side_its_first_key_comes_from() {
    let catalogue = Catalogue::operators();
    let statements = [
        "SELECT e._id, e.amount, u.segment FROM events AS e JOIN users AS u ON e.user_id = u._id \
         ORDER BY e.amount DESC NULLS LAST LIMIT 7",
        "SELECT s._id, s.pages, e.qty FROM sessions AS s JOIN events AS e ON s._id = e.session_id \
         WHERE e.qty > 2 ORDER BY s.pages, s._id, e.qty LIMIT 11",
    ];
    for sql in statements {
        for delay in [0, 3] {
            let (rows, sent, _) = spread(&catalogue, sql, delay);
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}, after {delay} batches");
            assert!(sent > 0, "{sql}: the threshold reached the fragments");
        }
    }
}

#[test]
fn a_top_k_over_operators_the_coordinator_runs_gives_the_rows_of_one_core() {
    // The threshold goes down through an aggregation by the key and a join to its side, and stops at a computed
    // column, a bounded aggregation or constant rows; the rows are those of one core either way.
    let catalogue = Catalogue::operators();
    for sql in [
        "SELECT u.segment, count(*) FROM events AS e JOIN users AS u ON e.user_id = u._id \
         GROUP BY u.segment ORDER BY u.segment LIMIT 2",
        "SELECT u.segment, max(e.amount) AS m FROM events AS e JOIN users AS u ON e.user_id = u._id \
         GROUP BY u.segment ORDER BY m DESC LIMIT 2",
        "SELECT e.amount * 2 AS d, u.segment FROM events AS e JOIN users AS u ON e.user_id = u._id \
         ORDER BY d LIMIT 3",
        "SELECT column1 FROM (VALUES (3), (1), (2)) AS v ORDER BY column1 LIMIT 2",
        // More rows than a top-k keeps: a sort, which sends no threshold.
        "SELECT _id, amount FROM events ORDER BY amount, _id LIMIT 100000",
    ] {
        for delay in [0, 1] {
            let (rows, _, _) = spread(&catalogue, sql, delay);
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}, after {delay} batches");
        }
    }
}

#[test]
fn keyed_stages_take_a_threshold_by_their_group_key_or_join_side_but_not_from_another_stage() {
    let catalogue = Catalogue::operators();
    let cut_of = |sql: &str| {
        let plan = catalogue.physical(sql).expect("planned");
        keyed_cut(&plan, &Chained { catalogue: &catalogue }, 512).expect("a keyed cut")
    };
    // The final aggregation by its key: the key names a column of the leaf.
    let cut = cut_of("SELECT user_id, sum(amount) FROM events GROUP BY user_id");
    let targets = keyed_targets(&cut, &[Want { tag: 3, column: 0 }]);
    assert_eq!(targets.len(), 1, "{targets:?}");
    assert_eq!(targets[0].1, 3);
    // A column past the groups names nothing.
    assert!(keyed_targets(&cut, &[Want { tag: 3, column: 9 }]).is_empty());
    // A join: each side's column goes to its own leaf.
    let cut = cut_of("SELECT * FROM events AS e JOIN sessions AS s ON e.session_id = s._id");
    assert!(cut.stage.post.is_empty(), "nothing runs after the join");
    let left = keyed_targets(&cut, &[Want { tag: 1, column: 0 }]);
    let last = cut.schema.fields().len() - 1;
    let right = keyed_targets(&cut, &[Want { tag: 2, column: last }]);
    assert_eq!((left.len(), right.len()), (1, 1), "{left:?} {right:?}");
    assert_ne!(left[0].0, right[0].0, "each side's own leaf");
    // A join over another keyed stage: that side's fragments are the stage's, which take no filter.
    let cut = cut_of(
        "SELECT * FROM (SELECT user_id, count(*) AS n FROM events GROUP BY user_id) AS g \
         JOIN sessions AS s ON g.user_id = s.user_id",
    );
    if cut.stage.post.is_empty() {
        assert!(keyed_targets(&cut, &[Want { tag: 4, column: 0 }]).is_empty());
    }
}

#[test]
fn a_bounded_aggregation_passes_no_threshold_down() {
    use teseladb_sqlexec::dynamic_targets::wants_of_inputs;
    use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan};
    fn bounded(plan: &PhysicalPlan) -> Option<&PhysicalPlan> {
        if matches!(&plan.op, OperatorSpec::Aggregate(spec) if spec.limit.is_some()) {
            return Some(plan);
        }
        plan.inputs.iter().find_map(bounded)
    }
    let catalogue = Catalogue::operators();
    let sql =
        "SELECT user_id, max(amount) AS m FROM events GROUP BY user_id ORDER BY m DESC LIMIT 3";
    let plan = catalogue.physical(sql).expect("planned");
    let aggregate = bounded(&plan).expect("a top-k aggregation");
    // Its groups are the best ones, not those of a key range: a bound on the key would drop some.
    assert_eq!(wants_of_inputs(aggregate, &[Want { tag: 0, column: 0 }]), vec![Vec::new()]);
}

#[test]
fn a_top_k_whose_first_key_puts_nulls_first_sends_nothing() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT _id, amount FROM events ORDER BY amount NULLS FIRST LIMIT 5";
    let (rows, sent, dropped) = spread(&catalogue, sql, 0);
    assert_eq!(sorted(rows), sorted(catalogue.rows(sql)));
    assert_eq!((sent, dropped), (0, 0));
}

/// A cluster whose nodes all read chained keyed stages, over two partitions: what cuts a plan into keyed stages.
struct Chained<'a> {
    catalogue: &'a Catalogue,
}

impl ScanFactory for Chained<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        sql::Scans(self.catalogue).scan(spec)
    }
}

impl LeafFactory for Chained<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        Some((format!("db.{}", scan.table.table()), 1))
    }

    fn gather(&mut self, _cut: &LeafCut) -> Result<Box<dyn Operator>> {
        Err(teseladb_sqlexec::error::not_supported("the test only cuts"))
    }

    fn partitions(&self, _scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        vec![(1, 0), (2, 0)]
    }

    fn stage_chains(&self) -> bool {
        true
    }
}

#[test]
fn a_threshold_on_a_column_a_keyed_stages_chain_moved_reaches_no_fragment() {
    let catalogue = Catalogue::operators();
    // The partitions run the final aggregation, then the projection that puts the sum first.
    let sql = "SELECT sum(amount) AS s, user_id FROM events GROUP BY user_id";
    let plan = catalogue.physical(sql).expect("planned");
    let cut = keyed_cut(&plan, &Chained { catalogue: &catalogue }, 512).expect("a keyed cut");
    assert!(cut.above.is_none(), "{sql}: nothing above the stage");
    assert!(!cut.stage.post.is_empty(), "{sql}: the projection runs on the partitions");
    // Column 0 of what the partitions send is the sum: a threshold on it is no bound of the group key, which is the
    // aggregation's column 0, and dropping the fragments' groups by it would drop groups of the answer.
    assert_eq!(keyed_targets(&cut, &[Want { tag: 0, column: 0 }]), Vec::new());
    assert_eq!(keyed_targets(&cut, &[Want { tag: 0, column: 1 }]), Vec::new());
}

#[test]
fn a_factory_that_gives_partitions_but_opens_no_keyed_stage_refuses_the_statement_as_not_supported()
{
    let catalogue = Catalogue::operators();
    let sql = "SELECT sum(amount) AS s, user_id FROM events GROUP BY user_id";
    let plan = catalogue.physical(sql).expect("planned");
    let error = instantiate_spread(&plan, &mut Chained { catalogue: &catalogue }, 512)
        .expect_err("no keyed stage opened");
    assert_eq!(
        teseladb_sqlexec::error::code_of(&error),
        Some(teseladb_sqlexec::error::COMMAND_NOT_SUPPORTED),
        "{error}"
    );
    assert!(error.to_string().contains("keyed stages are not opened here"), "{error}");
}

#[test]
fn a_top_k_over_an_aggregation_by_its_key_gives_the_rows_of_one_core() {
    let catalogue = Catalogue::operators();
    for sql in [
        "SELECT user_id, count(*) AS n, sum(amount) FROM events GROUP BY user_id ORDER BY user_id LIMIT 4",
        "SELECT country, max(qty) FROM events GROUP BY country ORDER BY country DESC NULLS LAST LIMIT 3",
    ] {
        for delay in [0, 1] {
            let (rows, _, _) = spread(&catalogue, sql, delay);
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}, after {delay} batches");
        }
    }
}
