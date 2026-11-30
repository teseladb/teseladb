//! The `sql-exchange` workload (025 FR-044, FR-046, FR-052, FR-088, SC-013, T115): statements spread over the
//! ranges of a collection, their leaf fragments and keyed stages sending their batches through the exchange
//! (`teseladb_sqlexec::exchange`'s senders and receivers, with their credit and attempts) over the simulator's
//! network, with its losses and partitions, and with nodes that die in the middle of an attempt.
//!
//! Every frame and every credit travels with the network's latency, and the senders of an exchange run at the same
//! time. A line (one attempt of one sender to one partition, and its credit back) keeps its order, as the one
//! connection it runs on does; frames of different lines overtake each other. An attempt dies when one of its frames
//! or credits is lost (the connection breaks) or when its node dies at a drawn frame. What it sent before is still on
//! the wire and arrives later, also after its next attempt started. The coordinator notices the death after a drawn
//! delay and runs the fragment again on the next node, and the receivers learn it as the node does:
//!
//! - a gather to the coordinator (`sql_dist`): the coordinator's receiver ends the old attempts and grants the new
//!   one (`ExchangeReceiver::next_attempt`), and that grant travels to the new attempt's node;
//! - the partitions of a keyed stage (`sql_stage`): the coordinator grants each partition's first credit with the
//!   fragment, and each partition ends the older attempts of a sender when the first frame of a newer one reaches it.
//!
//! The statement must give the rows one core gives (`sql_equivalence`), or end with a retryable error after its
//! attempts; a receiver that refuses a frame, a grant for another attempt than the coordinator runs, or an exchange
//! that stalls, is a violation. The network's duplicates are not carried: a connection does not deliver a frame
//! twice, and a copy over a new connection is a frame of an attempt that ended, which the late frames already cover.
//!
//! It catches the variants of the exchange: a sender that loses a batch (`sql_exchange_loses_batch`: the receiver
//! sees a frame out of order), a receiver that ignores the credit it owes (`sql_receiver_ignores_credit`: the
//! senders stall) and a chunk applied twice after a retry (`sql_chunk_applied_twice`: rows twice).

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_raftlog::Completions;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::exchange::{
    BatchFrame, CreditFrame, ExchangeReceiver, ExchangeSender, Partitioning,
};
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, read_schema};
use teseladb_sqlexec::keyed::{KeyedCut, stage_operators};
use teseladb_sqlexec::leaf::{LeafCut, LeafFactory, instantiate_spread};
use teseladb_sqlexec::memory::{MemoryCatalogue, Scans};
use teseladb_sqlexec::operator::{Operator, StatementEnv};
use teseladb_sqlexec::physical_planner::{ScanFactory, ScanSpec};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result as SqlResult, SqlError};
use teseladb_types::Nanos;

use crate::checkers::Violation;
use crate::checkers::sql_equivalence::{CHECKER, compare, sql_rows};
use crate::workloads::Workload;
use crate::workloads::sql::{batch, documents, ranges, schema, statement};
use crate::world::{Event, World};

/// Clients drawing statements.
const CLIENTS: u32 = 3;
/// Attempts of a sender before its statement ends with a retryable error (`sql_fragments::MAX_ATTEMPTS`).
const MAX_ATTEMPTS: u8 = 3;
/// The credit of every receiver, small so that senders wait for it.
const CREDIT: u64 = 512;
/// The chance that the node of an attempt dies while it sends.
const DEATH: f64 = 0.25;
/// The most the coordinator takes to notice that an attempt died, in microseconds: about the network's usual
/// latency, so that the late frames of the dead attempt land before and after its next attempt starts.
const NOTICE_MICROS: u64 = 1_000;
/// The seed of the statement's hash partitions.
const SEED: u64 = 0x5157_0115;
/// The instant of the statements, in microseconds since 1970.
const EPOCH_MICROS: i64 = 1_700_000_000_000_000;

/// How an exchange ended when it did not give its rows.
#[derive(Debug, Clone)]
enum Outcome {
    /// A sender used its attempts: the statement ends with a retryable error, which is right under faults.
    Retryable,
    /// The exchange broke: a receiver refused a frame, or it stalled.
    Broken(String),
}

/// The `sql-exchange` workload.
#[derive(Debug, Default)]
pub struct SqlExchange {
    /// The nodes of the simulated cluster, which the fragments and the partitions run on.
    nodes: u32,
    /// Statements whose rows were checked.
    checked: u64,
    /// Statements that ended retryably.
    retried_out: u64,
    /// What the exchanges went through, over every statement.
    seen: Seen,
    /// The first violation.
    failed: Option<Violation>,
}

impl SqlExchange {
    /// A new workload (it runs no cluster: the exchange runs over the simulated network between drawn nodes).
    pub fn boxed(nodes: u32, _cores: u16) -> Box<dyn Workload> {
        Box::new(SqlExchange { nodes: nodes.max(1), ..SqlExchange::default() })
    }

    fn fail(&mut self, detail: String) {
        if self.failed.is_none() {
            self.failed = Some(Violation::safety(CHECKER, detail));
        }
    }

    fn next_turn(w: &mut World, client: u32) {
        let at = w.now() + Nanos::from_millis(w.rng.range(20, 80));
        w.schedule(at, Event::Client { client });
    }

    /// One turn: a statement spread over the network against the same statement on one core.
    fn turn(&mut self, w: &mut World) {
        let nodes = self.nodes.max(1);
        let docs = documents(w);
        let cuts = ranges(w, docs.len());
        let pair = statement(w);
        let partitions = w.rng.range(2, 5) as u32;
        let chunk_rows = w.rng.range(1, 4) as usize;
        let now = EPOCH_MICROS + (w.now().as_nanos() / 1_000) as i64;
        let mut parts = Vec::new();
        let mut infos = Vec::new();
        let mut from = 0;
        for (index, &to) in cuts.iter().enumerate() {
            let rows = &docs[from..to.max(from)];
            match batch(rows) {
                Ok(part) => parts.push(part),
                Err(error) => return self.fail(error),
            }
            infos.push(RangeInfo { id: index as u64 + 1, node: index as u32 % nodes, rows: 0 });
            from = to.max(from);
        }
        let catalogue = MemoryCatalogue::new().with_table("c", schema(), parts.clone(), infos);
        let env = StatementEnv::new(now, 7, MemoryAccount::new(1 << 30));
        let want = match catalogue.run_in(&pair.sql, None, &env) {
            Ok((batches, _)) => sql_rows(&batches),
            Err(error) => Err(format!("{}: {error}", pair.sql)),
        };
        let want = match want {
            Ok(want) => want,
            Err(error) => return self.fail(error),
        };
        let plan = match catalogue.physical(&pair.sql) {
            Ok(plan) => plan,
            Err(error) => return self.fail(format!("{}: {error}", pair.sql)),
        };
        let mut spread = Spread {
            w,
            catalogue: &catalogue,
            ranges: parts,
            partitions: (0..partitions).map(|p| (p % nodes, p)).collect(),
            nodes,
            chunk_rows,
            now,
            next_exchange: 0,
            next_sender: 0,
            outcome: None,
            seen: Seen::default(),
        };
        let got = instantiate_spread(&plan, &mut spread, 1024)
            .and_then(|mut root| Driver::with_units(&env, 97).run(&mut root));
        self.seen.add(&spread.seen);
        match (spread.outcome.take(), got) {
            (Some(Outcome::Retryable), _) => self.retried_out += 1,
            (Some(Outcome::Broken(detail)), _) => self.fail(format!("{}: {detail}", pair.sql)),
            (None, Err(error)) => self.fail(format!("{}: {error}", pair.sql)),
            (None, Ok(batches)) => {
                self.checked += 1;
                match sql_rows(&batches) {
                    Ok(got) => {
                        if let Err(detail) = compare(&pair.sql, &got, &want) {
                            self.fail(detail);
                        }
                    }
                    Err(error) => self.fail(error),
                }
            }
        }
    }
}

/// The statement's leaves and keyed stages, their batches carried by the exchange over the simulated network.
struct Spread<'a> {
    w: &'a mut World,
    catalogue: &'a MemoryCatalogue,
    /// The documents of each range, with every column of the collection.
    ranges: Vec<RecordBatch>,
    partitions: Vec<(u32, u32)>,
    /// The rows of each chunk a sender sends.
    chunk_rows: usize,
    now: i64,
    next_exchange: u32,
    next_sender: u32,
    outcome: Option<Outcome>,
    nodes: u32,
    /// What this statement's exchanges went through.
    seen: Seen,
}

/// What the exchanges went through: the faults the workload must reach for its check to mean something.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Seen {
    /// Attempts run again after one died.
    retries: u64,
    /// Frames that reached their partition after their sender's next attempt started.
    late_frames: u64,
    /// Frames that reached their partition before a frame sent earlier on another line.
    overtaken: u64,
}

impl Seen {
    fn add(&mut self, other: &Seen) {
        self.retries += other.retries;
        self.late_frames += other.late_frames;
        self.overtaken += other.overtaken;
    }
}

/// What the exchange carries on the simulated network, and the coordinator's own timer.
#[derive(Debug)]
enum Wire {
    /// A batch frame of an attempt of a sender, to its partition, with the order it was sent in.
    Batch { partition: usize, frame: BatchFrame, sent: u64 },
    /// Credit of a partition, back to an attempt of a sender.
    Credit { partition: usize, credit: CreditFrame },
    /// The coordinator noticed that the attempt of the sender at `index` died and runs it again.
    Retry { index: usize },
}

/// How the receivers of an exchange learn that a sender runs again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retries {
    /// A gather to the coordinator: its receiver ends the old attempts and grants the new one.
    Coordinator,
    /// The partitions of a keyed stage: each ends the older attempts of a sender at the first frame of a newer one.
    Partitions,
}

/// One sender of an exchange and its running attempt.
struct Running {
    /// The sender's number in the statement.
    sender: u32,
    /// The attempt that runs, from 1 (0 before the first).
    attempt: u8,
    /// The node the attempt runs on.
    node: u32,
    /// The attempt's sender; `None` while the attempt is dead and once it sent everything.
    out: Option<ExchangeSender>,
    /// The next chunk the attempt takes.
    next_chunk: usize,
    /// The attempt took every chunk and marked its end.
    finished: bool,
    /// The frame before which the attempt's node dies, if it dies.
    dies_at: Option<u64>,
    /// The frames the attempt sent.
    sent: u64,
    /// The attempt sent every frame.
    done: bool,
}

/// One exchange while its frames travel: its receivers, what is on the wire and its senders' attempts.
struct Flow {
    exchange: u32,
    first: u32,
    keys: Option<Vec<usize>>,
    schema: SchemaRef,
    retries: Retries,
    receivers: Vec<ExchangeReceiver>,
    /// What travels, by arrival instant and then by the order it was put on the wire.
    wire: BTreeMap<(Nanos, u64), Wire>,
    /// Messages put on the wire so far.
    order: u64,
    /// The instant of the message being handled.
    clock: Nanos,
    /// The arrival of the last message of each line (sender, attempt, partition, whether it is credit): a line runs
    /// on one connection and keeps its order.
    lines: BTreeMap<(u32, u8, usize, bool), Nanos>,
    /// The newest attempt of each sender each partition saw (`Retries::Partitions`), by (partition, sender).
    newest: BTreeMap<(usize, u32), u8>,
    /// The order of the last batch frame that reached each partition.
    last_arrival: BTreeMap<usize, u64>,
    runs: Vec<Running>,
}

impl Flow {
    /// The index of `sender` among the exchange's senders.
    fn index(&self, sender: u32) -> Option<usize> {
        let index = sender.checked_sub(self.first)? as usize;
        (index < self.runs.len()).then_some(index)
    }

    /// Puts `wire` on the wire at `at`.
    fn put(&mut self, at: Nanos, wire: Wire) {
        self.order += 1;
        self.wire.insert((at, self.order), wire);
    }
}

/// `batch` with `schema`, as a receiver decodes it.
fn with_schema(batch: &RecordBatch, schema: &SchemaRef) -> SqlResult<RecordBatch> {
    let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
    Ok(RecordBatch::try_new_with_options(Rc::clone(schema), batch.columns().to_vec(), &options)?)
}

/// `batches` cut into chunks of at most `rows` rows each.
fn chunks(batches: &[RecordBatch], rows: usize) -> Vec<RecordBatch> {
    let mut out = Vec::new();
    for batch in batches {
        let mut offset = 0;
        while offset < batch.num_rows() {
            let len = rows.min(batch.num_rows() - offset);
            out.push(batch.slice(offset, len));
            offset += len;
        }
    }
    out
}

impl Spread<'_> {
    fn env(&self) -> StatementEnv {
        StatementEnv::new(self.now, 7, MemoryAccount::new(1 << 30))
    }

    /// What each fragment of `spec` gives over its range, in chunks with `schema`.
    fn leaf_outputs(
        &self,
        spec: &FragmentSpec,
        schema: &SchemaRef,
    ) -> SqlResult<Vec<Vec<RecordBatch>>> {
        let spec = FragmentSpec::decode(&spec.encode()?)?;
        let read = read_schema(&spec)?;
        let config = Rc::new(ConfigOptions::default());
        let mut out = Vec::with_capacity(self.ranges.len());
        for range in &self.ranges {
            let columns = read
                .fields()
                .iter()
                .map(|field| {
                    range.column_by_name(field.name()).cloned().ok_or_else(|| {
                        SqlError::Plan(format!(
                            "a fragment reads a column {} the table lacks",
                            field.name()
                        ))
                    })
                })
                .collect::<SqlResult<Vec<_>>>()?;
            let options = RecordBatchOptions::new().with_row_count(Some(range.num_rows()));
            let input = RecordBatch::try_new_with_options(Rc::clone(&read), columns, &options)?;
            let reader = Node::leaf(Box::new(BatchSource::new(Rc::clone(&read), vec![input])));
            let (mut root, _) = fragment_operators(&spec, reader, &node_functions(), &config)?;
            let given = Driver::with_units(&self.env(), 97).run(&mut root)?;
            let given = given
                .iter()
                .map(|batch| with_schema(batch, schema))
                .collect::<SqlResult<Vec<_>>>()?;
            out.push(chunks(&given, self.chunk_rows));
        }
        Ok(out)
    }

    /// The node partition `partition` runs on; partition 0 of a gather is the coordinator.
    fn partition_node(&self, partition: usize) -> u32 {
        self.partitions.get(partition).map_or(0, |&(node, _)| node)
    }

    /// The batches each of `partitions` partitions receives of `outputs` (one list of chunks per sender), sent by
    /// the hash of `keys` (or gathered without), batches of `schema`; with the number of the exchange and of its
    /// first sender. The senders run at the same time and every frame and credit travels the simulated network.
    fn exchange(
        &mut self,
        outputs: &[Vec<RecordBatch>],
        keys: Option<Vec<usize>>,
        partitions: usize,
        schema: &SchemaRef,
    ) -> Result<(Vec<Vec<RecordBatch>>, u32, u32), Outcome> {
        let exchange = self.next_exchange;
        self.next_exchange += 1;
        let first = self.next_sender;
        let senders = outputs.len() as u32;
        self.next_sender += senders;
        let broken = |error: SqlError| Outcome::Broken(error.to_string());
        let receivers = (0..partitions)
            .map(|_| {
                ExchangeReceiver::try_new(exchange, senders, CREDIT, Rc::clone(schema))
                    .map(|receiver| receiver.with_first_sender(first))
            })
            .collect::<SqlResult<Vec<_>>>()
            .map_err(broken)?;
        let retries = if keys.is_some() { Retries::Partitions } else { Retries::Coordinator };
        let runs = (0..senders)
            .map(|index| Running {
                sender: first + index,
                attempt: 0,
                node: index % self.nodes,
                out: None,
                next_chunk: 0,
                finished: false,
                dies_at: None,
                sent: 0,
                done: false,
            })
            .collect();
        let mut flow = Flow {
            exchange,
            first,
            keys,
            schema: Rc::clone(schema),
            retries,
            receivers,
            wire: BTreeMap::new(),
            order: 0,
            clock: self.w.now(),
            lines: BTreeMap::new(),
            newest: BTreeMap::new(),
            last_arrival: BTreeMap::new(),
            runs,
        };
        for (index, chunks) in outputs.iter().enumerate() {
            self.start(&mut flow, index, chunks.len())?;
        }
        loop {
            for (index, chunks) in outputs.iter().enumerate() {
                self.pump(&mut flow, index, chunks)?;
            }
            let Some(((at, _), wire)) = flow.wire.pop_first() else { break };
            flow.clock = at;
            match wire {
                Wire::Batch { partition, frame, sent } => {
                    self.deliver(&mut flow, partition, frame, sent)?;
                }
                Wire::Credit { partition, credit } => grant(&mut flow, partition, credit),
                Wire::Retry { index } => {
                    let chunks = outputs.get(index).map_or(0, Vec::len);
                    self.start(&mut flow, index, chunks)?;
                }
            }
        }
        // Nothing travels and nothing waits for the coordinator: a sender that did not send everything waits for
        // credit that never comes.
        if let Some(run) = flow.runs.iter().find(|run| !run.done) {
            return Err(Outcome::Broken(format!(
                "sender {} (attempt {}) of exchange {exchange} stalled without credit",
                run.sender, run.attempt
            )));
        }
        let mut out = Vec::with_capacity(partitions);
        for (partition, receiver) in flow.receivers.iter_mut().enumerate() {
            let batches: Vec<RecordBatch> = std::iter::from_fn(|| receiver.take_batch()).collect();
            if !receiver.is_finished() {
                return Err(Outcome::Broken(format!(
                    "partition {partition} of exchange {exchange} did not hear the end of every sender"
                )));
            }
            out.push(batches);
        }
        Ok((out, first, senders))
    }

    /// The coordinator runs the sender at `index` (its next attempt, on the next node after the first), which sends
    /// `chunks` chunks; a sender past its attempts ends the statement retryably.
    fn start(&mut self, flow: &mut Flow, index: usize, chunks: usize) -> Result<(), Outcome> {
        let broken = |error: SqlError| Outcome::Broken(error.to_string());
        let partitions = flow.receivers.len();
        let partitioning = match &flow.keys {
            Some(keys) => Partitioning::Hash { keys: keys.clone() },
            None => Partitioning::Gather,
        };
        let nodes = self.nodes;
        let run = &mut flow.runs[index];
        if run.attempt >= MAX_ATTEMPTS {
            return Err(Outcome::Retryable);
        }
        run.attempt += 1;
        if run.attempt > 1 {
            run.node = (run.node + 1) % nodes;
            self.seen.retries += 1;
        }
        let mut out = ExchangeSender::try_new(
            flow.exchange,
            run.sender,
            run.attempt,
            partitioning,
            partitions,
            Rc::clone(&flow.schema),
            SEED,
        )
        .map_err(broken)?;
        run.next_chunk = 0;
        run.finished = false;
        run.sent = 0;
        run.done = false;
        run.dies_at = self.w.rng.chance(DEATH).then(|| self.w.rng.range(0, 2 * chunks as u64 + 2));
        let (sender, attempt, node) = (run.sender, run.attempt, run.node);
        if attempt == 1 || flow.retries == Retries::Partitions {
            // The first credit of every partition travels with the fragment.
            for partition in 0..partitions {
                out.grant(partition, CREDIT);
            }
            flow.runs[index].out = Some(out);
            return Ok(());
        }
        flow.runs[index].out = Some(out);
        // The coordinator's receiver ends the old attempts and grants the new one, as `sql_dist::carry` does.
        for partition in 0..partitions {
            let grant = flow.receivers[partition].next_attempt(sender);
            if grant.attempt != attempt {
                return Err(Outcome::Broken(format!(
                    "the coordinator runs attempt {attempt} of sender {sender} of exchange {} and its receiver \
                     granted attempt {}",
                    flow.exchange, grant.attempt
                )));
            }
            let from = self.partition_node(partition);
            let line = (sender, attempt, partition, true);
            if !self.carry(flow, from, node, line, Wire::Credit { partition, credit: grant }) {
                self.die(flow, index);
                return Ok(());
            }
        }
        Ok(())
    }

    /// Sends what the credit of the attempt of the sender at `index` lets it send, taking its chunks as it wants
    /// them; the attempt dies at its drawn frame or at the first frame the network loses.
    fn pump(
        &mut self,
        flow: &mut Flow,
        index: usize,
        chunks: &[RecordBatch],
    ) -> Result<(), Outcome> {
        let broken = |error: SqlError| Outcome::Broken(error.to_string());
        loop {
            let run = &mut flow.runs[index];
            if run.done {
                return Ok(());
            }
            // A dead attempt waits for the coordinator to run the next.
            let Some(out) = run.out.as_mut() else { return Ok(()) };
            while !run.finished && out.wants_chunks() {
                match chunks.get(run.next_chunk) {
                    Some(chunk) => {
                        let number = run.next_chunk as u32;
                        out.push(number, chunk).map_err(broken)?;
                        out.end_chunk(number);
                        run.next_chunk += 1;
                    }
                    None => {
                        out.finish();
                        run.finished = true;
                    }
                }
            }
            let Some((partition, frame)) = out.next_frame() else {
                if run.finished && out.waiting_frames() == 0 {
                    run.done = true;
                    run.out = None;
                }
                return Ok(());
            };
            if run.dies_at == Some(run.sent) {
                // Its node dies: what it sent is on the wire, this frame and the rest never leave.
                self.die(flow, index);
                return Ok(());
            }
            run.sent += 1;
            let (sender, attempt, from) = (run.sender, run.attempt, run.node);
            let sent = flow.order + 1;
            let to = self.partition_node(partition);
            let line = (sender, attempt, partition, false);
            if !self.carry(flow, from, to, line, Wire::Batch { partition, frame, sent }) {
                // Lost on the way: the connection breaks and the attempt with it.
                self.die(flow, index);
                return Ok(());
            }
        }
    }

    /// Puts `wire` on the line `line` from node `from` to node `to`: `false` if the network loses it. Between the
    /// cores of one node nothing is lost and nothing waits.
    fn carry(
        &mut self,
        flow: &mut Flow,
        from: u32,
        to: u32,
        line: (u32, u8, usize, bool),
        wire: Wire,
    ) -> bool {
        let at = if from == to {
            flow.clock
        } else {
            let World { net, rng, .. } = &mut *self.w;
            match net.send(from, to, 0, flow.clock, rng) {
                Some(flight) => flight.at,
                None => return false,
            }
        };
        // One line is one connection: what it carries arrives in the order it was sent.
        let last = flow.lines.entry(line).or_insert(Nanos::ZERO);
        let at = at.max(*last);
        *last = at;
        flow.put(at, wire);
        true
    }

    /// The attempt of the sender at `index` died: the coordinator notices it after a drawn delay and runs it again.
    fn die(&mut self, flow: &mut Flow, index: usize) {
        flow.runs[index].out = None;
        let notice = Nanos::from_micros(self.w.rng.range(0, NOTICE_MICROS));
        let at = flow.clock + notice;
        flow.put(at, Wire::Retry { index });
    }

    /// A batch frame reaches its partition, which gives back the credit it owes to the attempts that run.
    fn deliver(
        &mut self,
        flow: &mut Flow,
        partition: usize,
        frame: BatchFrame,
        sent: u64,
    ) -> Result<(), Outcome> {
        let sender = frame.sender;
        if let Some(index) = flow.index(sender)
            && frame.attempt < flow.runs[index].attempt
        {
            self.seen.late_frames += 1;
        }
        let last = flow.last_arrival.entry(partition).or_insert(0);
        if sent < *last {
            self.seen.overtaken += 1;
        }
        *last = (*last).max(sent);
        if flow.retries == Retries::Partitions {
            // As `sql_stage` does: the first frame of a newer attempt ends the older ones at this partition.
            let newest = *flow.newest.entry((partition, sender)).or_insert(frame.attempt);
            if frame.attempt > newest {
                for old in newest..frame.attempt {
                    flow.receivers[partition].end_attempt(sender, old);
                }
                flow.newest.insert((partition, sender), frame.attempt);
            }
        }
        let receiver = &mut flow.receivers[partition];
        receiver.receive(frame).map_err(|error| Outcome::Broken(error.to_string()))?;
        let credits = receiver.credits();
        let from = self.partition_node(partition);
        for credit in credits {
            let Some(index) = flow.index(credit.sender) else { continue };
            let run = &flow.runs[index];
            // Credit for an attempt that was replaced finds no one to take it.
            if credit.attempt != run.attempt {
                continue;
            }
            let (to, waits) = (run.node, run.out.is_some());
            let line = (credit.sender, credit.attempt, partition, true);
            if !self.carry(flow, from, to, line, Wire::Credit { partition, credit }) && waits {
                // The connection back breaks: the attempt it was for dies with it.
                self.die(flow, index);
            }
        }
        Ok(())
    }

    fn fail_with<T>(&mut self, outcome: Outcome) -> SqlResult<T> {
        let detail = format!("{outcome:?}");
        self.outcome.get_or_insert(outcome);
        Err(SqlError::Execution(detail))
    }
}

/// Credit reaches the attempt it is for, if that attempt still runs.
fn grant(flow: &mut Flow, partition: usize, credit: CreditFrame) {
    let Some(index) = flow.index(credit.sender) else { return };
    let run = &mut flow.runs[index];
    if run.attempt == credit.attempt
        && let Some(out) = run.out.as_mut()
    {
        out.grant(partition, u64::from(credit.bytes));
    }
}

impl ScanFactory for Spread<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> SqlResult<Box<dyn Operator>> {
        Scans(self.catalogue).scan(spec)
    }
}

impl LeafFactory for Spread<'_> {
    fn place(&self, _scan: &ScanSpec) -> Option<(String, i64)> {
        Some(("sim.c".to_owned(), 0))
    }

    fn gather(&mut self, cut: &LeafCut) -> SqlResult<Box<dyn Operator>> {
        let outputs = self.leaf_outputs(&cut.spec, &cut.schema)?;
        match self.exchange(&outputs, None, 1, &cut.schema) {
            Ok((mut parts, _, _)) => {
                Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), parts.remove(0))))
            }
            Err(outcome) => self.fail_with(outcome),
        }
    }

    fn partitions(&self, _scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        self.partitions.clone()
    }

    fn gather_keyed(&mut self, cut: &KeyedCut) -> SqlResult<Box<dyn Operator>> {
        let partitions = cut.partitions.len();
        let mut stage = cut.stage.clone();
        let mut received: Vec<Vec<Vec<RecordBatch>>> = Vec::new();
        for (index, leaf) in cut.inputs.iter().enumerate() {
            let outputs = self.leaf_outputs(&leaf.spec, &leaf.schema)?;
            let keys = leaf
                .spec
                .out
                .keys
                .iter()
                .map(|key| match key {
                    ExprSpec::Column(name) => Ok(leaf.schema.index_of(name)?),
                    _ => Err(SqlError::Plan("a key that is not a column".into())),
                })
                .collect::<SqlResult<Vec<_>>>()?;
            let (parts, first, senders) =
                match self.exchange(&outputs, Some(keys), partitions, &leaf.schema) {
                    Ok(done) => done,
                    Err(outcome) => return self.fail_with(outcome),
                };
            if let Some(input) = stage.inputs.get_mut(index) {
                input.exchange = self.next_exchange - 1;
                input.first_sender = first;
                input.senders = senders;
            }
            received.push(parts);
        }
        let config = Rc::new(ConfigOptions::default());
        let mut given = Vec::with_capacity(partitions);
        for partition in 0..partitions {
            stage.partition = partition as u32;
            let inputs = cut
                .inputs
                .iter()
                .zip(&mut received)
                .map(|(leaf, parts)| {
                    let batches = std::mem::take(&mut parts[partition]);
                    Node::leaf(Box::new(BatchSource::new(Rc::clone(&leaf.schema), batches)))
                })
                .collect();
            let (mut root, _) = stage_operators(&stage, inputs, &node_functions(), &config)?;
            let out = Driver::with_units(&self.env(), 97).run(&mut root)?;
            let out = out
                .iter()
                .map(|batch| with_schema(batch, &cut.schema))
                .collect::<SqlResult<Vec<_>>>()?;
            given.push(chunks(&out, self.chunk_rows));
        }
        match self.exchange(&given, None, 1, &cut.schema) {
            Ok((mut parts, _, _)) => {
                Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), parts.remove(0))))
            }
            Err(outcome) => self.fail_with(outcome),
        }
    }
}

impl Workload for SqlExchange {
    fn name(&self) -> &'static str {
        "sql-exchange"
    }

    fn cluster(&self) -> bool {
        false
    }

    fn start(&mut self, w: &mut World) {
        for client in 0..CLIENTS {
            Self::next_turn(w, client);
        }
    }

    fn on_client(&mut self, w: &mut World, client: u32) {
        if self.failed.is_none() {
            self.turn(w);
        }
        Self::next_turn(w, client);
    }

    fn on_completions(&mut self, _w: &mut World, _node: u32, _core: u16, _c: Completions) {}

    fn on_crash(&mut self, _w: &mut World, _node: u32) {}

    fn on_restart(&mut self, _w: &mut World, _node: u32) -> Result<(), Violation> {
        self.failed.clone().map_or(Ok(()), Err)
    }

    fn on_heal(&mut self, _w: &mut World) {}

    fn finish(&mut self, _w: &mut World) -> Result<(), Violation> {
        if let Some(v) = self.failed.clone() {
            return Err(v);
        }
        if self.checked == 0 {
            return Err(Violation::liveness(
                CHECKER,
                format!("no statement was checked ({} ended retryably)", self.retried_out),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// A workload over three nodes of a world whose network loses one message in fifty.
    fn lossy(seed: u64) -> (World, SqlExchange) {
        let mut w = World::new(seed, 3, 1, false);
        w.net.params.loss = 0.02;
        (w, SqlExchange { nodes: 3, ..SqlExchange::default() })
    }

    #[test]
    fn spread_statements_give_the_rows_of_one_core_through_late_frames_losses_and_dead_attempts() {
        let (mut w, mut spread) = lossy(7);
        for _ in 0..300 {
            spread.turn(&mut w);
        }
        assert_eq!(spread.failed, None);
        assert!(spread.checked > 100, "checked {}", spread.checked);
        // The faults the check is for were reached: attempts ran again, frames of replaced attempts arrived after
        // their next attempt started, and frames of one line overtook those of another.
        assert!(spread.seen.retries > 10, "{:?}", spread.seen);
        assert!(spread.seen.late_frames > 0, "{:?}", spread.seen);
        assert!(spread.seen.overtaken > 0, "{:?}", spread.seen);
        assert_eq!(spread.finish(&mut w), Ok(()));
    }

    #[test]
    fn a_network_that_loses_nothing_checks_or_retries_every_statement() {
        let mut w = World::new(5, 3, 1, false);
        w.net.params.loss = 0.0;
        let mut spread = SqlExchange { nodes: 3, ..SqlExchange::default() };
        for _ in 0..100 {
            spread.turn(&mut w);
        }
        assert_eq!(spread.failed, None);
        // Every statement is checked or ends retryably (its nodes died three times in a row); none breaks.
        assert_eq!(spread.checked + spread.retried_out, 100);
        assert!(spread.checked > spread.retried_out, "{} {}", spread.checked, spread.retried_out);
    }

    #[test]
    fn the_coordinators_receiver_numbers_a_new_attempt_as_the_coordinator_does() {
        let schema = schema();
        let mut receiver =
            ExchangeReceiver::try_new(0, 1, CREDIT, Rc::clone(&schema)).expect("a receiver");
        // Attempt 1 died before any frame arrived, and so did attempt 2: the grants still follow the coordinator.
        assert_eq!(receiver.next_attempt(0).attempt, 2);
        assert_eq!(receiver.next_attempt(0).attempt, 3);
    }
}
