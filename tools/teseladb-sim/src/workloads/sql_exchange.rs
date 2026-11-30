//! The `sql-exchange` workload (025 FR-044, FR-046, FR-052, FR-088, SC-013, T115): statements spread over the
//! ranges of a collection, their leaf fragments and keyed stages sending their batches through the exchange
//! (`teseladb_sqlexec::exchange`'s senders and receivers, with their credit and attempts) over the simulator's
//! network, with its losses and partitions, and with nodes that die in the middle of an attempt. A fragment whose
//! attempt dies (a frame lost, a connection cut, its node down) runs again as the coordinator runs it: its old
//! attempt ends at every receiver and the new one sends every chunk again, which each receiver takes once. The
//! statement must give the rows one core gives (`sql_equivalence`), or end with a retryable error after its
//! attempts; a receiver that refuses a frame, or an exchange that stalls, is a violation.
//!
//! It catches the variants of the exchange: a sender that loses a batch (`sql_exchange_loses_batch`: the receiver
//! sees a frame out of order), a receiver that ignores the credit it owes (`sql_receiver_ignores_credit`: the
//! senders stall) and a chunk applied twice after a retry (`sql_chunk_applied_twice`: rows twice).

use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_raftlog::Completions;
use teseladb_sqlexec::driver::{Driver, Node};
use teseladb_sqlexec::exchange::{ExchangeReceiver, ExchangeSender, Partitioning};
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
        };
        let got = instantiate_spread(&plan, &mut spread, 1024)
            .and_then(|mut root| Driver::with_units(&env, 97).run(&mut root));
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

    /// The batches each of `partitions` partitions receives of `outputs` (one list of chunks per sender), sent by
    /// the hash of `keys` (or gathered without), batches of `schema`; with the number of the exchange and of its
    /// first sender.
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
        let mut receivers = (0..partitions)
            .map(|_| {
                ExchangeReceiver::try_new(exchange, senders, CREDIT, Rc::clone(schema))
                    .map(|receiver| receiver.with_first_sender(first))
            })
            .collect::<SqlResult<Vec<_>>>()
            .map_err(broken)?;
        for (index, chunks) in outputs.iter().enumerate() {
            let sender = first + index as u32;
            let mut attempt = 1;
            loop {
                let partitioning = match &keys {
                    Some(keys) => Partitioning::Hash { keys: keys.clone() },
                    None => Partitioning::Gather,
                };
                let send = Send { exchange, sender, attempt, node: index as u32 % self.nodes };
                if self.attempt(&mut receivers, send, partitioning, chunks, schema)? {
                    break;
                }
                // The attempt died: the coordinator ends it at every receiver and runs the next.
                for receiver in &mut receivers {
                    receiver.end_attempt(sender, attempt);
                }
                attempt += 1;
                if attempt > MAX_ATTEMPTS {
                    return Err(Outcome::Retryable);
                }
            }
        }
        let mut out = Vec::with_capacity(partitions);
        for (partition, receiver) in receivers.iter_mut().enumerate() {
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

    /// One attempt of a sender: `true` once every frame reached its receiver, `false` when it died on the way.
    fn attempt(
        &mut self,
        receivers: &mut [ExchangeReceiver],
        send: Send,
        partitioning: Partitioning,
        chunks: &[RecordBatch],
        schema: &SchemaRef,
    ) -> Result<bool, Outcome> {
        let broken = |error: SqlError| Outcome::Broken(error.to_string());
        let partitions = receivers.len();
        let mut sender = ExchangeSender::try_new(
            send.exchange,
            send.sender,
            send.attempt,
            partitioning,
            partitions,
            Rc::clone(schema),
            SEED,
        )
        .map_err(broken)?;
        for partition in 0..partitions {
            sender.grant(partition, CREDIT);
        }
        // The frame its node dies before sending, if it dies.
        let dies =
            self.w.rng.chance(DEATH).then(|| self.w.rng.range(0, 2 * chunks.len() as u64 + 2));
        let mut next_chunk = 0;
        let mut finished = false;
        let mut sent = 0_u64;
        loop {
            while !finished && sender.wants_chunks() {
                match chunks.get(next_chunk) {
                    Some(chunk) => {
                        let number = next_chunk as u32;
                        sender.push(number, chunk).map_err(broken)?;
                        sender.end_chunk(number);
                        next_chunk += 1;
                    }
                    None => {
                        sender.finish();
                        finished = true;
                    }
                }
            }
            let Some((partition, frame)) = sender.next_frame() else {
                if finished && sender.waiting_frames() == 0 {
                    return Ok(true);
                }
                return Err(Outcome::Broken(format!(
                    "sender {} (attempt {}) of exchange {} stalled without credit",
                    send.sender, send.attempt, send.exchange
                )));
            };
            if dies == Some(sent) {
                return Ok(false);
            }
            let to = self.partitions.get(partition).map_or(0, |&(node, _)| node);
            let now = self.w.now();
            let World { net, rng, .. } = &mut *self.w;
            if net.send(send.node, to, 0, now, rng).is_none() {
                // Lost or unreachable: the connection is cut and the attempt ends.
                return Ok(false);
            }
            sent += 1;
            let receiver = &mut receivers[partition];
            receiver.receive(frame).map_err(broken)?;
            for credit in receiver.credits() {
                if credit.sender == send.sender && credit.attempt == send.attempt {
                    sender.grant(partition, u64::from(credit.bytes));
                }
            }
        }
    }

    fn fail_with<T>(&mut self, outcome: Outcome) -> SqlResult<T> {
        let detail = format!("{outcome:?}");
        self.outcome.get_or_insert(outcome);
        Err(SqlError::Execution(detail))
    }
}

/// Who sends in one attempt.
#[derive(Debug, Clone, Copy)]
struct Send {
    exchange: u32,
    sender: u32,
    attempt: u8,
    node: u32,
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
