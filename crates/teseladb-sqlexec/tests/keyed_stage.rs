//! Keyed stages spread over partitions (025 FR-039, FR-043, FR-046, T225): the final half of an aggregation with
//! groups and the hash join run on the partitions the cut gives them, each over the rows whose key hashes to it, sent
//! through the exchange by the fragments of the leaves; together they give the rows one core gives.

mod sql;

use std::rc::Rc;

use sql::{Catalogue, env, sorted, tables, text_rows};
use teseladb_columns::array::{RecordBatch, RecordBatchOptions};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::error::{COMMAND_NOT_SUPPORTED, code_of};
use teseladb_sqlexec::exchange::{ExchangeReceiver, ExchangeSender, Partitioning};
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec, OutKind, PartialSpec};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, read_schema};
use teseladb_sqlexec::keyed::{KeyedCut, StageOp, StageSpec, resolve_local, stage_operators};
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread};
use teseladb_sqlexec::operator::Operator;
use teseladb_sqlexec::physical_planner::{ScanFactory, ScanSpec};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::config::ConfigOptions;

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
}

impl ScanFactory for Spread<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        sql::Scans(self.catalogue).scan(spec)
    }
}

impl Spread<'_> {
    /// What the fragments of `leaf` send, by partition, through real senders and receivers of the exchange.
    fn send(&self, leaf: &LeafCut, exchange: u32, first: u32) -> Result<Vec<Vec<RecordBatch>>> {
        let spec = FragmentSpec::decode(&leaf.spec.encode()?)?;
        let partitioning = match spec.out.kind {
            OutKind::Hash => Partitioning::Hash {
                keys: spec
                    .out
                    .keys
                    .iter()
                    .map(|key| match key {
                        ExprSpec::Column(name) => leaf.schema.index_of(name).expect("a key column"),
                        other => panic!("a key that is not a column: {other:?}"),
                    })
                    .collect(),
            },
            // A small build side goes whole to every partition.
            OutKind::Broadcast => Partitioning::Broadcast,
            // Resolved for each fragment below: to the partition on its own core.
            OutKind::Local(_) => Partitioning::To { partition: 0 },
            OutKind::Gather => panic!("a leaf of a keyed stage gathers: {spec:?}"),
        };
        let ranges = table_ranges(&spec, leaf.scan.table.table(), self.parts);
        let senders = u32::try_from(ranges.len()).expect("few ranges");
        let mut receivers = (0..self.partitions.len())
            .map(|_| {
                ExchangeReceiver::try_new(exchange, senders, CREDIT, Rc::clone(&leaf.schema))
                    .map(|receiver| receiver.with_first_sender(first))
            })
            .collect::<Result<Vec<_>>>()?;
        for (index, range) in ranges.into_iter().enumerate() {
            // The fragment of range `index` runs on the core of partition `index` modulo the partitions, as a range
            // of the node runs on a core that also runs a partition.
            let here = self.partitions[index % self.partitions.len()];
            let partitioning = match resolve_local(&spec, &self.partitions, here) {
                OutKind::Local(partition) => {
                    Partitioning::To { partition: usize::try_from(partition).expect("a place") }
                }
                _ => partitioning.clone(),
            };
            let mut sender = ExchangeSender::try_new(
                exchange,
                first + index as u32,
                1,
                partitioning,
                self.partitions.len(),
                Rc::clone(&leaf.schema),
                SEED,
            )?;
            for partition in 0..self.partitions.len() {
                sender.grant(partition, CREDIT);
            }
            for batch in run_fragment(&spec, range) {
                sender.push(0, &with_schema(&batch, &leaf.schema))?;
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

    fn gather_keyed(&mut self, cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        assert_eq!(cut.partitions, self.partitions);
        let mut stage = cut.stage.clone();
        let mut sent = Vec::new();
        let mut first = 0;
        for (index, leaf) in cut.inputs.iter().enumerate() {
            let exchange = index as u32;
            let by_partition = self.send(leaf, exchange, first)?;
            let senders = u32::try_from(self.parts).expect("few ranges");
            stage.inputs[index].exchange = exchange;
            stage.inputs[index].first_sender = first;
            stage.inputs[index].senders = senders;
            first += senders;
            sent.push(by_partition);
        }
        let functions = node_functions();
        let config = Rc::new(ConfigOptions::default());
        let mut out = Vec::new();
        let mut busy = 0;
        for (partition, &(_, core)) in self.partitions.iter().enumerate() {
            stage.partition = partition as u32;
            stage.core = core;
            // As it travels.
            let travelled = StageSpec::decode(&stage.encode()?)?;
            assert_eq!(travelled, stage);
            let mut received = 0;
            let inputs: Vec<Node> = cut
                .inputs
                .iter()
                .zip(&mut sent)
                .map(|(leaf, by_partition)| {
                    let batches = std::mem::take(&mut by_partition[partition]);
                    received += batches.iter().map(RecordBatch::num_rows).sum::<usize>();
                    Node::leaf(Box::new(BatchSource::new(Rc::clone(&leaf.schema), batches)))
                })
                .collect();
            if received > 0 {
                busy += 1;
            }
            let (mut root, _) = stage_operators(&travelled, inputs, &functions, &config)?;
            for batch in Driver::with_units(&env(), 97).run(&mut root)? {
                self.gathered += batch.num_rows();
                out.push(with_schema(&batch, &cut.schema));
            }
            self.stages.push(travelled);
        }
        self.busy.push(busy);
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
    let plan = catalogue.physical(sql).expect("planned");
    let mut spread = Spread {
        catalogue,
        parts: 4,
        partitions,
        stages: Vec::new(),
        busy: Vec::new(),
        gathered: 0,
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
            assert_eq!(spread.stages.len(), count, "{sql}: one stage per partition");
            assert!(
                spread.stages.iter().all(|stage| stage.op == StageOp::FinalAggregate
                    && matches!(stage.inputs[0].leaf.partial, Some(PartialSpec::Aggregate { .. }))),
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
                stage.inputs.iter().map(|input| input.leaf.out.kind.clone()).collect();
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
            .map(|input| match &input.leaf.partial {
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
                matches!(&input.leaf.partial, Some(PartialSpec::Aggregate { top: None, .. }))
            }),
            "the unbounded plan bounds nothing"
        );
    }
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
    let statements: [(&str, Box<dyn Fn(usize) -> usize>); 4] = [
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
fn a_chain_of_a_keyed_stage_over_other_columns_or_after_a_final_aggregation_is_refused() {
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
    // A chain after the final half of an aggregation never travels.
    let (_, grouped) = spread_rows(
        &catalogue,
        "SELECT user_id, count(*) FROM events GROUP BY user_id",
        layouts()[0].clone(),
    );
    let mut wrong = grouped.stages.first().expect("a stage").clone();
    wrong.post = stage.post.clone();
    StageSpec::decode(&wrong.encode().expect("encoded")).expect_err("refused");
}

#[test]
fn a_local_exchange_resolves_to_the_partition_on_the_fragments_own_core() {
    use teseladb_sqlexec::fragment::OutSpec;
    let catalogue = Catalogue::operators();
    let sql = "SELECT user_id, count(*) FROM events GROUP BY user_id";
    let (_, spread) = spread_rows(&catalogue, sql, layouts()[1].clone());
    let mut spec = spread.stages.first().expect("a stage").inputs[0].leaf.clone();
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
    assert!(!StageSpec::is_stage(&stage.inputs[0].leaf.encode().expect("a leaf")));
    let functions = node_functions();
    stage.check_functions(|name| functions.knows(name)).expect("known");
    let error = stage.check_functions(|name| name != "count").expect_err("refused");
    assert_eq!(code_of(&error), Some(COMMAND_NOT_SUPPORTED));
}
