//! The partitions of keyed stages a node runs for the statements of the cluster (025 FR-039, FR-043, FR-046, T225).
//!
//! A coordinator opens each partition of a keyed stage (the final half of an aggregation with groups, a hash join)
//! with an `SqlFragment` frame whose spec is a [`StageSpec`]; the node runs it on the core the spec names, in an
//! engine thread of the SQL's scheduling group, without a place in the node's queue (FR-038, as a leaf fragment).
//! Its inbox listens to its partition of each input exchange (the rows the leaf fragments send it by the hash of
//! their key, or the partitions of the stage below it), to the credits of its output and to its end. It gives back the
//! credit of every batch it takes to the node that sent it, runs its operator and its chain over what it received
//! ([`stage_operators_with`], whose hash join sends the bounds of its build side to the coordinator) and sends what
//! that gives, one chunk per batch, as credit allows: to the coordinator, or to the partitions of the next stage as
//! its spec's `out` says (by the hash of their keys, to the partition of its own place, which runs on its core, or to
//! every partition), whose first credit the coordinator grants it; at the end it tells the coordinator it is done.
//!
//! A leaf fragment that runs again (another attempt) sends its rows again: when the first frame of a newer attempt of
//! a sender comes, the partition ends that sender's older attempts in its receiver, which drops their chunks not yet
//! whole and keeps the ones it took (the receiver takes each chunk once). A partition is not retried: an error ends
//! the statement.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::time::DateTime;
use teseladb_io::engine::wait;
use teseladb_io::peer::{SqlBatch, SqlBatchBody, SqlEndReason, SqlFragment, SqlFrame};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::counters::RemoteCounters;
use teseladb_sqlexec::driver::{Advance, Node, PlanStats, Stepper};
use teseladb_sqlexec::error::max_time_expired;
use teseladb_sqlexec::exchange::{ExchangeReceiver, ExchangeSender, Partitioning};
use teseladb_sqlexec::fragment::OutKind;
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::join::{BoundsSink, KeyBounds};
use teseladb_sqlexec::keyed::{StageSpec, input_schema, stage_operators_with};
use teseladb_sqlexec::operator::{FunctionEnv, Inputs, IoRequest, Operator, StatementEnv, Step};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_types::{Bytes, NodeId};

use crate::sql::spill::FragmentStore;
use crate::sql_exchange::{
    self, Endpoint, Inbox, MAX_FRAME_ROWS_BYTES, batch_from_wire, batch_to_wire, credit_to_wire,
};
use crate::sql_fragments::FragmentSpill;
use crate::sql_fragments::{
    counters_bytes, end_frame, micros_since, partitioning_of, statement_seed,
};
use crate::sql_host::FragmentNode;

/// How long the loop of a partition parks at most while it waits for a frame.
const WAIT: Duration = Duration::from_millis(100);

/// Partitions of keyed stages this node ran, and the cores (as bits) they ran on.
static STAGES: AtomicU64 = AtomicU64::new(0);
static STAGE_CORES: AtomicU64 = AtomicU64::new(0);

/// The partitions of keyed stages this node ran since it started, and the cores they ran on, as bits.
pub fn stages_run() -> (u64, u64) {
    (STAGES.load(Ordering::Relaxed), STAGE_CORES.load(Ordering::Relaxed))
}

/// How long a partition that feeds another stage waits before it ends, once it gave every batch, in milliseconds:
/// 0 (none) unless a test sets it ([`hold_feeding_partitions`]).
static HOLD_FEEDING_MS: AtomicU64 = AtomicU64::new(0);
/// The partitions held by [`hold_feeding_partitions`] since the node started.
static HELD_PARTITIONS: AtomicU64 = AtomicU64::new(0);

/// Test seam: every partition of this node that feeds another stage (its `out` is not the coordinator), once it gave
/// every batch, waits `hold` before it sends its end, still answering credit and its end. The stage it feeds then
/// cannot end meanwhile, so a test can lose this node in the middle of a statement whose keyed cut nothing of has
/// reached the coordinator yet. `Duration::ZERO` lets them end at once again.
pub fn hold_feeding_partitions(hold: Duration) {
    HOLD_FEEDING_MS.store(u64::try_from(hold.as_millis()).unwrap_or(u64::MAX), Ordering::Relaxed);
}

/// The partitions [`hold_feeding_partitions`] held since the node started.
pub fn feeding_partitions_held() -> u64 {
    HELD_PARTITIONS.load(Ordering::Relaxed)
}

/// Until when a partition sending with `out` that just gave its last batch waits before it ends: `None`, it ends now.
fn held_until(out: &teseladb_sqlexec::fragment::OutSpec) -> Option<Instant> {
    let hold = HOLD_FEEDING_MS.load(Ordering::Relaxed);
    if hold == 0 || out.kind == OutKind::Gather {
        return None;
    }
    HELD_PARTITIONS.fetch_add(1, Ordering::Relaxed);
    Some(Instant::now() + Duration::from_millis(hold))
}

/// What the inputs of a partition received, shared by its input operators and its loop.
struct Arrivals {
    /// The exchange of each input, in the order of the inputs.
    exchanges: Vec<u32>,
    receivers: Vec<ExchangeReceiver>,
    /// The node of each sender's latest frame: where its credit goes.
    nodes: BTreeMap<u32, NodeId>,
    /// The newest attempt seen of each sender.
    attempts: BTreeMap<u32, u8>,
    /// An input operator found nothing to give.
    starved: bool,
}

impl Arrivals {
    /// Takes the batch frame `batch` of `from`: the credits to give back.
    fn take(
        &mut self,
        statement: u128,
        from: NodeId,
        batch: SqlBatch,
    ) -> Result<Vec<(NodeId, SqlFrame)>> {
        let Some((_, partition, frame)) = batch_from_wire(batch) else { return Ok(Vec::new()) };
        let Some(index) = self.exchanges.iter().position(|&exchange| exchange == frame.exchange)
        else {
            return Ok(Vec::new());
        };
        let sender = frame.sender;
        self.nodes.insert(sender, from);
        let seen = *self.attempts.entry(sender).or_insert(frame.attempt);
        if frame.attempt > seen {
            // The sender runs again: what its older attempts left half done goes.
            for old in seen..frame.attempt {
                self.receivers[index].end_attempt(sender, old);
            }
            self.attempts.insert(sender, frame.attempt);
        }
        self.receivers[index].receive(frame)?;
        let credits = self.receivers[index].credits();
        Ok(credits
            .into_iter()
            .filter_map(|credit| {
                let node = *self.nodes.get(&credit.sender)?;
                Some((node, credit_to_wire(statement, partition, credit)))
            })
            .collect())
    }
}

/// The batches one input of a partition received.
struct Received {
    arrivals: Rc<RefCell<Arrivals>>,
    index: usize,
    schema: SchemaRef,
}

impl std::fmt::Debug for Received {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Received").field("index", &self.index).finish_non_exhaustive()
    }
}

impl Operator for Received {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        let mut arrivals = self.arrivals.borrow_mut();
        let Some(receiver) = arrivals.receivers.get_mut(self.index) else {
            return Step::Failed(teseladb_sqlexec::error::internal("an input of no receiver"));
        };
        if let Some(batch) = receiver.take_batch() {
            budget.charge_units(1);
            return Step::Output(batch);
        }
        if receiver.is_finished() {
            return Step::Done;
        }
        arrivals.starved = true;
        Step::Yield
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "Receive"
    }
}

/// A partition of a keyed stage while it runs.
struct Partition<'a> {
    me: NodeId,
    frame: &'a SqlFragment,
    arrivals: Rc<RefCell<Arrivals>>,
    sender: ExchangeSender,
    /// Where its output goes, by partition: the coordinator's node, or the node of each partition of the next stage.
    to: Vec<NodeId>,
}

impl Partition<'_> {
    /// Takes `frame` from `from`: `false` when it ends the partition.
    fn on_frame(&mut self, from: NodeId, frame: SqlFrame) -> Result<bool> {
        let (statement, fragment) = (self.frame.statement, self.frame.fragment);
        match frame {
            SqlFrame::Batch(batch) if matches!(batch.body, SqlBatchBody::Rows(_)) => {
                let credits = self.arrivals.borrow_mut().take(statement, from, batch)?;
                for (node, credit) in credits {
                    sql_exchange::send(self.me, node, credit);
                }
            }
            SqlFrame::Credit { exchange, sender, partition, attempt, bytes, .. }
                if exchange == self.frame.exchange
                    && sender == fragment
                    && attempt == self.frame.attempt =>
            {
                self.sender.grant(partition as usize, u64::from(bytes));
            }
            SqlFrame::End { fragment: None, .. } => return Ok(false),
            SqlFrame::End { fragment: Some(ended), .. } if ended == fragment => return Ok(false),
            _ => {}
        }
        Ok(true)
    }

    /// Sends every frame its credit allows.
    fn flush(&mut self) {
        while let Some((partition, out)) = self.sender.next_frame() {
            let Some(&to) = self.to.get(partition) else { continue };
            let wire = batch_to_wire(self.frame.statement, partition as u32, &out);
            sql_exchange::send(self.me, to, wire);
        }
    }
}

/// Runs the partition `frame` of a keyed stage that `coordinator` opened, to its end, or until this node loses its
/// link to the coordinator, which had been lost `seen` times when the frame came. Its operators spill to the node's
/// temporary store through this shard's disk executor (FR-035; none: to memory), with the node's parameters and
/// limits of memory as `node` has them (FR-034, FR-038).
pub fn run(
    me: NodeId,
    (coordinator, seen): (NodeId, u64),
    frame: SqlFragment,
    node: &FragmentNode,
) {
    let (statement, fragment) = (frame.statement, frame.fragment);
    STAGES.fetch_add(1, Ordering::Relaxed);
    if let Some(core) = wait::this_shard().filter(|&core| core < 64) {
        STAGE_CORES.fetch_or(1 << core, Ordering::Relaxed);
    }
    let Ok(mut inbox) = Inbox::open() else { return };
    let spec = match StageSpec::decode(&frame.spec) {
        Ok(spec) => spec,
        Err(error) => {
            sql_exchange::send(me, coordinator, end_frame(statement, fragment, &error));
            return;
        }
    };
    inbox.listen(Endpoint::Fragment { statement, fragment });
    inbox.listen(Endpoint::Sender { statement, exchange: frame.exchange, sender: fragment });
    for input in &spec.inputs {
        inbox.listen(Endpoint::Receiver {
            statement,
            exchange: input.exchange,
            partition: spec.partition,
        });
    }
    // A statement that ended while the partition was being opened reached none of its endpoints.
    if sql_exchange::has_ended(statement) {
        return;
    }
    let _running = crate::sql_host::Running::start();
    let mut store = match FragmentStore::on_shard(node.temp()) {
        Ok(store) => store,
        Err(message) => {
            let error = SqlError::Internal(message);
            sql_exchange::send(me, coordinator, end_frame(statement, fragment, &error));
            return;
        }
    };
    let mut peers = crate::sql::peers::Watch::default();
    peers.watch_from(coordinator, seen);
    // Only under `EXPLAIN ANALYZE` the partition counts its operator (FR-039).
    let mut counters = spec.statement().analyze.then(RemoteCounters::default);
    let answer = drive(
        (me, coordinator, &peers),
        (&frame, &spec, &inbox),
        (&mut store, node),
        &mut counters,
    );
    // The partition's files go however it ends.
    store.clear();
    match answer {
        Ok(true) => {
            // What its operator did and the peak of its memory; none for any other statement.
            let done = SqlFrame::End {
                statement,
                fragment: Some(fragment),
                reason: SqlEndReason::Done,
                counters: counters.as_ref().map_or_else(Bytes::default, counters_bytes),
            };
            sql_exchange::send(me, coordinator, done);
        }
        Ok(false) => {}
        Err(error) => {
            sql_exchange::send(me, coordinator, end_frame(statement, fragment, &error));
        }
    }
}

/// The environment of the statement the stage belongs to, its functions and their configuration.
/// The environment has this node's account in the shard's share and its operator limit (`node`, FR-034).
fn statement_env(
    spec: &StageSpec,
    node: &FragmentNode,
) -> Result<(StatementEnv, teseladb_sqlexec::fragment_expr::NodeFunctions, Rc<ConfigOptions>)> {
    let statement = spec.statement();
    let instant = DateTime::from_timestamp_micros(statement.now_micros)
        .unwrap_or_else(|| DateTime::from_timestamp_nanos(0));
    let functions = FunctionEnv::new(instant, statement.seed, statement.zone.clone());
    let known = node_functions().with_functions(functions.seeded_functions());
    let mut config = ConfigOptions::default();
    functions.configure(&mut config)?;
    spec.check_functions(|name| known.knows(name))?;
    let rows = usize::try_from(spec.batch_rows).unwrap_or(1);
    let env = node.env(functions, rows);
    Ok((env, known, Rc::new(config)))
}

/// Where the hash join of the partition `frame` sends the bounds of its part of the build side once it is whole (025
/// FR-052): to `coordinator`, as `SqlFilter` frames for [`crate::sql_filters::TO_COORDINATOR`] that name the
/// partition, which the coordinator joins with those of the other partitions before the probe side's fragments get
/// them. A bound no literal can carry is not sent; the coordinator then sends nothing on that column.
fn bounds_to_coordinator(me: NodeId, coordinator: NodeId, frame: &SqlFragment) -> BoundsSink {
    let (statement, part) = (frame.statement, frame.fragment);
    BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        use crate::sql_filter_trace::{Step, note};
        note(Step::BoundsProduced, 1);
        for key in bounds {
            // Nothing travels for this column: the widest filter, which keeps every row.
            let filter = crate::sql_filters::DynamicFilter::of_bounds(key).unwrap_or_else(|| {
                note(Step::BoundsUntravelled, 1);
                crate::sql_filters::DynamicFilter {
                    column: key.column.clone(),
                    low: None,
                    high: None,
                    values: None,
                }
            });
            let Ok(bytes) = filter.encode_from(part) else { continue };
            let frame = SqlFrame::Filter {
                statement,
                fragment: crate::sql_filters::TO_COORDINATOR,
                column: key.column.clone(),
                filter: bytes,
            };
            sql_exchange::send(me, coordinator, frame);
            note(Step::PartitionBoundsSent, 1);
        }
    }))
}

/// Drives the partition to its end: `true` when it gave everything, `false` when `SqlEnd` ended it or the link to its
/// coordinator was lost. What its operator did (its receivers' steps with it) and the peak of its memory go to
/// `counters` when it has some (`EXPLAIN ANALYZE`); with `None` nothing is counted.
fn drive(
    (me, coordinator, peers): (NodeId, NodeId, &crate::sql::peers::Watch),
    (frame, spec, inbox): (&SqlFragment, &StageSpec, &Inbox),
    (store, node): (&mut FragmentStore, &FragmentNode),
    counters: &mut Option<RemoteCounters>,
) -> Result<bool> {
    let (env, functions, config) = statement_env(spec, node)?;
    let schemas = spec
        .inputs
        .iter()
        .map(|input| input_schema(input, &functions, &config))
        .collect::<Result<Vec<_>>>()?;
    let receivers = spec
        .inputs
        .iter()
        .zip(&schemas)
        .map(|(input, schema)| {
            Ok(ExchangeReceiver::try_new(
                input.exchange,
                input.senders,
                spec.credit,
                Rc::clone(schema),
            )?
            .with_first_sender(input.first_sender))
        })
        .collect::<Result<Vec<_>>>()?;
    let arrivals = Rc::new(RefCell::new(Arrivals {
        exchanges: spec.inputs.iter().map(|input| input.exchange).collect(),
        receivers,
        nodes: BTreeMap::new(),
        attempts: BTreeMap::new(),
        starved: false,
    }));
    let inputs: Vec<Node> = schemas
        .iter()
        .enumerate()
        .map(|(index, schema)| {
            Node::leaf(Box::new(Received {
                arrivals: Rc::clone(&arrivals),
                index,
                schema: Rc::clone(schema),
            }))
        })
        .collect();
    let sink = bounds_to_coordinator(me, coordinator, frame);
    let (root, schema) = stage_operators_with(spec, inputs, &functions, &config, Some(sink))?;
    // Under `EXPLAIN ANALYZE`, the partition's one operator, the keyed stage's, as `EXPLAIN` shows it (FR-039).
    let stats = counters.as_ref().map(|_| Rc::new(PlanStats::default()));
    let mut root = match &stats {
        Some(stats) => root.counted(stats, 0),
        None => root,
    };
    // To the coordinator (one output), or to the partitions of the next stage as its spec says: by the hash of the keys
    // that stage needs, to the partition of its own place, or to every partition (FR-043, FR-046).
    let to: Vec<NodeId> = if frame.outputs.is_empty() {
        vec![coordinator]
    } else {
        frame.outputs.iter().map(|destination| destination.node).collect()
    };
    let partitioning = match spec.out.kind {
        OutKind::Gather => Partitioning::Gather,
        _ => partitioning_of(&spec.out, &schema)?,
    };
    let mut sender = ExchangeSender::try_new(
        frame.exchange,
        frame.fragment,
        frame.attempt,
        partitioning,
        to.len(),
        schema,
        statement_seed(frame.statement),
    )?;
    sender.set_max_frame_bytes(MAX_FRAME_ROWS_BYTES);
    let mut partition = Partition { me, frame, arrivals: Rc::clone(&arrivals), sender, to };
    // The budget of the steps as `setParameter` left it on this node (FR-028, FR-084).
    let units = node.units();
    let mut stepper = Stepper::new();
    let mut chunk: u32 = 0;
    let mut finished = false;
    let mut credit_waiting = false;
    // Its last batch given, it ends once this passes (the test seam [`hold_feeding_partitions`]).
    let mut ending: Option<Instant> = None;
    loop {
        while let Some((from, heard)) = inbox.try_recv() {
            if !partition.on_frame(from, heard)? {
                return Ok(false);
            }
        }
        if let Some(at) = ending
            && Instant::now() >= at
        {
            ending = None;
            partition.sender.finish();
            finished = true;
        }
        // Rows or credits for the partition were dropped: it cannot give its rows whole.
        if inbox.overflowed() {
            return Err(sql_exchange::mailbox_overflow());
        }
        partition.flush();
        if finished && partition.sender.waiting_frames() == 0 {
            if let (Some(counters), Some(stats)) = (counters.as_mut(), &stats) {
                counters.add(&stats.all());
                counters.held(env.memory.peak() as u64);
            }
            return Ok(true);
        }
        if crate::clock::wall_ms() >= frame.deadline_ms {
            return Err(max_time_expired("the statement's deadline passed in a keyed stage"));
        }
        // Its coordinator lost: nobody takes what it gives, and nobody ends it (025 FR-025).
        if teseladb_sqlexec::remote_end::ends_without_coordinator(peers.is_alive(coordinator)) {
            return Ok(false);
        }
        // A wait of the sender for credit counts once, when it starts (FR-086).
        let no_credit = !finished && !partition.sender.wants_chunks();
        if no_credit && !credit_waiting {
            crate::sql::metrics::credit_wait();
        }
        credit_waiting = no_credit;
        let mut parked = finished || no_credit || ending.is_some();
        if !parked {
            let mut budget = Budget::new(units);
            // The step and what it spills count in the node's metrics as a statement's own steps do (FR-086).
            let operator = stepper.operator(&root);
            let start = Instant::now();
            let advanced = stepper.advance(&mut root, &env, &mut budget, &mut |request| {
                if let IoRequest::SpillWrite { chunk, .. } = &request {
                    crate::sql::metrics::spilled(operator, chunk.len() as u64);
                }
                store.execute(request)
            })?;
            if stats.is_some() {
                stepper.charge(&root, micros_since(start));
            }
            crate::sql::metrics::step(operator, start.elapsed(), node.budget());
            match advanced {
                Advance::Batch(batch) => {
                    partition.sender.push(chunk, &batch)?;
                    partition.sender.end_chunk(chunk);
                    chunk = chunk.wrapping_add(1);
                }
                Advance::Done => match held_until(&spec.out) {
                    Some(at) => ending = Some(at),
                    None => {
                        partition.sender.finish();
                        finished = true;
                    }
                },
                Advance::Stepped(_) => {}
            }
            parked = std::mem::replace(&mut arrivals.borrow_mut().starved, false);
        }
        if parked {
            if let Some((from, heard)) = inbox.recv_until(Instant::now() + WAIT)
                && !partition.on_frame(from, heard)?
            {
                return Ok(false);
            }
        } else {
            wait::yield_if_asked();
        }
    }
}
