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

mod coordination;
mod run;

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

use run::partitioning;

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
    /// [`FragmentHost::piece_plan`] with the fragment's filters as they are now and as they come: a filter the
    /// fragment takes while the piece is read reaches the piece's scan at its next step (025 FR-052). By default the
    /// piece is planned with the filters of now only.
    fn piece_plan_live(
        &mut self,
        spec: &FragmentSpec,
        piece: &KeySpan,
        mark: Hlc,
        live: &crate::sql_filters::SharedFilters,
    ) -> Result<Node> {
        let filters = live.borrow().filters().to_vec();
        self.piece_plan(spec, piece, mark, &filters)
    }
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

/// The `SqlEnd` of `fragment` of `statement` for `error`, with the text the error was raised with: a failure a stage
/// received from a fragment below it and hands on is not wrapped once more.
pub fn end_frame(statement: u128, fragment: u32, error: &SqlError) -> SqlFrame {
    let code = code_of(error).unwrap_or(coded::INTERNAL_ERROR);
    note_fragment_error(code, error);
    SqlFrame::End {
        statement,
        fragment: Some(fragment),
        reason: SqlEndReason::Error { code, message: coded::message_of(error) },
        counters: Bytes::default(),
    }
}

/// Fragments and partitions of this node that ended with an error, since the node started.
static FRAGMENT_ERRORS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The code and message of the last of them.
static LAST_FRAGMENT_ERROR: std::sync::Mutex<Option<(i32, String)>> = std::sync::Mutex::new(None);

fn note_fragment_error(code: i32, error: &SqlError) {
    FRAGMENT_ERRORS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut last = LAST_FRAGMENT_ERROR.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *last = Some((code, error.to_string()));
}

/// How many fragments and partitions of this node ended with an error since it started, and the code and message of
/// the last one (`serverStatus.sql.fragmentErrors`): a leaf that a coordinator placed here and that ended at once
/// shows here, where `serverStatus.sql.fragments`, which counts those running, never sees it.
pub fn fragment_errors() -> (u64, Option<(i32, String)>) {
    let last =
        LAST_FRAGMENT_ERROR.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    (FRAGMENT_ERRORS.load(std::sync::atomic::Ordering::Relaxed), last)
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
    /// The same filters, shared with the piece it reads here: one that comes while the piece is read reaches its scan.
    live: crate::sql_filters::SharedFilters,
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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::datatypes::{DataType, Field, Schema};

    use super::*;

    /// A fragment that ended with a code of the reference's table keeps that code's name in the statement's error:
    /// a leaf refused by its overloaded range ended the operators' `op_window` at scale 1 on one core with code 262
    /// and `codeName` `InternalError` (025 T084, run of 02-12-2026), where 262 is `ExceededTimeLimit`.
    #[test]
    fn a_fragment_s_code_keeps_its_own_name_in_the_statement_s_error() {
        let overloaded = coordination::coded_error(262, "the range is overloaded".into(), false);
        assert_eq!((overloaded.code, overloaded.name), (262, "ExceededTimeLimit"));
        let timeout =
            coordination::coded_error(89, "the range did not answer in time".into(), false);
        assert_eq!(timeout.name, "NetworkTimeout");
        assert_eq!(coordination::coded_error(424_242, "x".into(), false).name, "InternalError");
        assert_eq!(coordination::coded_error(10107, "x".into(), true).name, "RetryableError");
        assert_eq!(coordination::coded_error(239, "x".into(), false).name, "SnapshotTooOld");
    }

    #[test]
    fn a_fragment_that_ends_with_an_error_is_counted_with_its_code_and_message() {
        let (before, _) = fragment_errors();
        let error = SqlError::Internal("the replica refused the mark".into());
        let frame = end_frame(7, 3, &error);
        assert!(matches!(frame, SqlFrame::End { fragment: Some(3), .. }), "{frame:?}");
        let (after, last) = fragment_errors();
        // Other tests of this binary may end fragments meanwhile: at least this one counted.
        assert!(after > before, "{before} -> {after}");
        let (code, message) = last.expect("a last error");
        if after == before + 1 {
            assert_eq!(code, coded::INTERNAL_ERROR);
            assert!(message.contains("the replica refused the mark"), "{message}");
        }
    }

    fn out(kind: OutKind, keys: Vec<ExprSpec>) -> OutSpec {
        OutSpec { kind, keys, destinations: Vec::new() }
    }

    fn schema() -> SchemaRef {
        Rc::new(Schema::new(vec![
            Field::new("a", DataType::Int64, true),
            Field::new("b", DataType::Utf8, true),
        ]))
    }

    #[test]
    fn a_failed_piece_keeps_its_code_or_is_an_internal_error() {
        let coded_failure = coded::exceeded_memory_limit("over");
        match piece_failed(3, &coded_failure) {
            PieceOut::Failed { piece, error } => {
                assert_eq!((piece, error.code), (3, coded::EXCEEDED_MEMORY_LIMIT));
            }
            _ => panic!("not a failure"),
        }
        match piece_failed(4, &SqlError::Plan("no column".into())) {
            PieceOut::Failed { piece, error } => {
                assert_eq!(
                    (piece, error.code, error.name),
                    (4, coded::INTERNAL_ERROR, "InternalError")
                );
                assert!(!error.retryable);
                assert!(error.message.contains("no column"), "{}", error.message);
            }
            _ => panic!("not a failure"),
        }
    }

    #[test]
    fn every_sender_of_a_statement_takes_the_same_seed_from_both_halves_of_its_number() {
        assert_eq!(statement_seed(0), 0);
        assert_eq!(statement_seed(5), 5);
        assert_eq!(statement_seed(5_u128 << 64), 5);
        assert_eq!(statement_seed((5_u128 << 64) | 5), 0, "the halves cancel");
        assert_eq!(statement_seed(u128::MAX), 0);
    }

    #[test]
    fn the_end_of_a_failed_fragment_carries_its_code_or_internal_error() {
        let SqlFrame::End { fragment, reason, .. } = end_frame(9, 2, &coded::interrupted("killed"))
        else {
            panic!("not an end")
        };
        assert_eq!(fragment, Some(2));
        assert!(matches!(reason, SqlEndReason::Error { code: coded::INTERRUPTED, .. }));
        let SqlFrame::End { reason, .. } = end_frame(9, 2, &SqlError::Plan("x".into())) else {
            panic!("not an end")
        };
        assert!(matches!(reason, SqlEndReason::Error { code: coded::INTERNAL_ERROR, .. }));
    }

    #[test]
    fn a_stage_that_hands_on_a_failure_it_received_sends_the_text_the_failure_was_raised_with() {
        let raised = SqlError::Plan("Tdigest max_size value must be a literal".into());
        // What a stage holds after a fragment below it ended with that error.
        let received = SqlError::External(Box::new(CodedError {
            code: coded::INTERNAL_ERROR,
            name: "InternalError",
            message: raised.to_string(),
            retryable: false,
        }));
        let SqlFrame::End { reason, .. } = end_frame(9, 2, &received) else { panic!("not an end") };
        let SqlEndReason::Error { code, message } = reason else { panic!("not an error") };
        assert_eq!((code, message), (coded::INTERNAL_ERROR, raised.to_string()));
    }

    #[test]
    fn the_next_tick_of_the_last_logical_mark_moves_to_the_next_physical_one() {
        let mark = Hlc { physical: 7, logical: 3 };
        assert_eq!(next_tick(mark), Hlc { physical: 7, logical: 4 });
        let last = Hlc { physical: u64::MAX, logical: u32::MAX };
        assert_eq!(next_tick(last), Hlc { physical: u64::MAX, logical: 0 }, "it saturates");
    }

    #[test]
    fn each_kind_of_output_spreads_its_rows_as_its_name_says() {
        assert_eq!(
            partitioning_of(&out(OutKind::Gather, Vec::new()), &schema()).ok(),
            Some(Partitioning::Gather)
        );
        assert_eq!(
            partitioning_of(&out(OutKind::Broadcast, Vec::new()), &schema()).ok(),
            Some(Partitioning::Broadcast)
        );
        assert_eq!(
            partitioning_of(&out(OutKind::Local(2), Vec::new()), &schema()).ok(),
            Some(Partitioning::To { partition: 2 })
        );
        let keys = vec![ExprSpec::Column("b".into()), ExprSpec::Column("a".into())];
        assert_eq!(
            partitioning_of(&out(OutKind::Hash, keys.clone()), &schema()).ok(),
            Some(Partitioning::Hash { keys: vec![1, 0] })
        );
        assert_eq!(
            partitioning_of(&out(OutKind::HashNullAware, keys), &schema()).ok(),
            Some(Partitioning::HashNullAware { keys: vec![1, 0] })
        );
    }

    #[test]
    fn a_hash_key_that_is_no_column_of_the_batches_is_refused() {
        let missing = out(OutKind::Hash, vec![ExprSpec::Column("z".into())]);
        assert!(partitioning_of(&missing, &schema()).is_err());
        let computed = out(
            OutKind::Hash,
            vec![ExprSpec::Literal(teseladb_sqlexec::fragment::Literal::Int64(1))],
        );
        let error = partitioning_of(&computed, &schema()).expect_err("not a column");
        assert_eq!(code_of(&error), Some(coded::COMMAND_NOT_SUPPORTED));
    }

    #[test]
    fn the_errors_of_fragments_take_the_names_of_their_codes() {
        let name = |code: i32, retryable: bool| {
            coordination::coded_error(code, "m".into(), retryable).name
        };
        assert_eq!(name(coded::MAX_TIME_MS_EXPIRED, false), "MaxTimeMSExpired");
        assert_eq!(name(coded::INTERRUPTED, false), "Interrupted");
        assert_eq!(name(coded::EXCEEDED_MEMORY_LIMIT, false), "ExceededMemoryLimit");
        assert_eq!(name(coded::COMMAND_NOT_SUPPORTED, false), "CommandNotSupported");
        assert_eq!(name(coded::OUT_OF_DISK_SPACE, false), "OutOfDiskSpace");
        assert_eq!(name(13, false), "Unauthorized");
        assert_eq!(name(239, false), "SnapshotTooOld");
        assert_eq!(name(10107, true), "RetryableError");
        // Not retried, a known code keeps its own name: a code with another name is no reply of the reference.
        assert_eq!(name(10107, false), "NotWritablePrimary");
        assert_eq!(name(424_242, false), "InternalError");
        assert!(coordination::coded_error(6, "m".into(), true).retryable);
    }
}
