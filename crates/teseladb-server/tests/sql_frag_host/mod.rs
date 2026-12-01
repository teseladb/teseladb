//! What the tests of the fragments share: a node with one collection `orders` of the numbers `0..rows` (key = the
//! number in eight big-endian bytes), its catalogue, its authorization state and its liveness, and a harness that
//! carries the frames of one fragment to the receivers of its partitions and back.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Int64Array};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_io::peer::{KeySpan, SqlBatchBody, SqlDestination, SqlFragment, SqlFrame};
use teseladb_keys::Hlc;
use teseladb_server::sql_exchange::{batch_from_wire, credit_to_wire};
use teseladb_server::sql_filters::{DynamicFilter, SharedFilters};
use teseladb_server::sql_fragments::{
    AwayPiece, FragmentHost, FragmentRun, PieceOut, Progress, read_away,
};
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::Node;
use teseladb_sqlexec::error::CodedError;
use teseladb_sqlexec::exchange::ExchangeReceiver;
use teseladb_sqlexec::fragment::{FragmentSpec, OutKind, OutSpec, ScanSpec};
use teseladb_sqlexec::operator::{
    Inputs, IoRequest, IoResult, Operator, SpillFile, StatementEnv, Step,
};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_types::{Bytes, NodeId};

/// A statement of [`COORDINATOR`]: its node in the high 64 bits, as coordinators number them.
pub const STATEMENT: u128 = (1 << 64) | 0x5157_0025;
pub const COORDINATOR: NodeId = NodeId(1);
pub const EXCHANGE: u32 = 1;
pub const SCHEMA_VERSION: i64 = 3;
pub const MARK: Hlc = Hlc { physical: 1_700_000_000_000, logical: 2 };
pub const CREDIT: u64 = 1 << 20;

pub fn key(n: i64) -> Vec<u8> {
    (n as u64).to_be_bytes().to_vec()
}

fn number(key: &[u8]) -> i64 {
    let mut bytes = [0_u8; 8];
    let len = key.len().min(8);
    bytes[8 - len..].copy_from_slice(&key[..len]);
    u64::from_be_bytes(bytes) as i64
}

pub fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]))
}

pub fn env() -> StatementEnv {
    StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 32))
}

fn coded(code: i32, name: &'static str, message: &str) -> SqlError {
    SqlError::External(Box::new(CodedError {
        code,
        name,
        message: message.into(),
        retryable: false,
    }))
}

/// A node that holds the numbers `0..rows`.
pub struct Host {
    pub rows: i64,
    pub per_piece: i64,
    pub schema_version: i64,
    pub readers: BTreeSet<String>,
    pub now_ms: u64,
    pub dead: BTreeSet<NodeId>,
    /// The filters each piece was planned with.
    pub planned: Rc<RefCell<Vec<Vec<DynamicFilter>>>>,
    /// The marks the range was cut at and each piece was planned at, in order.
    pub marks: Rc<RefCell<Vec<Hlc>>>,
    /// Whether each piece's batches go through the fragment's spill (written, then read back) before they leave.
    pub spill: bool,
    /// The node's common queue of pieces (FR-045): `None`, a node that reads every piece where its fragment runs.
    pub queue: Option<Vec<AwayPiece>>,
    /// The pieces the queue still takes; past them it takes none, as a node whose reactors cannot be woken.
    pub queue_room: usize,
    /// At each step of a piece read where its fragment runs, how many of the fragment's dynamic filters it saw.
    pub live_steps: Rc<RefCell<Vec<usize>>>,
}

/// A piece read where its fragment runs that notes, at each step, how many of the fragment's filters it sees now: a
/// filter that comes while it is read reaches it at its next step (025 FR-052).
#[derive(Debug)]
pub struct Watched {
    inner: Box<dyn Operator>,
    live: SharedFilters,
    seen: Rc<RefCell<Vec<usize>>>,
}

impl Operator for Watched {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.seen.borrow_mut().push(self.live.borrow().filters().len());
        self.inner.step(budget, input, env)
    }

    fn schema(&self) -> SchemaRef {
        schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "watched piece"
    }
}

/// A piece whose every batch is spilled as its values' bytes and read back before it is given.
#[derive(Debug)]
pub struct SpilledPiece {
    batches: std::collections::VecDeque<RecordBatch>,
    file: u64,
}

impl Operator for SpilledPiece {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _: &StatementEnv) -> Step {
        budget.charge(1, 0);
        match input.take_io() {
            None => match self.batches.front() {
                None => Step::Done,
                Some(batch) => {
                    let column = batch.column(0).as_any().downcast_ref::<Int64Array>();
                    let chunk = column
                        .map(|c| c.values().iter().flat_map(|n| n.to_le_bytes()).collect())
                        .unwrap_or_default();
                    Step::NeedIo(IoRequest::SpillWrite { file: SpillFile(self.file), chunk })
                }
            },
            Some(IoResult::Written { chunk, .. }) => {
                Step::NeedIo(IoRequest::SpillRead { file: SpillFile(self.file), chunk })
            }
            Some(IoResult::Bytes(bytes)) => {
                self.batches.pop_front();
                self.file += 1;
                let values: Vec<i64> =
                    bytes.as_chunks::<8>().0.iter().map(|b| i64::from_le_bytes(*b)).collect();
                let column: ArrayRef = Rc::new(Int64Array::from(values));
                match RecordBatch::try_new(schema(), vec![column]) {
                    Ok(batch) => Step::Output(batch),
                    Err(e) => Step::Failed(e.into()),
                }
            }
            Some(other) => Step::Failed(SqlError::Internal(format!("{other:?}"))),
        }
    }

    fn schema(&self) -> SchemaRef {
        schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "spilled piece"
    }
}

impl Host {
    pub fn new(rows: i64, per_piece: i64) -> Self {
        Self {
            rows,
            per_piece,
            schema_version: SCHEMA_VERSION,
            readers: ["ana".to_owned()].into(),
            now_ms: 1_000,
            dead: BTreeSet::new(),
            planned: Rc::default(),
            marks: Rc::default(),
            spill: false,
            queue: None,
            queue_room: usize::MAX,
            live_steps: Rc::default(),
        }
    }

    /// A node whose fragments hand their pieces to its common queue, which takes `room` of them.
    pub fn with_queue(mut self, room: usize) -> Self {
        self.queue = Some(Vec::new());
        self.queue_room = room;
        self
    }

    /// The pieces waiting in the queue, taken from it in the order they came.
    pub fn take_queued(&mut self) -> Vec<AwayPiece> {
        self.queue.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// The operator that gives the numbers of `piece`, planned at `mark` with `filters`, which it records.
    fn piece_source(
        &mut self,
        piece: &KeySpan,
        mark: Hlc,
        filters: &[DynamicFilter],
    ) -> Box<dyn Operator> {
        self.marks.borrow_mut().push(mark);
        self.planned.borrow_mut().push(filters.to_vec());
        let (start, end) = (number(&piece.start), number(&piece.end).min(self.rows));
        let batches: Vec<RecordBatch> = (start..end)
            .step_by(100)
            .map(|from| {
                let column: ArrayRef =
                    Rc::new(Int64Array::from_iter_values(from..(from + 100).min(end)));
                RecordBatch::try_new(schema(), vec![column]).expect("a batch")
            })
            .collect();
        if self.spill {
            return Box::new(SpilledPiece { batches: batches.into(), file: 0 });
        }
        Box::new(BatchSource::new(schema(), batches))
    }

    /// Reads `piece` as a fold thread or a free reactor would: its plan built away from its fragment, its batches
    /// encoded for the partitions of the exchange. What it gives, in order.
    pub fn read_away(&mut self, piece: &AwayPiece) -> Vec<PieceOut> {
        let spec = FragmentSpec::decode(&piece.spec).expect("its specification");
        let root = self.piece_plan(&spec, &piece.span, piece.mark, &piece.filters).expect("a plan");
        let mut outs = Vec::new();
        read_away(piece, &spec, root, schema(), &env(), 1_000, &|| false, &mut || {}, &mut |out| {
            outs.push(out);
            true
        });
        outs
    }
}

impl FragmentHost for Host {
    fn admit(&mut self, frame: &SqlFragment, spec: &FragmentSpec) -> Result<()> {
        if spec.scan.collection != "orders" {
            return Err(coded(26, "NamespaceNotFound", "no such table"));
        }
        if spec.scan.schema_version != self.schema_version {
            return Err(coded(115, "CommandNotSupported", "the table's schema changed"));
        }
        if !self.readers.contains(&frame.user) {
            return Err(coded(13, "Unauthorized", "not authorized to read orders"));
        }
        Ok(())
    }

    fn output_schema(&mut self, _spec: &FragmentSpec) -> Result<SchemaRef> {
        Ok(schema())
    }

    fn pieces(&mut self, spec: &FragmentSpec, mark: Hlc) -> Result<Vec<KeySpan>> {
        self.marks.borrow_mut().push(mark);
        let start = number(&spec.scan.start);
        let end = if spec.scan.end.is_empty() { self.rows } else { number(&spec.scan.end) };
        Ok((start..end)
            .step_by(self.per_piece as usize)
            .map(|from| KeySpan { start: key(from), end: key((from + self.per_piece).min(end)) })
            .collect())
    }

    fn piece_plan(
        &mut self,
        _spec: &FragmentSpec,
        piece: &KeySpan,
        mark: Hlc,
        filters: &[DynamicFilter],
    ) -> Result<Node> {
        Ok(Node::leaf(self.piece_source(piece, mark, filters)))
    }

    fn piece_plan_live(
        &mut self,
        _spec: &FragmentSpec,
        piece: &KeySpan,
        mark: Hlc,
        live: &SharedFilters,
    ) -> Result<Node> {
        let filters = live.borrow().filters().to_vec();
        let inner = self.piece_source(piece, mark, &filters);
        let watched = Watched {
            inner,
            live: Rc::clone(live),
            seen: Rc::clone(&self.live_steps),
        };
        Ok(Node::leaf(Box::new(watched)))
    }

    fn send_away(&mut self, piece: AwayPiece) -> std::result::Result<(), AwayPiece> {
        match self.queue.as_mut() {
            Some(queue) if self.queue_room > 0 => {
                self.queue_room -= 1;
                queue.push(piece);
                Ok(())
            }
            _ => Err(piece),
        }
    }

    fn is_alive(&self, node: NodeId) -> bool {
        !self.dead.contains(&node)
    }

    fn now_ms(&self) -> u64 {
        self.now_ms
    }
}

pub fn spec(kind: OutKind, partitions: u32) -> FragmentSpec {
    FragmentSpec {
        statement: teseladb_sqlexec::fragment::StatementSpec::default(),
        scan: ScanSpec {
            collection: "orders".into(),
            schema_version: SCHEMA_VERSION,
            start: key(0),
            end: Vec::new(),
            columns: vec!["n".into()],
            types: vec!["Int64".into()],
            limit: None,
        },
        filter: None,
        project: Vec::new(),
        partial: None,
        archive: false,
        out: OutSpec {
            keys: if kind == OutKind::Hash {
                vec![teseladb_sqlexec::fragment::ExprSpec::Column("n".into())]
            } else {
                Vec::new()
            },
            kind,
            destinations: (0..partitions).map(|p| (10 + p, 0)).collect(),
        },
        batch_rows: 1024,
        client_batch_rows: None,
        statistics: false,
    }
}

pub fn frame(spec: &FragmentSpec, fragment: u32) -> SqlFragment {
    SqlFragment {
        statement: STATEMENT,
        fragment,
        attempt: 1,
        mark: MARK,
        deadline_ms: 60_000,
        user: "ana".into(),
        auth_db: "admin".into(),
        tenant: 0,
        spec: Bytes::from_vec(spec.encode().expect("encoded")),
        pieces: Vec::new(),
        exchange: EXCHANGE,
        outputs: spec
            .out
            .destinations
            .iter()
            .map(|&(node, core)| SqlDestination {
                node: NodeId(u64::from(node)),
                core: core as u16,
            })
            .collect(),
    }
}

/// The receivers of a statement's partitions and what reached the coordinator.
pub struct Exchange {
    pub receivers: Vec<ExchangeReceiver>,
    pub to_coordinator: Vec<SqlFrame>,
}

impl Exchange {
    pub fn new(partitions: usize, senders: u32) -> Self {
        Self {
            receivers: (0..partitions)
                .map(|_| {
                    ExchangeReceiver::try_new(EXCHANGE, senders, CREDIT, schema())
                        .expect("a receiver")
                })
                .collect(),
            to_coordinator: Vec::new(),
        }
    }

    /// Every receiver opens the exchange with its credit to `run`.
    pub fn open(&self, run: &mut FragmentRun) {
        for (partition, receiver) in self.receivers.iter().enumerate() {
            let credit = teseladb_sqlexec::exchange::CreditFrame {
                exchange: EXCHANGE,
                sender: run.fragment(),
                attempt: run.attempt(),
                bytes: receiver.initial_credit() as u32,
            };
            run.on_frame(&credit_to_wire(STATEMENT, partition as u32, credit)).expect("credit");
        }
    }

    /// The coordinator replaced the attempt of `run`'s fragment: every receiver ends the attempts it saw and grants
    /// `run`, the next one.
    pub fn next_attempt(&mut self, run: &mut FragmentRun) {
        for (partition, receiver) in self.receivers.iter_mut().enumerate() {
            let credit = receiver.next_attempt(run.fragment());
            assert_eq!(credit.attempt, run.attempt());
            run.on_frame(&credit_to_wire(STATEMENT, partition as u32, credit)).expect("credit");
        }
    }

    /// Carries the frames `out` of `run`: batches to their receivers (whose credits go back to `run`), the rest to
    /// the coordinator.
    pub fn carry(&mut self, run: &mut FragmentRun, out: Vec<(NodeId, SqlFrame)>) -> Result<()> {
        for (to, frame) in out {
            match frame {
                SqlFrame::Batch(batch) if matches!(batch.body, SqlBatchBody::Rows(_)) => {
                    let (_, partition, frame) = batch_from_wire(batch).expect("rows");
                    let receiver = &mut self.receivers[partition as usize];
                    receiver.receive(frame)?;
                    for credit in receiver.credits() {
                        run.on_frame(&credit_to_wire(STATEMENT, partition, credit))?;
                    }
                }
                other => {
                    assert_eq!(to, COORDINATOR, "{other:?}");
                    self.to_coordinator.push(other);
                }
            }
        }
        Ok(())
    }

    /// The numbers every receiver took, sorted.
    pub fn numbers(&mut self) -> Vec<i64> {
        let mut all = Vec::new();
        for receiver in &mut self.receivers {
            while let Some(batch) = receiver.take_batch() {
                let column = batch.column(0).as_any().downcast_ref::<Int64Array>().expect("ints");
                all.extend(column.values().iter().copied());
            }
        }
        all.sort_unstable();
        all
    }
}

/// Steps `run` until it ends, or `steps` steps, carrying its frames.
pub fn run(
    run: &mut FragmentRun,
    host: &mut Host,
    exchange: &mut Exchange,
    steps: usize,
) -> Option<Progress> {
    let env = env();
    for _ in 0..steps {
        let mut out = Vec::new();
        let progress = run.step(host, &env, 1_000, &mut out);
        exchange.carry(run, out).expect("carried");
        if let Progress::Ended(_) = progress {
            return Some(progress);
        }
    }
    None
}
