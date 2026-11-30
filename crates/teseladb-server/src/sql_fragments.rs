//! The leaf fragments of a statement and their attempts (025 FR-024, FR-025, FR-044, FR-052, FR-055, FR-086,
//! contract `exchange-frames.md`), as two state machines without I/O.
//!
//! - [`FragmentRun`] runs on the node that holds a range: it opens from an `SqlFragment` (the node checks the
//!   specification against its catalogue and authorizes the user with its own state, [`FragmentHost::admit`]), cuts
//!   its range into pieces at the statement's mark (or takes the pieces of the first attempt on a retry), tells the
//!   coordinator its pieces in its first `SqlBatch`, then runs one piece at a time into the exchange's sender: a
//!   piece's batches go to their partitions and each piece ends with its mark in every partition. It asks for no
//!   piece while its sender has no credit. Dynamic filters (`SqlFilter`) apply to what it still reads. It ends on
//!   `SqlEnd`, when the statement's deadline passes and when the coordinator's node is dead (007 liveness), and it
//!   tells the coordinator its end. It does not take a place in the node's queue of statements (FR-038): the
//!   coordinator's statement holds it.
//! - [`Coordination`] runs with the statement on the coordinator: it opens each leaf fragment on the node of its
//!   range and keeps its pieces; when the leader of a range changes, its node falls or the fragment fails with a
//!   retryable error, it ends the old attempt and opens the next on the new leader, at the same mark and with the
//!   same pieces, so the receivers (which take each chunk once, from the attempt that completes it first) see no row
//!   twice and lose none. After [`MAX_ATTEMPTS`] attempts, or when a node that runs a stage other than a leaf
//!   falls, the statement ends with a `RetryableError`. `killOp` and the deadline end every fragment with
//!   `SqlEnd`.
//!
//! The seam with the node is [`FragmentHost`]; with the command path, [`Coordination`] (see `lanes/B5-frag.md`).

use std::collections::{BTreeMap, BTreeSet};

use teseladb_columns::datatypes::SchemaRef;
use teseladb_io::peer::{KeySpan, SqlBatch, SqlBatchBody, SqlEndReason, SqlFragment, SqlFrame};
use teseladb_keys::Hlc;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::driver::{Advance, MemorySpillStore, Node, Stepper};
use teseladb_sqlexec::error::{self as coded, CodedError, code_of};
use teseladb_sqlexec::exchange::{ExchangeSender, Partitioning};
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec, OutKind};
use teseladb_sqlexec::fragment_mark::fragment_read_mark;
use teseladb_sqlexec::operator::{IoRequest, IoResult, StatementEnv};
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_types::{Bytes, NodeId};

use crate::sql_exchange::{MAX_FRAME_ROWS_BYTES, batch_to_wire};
use crate::sql_filters::DynamicFilter;

/// Attempts of a leaf fragment before its statement ends with a `RetryableError`.
pub const MAX_ATTEMPTS: u8 = 3;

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
    Ok(match spec.out.kind {
        OutKind::Gather => Partitioning::Gather,
        OutKind::Broadcast => Partitioning::Broadcast,
        OutKind::Hash => {
            let keys = spec
                .out
                .keys
                .iter()
                .map(|key| match key {
                    ExprSpec::Column(name) => Ok(schema.index_of(name)?),
                    _ => Err(coded::not_supported("a hash key of a fragment that is not a column")),
                })
                .collect::<Result<Vec<_>>>()?;
            Partitioning::Hash { keys }
        }
    })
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
        })
    }

    /// The same fragment, its operators spilling to `store` (the node's temporary store on the shard it runs on).
    #[must_use]
    pub fn with_spill(mut self, store: Box<dyn FragmentSpill>) -> Self {
        self.store.clear();
        self.store = store;
        self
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
                self.filters.push(DynamicFilter::decode(column, filter)?);
            }
            SqlFrame::End { .. } => self.ended = Some(Outcome::Cancelled),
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
        self.ended = Some(outcome.clone());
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
        if !host.is_alive(self.coordinator) {
            return self.end(Outcome::Cancelled);
        }
        if !self.announced {
            self.announced = true;
            out.push((self.coordinator, self.pieces_frame()));
        }
        self.flush(out);
        if self.finished {
            if self.sender.waiting_frames() > 0 {
                return Progress::Waiting;
            }
            let done = done_frame(self.frame.statement, self.frame.fragment, SqlEndReason::Done);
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
        if self.current.is_none() {
            if self.next_piece == self.pieces.len() {
                self.sender.finish();
                self.finished = true;
                return Ok(Progress::Working);
            }
            if !self.sender.wants_chunks() {
                return Ok(Progress::Waiting);
            }
            let number = self.next_piece as u32;
            let piece = &self.pieces[self.next_piece];
            let root = host.piece_plan(&self.spec, piece, self.mark, &self.filters)?;
            self.next_piece += 1;
            self.current = Some(Current { number, root, stepper: Stepper::new() });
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
        crate::sql::metrics::step(operator, start.elapsed(), allowed);
        match advanced {
            Advance::Batch(batch) => {
                let mut batch = batch;
                for filter in &self.filters {
                    batch = filter.apply(&batch)?;
                }
                self.sender.push(current.number, &batch)?;
            }
            Advance::Done => {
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
    /// The partitions of keyed stages (T225), by their fragment number: the node each runs on and whether it ended.
    stages: BTreeMap<u32, (NodeId, bool)>,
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
            stages: BTreeMap::new(),
            failed: None,
            retries: 0,
        }
    }

    /// Opens a partition of a keyed stage, `frame` (its spec a `StageSpec`), on `node`: the frame to send. It is not
    /// retried: its node falling or its error ends the statement (`RetryableError` when the error is one).
    pub fn open_stage(&mut self, node: NodeId, frame: SqlFragment) -> (NodeId, SqlFrame) {
        self.inner.insert(node);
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
        self.leaves.insert(frame.fragment, Leaf { node, frame, done: false });
        (node, wire)
    }

    /// A stage other than a leaf runs on `node`: its fall ends the statement.
    pub fn inner_stage_on(&mut self, node: NodeId) {
        self.inner.insert(node);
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
                if let Some(leaf) = self.leaves.get_mut(sender)
                    && leaf.frame.attempt == *attempt
                    && leaf.frame.pieces.is_empty()
                {
                    leaf.frame.pieces = pieces.iter().map(|(_, span)| span.clone()).collect();
                }
                Vec::new()
            }
            SqlFrame::End { fragment: Some(fragment), reason, .. } => {
                if self.stages.contains_key(fragment) {
                    self.stage_ended(*fragment, reason);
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
                            self.retry(*fragment, node)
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
            Some(leaf) if !leaf.done && leaf.node != node => self.retry(fragment, node),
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
                Some(leader) if leader != node => out.extend(self.retry(fragment, leader)),
                _ => self.fail(coded_error(
                    coded::INTERNAL_ERROR,
                    format!("the range of fragment {fragment} has no leader"),
                    true,
                )),
            }
        }
        out
    }

    fn retry(&mut self, fragment: u32, node: NodeId) -> Vec<(NodeId, SqlFrame)> {
        let Some(leaf) = self.leaves.get_mut(&fragment) else {
            return Vec::new();
        };
        let old = leaf.node;
        let ended = done_frame(self.statement, fragment, SqlEndReason::Cancelled);
        if leaf.frame.attempt >= MAX_ATTEMPTS {
            let message = format!("fragment {fragment} failed {MAX_ATTEMPTS} attempts");
            self.fail(coded_error(coded::INTERNAL_ERROR, message, true));
            return vec![(old, ended)];
        }
        leaf.frame.attempt += 1;
        leaf.node = node;
        self.retries += 1;
        // The old attempt ends, and so do its chunks not whole at the receivers, which grant the next attempt.
        let mut nodes: BTreeSet<NodeId> =
            leaf.frame.outputs.iter().map(|destination| destination.node).collect();
        nodes.insert(old);
        let mut out: Vec<(NodeId, SqlFrame)> =
            nodes.into_iter().map(|to| (to, ended.clone())).collect();
        out.push((node, SqlFrame::Fragment(Box::new(leaf.frame.clone()))));
        out
    }

    /// `killOp`, a closed cursor or the deadline: every node with a fragment gets `SqlEnd` for all of them.
    pub fn kill(&mut self, reason: SqlEndReason) -> Vec<(NodeId, SqlFrame)> {
        let nodes: BTreeSet<NodeId> = self
            .leaves
            .values()
            .filter(|leaf| !leaf.done)
            .map(|leaf| leaf.node)
            .chain(self.inner.iter().copied())
            .collect();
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
