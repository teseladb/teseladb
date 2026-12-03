//! Keyed stages spread over partitions (025 FR-039, FR-043, FR-046, FR-048, FR-049, T225): the final half of an
//! aggregation with groups and the hash join run on the partitions the cut gives them, each over the rows whose key
//! hashes to it, sent through the exchange by the fragments of the leaves or by the partitions of the stages below;
//! together they give the rows one core gives.

mod sql;

use std::rc::Rc;

use sql::{Catalogue, env, sorted, tables, text_rows};
use teseladb_columns::array::{RecordBatch, RecordBatchOptions};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::error::{COMMAND_NOT_SUPPORTED, INTERNAL_ERROR, code_of};
use teseladb_sqlexec::exchange::{ExchangeReceiver, ExchangeSender, Partitioning};
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec, OutKind, OutSpec, PartialSpec};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, read_schema};
use teseladb_sqlexec::keyed::{
    KeyedCut, KeyedInput, StageOp, StageSource, StageSpec, input_schema, resolve_local,
    resolve_stage_local, stage_operators,
};
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread};
use teseladb_sqlexec::operator::Operator;
use teseladb_sqlexec::physical_planner::{ScanFactory, ScanSpec, TOP_K_MAX_ROWS};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::config::ConfigOptions;

/// The most rows that may reach the coordinator over a number of partitions.
type MostRows = Box<dyn Fn(usize) -> usize>;

/// The credit of every receiver: the test moves every frame at once.
const CREDIT: u64 = 1 << 40;
/// The seed of the statement's hash.
const SEED: u64 = 0x5157_0025;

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

/// `batch` with `schema`, as the receiver decodes it.
fn with_schema(batch: &RecordBatch, schema: &SchemaRef) -> RecordBatch {
    let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
    RecordBatch::try_new_with_options(Rc::clone(schema), batch.columns().to_vec(), &options)
        .expect("same columns")
}

/// What the fragment `spec` gives over the rows of one range.
fn run_fragment(spec: &FragmentSpec, range: RecordBatch) -> Vec<RecordBatch> {
    let reader = Node::leaf(Box::new(BatchSource::new(range.schema(), vec![range])));
    let config = Rc::new(ConfigOptions::default());
    let (mut root, _) =
        fragment_operators(spec, reader, &node_functions(), &config).expect("operators");
    Driver::with_units(&env(), 97).run(&mut root).expect("rows")
}

/// The statement's leaves and keyed stages run here: each leaf's fragments over `parts` ranges of their table, each
/// keyed stage over `partitions` partitions fed through the exchange.
struct Spread<'a> {
    catalogue: &'a Catalogue,
    parts: usize,
    partitions: Vec<(u32, u32)>,
    /// The keyed stages opened, as each partition received them.
    stages: Vec<StageSpec>,
    /// The partitions that received at least one row, per stage.
    busy: Vec<usize>,
    /// The rows that crossed into the coordinator.
    gathered: usize,
    /// Whether every node reads chained stages.
    chains: bool,
    /// The partitions the coordinator opens the cut on again after a node fell, if one fell.
    moved: Option<Vec<(u32, u32)>>,
}

/// How a sender sending with `out` sends batches of `schema`.
fn partitioning_of(out: &OutSpec, schema: &SchemaRef) -> Partitioning {
    let keys = || -> Vec<usize> {
        out.keys
            .iter()
            .map(|key| match key {
                ExprSpec::Column(name) => schema.index_of(name).expect("a key column"),
                other => panic!("a key that is not a column: {other:?}"),
            })
            .collect()
    };
    match out.kind {
        OutKind::Hash => Partitioning::Hash { keys: keys() },
        OutKind::HashNullAware => Partitioning::HashNullAware { keys: keys() },
        // A small build side goes whole to every partition.
        OutKind::Broadcast => Partitioning::Broadcast,
        OutKind::Local(partition) => {
            Partitioning::To { partition: usize::try_from(partition).expect("a place") }
        }
        OutKind::Gather => panic!("a sender into a keyed stage gathers: {out:?}"),
    }
}

/// Whether a stage of `spread` is fed by another stage.
fn chained(spread: &Spread<'_>) -> bool {
    spread
        .stages
        .iter()
        .any(|stage| stage.inputs.iter().any(|input| matches!(input.source, StageSource::Stage(_))))
}

impl ScanFactory for Spread<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        sql::Scans(self.catalogue).scan(spec)
    }
}

/// The senders of one exchange: each its partitioning and its batches.
type Senders = Vec<(Partitioning, Vec<RecordBatch>)>;

impl Spread<'_> {
    /// What `senders`, numbered from `first`, send through exchange `exchange` (batches of `schema`) to `partitions`
    /// partitions, through real senders and receivers; the receivers decode with `received`.
    fn exchange(
        &self,
        (exchange, first): (u32, u32),
        senders: Senders,
        (schema, received): (&SchemaRef, &SchemaRef),
        partitions: usize,
    ) -> Result<Vec<Vec<RecordBatch>>> {
        let count = u32::try_from(senders.len()).expect("few senders");
        let mut receivers = (0..partitions)
            .map(|_| {
                ExchangeReceiver::try_new(exchange, count, CREDIT, Rc::clone(received))
                    .map(|receiver| receiver.with_first_sender(first))
            })
            .collect::<Result<Vec<_>>>()?;
        for (index, (partitioning, batches)) in senders.into_iter().enumerate() {
            let mut sender = ExchangeSender::try_new(
                exchange,
                first + index as u32,
                1,
                partitioning,
                partitions,
                Rc::clone(schema),
                SEED,
            )?;
            for partition in 0..partitions {
                sender.grant(partition, CREDIT);
            }
            for batch in batches {
                sender.push(0, &with_schema(&batch, schema))?;
            }
            sender.end_chunk(0);
            sender.finish();
            while let Some((partition, frame)) = sender.next_frame() {
                receivers[partition].receive(frame)?;
            }
        }
        Ok(receivers
            .iter_mut()
            .map(|receiver| {
                let batches: Vec<RecordBatch> =
                    std::iter::from_fn(|| receiver.take_batch()).collect();
                assert!(receiver.is_finished(), "every sender ended");
                batches
            })
            .collect())
    }

    /// What the fragments of `leaf` send to `partitions`, by partition.
    fn send_leaf(
        &self,
        leaf: &LeafCut,
        (exchange, first): (u32, u32),
        partitions: &[(u32, u32)],
        received: &SchemaRef,
    ) -> Result<Vec<Vec<RecordBatch>>> {
        let spec = FragmentSpec::decode(&leaf.spec.encode()?)?;
        let senders = table_ranges(&spec, leaf.scan.table.table(), self.parts)
            .into_iter()
            .enumerate()
            .map(|(index, range)| {
                // The fragment of range `index` runs on the core of partition `index` modulo the partitions, as a
                // range of the node runs on a core that also runs a partition.
                let here = partitions[index % partitions.len()];
                let mut out = spec.out.clone();
                out.kind = resolve_local(&spec, partitions, here);
                (partitioning_of(&out, &leaf.schema), run_fragment(&spec, range))
            })
            .collect();
        self.exchange((exchange, first), senders, (&leaf.schema, received), partitions.len())
    }

    /// Runs every partition of `cut`, fed through real exchanges by the fragments of its leaves and by the partitions
    /// of the stages below it, numbering exchanges and senders from `next`: what each partition gives, with the
    /// schema it gives.
    fn run_stage(
        &mut self,
        cut: &KeyedCut,
        next: &mut (u32, u32),
    ) -> Result<(Vec<Vec<RecordBatch>>, SchemaRef)> {
        let partitions = cut.partitions.clone();
        let functions = node_functions();
        let config = Rc::new(ConfigOptions::default());
        let mut stage = cut.stage.clone();
        let mut sent = Vec::new();
        for (index, input) in cut.inputs.iter().enumerate() {
            let exchange = next.0;
            next.0 += 1;
            let received = input_schema(&stage.inputs[index], &functions, &config)?;
            let (first, senders, by_partition) = match input {
                KeyedInput::Leaf(leaf) => {
                    let first = next.1;
                    let by = self.send_leaf(leaf, (exchange, first), &partitions, &received)?;
                    (first, u32::try_from(self.parts).expect("few ranges"), by)
                }
                KeyedInput::Stage(below) => {
                    let (outputs, schema) = self.run_stage(below, next)?;
                    let first = next.1;
                    let senders: Senders = outputs
                        .into_iter()
                        .enumerate()
                        .map(|(partition, batches)| {
                            let mut out = below.stage.out.clone();
                            out.kind = resolve_stage_local(&below.stage.out, partition as u32);
                            (partitioning_of(&out, &schema), batches)
                        })
                        .collect();
                    let count = u32::try_from(senders.len()).expect("few partitions");
                    let by = self.exchange(
                        (exchange, first),
                        senders,
                        (&schema, &received),
                        partitions.len(),
                    )?;
                    (first, count, by)
                }
            };
            next.1 += senders;
            stage.inputs[index].exchange = exchange;
            stage.inputs[index].first_sender = first;
            stage.inputs[index].senders = senders;
            sent.push((by_partition, received));
        }
        let mut outputs = Vec::new();
        let mut given = Rc::clone(&cut.schema);
        let mut busy = 0;
        for (partition, &(_, core)) in partitions.iter().enumerate() {
            stage.partition = partition as u32;
            stage.core = core;
            // As the coordinator opens it: a local exchange to the partition of its own place.
            stage.out.kind = resolve_stage_local(&cut.stage.out, partition as u32);
            // As it travels.
            let travelled = StageSpec::decode(&stage.encode()?)?;
            assert_eq!(travelled, stage);
            let mut received = 0;
            let inputs: Vec<Node> = sent
                .iter_mut()
                .map(|(by_partition, schema)| {
                    let batches = std::mem::take(&mut by_partition[partition]);
                    received += batches.iter().map(RecordBatch::num_rows).sum::<usize>();
                    Node::leaf(Box::new(BatchSource::new(Rc::clone(schema), batches)))
                })
                .collect();
            if received > 0 {
                busy += 1;
            }
            let (mut root, schema) = stage_operators(&travelled, inputs, &functions, &config)?;
            given = schema;
            outputs.push(Driver::with_units(&env(), 97).run(&mut root)?);
            self.stages.push(travelled);
        }
        self.busy.push(busy);
        Ok((outputs, given))
    }
}

impl LeafFactory for Spread<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        Some((format!("db.{}", scan.table.table()), 1))
    }

    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>> {
        let spec = FragmentSpec::decode(&cut.spec.encode()?)?;
        let mut batches = Vec::new();
        for range in table_ranges(&spec, cut.scan.table.table(), self.parts) {
            for batch in run_fragment(&spec, range) {
                self.gathered += batch.num_rows();
                batches.push(with_schema(&batch, &cut.schema));
            }
        }
        Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), batches)))
    }

    fn partitions(&self, _scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        self.partitions.clone()
    }

    fn stage_chains(&self) -> bool {
        self.chains
    }

    fn gather_keyed(&mut self, cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        assert_eq!(cut.partitions, self.partitions);
        // A node fell: the coordinator opens the whole cut again on the partitions left (FR-055).
        let cut = match &self.moved {
            Some(moved) => cut.on_partitions(moved),
            None => cut.clone(),
        };
        // Every stage of a cut runs on the same partitions, the cut itself last.
        let stages = cut.stages();
        assert!(stages.iter().all(|stage| stage.partitions == cut.partitions));
        assert!(stages.last().is_some_and(|last| std::ptr::eq(*last, &cut)));
        let mut next = (0, 0);
        let (outputs, _) = self.run_stage(&cut, &mut next)?;
        let mut out = Vec::new();
        for batch in outputs.into_iter().flatten() {
            self.gathered += batch.num_rows();
            out.push(with_schema(&batch, &cut.schema));
        }
        Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), out)))
    }
}

/// Four partitions: four cores of one node, or cores of three nodes.
fn layouts() -> [Vec<(u32, u32)>; 2] {
    [vec![(0, 0), (0, 1), (0, 2), (0, 3)], vec![(0, 1), (1, 1), (2, 1)]]
}

fn spread_rows<'a>(
    catalogue: &'a Catalogue,
    sql: &str,
    partitions: Vec<(u32, u32)>,
) -> (Vec<String>, Spread<'a>) {
    spread_rows_with(catalogue, sql, partitions, (true, None))
}

/// The rows of `sql` spread over `partitions`, with chained stages or not, and opened again on `moved` if given.
fn spread_rows_with<'a>(
    catalogue: &'a Catalogue,
    sql: &str,
    partitions: Vec<(u32, u32)>,
    (chains, moved): (bool, Option<Vec<(u32, u32)>>),
) -> (Vec<String>, Spread<'a>) {
    let plan = catalogue.physical(sql).expect("planned");
    let mut spread = Spread {
        catalogue,
        parts: 4,
        partitions,
        stages: Vec::new(),
        busy: Vec::new(),
        gathered: 0,
        chains,
        moved,
    };
    let mut root =
        instantiate_spread(&plan, &mut spread, 512).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows = Driver::with_units(&env(), 97).run(&mut root).expect("rows");
    (text_rows(&rows), spread)
}

#[test]
fn the_final_half_of_an_aggregation_with_groups_runs_on_every_partition_and_gives_the_rows_of_one_core()
 {
    let catalogue = Catalogue::operators();
    let statements = [
        "SELECT user_id, count(*) AS n, sum(amount) AS s, max(qty) FROM events GROUP BY user_id",
        "SELECT country, device, count(*) AS n, avg(amount) AS a, min(ts) FROM events WHERE qty > 1 GROUP BY country, device",
        "SELECT qty % 3 AS k, sum(amount * qty), count(DISTINCT country) FROM events GROUP BY qty % 3",
        "SELECT session_id, count(*) FILTER (WHERE qty > 5) AS big FROM events GROUP BY session_id",
    ];
    for partitions in layouts() {
        let count = partitions.len();
        for sql in statements {
            let (rows, spread) = spread_rows(&catalogue, sql, partitions.clone());
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
            // One stage per partition, and one more for the aggregation by `k` above the one by `k` and `country`
            // when the optimizer turns `count(DISTINCT country)` into two.
            let levels = if sql.contains("DISTINCT") { 2 } else { 1 };
            let stages = spread.stages.len();
            assert!(
                stages % count == 0 && (1..=levels).contains(&(stages / count)),
                "{sql}: {stages} partitions run over {count} partitions"
            );
            assert!(
                spread.stages.iter().all(|stage| stage.op == StageOp::FinalAggregate
                    && matches!(
                        stage.inputs[0].source.spec().partial,
                        Some(PartialSpec::Aggregate { .. })
                    )),
                "{sql}: {:?}",
                spread.stages
            );
            // Many groups (one per user) land on more than one partition.
            if sql.contains("GROUP BY user_id") {
                assert!(spread.busy.iter().all(|&busy| busy >= 2), "{sql}: {:?}", spread.busy);
            }
        }
    }
}

#[test]
fn a_hash_join_runs_on_every_partition_over_both_sides_sent_by_their_keys() {
    let catalogue = Catalogue::operators();
    let statements = [
        "SELECT e._id, u.segment FROM events AS e JOIN users AS u ON e.user_id = u._id WHERE e.qty > 3",
        "SELECT count(*), sum(e.amount) FROM events AS e JOIN users AS u ON e.user_id = u._id",
        "SELECT u._id, e._id FROM users AS u LEFT JOIN events AS e ON e.user_id = u._id",
        "SELECT s._id, s.pages, e.qty FROM sessions AS s FULL JOIN events AS e ON s._id = e.session_id",
    ];
    for partitions in layouts() {
        for sql in statements {
            let (rows, spread) = spread_rows(&catalogue, sql, partitions.clone());
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
            assert!(
                spread.stages.iter().any(|stage| matches!(stage.op, StageOp::HashJoin { .. })),
                "{sql}: no join was spread"
            );
            assert!(spread.busy.iter().all(|&busy| busy >= 2), "{sql}: {:?}", spread.busy);
        }
    }
}

#[test]
fn a_small_build_side_goes_whole_to_every_partition_and_the_join_gives_the_rows_of_one_core() {
    // The original collects a build side under its thresholds instead of repartitioning both sides: here `users`
    // (300 rows) builds and goes to every partition, and `events` is not repartitioned: each of its fragments sends
    // to the partition on its own core, on one node of four cores and on three nodes.
    let catalogue = Catalogue::operators();
    let sql =
        "SELECT count(*), sum(e.amount) FROM events AS e JOIN users AS u ON e.user_id = u._id";
    let plan = catalogue.physical(sql).expect("planned");
    assert!(plan.to_string().contains("broadcast"), "{plan}");
    for partitions in layouts() {
        let (rows, spread) = spread_rows(&catalogue, sql, partitions.clone());
        assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
        let joins: Vec<&StageSpec> = spread
            .stages
            .iter()
            .filter(|stage| matches!(stage.op, StageOp::HashJoin { .. }))
            .collect();
        assert!(!joins.is_empty(), "no join was spread");
        for stage in joins {
            let kinds: Vec<OutKind> =
                stage.inputs.iter().map(|input| input.source.spec().out.kind.clone()).collect();
            assert!(
                matches!(kinds.as_slice(), [OutKind::Local(_), OutKind::Broadcast]),
                "{stage:?}"
            );
        }
    }
    // A left join whose small side is its preserved side keeps both sides hashed: each partition would give the
    // unmatched build rows again.
    let sql = "SELECT u._id, e._id FROM users AS u LEFT JOIN events AS e ON e.user_id = u._id";
    let plan = catalogue.physical(sql).expect("planned");
    assert!(!plan.to_string().contains("broadcast"), "{plan}");
}

#[test]
fn a_top_k_aggregation_keeps_k_groups_in_each_fragment_and_the_final_half_gives_the_unbounded_rows()
{
    use teseladb_sqlexec::fragment::PartialTop;
    let catalogue = Catalogue::operators();
    let bounded =
        "SELECT user_id, max(ts) AS t FROM events GROUP BY user_id ORDER BY t DESC LIMIT 5";
    // A second key of the order leaves the aggregation unbounded, with the same rows (the maxima differ).
    let unbounded = "SELECT user_id, max(ts) AS t FROM events GROUP BY user_id ORDER BY t DESC, user_id LIMIT 5";
    let mut latest: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();
    for event in tables::events() {
        let max = latest.entry(event.user_id).or_insert(event.ts);
        *max = (*max).max(event.ts);
    }
    let mut by_max: Vec<(i64, i64)> = latest.into_iter().collect();
    by_max.sort_by_key(|row| std::cmp::Reverse(row.1));
    assert!(by_max[4].1 > by_max[5].1, "the fifth maximum is not tied with the sixth");
    let expected: Vec<String> =
        by_max.iter().take(5).map(|(user, time)| format!("{user}|{time}")).collect();
    for partitions in layouts() {
        let (rows, spread) = spread_rows(&catalogue, bounded, partitions.clone());
        assert_eq!(rows, expected, "{bounded}");
        let (plain, plain_spread) = spread_rows(&catalogue, unbounded, partitions.clone());
        assert_eq!(rows, plain, "the bounded plan gives the rows of the unbounded one");
        let tops: Vec<Option<PartialTop>> = spread
            .stages
            .iter()
            .flat_map(|stage| stage.inputs.iter())
            .map(|input| match &input.source.spec().partial {
                Some(PartialSpec::Aggregate { top, .. }) => top.clone(),
                _ => None,
            })
            .collect();
        assert!(!tops.is_empty(), "the aggregation was not spread");
        assert!(
            tops.iter()
                .all(|top| { top.as_ref().is_some_and(|top| top.limit == 5 && top.descending) }),
            "{tops:?}"
        );
        assert!(
            plain_spread.stages.iter().flat_map(|stage| stage.inputs.iter()).all(|input| {
                matches!(
                    &input.source.spec().partial,
                    Some(PartialSpec::Aggregate { top: None, .. })
                )
            }),
            "the unbounded plan bounds nothing"
        );
    }
}

/// The partitions of a stage keep the first rows of an order themselves while a heap pays for them, as the fragments
/// of a leaf do: past `TOP_K_MAX_ROWS` a partition's heap would hold every row it has and cut none, and its rows go up
/// as they are (025 campaign, profiled pass t2-all, for the fragments of a leaf).
#[test]
fn a_limit_past_what_a_heap_pays_for_leaves_the_partitions_without_a_top_k() {
    let catalogue = Catalogue::operators();
    let with_top_k = |spread: &Spread<'_>| {
        let ends = spread.stages.iter().flat_map(|stage| &stage.post);
        ends.filter(|step| matches!(step.partial, Some(PartialSpec::TopK { .. }))).count()
    };
    let statement = |limit: usize| {
        format!(
            "SELECT user_id, count(*) AS n FROM events GROUP BY user_id ORDER BY n, user_id LIMIT {limit}"
        )
    };
    let few = statement(5);
    let (rows, spread) = spread_rows(&catalogue, &few, layouts()[0].clone());
    assert_eq!(rows, catalogue.rows(&few), "{few}");
    assert!(with_top_k(&spread) > 0, "{few}: its partitions keep their first five rows");
    let many = statement(TOP_K_MAX_ROWS + 1);
    let (rows, spread) = spread_rows(&catalogue, &many, layouts()[0].clone());
    assert!(!rows.is_empty(), "{many}");
    assert_eq!(rows, catalogue.rows(&many), "{many}");
    assert_eq!(with_top_k(&spread), 0, "{many}: its partitions keep a heap of that many rows");
}

#[test]
fn the_partitions_of_a_join_run_the_partial_half_of_the_aggregation_above_it_and_send_only_its_states()
 {
    // The shapes of TPC-H Q12 (groups over the join, a filter in a leaf), Q14 (no group, a CASE over both sides),
    // Q13 (a left join grouped by the preserved key, grouped again above) and Q4 (a semi join): the aggregation's
    // partial half runs in the join's partitions, as the original runs it under its repartition, and the coordinator
    // receives the states of the groups instead of the rows of the join.
    let catalogue = Catalogue::operators();
    let groups = tables::USER_SEGMENTS.len();
    let users = usize::try_from(tables::USERS).expect("few users");
    let countries = tables::COUNTRIES.len();
    let statements: [(&str, MostRows); 4] = [
        (
            "SELECT u.segment, count(*) AS n, sum(e.qty * e.user_id) AS s FROM events AS e \
             JOIN users AS u ON e.user_id = u._id WHERE e.qty > 2 GROUP BY u.segment",
            Box::new(move |partitions| groups * partitions),
        ),
        (
            "SELECT 100 * sum(CASE WHEN u.segment = 'a' THEN e.qty ELSE 0 END) / sum(e.qty) AS share \
             FROM events AS e JOIN users AS u ON e.user_id = u._id",
            Box::new(|partitions| partitions),
        ),
        (
            "SELECT c, count(*) AS k FROM (SELECT u._id AS id, count(e.qty) AS c FROM users AS u \
             LEFT JOIN events AS e ON e.user_id = u._id GROUP BY u._id) AS t GROUP BY c",
            Box::new(move |_| users),
        ),
        (
            "SELECT country, count(*) AS n FROM users AS u WHERE EXISTS \
             (SELECT 1 FROM events AS e WHERE e.user_id = u._id AND e.qty > 5) GROUP BY country",
            Box::new(move |partitions| countries * partitions),
        ),
    ];
    for partitions in layouts() {
        for (sql, most) in &statements {
            let (rows, spread) = spread_rows(&catalogue, sql, partitions.clone());
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
            let join = spread
                .stages
                .iter()
                .find(|stage| matches!(stage.op, StageOp::HashJoin { .. }))
                .unwrap_or_else(|| panic!("{sql}: no join was spread"));
            assert!(
                matches!(
                    join.post.last().and_then(|step| step.partial.as_ref()),
                    Some(PartialSpec::Aggregate { .. })
                ),
                "{sql}: the join's partitions do not aggregate: {:?}",
                join.post
            );
            assert!(
                spread.gathered <= most(partitions.len()),
                "{sql}: {} rows reached the coordinator over {} partitions",
                spread.gathered,
                partitions.len()
            );
        }
    }
}

#[test]
fn a_chain_of_a_keyed_stage_over_other_columns_or_that_reduces_before_its_end_is_refused() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT u.segment, count(*) AS n FROM events AS e JOIN users AS u ON e.user_id = u._id \
               GROUP BY u.segment";
    let (_, spread) = spread_rows(&catalogue, sql, layouts()[0].clone());
    let stage = spread
        .stages
        .iter()
        .find(|stage| !stage.post.is_empty())
        .expect("a join stage with its chain")
        .clone();
    let functions = node_functions();
    let config = Rc::new(ConfigOptions::default());
    let inputs = |stage: &StageSpec| -> Vec<Node> {
        stage
            .inputs
            .iter()
            .map(|input| {
                let schema = teseladb_sqlexec::keyed::input_schema(input, &functions, &config)
                    .expect("its schema");
                Node::leaf(Box::new(BatchSource::new(schema, Vec::new())))
            })
            .collect()
    };
    stage_operators(&stage, inputs(&stage), &functions, &config).expect("the stage as it came");
    // A first step that names a column the join does not give.
    let mut wrong = stage.clone();
    wrong.post[0].scan.columns[0] = "not_a_column".into();
    let wrong = StageSpec::decode(&wrong.encode().expect("encoded")).expect("it travels");
    stage_operators(&wrong, inputs(&wrong), &functions, &config).expect_err("refused");
    // A chain after the final half of an aggregation travels (a `HAVING`, a projection, the partial half of the next
    // aggregation), but one over the columns of a join is refused where it would run.
    let (_, grouped) = spread_rows(
        &catalogue,
        "SELECT user_id, count(*) FROM events GROUP BY user_id",
        layouts()[0].clone(),
    );
    let mut wrong = grouped.stages.first().expect("a stage").clone();
    wrong.post = stage.post.clone();
    let wrong = StageSpec::decode(&wrong.encode().expect("encoded")).expect("it travels");
    assert!(wrong.chained(), "a stage with a chain is of the chained version");
    stage_operators(&wrong, inputs(&wrong), &functions, &config).expect_err("refused");
    // A step that reduces before the end of the chain never travels.
    let reducing = stage.post.last().expect("a step").clone();
    assert!(reducing.partial.is_some(), "{reducing:?}");
    let mut wrong = stage.clone();
    wrong.post = vec![reducing.clone(), reducing];
    StageSpec::decode(&wrong.encode().expect("encoded")).expect_err("refused");
}

#[test]
fn a_final_aggregation_ordered_by_a_function_of_its_own_alias_runs_on_the_partitions() {
    // The original's clickbench.slt (query 42 of the extended set): the groups are a function of a column, and the
    // order a function of the group's alias, so the chain after the final half of the aggregation computes it.
    let catalogue = Catalogue::operators();
    let sql = "SELECT DATE_TRUNC('minute', to_timestamp_seconds(ts)) AS M, COUNT(*) AS PageViews FROM events \
               WHERE qty > 1 AND user_id >= 0 GROUP BY DATE_TRUNC('minute', to_timestamp_seconds(ts)) \
               ORDER BY DATE_TRUNC('minute', M) LIMIT 10 OFFSET 3";
    let expected = catalogue.rows(sql);
    assert_eq!(expected.len(), 10, "{expected:?}");
    for partitions in layouts() {
        let (rows, _) = spread_rows(&catalogue, sql, partitions);
        assert_eq!(rows, expected, "{sql}");
    }
}

#[test]
fn a_local_exchange_resolves_to_the_partition_on_the_fragments_own_core() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT user_id, count(*) FROM events GROUP BY user_id";
    let (_, spread) = spread_rows(&catalogue, sql, layouts()[1].clone());
    let mut spec = spread.stages.first().expect("a stage").inputs[0].source.spec().clone();
    let outputs = vec![(0, 1), (1, 1), (2, 1)];
    spec.out = OutSpec { kind: OutKind::Local(0), keys: Vec::new(), destinations: outputs.clone() };
    assert_eq!(resolve_local(&spec, &outputs, (1, 1)), OutKind::Local(1));
    assert_eq!(resolve_local(&spec, &outputs, (2, 1)), OutKind::Local(2));
    // A core that runs no partition: without keys, the first; with keys, their hash.
    assert_eq!(resolve_local(&spec, &outputs, (1, 0)), OutKind::Local(0));
    spec.out.keys = vec![ExprSpec::Column("_id".into())];
    assert_eq!(resolve_local(&spec, &outputs, (1, 0)), OutKind::Hash);
    // Another kind stays.
    spec.out.kind = OutKind::Broadcast;
    assert_eq!(resolve_local(&spec, &outputs, (1, 1)), OutKind::Broadcast);
    spec.out.kind = OutKind::Local(2);
    let decoded = FragmentSpec::decode(&spec.encode().expect("encoded")).expect("decoded");
    assert_eq!(decoded.out.kind, OutKind::Local(2), "the place travels with the fragment");
}

#[test]
fn what_cannot_be_spread_by_key_stays_at_the_coordinator_with_the_same_rows() {
    let catalogue = Catalogue::operators();
    let statements = [
        // No group: one group, nothing to spread.
        "SELECT count(*), sum(amount) FROM events",
        // `random()` does not travel.
        "SELECT user_id, count(*) FROM events WHERE random() < 2 GROUP BY user_id",
    ];
    for sql in statements {
        let (rows, spread) = spread_rows(&catalogue, sql, layouts()[0].clone());
        assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
        assert!(spread.stages.is_empty(), "{sql}: {:?}", spread.stages);
    }
    // A condition beside the keys: spread when its columns name themselves alone, else at the coordinator; the same
    // rows either way.
    let sql = "SELECT count(*) FROM events AS e JOIN users AS u ON e.user_id = u._id AND e.country <> u.country";
    let (rows, _) = spread_rows(&catalogue, sql, layouts()[1].clone());
    assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
}

#[test]
fn semi_anti_outer_and_mixed_joins_and_aggregations_over_them_give_the_rows_of_one_core() {
    // Shapes the keyed cut takes or leaves: semi and anti joins (EXISTS, NOT EXISTS, NOT IN), a right join, joins of
    // an aggregation with a leaf and of two aggregations, keys of two types, two keys, a limit under an aggregation,
    // a distinct count and a HAVING; with and without chained stages, the same rows as one core.
    let catalogue = Catalogue::operators();
    let statements = [
        "SELECT u._id FROM users AS u WHERE EXISTS (SELECT 1 FROM events AS e WHERE e.user_id = u._id AND e.qty > 7)",
        "SELECT u._id FROM users AS u WHERE NOT EXISTS (SELECT 1 FROM events AS e WHERE e.user_id = u._id AND e.qty > 3)",
        "SELECT u._id FROM users AS u WHERE u._id NOT IN (SELECT user_id FROM events WHERE qty > 8)",
        "SELECT e.country, u.country FROM events AS e RIGHT JOIN users AS u ON e.user_id = u._id WHERE u.score > 50",
        "SELECT g.user_id, g.n, u.segment FROM (SELECT user_id, count(*) AS n FROM events GROUP BY user_id) AS g \
         JOIN users AS u ON g.user_id = u._id",
        "SELECT a.user_id FROM (SELECT DISTINCT user_id FROM events) AS a \
         JOIN (SELECT DISTINCT user_id FROM sessions) AS b ON a.user_id = b.user_id",
        "SELECT e.qty, count(*) FROM events AS e JOIN users AS u ON e.qty = u.score GROUP BY e.qty",
        "SELECT s.user_id, count(*) FROM sessions AS s JOIN events AS e ON s._id = e.session_id \
         AND s.user_id = e.user_id GROUP BY s.user_id",
        "SELECT country, count(*) FROM (SELECT * FROM events LIMIT 500) AS l GROUP BY country",
        "SELECT count(DISTINCT user_id), count(*) FROM events",
        "SELECT country, sum(amount) FROM events GROUP BY country HAVING sum(amount) > 10",
        "SELECT e.user_id, count(*) FROM events AS e JOIN users AS u ON e.user_id = u._id GROUP BY e.user_id \
         ORDER BY e.user_id LIMIT 7",
    ];
    for partitions in layouts() {
        for chains in [true, false] {
            for sql in statements {
                let (rows, _) =
                    spread_rows_with(&catalogue, sql, partitions.clone(), (chains, None));
                assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql} (chains {chains})");
            }
        }
    }
}

#[test]
fn halves_of_aggregations_and_joins_whose_keys_do_not_pair_by_type_stay_at_the_coordinator() {
    use teseladb_sqlexec::aggregate::AggregateMode;
    use teseladb_sqlexec::keyed::keyed_cut;
    use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan};

    fn first_mut<'a>(
        plan: &'a mut PhysicalPlan,
        wanted: &dyn Fn(&OperatorSpec) -> bool,
    ) -> Option<&'a mut PhysicalPlan> {
        if wanted(&plan.op) {
            return Some(plan);
        }
        plan.inputs.iter_mut().find_map(|input| first_mut(input, wanted))
    }
    let catalogue = Catalogue::operators();
    let cut_of = |plan: &PhysicalPlan, chains: bool| {
        let spread = Spread {
            catalogue: &catalogue,
            parts: 4,
            partitions: layouts()[0].clone(),
            stages: Vec::new(),
            busy: Vec::new(),
            gathered: 0,
            chains,
            moved: None,
        };
        keyed_cut(plan, &spread, 512).is_some()
    };
    let is_aggregate = |op: &OperatorSpec| matches!(op, OperatorSpec::Aggregate(_));
    let is_join = |op: &OperatorSpec| matches!(op, OperatorSpec::HashJoin(_));
    for chains in [true, false] {
        // The partial half of an aggregation is the fragments', not a keyed stage's.
        let mut grouped = catalogue
            .physical("SELECT user_id, count(*) FROM events GROUP BY user_id")
            .expect("planned");
        let aggregate = first_mut(&mut grouped, &is_aggregate).expect("an aggregation");
        assert!(cut_of(aggregate, chains), "chains {chains}: the whole aggregation spreads");
        if let OperatorSpec::Aggregate(spec) = &mut aggregate.op {
            spec.mode = AggregateMode::Partial;
        }
        assert!(!cut_of(aggregate, chains), "chains {chains}: a partial half");

        let sql =
            "SELECT e._id, s.pages FROM events AS e JOIN sessions AS s ON e.session_id = s._id";
        let mut joined = catalogue.physical(sql).expect("planned");
        let join = first_mut(&mut joined, &is_join).expect("a join");
        assert!(cut_of(join, chains), "chains {chains}: the join spreads");
        // Keys of two types: the session key against a column of text.
        let mut mixed = join.clone();
        let text =
            mixed.inputs[0].schema.fields().iter().position(|field| {
                field.data_type() == &teseladb_columns::datatypes::DataType::Utf8
            });
        if let (OperatorSpec::HashJoin(spec), Some(text)) = (&mut mixed.op, text) {
            spec.left_keys[0] = text;
            assert!(!cut_of(&mixed, chains), "chains {chains}: keys of two types");
        }
        // A left key without its right key.
        let mut uneven = join.clone();
        if let OperatorSpec::HashJoin(spec) = &mut uneven.op {
            spec.left_keys.push(0);
        }
        assert!(!cut_of(&uneven, chains), "chains {chains}: keys that do not pair");
        // No keys at all.
        let mut keyless = join.clone();
        if let OperatorSpec::HashJoin(spec) = &mut keyless.op {
            spec.left_keys.clear();
            spec.right_keys.clear();
        }
        assert!(!cut_of(&keyless, chains), "chains {chains}: a join without keys");
    }
}

#[test]
fn a_join_stage_whose_keys_name_no_column_or_columns_of_two_types_is_refused_without_a_fault() {
    // Before, a key number past the columns of its side reached `HashJoin::try_new`, which indexed the schema with it:
    // a panic on the node that runs the partition.
    let catalogue = Catalogue::operators();
    let sql = "SELECT e._id, u.segment FROM events AS e JOIN users AS u ON e.user_id = u._id";
    let (_, spread) = spread_rows(&catalogue, sql, layouts()[0].clone());
    let stage = spread
        .stages
        .iter()
        .find(|stage| matches!(stage.op, StageOp::HashJoin { .. }))
        .expect("a join stage")
        .clone();
    let functions = node_functions();
    let config = Rc::new(ConfigOptions::default());
    let inputs = |stage: &StageSpec| -> Vec<Node> {
        stage
            .inputs
            .iter()
            .map(|input| {
                let schema = teseladb_sqlexec::keyed::input_schema(input, &functions, &config)
                    .expect("its schema");
                Node::leaf(Box::new(BatchSource::new(schema, Vec::new())))
            })
            .collect()
    };
    stage_operators(&stage, inputs(&stage), &functions, &config).expect("the stage as it came");
    let StageOp::HashJoin { right_keys, .. } = &stage.op else { unreachable!() };
    let right_key = right_keys[0];
    let mutated = |left: usize, right: usize| {
        let mut wrong = stage.clone();
        if let StageOp::HashJoin { left_keys, right_keys, .. } = &mut wrong.op {
            left_keys[0] = left;
            right_keys[0] = right;
        }
        StageSpec::decode(&wrong.encode().expect("encoded")).expect("it travels")
    };
    for wrong in [mutated(999, right_key), mutated(0, 999), mutated(usize::MAX >> 1, right_key)] {
        stage_operators(&wrong, inputs(&wrong), &functions, &config).expect_err("refused");
    }
    // A left key of another type than its right key: `_id` of events against the right key.
    let left_schema =
        teseladb_sqlexec::keyed::input_schema(&stage.inputs[0], &functions, &config).expect("left");
    let right_schema = teseladb_sqlexec::keyed::input_schema(&stage.inputs[1], &functions, &config)
        .expect("right");
    let other = left_schema
        .fields()
        .iter()
        .position(|field| field.data_type() != right_schema.field(right_key).data_type());
    if let Some(other) = other {
        let wrong = mutated(other, right_key);
        stage_operators(&wrong, inputs(&wrong), &functions, &config).expect_err("refused");
    }
}

#[test]
fn a_keyed_stage_that_is_not_one_or_names_an_unknown_function_is_refused() {
    StageSpec::decode(&[9, 0, 0, 0, 1, 2, 3, 4, 5]).expect_err("not BSON");
    let catalogue = Catalogue::operators();
    let sql = "SELECT user_id, count(*) FROM events GROUP BY user_id";
    let (_, spread) = spread_rows(&catalogue, sql, layouts()[0].clone());
    let stage = spread.stages.first().expect("a stage").clone();
    let bytes = stage.encode().expect("encoded");
    assert!(StageSpec::is_stage(&bytes));
    assert!(!StageSpec::is_stage(&stage.inputs[0].source.spec().encode().expect("a leaf")));
    // A stage over a leaf that sends to the coordinator, as a cluster without chained stages cuts it, keeps the first
    // version of the specification.
    let (_, plain) = spread_rows_with(&catalogue, sql, layouts()[0].clone(), (false, None));
    let first = plain.stages.first().expect("a stage");
    assert!(!first.chained(), "{first:?}");
    let functions = node_functions();
    stage.check_functions(|name| functions.knows(name)).expect("known");
    let error = stage.check_functions(|name| name != "count").expect_err("refused");
    assert_eq!(code_of(&error), Some(COMMAND_NOT_SUPPORTED));
}

/// The shapes of TPC-H Q3, Q5, Q18 and Q21 over the tables of the operator queries (users as customers, sessions as
/// orders, events as line items), each with the most rows that may reach the coordinator over `partitions`
/// partitions: the top-k of every partition, or the groups of the final aggregation.
fn tpch_shapes() -> Vec<(&'static str, &'static str, MostRows)> {
    let countries = tables::COUNTRIES.len();
    vec![
        (
            // Q3: three tables joined in two levels, grouped by the order, the first ten by revenue.
            "Q3",
            "SELECT s._id AS sid, s.pages, sum(e.qty) AS revenue FROM users AS u \
             JOIN sessions AS s ON s.user_id = u._id JOIN events AS e ON e.session_id = s._id \
             WHERE u.segment IN ('a', 'b', 'c') AND e.qty > 2 \
             GROUP BY s._id, s.pages ORDER BY revenue DESC, sid LIMIT 10",
            Box::new(|partitions| 10 * partitions),
        ),
        (
            // Q5: a join on two keys across levels (the customer's nation is the supplier's), grouped by nation.
            "Q5",
            "SELECT u.country AS nation, sum(e.qty) AS revenue FROM users AS u \
             JOIN sessions AS s ON s.user_id = u._id \
             JOIN events AS e ON e.session_id = s._id AND e.country = u.country \
             GROUP BY u.country ORDER BY revenue DESC, nation",
            Box::new(move |_| countries),
        ),
        (
            // Q18: the orders whose line items add up to a large quantity (an aggregation with HAVING under a semi
            // join), joined to their customers and line items, the first twenty.
            "Q18",
            "SELECT u._id AS uid, s._id AS sid, s.pages, sum(e.qty) AS q FROM users AS u \
             JOIN sessions AS s ON s.user_id = u._id JOIN events AS e ON e.session_id = s._id \
             WHERE s._id IN (SELECT session_id FROM events GROUP BY session_id HAVING sum(qty) > 30) \
             GROUP BY u._id, s._id, s.pages ORDER BY q DESC, sid LIMIT 20",
            Box::new(|partitions| 20 * partitions),
        ),
        (
            // Q21: a line item of an order with another supplier's line item (EXISTS) and none of another supplier
            // late (NOT EXISTS), three copies of the line items, grouped by supplier, the first five.
            "Q21",
            "SELECT u.segment AS supplier, count(*) AS numwait FROM users AS u \
             JOIN events AS l1 ON l1.user_id = u._id \
             WHERE l1.qty > 4 \
             AND EXISTS (SELECT 1 FROM events AS l2 WHERE l2.session_id = l1.session_id \
                         AND l2.user_id <> l1.user_id) \
             AND NOT EXISTS (SELECT 1 FROM events AS l3 WHERE l3.session_id = l1.session_id \
                             AND l3.user_id <> l1.user_id AND l3.qty > 7) \
             GROUP BY u.segment ORDER BY numwait DESC, supplier LIMIT 5",
            Box::new(|partitions| 5 * partitions),
        ),
    ]
}

#[test]
fn joins_and_aggregations_over_other_stages_run_on_the_partitions_and_give_the_rows_of_one_core() {
    // Before, only an aggregation over a leaf or a join of two leaves ran on the partitions: every join and
    // aggregation above them ran on the coordinator's one core over every row gathered (TPC-H Q3, Q5, Q18 and Q21
    // gathered millions of rows). Now each is a stage fed by the stages below, and the coordinator receives only the
    // top-k of each partition or the groups of the last aggregation.
    let catalogue = Catalogue::operators();
    for partitions in layouts() {
        for (name, sql, most) in tpch_shapes() {
            let (rows, spread) = spread_rows(&catalogue, sql, partitions.clone());
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{name}: {sql}");
            assert!(chained(&spread), "{name}: no stage is fed by another: {:?}", spread.stages);
            let joins: std::collections::BTreeSet<String> = spread
                .stages
                .iter()
                .filter(|stage| matches!(stage.op, StageOp::HashJoin { .. }))
                .map(|stage| format!("{:?}", stage.inputs))
                .collect();
            assert!(joins.len() >= 2, "{name}: {} joins ran on the partitions", joins.len());
            assert!(
                spread.gathered <= most(partitions.len()),
                "{name}: {} rows reached the coordinator over {} partitions",
                spread.gathered,
                partitions.len()
            );
        }
    }
}

#[test]
fn the_same_statements_without_chained_stages_give_the_same_rows_and_gather_more() {
    // A cluster with a node that does not read chained stages keeps the cut of the build before: the same rows, the
    // joins above the first level at the coordinator.
    let catalogue = Catalogue::operators();
    for (name, sql, _) in tpch_shapes() {
        let (rows, plain) = spread_rows_with(&catalogue, sql, layouts()[1].clone(), (false, None));
        assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{name}: {sql}");
        assert!(!chained(&plain), "{name}: {:?}", plain.stages);
        assert!(plain.stages.iter().all(|stage| !stage.chained()), "{name}");
        let (_, staged) = spread_rows(&catalogue, sql, layouts()[1].clone());
        assert!(
            staged.gathered < plain.gathered,
            "{name}: {} rows gathered chained, {} without",
            staged.gathered,
            plain.gathered
        );
    }
}

#[test]
fn a_stage_whose_rows_are_spread_by_the_keys_the_next_needs_sends_them_to_its_own_core() {
    // The original keeps a partitioning that already satisfies the next requirement (TPC-H Q13). Here the left join
    // of users and events by the user (both sides hashed: the small side is the preserved one) gives rows spread by
    // the user, which the aggregation by the user groups where they are: the join's partitions send their states to
    // the partition of the same place, never by a hash.
    let catalogue = Catalogue::operators();
    let sql = "SELECT u._id AS id, count(e.qty) AS c, sum(e.qty) AS q FROM users AS u \
               LEFT JOIN events AS e ON e.user_id = u._id GROUP BY u._id";
    for partitions in layouts() {
        let (rows, spread) = spread_rows(&catalogue, sql, partitions.clone());
        assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
        let join = spread
            .stages
            .iter()
            .find(|stage| matches!(stage.op, StageOp::HashJoin { .. }))
            .expect("a join on the partitions");
        let reused = matches!(join.out.kind, OutKind::Local(_));
        // A join with a broadcast build side keeps the probe's rows where they are: spread by nothing.
        let hashed = join.inputs.iter().all(|input| input.source.spec().out.kind == OutKind::Hash);
        if hashed {
            assert!(reused, "{sql}: the join's states went by a hash: {:?}", join.out);
            // Each partition's states go to the partition of its own place.
            let places: Vec<u32> = spread
                .stages
                .iter()
                .filter(|stage| matches!(stage.op, StageOp::HashJoin { .. }))
                .map(|stage| match stage.out.kind {
                    OutKind::Local(place) => place,
                    _ => u32::MAX,
                })
                .collect();
            let own: Vec<u32> = (0..places.len() as u32).collect();
            assert_eq!(places, own, "{sql}");
        } else {
            assert!(!reused, "{sql}: rows spread by nothing were kept in place: {:?}", join.out);
        }
        assert!(spread.gathered <= rows_of(&catalogue, sql), "{sql}");
    }
}

#[test]
fn joins_of_stages_already_spread_by_their_keys_keep_them_in_place_and_give_the_rows_of_one_core() {
    // Each side of these joins is an aggregation by the join key, a stage whose rows are already spread by it: the
    // join takes them where they are on one side or both, and hashes only the other.
    let per_user_events = "(SELECT user_id AS k, count(*) AS c FROM events GROUP BY user_id)";
    let per_user_pages = "(SELECT user_id AS k, sum(pages) AS p FROM sessions GROUP BY user_id)";
    let statements = [
        // Both sides spread by the key, in the same places.
        format!(
            "SELECT a.k, a.c, b.p FROM {per_user_events} AS a JOIN {per_user_pages} AS b ON a.k = b.k"
        ),
        // The left side spread by the key, the right a table.
        format!(
            "SELECT a.k, a.c, u.segment FROM {per_user_events} AS a JOIN users AS u ON u._id = a.k"
        ),
        // The right side spread by the key, the left a table.
        format!("SELECT u.segment, a.c FROM users AS u JOIN {per_user_events} AS a ON a.k = u._id"),
        // A right join keeps every row of its right side: its rows stay spread by the right keys.
        format!(
            "SELECT b.k, a.c, b.p FROM {per_user_events} AS a RIGHT JOIN {per_user_pages} AS b ON a.k = b.k"
        ),
        // A full join spreads its rows by nothing.
        format!(
            "SELECT a.k, b.k, a.c, b.p FROM {per_user_events} AS a FULL JOIN {per_user_pages} AS b ON a.k = b.k"
        ),
        // NOT IN whose probe side is already spread by its key.
        format!(
            "SELECT k FROM {per_user_events} AS a WHERE k NOT IN (SELECT user_id FROM sessions WHERE pages > 40)"
        ),
        // An aggregation by a key over a join of stages, which keeps the join's rows where they are.
        format!(
            "SELECT a.k, count(*) AS n FROM {per_user_events} AS a JOIN {per_user_pages} AS b ON a.k = b.k \
             WHERE b.p > 10 GROUP BY a.k"
        ),
    ];
    let catalogue = Catalogue::operators();
    for partitions in layouts() {
        for sql in &statements {
            let one_core = sorted(catalogue.rows(sql));
            assert!(!one_core.is_empty(), "{sql}: the statement gives rows");
            let (rows, spread) = spread_rows(&catalogue, sql, partitions.clone());
            assert_eq!(sorted(rows), one_core, "{sql}");
            assert!(!spread.stages.is_empty(), "{sql}: nothing ran on the partitions");
        }
    }
}

#[test]
fn a_join_condition_beside_the_keys_spreads_without_chains_unless_both_sides_name_a_column_alike() {
    // A cluster whose nodes do not all read chained stages spreads a join of two leaves with a condition beside its
    // keys when the condition's columns have one name each; with a name on both sides it stays at the coordinator.
    let catalogue = Catalogue::operators();
    let distinct_names = "SELECT s._id, e.qty FROM sessions AS s JOIN events AS e \
                          ON e.session_id = s._id AND e.qty > s.pages / 10";
    let shared_name = "SELECT u._id, s._id FROM users AS u JOIN sessions AS s \
                       ON s.user_id = u._id AND s._id > u._id";
    for (sql, spread_by_key) in [(distinct_names, true), (shared_name, false)] {
        let (rows, plain) = spread_rows_with(&catalogue, sql, layouts()[0].clone(), (false, None));
        assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{sql}");
        let joins =
            plain.stages.iter().filter(|stage| matches!(stage.op, StageOp::HashJoin { .. }));
        assert_eq!(joins.count() > 0, spread_by_key, "{sql}: {:?}", plain.stages);
    }
}

#[test]
fn a_stage_received_with_other_inputs_than_its_own_is_refused_with_its_code() {
    let catalogue = Catalogue::operators();
    let sql = "SELECT user_id, count(*) AS n FROM events GROUP BY user_id";
    let (_, spread) = spread_rows(&catalogue, sql, layouts()[0].clone());
    let stage = spread
        .stages
        .iter()
        .find(|stage| matches!(stage.op, StageOp::FinalAggregate))
        .expect("a final aggregation on the partitions")
        .clone();
    let functions = node_functions();
    let config = Rc::new(ConfigOptions::default());

    // Fewer batches than inputs: a broken invariant of the exchange.
    let Err(error) = stage_operators(&stage, Vec::new(), &functions, &config) else {
        panic!("a stage without its inputs");
    };
    assert_eq!(code_of(&error), Some(INTERNAL_ERROR), "{error}");

    // A final aggregation with no input, or over an input that is not a partial aggregation.
    let mut no_input = stage.clone();
    no_input.inputs.clear();
    let Err(error) = stage_operators(&no_input, Vec::new(), &functions, &config) else {
        panic!("a final aggregation without an input");
    };
    assert!(error.to_string().contains("without a valid input"), "{error}");
    let mut not_partial = stage.clone();
    not_partial.inputs[0].source.spec_mut().partial = None;
    let empty = Node::leaf(Box::new(BatchSource::new(
        Rc::new(teseladb_columns::datatypes::Schema::empty()),
        Vec::new(),
    )));
    let Err(error) = stage_operators(&not_partial, vec![empty], &functions, &config) else {
        panic!("a final aggregation over rows");
    };
    assert!(error.to_string().contains("input of a final aggregation"), "{error}");
}

/// The rows `sql` gives on one core.
fn rows_of(catalogue: &Catalogue, sql: &str) -> usize {
    catalogue.rows(sql).len()
}

#[test]
fn a_cut_opened_again_on_the_partitions_left_after_a_node_falls_gives_the_rows_of_one_core() {
    // Three nodes; node 1 falls before any row of the cut reached the coordinator. The coordinator opens every stage
    // of the cut again (FR-055): either with node 1's partition on a core of a node left, or on fewer partitions.
    // Every sender hashes over the destinations it is given, so both give the rows of one core.
    let catalogue = Catalogue::operators();
    let three = layouts()[1].clone();
    let moved = vec![(0, 1), (2, 1), (2, 1)];
    let fewer = vec![(0, 1), (2, 1)];
    for (name, sql, _) in tpch_shapes() {
        for after in [moved.clone(), fewer.clone()] {
            let (rows, spread) =
                spread_rows_with(&catalogue, sql, three.clone(), (true, Some(after.clone())));
            assert_eq!(sorted(rows), sorted(catalogue.rows(sql)), "{name} on {after:?}");
            assert!(chained(&spread), "{name}");
            // No stage runs on, and no sender sends to, the node that fell.
            for stage in &spread.stages {
                assert!(
                    stage.out.destinations.iter().all(|&(node, _)| node != 1),
                    "{name}: {:?}",
                    stage.out
                );
                for input in &stage.inputs {
                    if let StageSource::Leaf(leaf) = &input.source {
                        assert!(leaf.out.destinations.iter().all(|&(node, _)| node != 1), "{name}");
                    }
                }
            }
            let runs = spread.stages.len();
            assert_eq!(runs % after.len(), 0, "{name}: {runs} partitions run");
        }
    }
}

#[test]
fn not_in_runs_on_the_partitions_and_gives_the_rows_of_one_core_with_nulls_on_either_side() {
    // `NOT IN` is the null-aware anti join: no row when the subquery gives a null, no probe row with a null key
    // unless the subquery gives nothing. Before, it ran on the coordinator over every row of both sides. Now it is a
    // keyed stage whose partitions agree on both facts of the whole subquery: its null keys and a row of each batch
    // reach every partition.
    let catalogue = Catalogue::operators();
    // Users with a null key one in seven times.
    let left =
        "SELECT k FROM (SELECT CASE WHEN _id % 7 = 0 THEN NULL ELSE _id END AS k FROM users) AS u";
    let statements = [
        // Nulls on the probe side only: they never come.
        format!("{left} WHERE k NOT IN (SELECT user_id FROM events WHERE qty > 5)"),
        // A null on the build side: no row at all.
        format!(
            "{left} WHERE k NOT IN (SELECT CASE WHEN qty = 9 THEN NULL ELSE user_id END FROM events)"
        ),
        // Nulls on both sides, the build side's only in some ranges.
        format!(
            "{left} WHERE k NOT IN (SELECT CASE WHEN _id % 400 = 7 THEN NULL ELSE user_id END FROM events \
             WHERE qty > 7)"
        ),
        // An empty build side: every probe row, those with a null key included.
        format!("{left} WHERE k NOT IN (SELECT user_id FROM events WHERE qty > 100)"),
        // A build side of nulls only.
        format!(
            "{left} WHERE k NOT IN (SELECT CASE WHEN qty > 0 THEN NULL ELSE 1 END FROM events)"
        ),
    ];
    for partitions in layouts() {
        for sql in &statements {
            let one_core = sorted(catalogue.rows(sql));
            let (rows, spread) = spread_rows(&catalogue, sql, partitions.clone());
            assert_eq!(sorted(rows), one_core, "{sql}");
            let not_in = spread
                .stages
                .iter()
                .find(|stage| matches!(stage.op, StageOp::HashJoin { null_aware: true, .. }))
                .unwrap_or_else(|| panic!("{sql}: NOT IN was not spread: {:?}", spread.stages));
            assert!(not_in.chained(), "a null-aware stage is of the chained version");
            assert_eq!(
                not_in.inputs[1].source.spec().out.kind,
                OutKind::HashNullAware,
                "{sql}: the build side"
            );
        }
        // The cases do differ: nulls on the build side give nothing, an empty one gives every user.
        assert!(sorted(catalogue.rows(&statements[1])).is_empty());
        assert_eq!(catalogue.rows(&statements[3]).len(), tables::USERS as usize);
        assert!(!catalogue.rows(&statements[0]).is_empty());
    }
    // Without chained stages `NOT IN` stays at the coordinator, with the same rows.
    let (rows, plain) =
        spread_rows_with(&catalogue, &statements[2], layouts()[1].clone(), (false, None));
    assert_eq!(sorted(rows), sorted(catalogue.rows(&statements[2])));
    assert!(
        plain
            .stages
            .iter()
            .all(|stage| !matches!(stage.op, StageOp::HashJoin { null_aware: true, .. })),
        "{:?}",
        plain.stages
    );
}
