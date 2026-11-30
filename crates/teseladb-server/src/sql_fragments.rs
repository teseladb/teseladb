//! The leaf fragments of a statement and their attempts (025 FR-024, FR-025, FR-044, FR-052, FR-055, FR-086,
//! contract `exchange-frames.md`), as two state machines without I/O.
//!
//! - [`FragmentRun`] runs on the node that holds a range: it opens from an `SqlFragment` (the node checks the
//!   specification against its catalogue and authorizes the user with its own state, [`FragmentHost::admit`]), cuts
//!   its range into pieces at the statement's mark (or takes the pieces of the first attempt on a retry), tells the
//!   coordinator its pieces in its first `SqlBatch`, then hands its pieces to the node's common queue (FR-045,
//!   [`FragmentHost::send_away`]), at most [`MOST_PIECES_AWAY`] at once, and passes what each gives on to the
//!   exchange's sender in the order of its pieces ([`FragmentRun::on_piece`]); a piece the queue does not take it
//!   reads itself, one at a time. A piece's batches go to their partitions and each piece ends with its mark in every
//!   partition. It asks for no piece while its sender has no credit. Dynamic filters (`SqlFilter`) apply to what it still reads. It ends on
//!   `SqlEnd`, when the statement's deadline passes and when the coordinator's node is dead (007 liveness), and it
//!   tells the coordinator its end. It does not take a place in the node's queue of statements (FR-038): the
//!   coordinator's statement holds it.
//! - [`Coordination`] runs with the statement on the coordinator: it opens each leaf fragment on the node of its
//!   range and keeps its pieces; when the leader of a range changes, its node falls or the fragment fails with a
//!   retryable error, it ends the old attempt and opens the next on the new leader, at the same mark and with the
//!   same pieces, so the receivers (which take each chunk once, from the attempt that completes it first) see no row
//!   twice and lose none. After [`MAX_ATTEMPTS`] attempts the statement ends with a `RetryableError`. When a node
//!   that runs a partition of a keyed stage falls, the coordinator (`sql_dist`) opens the whole keyed cut again on
//!   the partitions left, if none of the cut's rows reached it yet and the cut was opened fewer than
//!   [`MAX_ATTEMPTS`] times; otherwise the statement ends with a `RetryableError`. `killOp` and the deadline end
//!   every fragment with `SqlEnd`.
//!
//! The seam with the node is [`FragmentHost`]; with the command path, [`Coordination`] (see `lanes/B5-frag.md`).

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_columns::datatypes::SchemaRef;
use teseladb_io::peer::{KeySpan, SqlBatch, SqlBatchBody, SqlEndReason, SqlFragment, SqlFrame};
use teseladb_keys::Hlc;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::counters::RemoteCounters;
use teseladb_sqlexec::driver::{
    Advance, MemorySpillStore, Node, OperatorStats, PlanStats, Stepper,
};
use teseladb_sqlexec::error::{self as coded, CodedError, code_of};
use teseladb_sqlexec::exchange::{ExchangeSender, Partitioning};
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec, OutKind, OutSpec};
use teseladb_sqlexec::fragment_mark::fragment_read_mark;
use teseladb_sqlexec::operator::{IoRequest, IoResult, StatementEnv};
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_types::{Bytes, NodeId};

use crate::sql_exchange::{MAX_FRAME_ROWS_BYTES, batch_to_wire};
use crate::sql_filters::DynamicFilter;

/// Attempts of a leaf fragment before its statement ends with a `RetryableError`: the receivers refuse a frame of any
/// other attempt.
pub const MAX_ATTEMPTS: u8 = teseladb_sqlexec::exchange::MAX_ATTEMPTS;

/// The codes a fragment may end with that the coordinator retries on another attempt: the range's leader changed
/// or moved (`NotWritablePrimary`, `InterruptedDueToReplStateChange`, `StaleConfig`, `NotPrimaryNoSecondaryOk`), the
/// node could not be reached (`HostUnreachable`, `NetworkTimeout`).
pub const RETRYABLE_CODES: [i32; 6] = [10107, 11602, 13388, 13435, 6, 89];

/// What a fragment needs of the node it runs on.
pub trait FragmentHost {
    /// Checks the specification against the node's catalogue and the schema version it brings, and authorizes
    /// `find` on its collection for the frame's user with the node's own authorization state (013 FR-012).
    fn admit(&mut self, frame: &SqlFragment, spec: &FragmentSpec) -> Result<()>;
    /// The schema of the batches of every piece.
    fn output_schema(&mut self, spec: &FragmentSpec) -> Result<SchemaRef>;
    /// The pieces of the fragment's range at `mark` (FR-045: by the block bounds of its view).
    fn pieces(&mut self, spec: &FragmentSpec, mark: Hlc) -> Result<Vec<KeySpan>>;
    /// The operators of one piece: the scan of `piece` at `mark`, the filter, the projection and the partial half,
    /// with the dynamic filters known now (the scan may skip blocks with them; the fragment applies them anyway).
    fn piece_plan(
        &mut self,
        spec: &FragmentSpec,
        piece: &KeySpan,
        mark: Hlc,
        filters: &[DynamicFilter],
    ) -> Result<Node>;
    /// Hands `piece` to the node's common queue of pieces (FR-045, 012 FR-039): a fold thread, when the node has
    /// them, or the first reactor that is free reads it and gives what it reads back through
    /// [`FragmentRun::on_piece`]. `Err` with the piece when the queue takes none: the fragment reads it where it runs,
    /// with [`FragmentHost::piece_plan`]. A node without a queue takes none.
    #[expect(
        clippy::result_large_err,
        reason = "the piece goes back by value to the fragment that reads it itself, once per piece"
    )]
    fn send_away(&mut self, piece: AwayPiece) -> std::result::Result<(), AwayPiece> {
        Err(piece)
    }
    /// Whether 007's liveness holds `node` alive.
    fn is_alive(&self, node: NodeId) -> bool;
    /// The node's wall clock, Unix milliseconds.
    fn now_ms(&self) -> u64;
}

/// Where the operators of a fragment spill (025 FR-035): the node gives the shard's disk store of its temporary
/// files ([`crate::sql::spill::FragmentStore`]); a fragment opened without one spills to memory.
pub trait FragmentSpill {
    /// Runs `request` to its end: the fragment's engine thread waits for the disk parked.
    fn execute(&mut self, request: IoRequest) -> IoResult;
    /// Removes the fragment's files still there. Called when the fragment ends, however it ends; a second call finds
    /// nothing left.
    fn clear(&mut self);
}

impl FragmentSpill for MemorySpillStore {
    fn execute(&mut self, request: IoRequest) -> IoResult {
        MemorySpillStore::execute(self, request)
    }

    fn clear(&mut self) {
        *self = MemorySpillStore::default();
    }
}

/// How a fragment ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Every piece went to its partitions.
    Done,
    /// `SqlEnd` came, or the coordinator's node is dead.
    Cancelled,
    /// It failed with this code.
    Failed(i32),
}

/// The pieces of one fragment in the node's common queue or being read away at once (FR-045): two let a piece be
/// read while the one before it is passed on, and bound what the fragment holds to the rows of one piece that ended
/// before the piece in front of it.
pub const MOST_PIECES_AWAY: usize = 2;

/// A piece of a fragment for the node's common queue (FR-045, 012 FR-039): everything the thread that takes it needs
/// to read it without its fragment, which stays on its core.
#[derive(Debug, Clone)]
pub struct AwayPiece {
    /// The statement.
    pub statement: u128,
    /// The fragment.
    pub fragment: u32,
    /// Its attempt.
    pub attempt: u8,
    /// The fragment's specification, in the bytes it came in.
    pub spec: Bytes,
    /// The piece's number, its chunk in the exchange.
    pub number: u32,
    /// The keys it covers.
    pub span: KeySpan,
    /// The mark it is read at: the fragment's ([`read_mark`]).
    pub mark: Hlc,
    /// The dynamic filters known when it went away; it applies them to what it reads.
    pub filters: Vec<DynamicFilter>,
    /// The partitions of the fragment's exchange.
    pub partitions: usize,
    /// The seed of the statement's hash partitions ([`statement_seed`]).
    pub seed: u64,
}

/// What a piece read away gives its fragment, in order: its rows, then its end or its error.
#[derive(Debug, Clone, PartialEq)]
pub enum PieceOut {
    /// Rows of the piece for `partition`, in the bytes of the exchange ([`ExchangeSender::encode`]).
    Rows {
        /// The piece.
        piece: u32,
        /// The partition they go to.
        partition: usize,
        /// The rows.
        bytes: Vec<u8>,
    },
    /// The piece was read to its end.
    Done {
        /// The piece.
        piece: u32,
        /// What each operator of the piece did, by its number ([`Node::counted_each`]): the fragment adds them to
        /// the counters it sends its coordinator (FR-039).
        counters: Vec<OperatorStats>,
    },
    /// Reading the piece failed: the fragment ends with this error.
    Failed {
        /// The piece.
        piece: u32,
        /// The error, with its code.
        error: CodedError,
    },
}

/// The encoder of the batches of an away piece: a sender with the partitioning, the partitions and the seed of its
/// fragment's, so the bytes it gives are those the fragment's sender would make (`schema`: the piece's output).
///
/// # Errors
///
/// A hash key that is not a column of `schema`.
pub fn piece_encoder(
    spec: &FragmentSpec,
    schema: &SchemaRef,
    partitions: usize,
    seed: u64,
) -> Result<ExchangeSender> {
    ExchangeSender::try_new(0, 0, 0, partitioning(spec, schema)?, partitions, schema.clone(), seed)
}

/// What piece `piece` gives its fragment when reading it failed with `error`: its code, or `InternalError`.
pub fn piece_failed(piece: u32, error: &SqlError) -> PieceOut {
    let error = coded::coded_of(error).cloned().unwrap_or_else(|| CodedError {
        code: coded::INTERNAL_ERROR,
        name: "InternalError",
        message: error.to_string(),
        retryable: false,
    });
    PieceOut::Failed { piece, error }
}

/// Reads `piece` to its end away from its fragment, with `root`, its plan built on the thread that took it, whose
/// batches have `schema`: each batch, after the piece's dynamic filters, goes to `post` encoded for its partitions,
/// then the piece's end, or its error. `between` runs between two steps (a reactor gives way there); `stopped` says
/// the fragment ended, and the piece stops without a word. It stops too once `post` says the fragment is gone.
pub fn read_away(
    piece: &AwayPiece,
    spec: &FragmentSpec,
    root: Node,
    schema: SchemaRef,
    env: &StatementEnv,
    units: u64,
    stopped: &dyn Fn() -> bool,
    between: &mut dyn FnMut(),
    post: &mut dyn FnMut(PieceOut) -> bool,
) {
    let number = piece.number;
    let failed = |error: &SqlError| piece_failed(number, error);
    let encoder = match piece_encoder(spec, &schema, piece.partitions, piece.seed) {
        Ok(encoder) => encoder,
        Err(error) => {
            post(failed(&error));
            return;
        }
    };
    let mut stepper = Stepper::new();
    let mut store = MemorySpillStore::default();
    // Only under `EXPLAIN ANALYZE` the piece's operators count (FR-039).
    let (mut root, mut count) = PieceCount::start(root, spec.statement.analyze);
    loop {
        if stopped() {
            return;
        }
        let mut budget = Budget::new(units);
        let start = count.as_ref().map(|_| std::time::Instant::now());
        let stepped =
            stepper.advance(&mut root, env, &mut budget, &mut |request| store.execute(request));
        if let Some(start) = start {
            stepper.charge(&root, micros_since(start));
        }
        let advanced = stepped.and_then(|advanced| match advanced {
            Advance::Batch(mut batch) => {
                let given = batch.num_rows();
                for filter in &piece.filters {
                    batch = filter.apply(&batch)?;
                }
                if let Some(count) = &mut count {
                    count.filtered(given, batch.num_rows());
                }
                Ok(Some(encoder.encode(&batch)?))
            }
            Advance::Done => Ok(None),
            Advance::Stepped(_) => Ok(Some(Vec::new())),
        });
        match advanced {
            Ok(Some(rows)) => {
                for (partition, bytes) in rows {
                    if !post(PieceOut::Rows { piece: number, partition, bytes }) {
                        return;
                    }
                }
            }
            Ok(None) => {
                let counters = count.as_ref().map(PieceCount::counters).unwrap_or_default();
                post(PieceOut::Done { piece: number, counters });
                return;
            }
            Err(error) => {
                post(failed(&error));
                return;
            }
        }
        between();
    }
}

/// A piece in the node's queue or being read away: the rows it gave before the piece in front of it ended, and
/// whether it ended.
#[derive(Debug, Default)]
struct Away {
    rows: Vec<(usize, Vec<u8>)>,
    done: bool,
}

/// What [`FragmentRun::step`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// It worked: call again.
    Working,
    /// It waits for credit or a frame.
    Waiting,
    /// It ended: its memory and files can go.
    Ended(Outcome),
}

/// What the operators of one piece do under `EXPLAIN ANALYZE` (FR-039): numbered by [`Node::counted_each`], with the
/// rows of its top operator that the fragment's dynamic filters dropped after it, so its rows are those sent.
#[derive(Debug)]
struct PieceCount {
    stats: Rc<PlanStats>,
    /// Rows the top operator gave that the dynamic filters dropped.
    dropped: u64,
}

impl PieceCount {
    /// `root`, counted when `analyze`; otherwise as it is, with nothing to count.
    fn start(root: Node, analyze: bool) -> (Node, Option<PieceCount>) {
        if !analyze {
            return (root, None);
        }
        let stats = Rc::new(PlanStats::default());
        let root = root.counted_each(&stats);
        (root, Some(PieceCount { stats, dropped: 0 }))
    }

    /// The top operator gave `given` rows of which `kept` passed the dynamic filters.
    fn filtered(&mut self, given: usize, kept: usize) {
        self.dropped += given.saturating_sub(kept) as u64;
    }

    /// What each operator did, by its number: the top one (the last) without the rows the dynamic filters dropped.
    fn counters(&self) -> Vec<OperatorStats> {
        let mut all = self.stats.all();
        if let Some(top) = all.last_mut() {
            top.rows = top.rows.saturating_sub(self.dropped);
        }
        all
    }
}

/// The microseconds since `start`, as the counters of `EXPLAIN ANALYZE` take a step's time.
pub fn micros_since(start: std::time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// `counters` as the bytes of the `SqlEnd` a fragment or a partition ends well with: what its operators did, by their
/// number, and the peak of its memory (FR-039, `exchange-frames.md`).
pub fn counters_bytes(counters: &RemoteCounters) -> Bytes {
    Bytes::from_vec(counters.encode())
}

/// The seed of the statement's hash partitions: every sender of the statement takes the same.
pub fn statement_seed(statement: u128) -> u64 {
    (statement as u64) ^ ((statement >> 64) as u64)
}

/// The `SqlEnd` of `fragment` of `statement` for `error`.
pub fn end_frame(statement: u128, fragment: u32, error: &SqlError) -> SqlFrame {
    let code = code_of(error).unwrap_or(coded::INTERNAL_ERROR);
    SqlFrame::End {
        statement,
        fragment: Some(fragment),
        reason: SqlEndReason::Error { code, message: error.to_string() },
        counters: Bytes::default(),
    }
}

/// The mark one logical tick after `mark`: the first a write committed after it can have.
pub fn next_tick(mark: Hlc) -> Hlc {
    match mark.logical.checked_add(1) {
        Some(logical) => Hlc { physical: mark.physical, logical },
        None => Hlc { physical: mark.physical.saturating_add(1), logical: 0 },
    }
}

/// The mark fragment `frame` reads its range at: the statement's (FR-023), through the seam the simulator's variant
/// `sql_fragment_other_mark` (T083) moves, so the node runs the same variant the simulator catches. The fragment's
/// number within its statement is its index.
pub fn read_mark(frame: &SqlFragment) -> Hlc {
    fragment_read_mark(frame.mark, frame.fragment as usize, next_tick)
}

fn done_frame(statement: u128, fragment: u32, reason: SqlEndReason) -> SqlFrame {
    SqlFrame::End { statement, fragment: Some(fragment), reason, counters: Bytes::default() }
}

/// The piece being read.
struct Current {
    number: u32,
    root: Node,
    stepper: Stepper,
    /// What its operators do, under `EXPLAIN ANALYZE` only.
    count: Option<PieceCount>,
}

/// A leaf fragment on the node that holds its range.
pub struct FragmentRun {
    frame: SqlFragment,
    coordinator: NodeId,
    spec: FragmentSpec,
    /// The mark its pieces are cut and read at, taken once per attempt ([`read_mark`]).
    mark: Hlc,
    pieces: Vec<KeySpan>,
    next_piece: usize,
    current: Option<Current>,
    sender: ExchangeSender,
    announced: bool,
    finished: bool,
    filters: Vec<DynamicFilter>,
    store: Box<dyn FragmentSpill>,
    ended: Option<Outcome>,
    /// The pieces in the node's queue or being read away, by number: the first is the one whose rows go on now.
    away: BTreeMap<u32, Away>,
    /// The error a piece read away failed with: the fragment ends with it at its next step.
    away_error: Option<CodedError>,
    /// What its operators did over the pieces read to their end, here or away, and the peak of its memory: the
    /// counters of its `SqlEnd` (FR-039).
    counters: RemoteCounters,
    /// Whether its sender is waiting for credit now: a wait counts once, when it starts (FR-086).
    credit_waiting: bool,
}

impl Drop for FragmentRun {
    /// A fragment its loop lets go of without an end (a frame that is not one, the node stopping) leaves no file.
    fn drop(&mut self) {
        self.store.clear();
    }
}

impl std::fmt::Debug for FragmentRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FragmentRun")
            .field("statement", &self.frame.statement)
            .field("fragment", &self.frame.fragment)
            .field("attempt", &self.frame.attempt)
            .field("next_piece", &self.next_piece)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

fn partitioning(spec: &FragmentSpec, schema: &SchemaRef) -> Result<Partitioning> {
    partitioning_of(&spec.out, schema)
}

/// How a sender that sends with `out` batches of `schema` spreads them: a leaf fragment, or a partition of a keyed
/// stage that sends to the next stage.
///
/// # Errors
///
/// A hash key that is not a column of `schema`.
pub(crate) fn partitioning_of(out: &OutSpec, schema: &SchemaRef) -> Result<Partitioning> {
    Ok(match out.kind {
        OutKind::Gather => Partitioning::Gather,
        OutKind::Broadcast => Partitioning::Broadcast,
        OutKind::Local(partition) => {
            Partitioning::To { partition: usize::try_from(partition).unwrap_or(0) }
        }
        OutKind::Hash | OutKind::HashNullAware => {
            let keys = out
                .keys
                .iter()
                .map(|key| match key {
                    ExprSpec::Column(name) => Ok(schema.index_of(name)?),
                    _ => Err(coded::not_supported("a hash key of a fragment that is not a column")),
                })
                .collect::<Result<Vec<_>>>()?;
            // The build side of a `NOT IN` spread by key also sends its null keys and a row of each batch everywhere.
            match out.kind {
                OutKind::HashNullAware => Partitioning::HashNullAware { keys },
                _ => Partitioning::Hash { keys },
            }
        }
    })
}

/// Whether the keys `[start, end)` lie inside `[outer_start, outer_end)`; an empty end is the end of the key space.
pub fn span_within(start: &[u8], end: &[u8], outer_start: &[u8], outer_end: &[u8]) -> bool {
    let ends_inside = outer_end.is_empty() || (!end.is_empty() && end <= outer_end);
    let ordered = end.is_empty() || start <= end;
    start >= outer_start && ends_inside && ordered
}

/// What a fragment frame from another node must hold before anything runs: an attempt the coordinator runs (1 to
/// [`MAX_ATTEMPTS`]), a destination for its output (the sender indexes them by partition), and, on a retry, pieces
/// inside the span of its specification (they are read as they come: a piece outside it would read keys of another
/// collection than the one the user was authorized on).
fn check_frame(frame: &SqlFragment, spec: &FragmentSpec) -> Result<()> {
    if frame.attempt == 0 || frame.attempt > MAX_ATTEMPTS {
        return Err(coded::internal(format!(
            "fragment {} opened at attempt {}, outside 1 to {MAX_ATTEMPTS}",
            frame.fragment, frame.attempt
        )));
    }
    if frame.outputs.is_empty() {
        return Err(coded::internal(format!(
            "fragment {} opened without a destination",
            frame.fragment
        )));
    }
    let (start, end) = (&spec.scan.start, &spec.scan.end);
    if frame.pieces.iter().any(|piece| !span_within(&piece.start, &piece.end, start, end)) {
        return Err(coded::internal(format!(
            "fragment {} retried with a piece outside its span",
            frame.fragment
        )));
    }
    Ok(())
}

impl FragmentRun {
    /// Opens the fragment `frame` came with from `coordinator`.
    ///
    /// # Errors
    ///
    /// The specification is not one, names a function or a table the node does not know, the user may not read
    /// the collection, or the range cannot be cut. The caller answers [`end_frame`] to the coordinator.
    pub fn open(
        coordinator: NodeId,
        frame: SqlFragment,
        host: &mut dyn FragmentHost,
    ) -> Result<Self> {
        let spec = FragmentSpec::decode(&frame.spec)?;
        check_frame(&frame, &spec)?;
        host.admit(&frame, &spec)?;
        let schema = host.output_schema(&spec)?;
        let mark = read_mark(&frame);
        let pieces =
            if frame.pieces.is_empty() { host.pieces(&spec, mark)? } else { frame.pieces.clone() };
        let mut sender = ExchangeSender::try_new(
            frame.exchange,
            frame.fragment,
            frame.attempt,
            partitioning(&spec, &schema)?,
            frame.outputs.len(),
            schema,
            statement_seed(frame.statement),
        )?;
        sender.set_max_frame_bytes(MAX_FRAME_ROWS_BYTES);
        Ok(Self {
            frame,
            coordinator,
            spec,
            mark,
            pieces,
            next_piece: 0,
            current: None,
            sender,
            announced: false,
            finished: false,
            filters: Vec::new(),
            store: Box::new(MemorySpillStore::default()),
            ended: None,
            away: BTreeMap::new(),
            away_error: None,
            counters: RemoteCounters::default(),
            credit_waiting: false,
        })
    }

    /// What its operators did so far, by their number, and the peak of its memory: what its `SqlEnd` carries when it
    /// ends well.
    pub fn counters(&self) -> &RemoteCounters {
        &self.counters
    }

    /// Notes whether its sender waits for credit now, counting each wait once, when it starts
    /// (`teseladb_sql_exchange_credit_waits_total`).
    fn note_credit(&mut self, waiting: bool) {
        if waiting && !self.credit_waiting {
            crate::sql::metrics::credit_wait();
        }
        self.credit_waiting = waiting;
    }

    /// Ends it with `outcome`, counting the end once by its result (`teseladb_sql_fragments_total{result}`).
    fn record_end(&mut self, outcome: Outcome) {
        use crate::sql::metrics::{FragmentResult, fragment_ended};
        if self.ended.is_none() {
            fragment_ended(match outcome {
                Outcome::Done => FragmentResult::Ok,
                Outcome::Cancelled => FragmentResult::Cancelled,
                Outcome::Failed(_) => FragmentResult::Error,
            });
        }
        self.ended = Some(outcome);
    }

    /// The same fragment, its operators spilling to `store` (the node's temporary store on the shard it runs on).
    #[must_use]
    pub fn with_spill(mut self, store: Box<dyn FragmentSpill>) -> Self {
        self.store.clear();
        self.store = store;
        self
    }

    /// Takes what a piece read away gave (FR-045): the rows of the first piece away go to the exchange at once,
    /// those of a later piece wait until every piece before it ended, so the chunks leave in the order of the
    /// pieces. What comes for a piece that is not away (the fragment ended, or another attempt sent it) is dropped.
    pub fn on_piece(&mut self, out: PieceOut) {
        match out {
            PieceOut::Rows { piece, partition, bytes } => {
                let first = self.away.keys().next() == Some(&piece);
                match self.away.get_mut(&piece) {
                    Some(_) if first => self.sender.push_rows(piece, partition, bytes),
                    Some(away) => away.rows.push((partition, bytes)),
                    None => {}
                }
            }
            PieceOut::Done { piece, counters } => {
                if let Some(away) = self.away.get_mut(&piece) {
                    away.done = true;
                    self.counters.add(&counters);
                    self.settle();
                }
            }
            PieceOut::Failed { piece, error } => {
                if self.away.contains_key(&piece) && self.away_error.is_none() {
                    self.away_error = Some(error);
                }
            }
        }
    }

    /// The pieces away that ended, from the first: each ends its chunk, and the next piece's rows go on.
    fn settle(&mut self) {
        while let Some(mut first) = self.away.first_entry() {
            let number = *first.key();
            for (partition, bytes) in std::mem::take(&mut first.get_mut().rows) {
                self.sender.push_rows(number, partition, bytes);
            }
            if !first.get().done {
                break;
            }
            first.remove();
            self.sender.end_chunk(number);
        }
    }

    /// The pieces in the node's queue or being read away.
    pub fn pieces_away(&self) -> usize {
        self.away.len()
    }

    fn away_piece(&self, number: u32) -> AwayPiece {
        AwayPiece {
            statement: self.frame.statement,
            fragment: self.frame.fragment,
            attempt: self.frame.attempt,
            spec: self.frame.spec.clone(),
            number,
            span: self.pieces[number as usize].clone(),
            mark: self.mark,
            filters: self.filters.clone(),
            partitions: self.frame.outputs.len(),
            seed: statement_seed(self.frame.statement),
        }
    }

    /// The statement.
    pub fn statement(&self) -> u128 {
        self.frame.statement
    }

    /// The fragment.
    pub fn fragment(&self) -> u32 {
        self.frame.fragment
    }

    /// Its attempt.
    pub fn attempt(&self) -> u8 {
        self.frame.attempt
    }

    /// The pieces it reads, in order.
    pub fn pieces(&self) -> &[KeySpan] {
        &self.pieces
    }

    /// The dynamic filters it applies.
    pub fn filters(&self) -> &[DynamicFilter] {
        &self.filters
    }

    /// Takes a frame for it: a credit of one of its receivers, a dynamic filter or its end.
    ///
    /// # Errors
    ///
    /// A filter whose bytes are not one.
    pub fn on_frame(&mut self, frame: &SqlFrame) -> Result<()> {
        match frame {
            SqlFrame::Credit { exchange, sender, partition, attempt, bytes, .. }
                if *exchange == self.frame.exchange
                    && *sender == self.frame.fragment
                    && *attempt == self.frame.attempt =>
            {
                self.sender.grant(*partition as usize, u64::from(*bytes));
            }
            SqlFrame::Filter { column, filter, .. } => {
                let filter = DynamicFilter::decode(column, filter)?;
                // A top-k's threshold that tightened replaces the one it sent before.
                self.filters.retain(|older| !filter.supersedes(older));
                self.filters.push(filter);
            }
            SqlFrame::End { .. } => self.record_end(Outcome::Cancelled),
            _ => {}
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut Vec<(NodeId, SqlFrame)>) {
        while let Some((partition, frame)) = self.sender.next_frame() {
            let node = self.frame.outputs[partition].node;
            out.push((node, batch_to_wire(self.frame.statement, partition as u32, &frame)));
        }
    }

    fn end(&mut self, outcome: Outcome) -> Progress {
        self.current = None;
        self.store.clear();
        self.away.clear();
        self.record_end(outcome.clone());
        Progress::Ended(outcome)
    }

    fn fail(&mut self, error: &SqlError, out: &mut Vec<(NodeId, SqlFrame)>) -> Progress {
        out.push((self.coordinator, end_frame(self.frame.statement, self.frame.fragment, error)));
        self.end(Outcome::Failed(code_of(error).unwrap_or(coded::INTERNAL_ERROR)))
    }

    /// One step: at most one operator step of the piece it reads, with a budget of `units`; the frames to send go
    /// to `out`.
    pub fn step(
        &mut self,
        host: &mut dyn FragmentHost,
        env: &StatementEnv,
        units: u64,
        out: &mut Vec<(NodeId, SqlFrame)>,
    ) -> Progress {
        if let Some(outcome) = &self.ended {
            return Progress::Ended(outcome.clone());
        }
        if host.now_ms() >= self.frame.deadline_ms {
            let error = coded::max_time_expired("the statement's deadline passed in a fragment");
            return self.fail(&error, out);
        }
        // The decision is the simulator's too (`teseladb_sqlexec::remote_end`).
        if teseladb_sqlexec::remote_end::ends_without_coordinator(host.is_alive(self.coordinator)) {
            return self.end(Outcome::Cancelled);
        }
        if !self.announced {
            self.announced = true;
            out.push((self.coordinator, self.pieces_frame()));
        }
        self.flush(out);
        if self.finished {
            let waiting = self.sender.waiting_frames() > 0;
            self.note_credit(waiting);
            if waiting {
                return Progress::Waiting;
            }
            // Counters only under `EXPLAIN ANALYZE`: any other statement's end carries none.
            let counters = if self.spec.statement.analyze {
                self.counters.held(env.memory.peak() as u64);
                counters_bytes(&self.counters)
            } else {
                Bytes::default()
            };
            let done = SqlFrame::End {
                statement: self.frame.statement,
                fragment: Some(self.frame.fragment),
                reason: SqlEndReason::Done,
                counters,
            };
            out.push((self.coordinator, done));
            return self.end(Outcome::Done);
        }
        match self.advance(host, env, units) {
            Ok(progress) => {
                self.flush(out);
                progress
            }
            Err(error) => self.fail(&error, out),
        }
    }

    fn advance(
        &mut self,
        host: &mut dyn FragmentHost,
        env: &StatementEnv,
        units: u64,
    ) -> Result<Progress> {
        if let Some(error) = self.away_error.take() {
            return Err(SqlError::External(Box::new(error)));
        }
        if self.current.is_none() {
            if self.next_piece == self.pieces.len() {
                if !self.away.is_empty() {
                    return Ok(Progress::Waiting);
                }
                self.sender.finish();
                self.finished = true;
                return Ok(Progress::Working);
            }
            let no_credit = !self.sender.wants_chunks();
            self.note_credit(no_credit);
            if no_credit || self.away.len() >= MOST_PIECES_AWAY {
                return Ok(Progress::Waiting);
            }
            let number = self.next_piece as u32;
            // FR-045: the piece waits in the node's common queue; one the queue does not take is read here, once no
            // piece before it is away, so the chunks leave in order.
            if host.send_away(self.away_piece(number)).is_ok() {
                self.away.insert(number, Away::default());
                self.next_piece += 1;
                return Ok(Progress::Working);
            }
            if !self.away.is_empty() {
                return Ok(Progress::Waiting);
            }
            let piece = &self.pieces[self.next_piece];
            let planned = host.piece_plan(&self.spec, piece, self.mark, &self.filters)?;
            let (root, count) = PieceCount::start(planned, self.spec.statement.analyze);
            self.next_piece += 1;
            self.current = Some(Current { number, root, stepper: Stepper::new(), count });
        }
        let Some(current) = self.current.as_mut() else {
            return Ok(Progress::Working);
        };
        let mut budget = Budget::new(units);
        let store = &mut self.store;
        // The step and what it spills count in the node's metrics as a statement's own steps do (FR-086).
        let operator = current.stepper.operator(&current.root);
        let start = std::time::Instant::now();
        let advanced =
            current.stepper.advance(&mut current.root, env, &mut budget, &mut |request| {
                if let IoRequest::SpillWrite { chunk, .. } = &request {
                    crate::sql::metrics::spilled(operator, chunk.len() as u64);
                }
                store.execute(request)
            })?;
        let allowed = std::time::Duration::from_micros(units / crate::sql::driver::UNITS_PER_MICRO);
        let elapsed = start.elapsed();
        if current.count.is_some() {
            // The step's time goes to the operator that took it, for `EXPLAIN ANALYZE` (FR-039).
            let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
            current.stepper.charge(&current.root, micros);
        }
        crate::sql::metrics::step(operator, elapsed, allowed);
        match advanced {
            Advance::Batch(batch) => {
                let given = batch.num_rows();
                let mut batch = batch;
                for filter in &self.filters {
                    batch = filter.apply(&batch)?;
                }
                if let Some(count) = &mut current.count {
                    count.filtered(given, batch.num_rows());
                }
                self.sender.push(current.number, &batch)?;
            }
            Advance::Done => {
                if let Some(count) = &current.count {
                    self.counters.add(&count.counters());
                }
                self.sender.end_chunk(current.number);
                self.current = None;
            }
            Advance::Stepped(_) => {}
        }
        Ok(Progress::Working)
    }

    fn pieces_frame(&self) -> SqlFrame {
        SqlFrame::Batch(SqlBatch {
            statement: self.frame.statement,
            exchange: self.frame.exchange,
            sender: self.frame.fragment,
            partition: 0,
            attempt: self.frame.attempt,
            piece: 0,
            seq: 0,
            last_of_piece: false,
            last_of_sender: false,
            body: SqlBatchBody::Pieces(
                self.pieces.iter().enumerate().map(|(i, span)| (i as u32, span.clone())).collect(),
            ),
        })
    }
}

/// A leaf fragment as its coordinator follows it.
#[derive(Debug, Clone)]
struct Leaf {
    node: NodeId,
    frame: SqlFragment,
    done: bool,
}

/// How a statement's fragments stand.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Some fragment still runs.
    Running,
    /// Every leaf fragment ended.
    Done,
    /// The statement ends with this error.
    Failed(CodedError),
}

/// The leaf fragments of a statement on its coordinator, with their attempts.
#[derive(Debug)]
pub struct Coordination {
    statement: u128,
    leaves: BTreeMap<u32, Leaf>,
    inner: BTreeSet<NodeId>,
    /// The nodes [`Coordination::inner_stage_on`] named: they stay in `inner` when a keyed cut is abandoned.
    marked: BTreeSet<NodeId>,
    /// The partitions of keyed stages (T225), by their fragment number: the node each runs on and whether it ended.
    stages: BTreeMap<u32, (NodeId, bool)>,
    /// Every node a fragment of the statement was sent to, attempts replaced and fragments ended included: each must
    /// hear the statement's end to forget it, or the frames that reach it late (the credit given back for a last
    /// chunk) wait in its router for an endpoint that never comes.
    reached: BTreeSet<NodeId>,
    failed: Option<CodedError>,
    retries: u64,
}

fn coded_error(code: i32, message: String, retryable: bool) -> CodedError {
    let name = match code {
        coded::MAX_TIME_MS_EXPIRED => "MaxTimeMSExpired",
        coded::INTERRUPTED => "Interrupted",
        coded::EXCEEDED_MEMORY_LIMIT => "ExceededMemoryLimit",
        coded::COMMAND_NOT_SUPPORTED => "CommandNotSupported",
        coded::OUT_OF_DISK_SPACE => "OutOfDiskSpace",
        13 => "Unauthorized",
        // The GC threshold passed the statement's mark on the range a fragment read (FR-023).
        239 => "SnapshotTooOld",
        _ if retryable => "RetryableError",
        _ => "InternalError",
    };
    CodedError { code, name, message, retryable }
}

impl Coordination {
    /// The fragments of `statement`.
    pub fn new(statement: u128) -> Self {
        Self {
            statement,
            leaves: BTreeMap::new(),
            inner: BTreeSet::new(),
            marked: BTreeSet::new(),
            stages: BTreeMap::new(),
            reached: BTreeSet::new(),
            failed: None,
            retries: 0,
        }
    }

    /// Opens a partition of a keyed stage, `frame` (its spec a `StageSpec`), on `node`: the frame to send. It is not
    /// retried alone: its error ends the statement (`RetryableError` when the error is one), and so does its node
    /// falling, unless the coordinator opened its whole keyed cut again elsewhere first ([`Coordination::abandon`]).
    pub fn open_stage(&mut self, node: NodeId, frame: SqlFragment) -> (NodeId, SqlFrame) {
        self.inner.insert(node);
        self.reached.insert(node);
        self.stages.insert(frame.fragment, (node, false));
        (node, SqlFrame::Fragment(Box::new(frame)))
    }

    /// The end of partition `fragment` of a keyed stage.
    fn stage_ended(&mut self, fragment: u32, reason: &SqlEndReason) {
        let Some(stage) = self.stages.get_mut(&fragment) else { return };
        if stage.1 {
            return;
        }
        stage.1 = true;
        if let SqlEndReason::Error { code, message } = reason {
            let retryable = RETRYABLE_CODES.contains(code);
            self.fail(coded_error(*code, message.clone(), retryable));
        }
    }

    /// Opens the leaf fragment `frame` (attempt 1) on `node`, the leader of its range: the frame to send.
    pub fn open(&mut self, node: NodeId, frame: SqlFragment) -> (NodeId, SqlFrame) {
        let wire = SqlFrame::Fragment(Box::new(frame.clone()));
        self.reached.insert(node);
        self.leaves.insert(frame.fragment, Leaf { node, frame, done: false });
        (node, wire)
    }

    /// A stage other than a leaf runs on `node`: its fall ends the statement.
    pub fn inner_stage_on(&mut self, node: NodeId) {
        self.inner.insert(node);
        self.marked.insert(node);
        self.reached.insert(node);
    }

    /// The coordinator opened again elsewhere the keyed cut whose leaf fragments and partitions are `fragments`
    /// (FR-055): it follows them no more, and a node that runs none of what is left falls without ending the
    /// statement. Their nodes still hear the statement's end.
    pub fn abandon(&mut self, fragments: &BTreeSet<u32>) {
        self.leaves.retain(|fragment, _| !fragments.contains(fragment));
        self.stages.retain(|fragment, _| !fragments.contains(fragment));
        self.inner = self
            .marked
            .iter()
            .copied()
            .chain(self.stages.values().map(|&(node, _)| node))
            .collect();
    }

    /// The partitions of keyed stages that run on `node` and did not end.
    pub fn stages_on(&self, node: NodeId) -> BTreeSet<u32> {
        self.stages
            .iter()
            .filter(|(_, (on, ended))| *on == node && !*ended)
            .map(|(&fragment, _)| fragment)
            .collect()
    }

    /// Whether an end of `fragment` from `from` is the end of what the coordinator follows of it now: of a leaf, from
    /// the node that runs its current attempt while it has not ended; of a partition, from its node while it has not
    /// ended. The end of an attempt that was replaced (a leader change, a node's fall), or of a fragment of a keyed cut
    /// opened again elsewhere, is not: `SqlEnd` names no attempt, and only its node tells them apart. A retry after a
    /// retryable error may run on the same node, but that attempt ended with its error and sends no other end.
    pub fn is_current_end(&self, from: NodeId, fragment: u32) -> bool {
        if let Some(&(node, ended)) = self.stages.get(&fragment) {
            return node == from && !ended;
        }
        self.leaves.get(&fragment).is_some_and(|leaf| leaf.node == from && !leaf.done)
    }

    /// Retries made.
    pub fn retries(&self) -> u64 {
        self.retries
    }

    /// How the fragments stand.
    pub fn verdict(&self) -> Verdict {
        if let Some(error) = &self.failed {
            return Verdict::Failed(error.clone());
        }
        let done = self.leaves.values().all(|leaf| leaf.done)
            && self.stages.values().all(|&(_, ended)| ended);
        if done { Verdict::Done } else { Verdict::Running }
    }

    fn fail(&mut self, error: CodedError) {
        if self.failed.is_none() {
            self.failed = Some(error);
        }
    }

    /// A frame of one of its fragments, from `from`; `leader_of` gives the current leader of a fragment's range.
    pub fn on_frame(
        &mut self,
        from: NodeId,
        frame: &SqlFrame,
        leader_of: &dyn Fn(u32) -> Option<NodeId>,
    ) -> Vec<(NodeId, SqlFrame)> {
        match frame {
            SqlFrame::Batch(SqlBatch {
                sender,
                attempt,
                body: SqlBatchBody::Pieces(pieces),
                ..
            }) => {
                // Only the node that runs the attempt tells its pieces: the next attempt reads them as they are.
                if let Some(leaf) = self.leaves.get_mut(sender)
                    && leaf.node == from
                    && leaf.frame.attempt == *attempt
                    && leaf.frame.pieces.is_empty()
                {
                    leaf.frame.pieces = pieces.iter().map(|(_, span)| span.clone()).collect();
                }
                Vec::new()
            }
            SqlFrame::End { fragment: Some(fragment), reason, .. } => {
                if let Some(&(node, _)) = self.stages.get(fragment) {
                    // The end of a partition counts only from the node that runs it, as a leaf's does.
                    if node == from {
                        self.stage_ended(*fragment, reason);
                    }
                    return Vec::new();
                }
                let Some(leaf) = self.leaves.get_mut(fragment) else {
                    return Vec::new();
                };
                if leaf.node != from || leaf.done {
                    // The end of an attempt already replaced.
                    return Vec::new();
                }
                match reason {
                    SqlEndReason::Done => {
                        leaf.done = true;
                        Vec::new()
                    }
                    SqlEndReason::Cancelled => Vec::new(),
                    SqlEndReason::Error { code, message } => {
                        if RETRYABLE_CODES.contains(code) {
                            let node = leader_of(*fragment).unwrap_or(from);
                            // The attempt that failed ended there: it hears no end of its own.
                            self.retry(*fragment, node, false)
                        } else {
                            self.fail(coded_error(*code, message.clone(), false));
                            Vec::new()
                        }
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    /// The leader of fragment `fragment`'s range is now `node`: the next attempt runs there.
    pub fn leader_moved(&mut self, fragment: u32, node: NodeId) -> Vec<(NodeId, SqlFrame)> {
        match self.leaves.get(&fragment) {
            Some(leaf) if !leaf.done && leaf.node != node => self.retry(fragment, node, true),
            _ => Vec::new(),
        }
    }

    /// `node` is dead: its leaf fragments run again on their new leaders; a stage other than a leaf on it ends the
    /// statement.
    pub fn node_down(
        &mut self,
        node: NodeId,
        leader_of: &dyn Fn(u32) -> Option<NodeId>,
    ) -> Vec<(NodeId, SqlFrame)> {
        if self.inner.contains(&node) {
            self.fail(coded_error(
                coded::INTERNAL_ERROR,
                format!("node {} that ran a stage of the statement is down", node.0),
                true,
            ));
            return Vec::new();
        }
        let on_it: Vec<u32> = self
            .leaves
            .iter()
            .filter(|(_, leaf)| leaf.node == node && !leaf.done)
            .map(|(&fragment, _)| fragment)
            .collect();
        let mut out = Vec::new();
        for fragment in on_it {
            match leader_of(fragment) {
                Some(leader) if leader != node => out.extend(self.retry(fragment, leader, true)),
                _ => self.fail(coded_error(
                    coded::INTERNAL_ERROR,
                    format!("the range of fragment {fragment} has no leader"),
                    true,
                )),
            }
        }
        out
    }

    /// Runs `fragment` again on `node`. `old_running`: whether its current attempt may still run, and must be told
    /// to end. One that ended on its own (it answered a retryable error) is not: its node holds a frame for an
    /// endpoint nobody listens to until the next one registers it, so an end sent there would end the next attempt
    /// when it runs on the same node, without a word to the coordinator, which would then wait for it forever.
    fn retry(&mut self, fragment: u32, node: NodeId, old_running: bool) -> Vec<(NodeId, SqlFrame)> {
        let Some(leaf) = self.leaves.get_mut(&fragment) else {
            return Vec::new();
        };
        let old = leaf.node;
        let ended = done_frame(self.statement, fragment, SqlEndReason::Cancelled);
        if leaf.frame.attempt >= MAX_ATTEMPTS {
            let message = format!("fragment {fragment} failed {MAX_ATTEMPTS} attempts");
            self.fail(coded_error(coded::INTERNAL_ERROR, message, true));
            return if old_running { vec![(old, ended)] } else { Vec::new() };
        }
        leaf.frame.attempt += 1;
        leaf.node = node;
        self.reached.insert(node);
        self.retries += 1;
        crate::sql::metrics::fragment_retried();
        // The old attempt ends, and so do its chunks not whole at the receivers, which grant the next attempt.
        let mut nodes: BTreeSet<NodeId> =
            leaf.frame.outputs.iter().map(|destination| destination.node).collect();
        if old_running {
            nodes.insert(old);
        }
        let mut out: Vec<(NodeId, SqlFrame)> =
            nodes.into_iter().map(|to| (to, ended.clone())).collect();
        out.push((node, SqlFrame::Fragment(Box::new(leaf.frame.clone()))));
        out
    }

    /// `killOp`, a closed cursor, the deadline or the statement's end: every node a fragment of it was sent to gets
    /// `SqlEnd` for all of them, also one whose fragments all ended, so that it forgets the statement and drops the
    /// frames that reach it after its fragments (025 FR-025).
    pub fn kill(&mut self, reason: SqlEndReason) -> Vec<(NodeId, SqlFrame)> {
        let nodes: BTreeSet<NodeId> =
            self.reached.iter().chain(self.inner.iter()).copied().collect();
        if self.failed.is_none() {
            let (code, message) = match &reason {
                SqlEndReason::Error { code, message } => (*code, message.clone()),
                _ => (coded::INTERRUPTED, "the statement was killed".to_owned()),
            };
            self.fail(coded_error(code, message, false));
        }
        nodes
            .into_iter()
            .map(|node| {
                let frame = SqlFrame::End {
                    statement: self.statement,
                    fragment: None,
                    reason: reason.clone(),
                    counters: Bytes::default(),
                };
                (node, frame)
            })
            .collect()
    }
}
