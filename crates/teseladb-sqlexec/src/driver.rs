//! A reference driver of a tree of operators, with the temporary store in memory.
//!
//! The shard drives the operators from a coroutine of the engine and executes their disk requests with the engine's
//! disk executor (FR-028, FR-035); this driver does the same in a plain loop, with the files of the temporary store in
//! memory. The tests, the simulator and a fold thread use it. It enters the statement's memory account around each
//! step, so the buffers an operator reserves are charged to its statement.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_sqlplan::common::{Result, SqlError};

use crate::budget::Budget;
use crate::error;
use crate::operator::{
    Batch, InputId, Inputs, IoRequest, IoResult, Operator, SPILL_CHUNK_BYTES, StatementEnv, Step,
};

/// An operator with the operators that feed its inputs.
#[derive(Debug)]
pub struct Node {
    op: Box<dyn Operator>,
    inputs: Inputs,
    children: Vec<Node>,
    probe: Option<Probe>,
}

impl Node {
    /// An operator fed by `children`, one per input.
    pub fn new(op: Box<dyn Operator>, children: Vec<Node>) -> Self {
        let inputs = Inputs::new(op.inputs());
        assert_eq!(inputs.count(), children.len(), "{} reads {} inputs", op.name(), inputs.count());
        Self { op, inputs, children, probe: None }
    }

    /// An operator with no input.
    pub fn leaf(op: Box<dyn Operator>) -> Self {
        Self::new(op, Vec::new())
    }

    /// The operator.
    pub fn op(&self) -> &dyn Operator {
        self.op.as_ref()
    }

    /// This tree with its steps counted in `stats` as those of operator `operator` of a plan (`EXPLAIN ANALYZE`):
    /// the root gives the operator's rows and batches, every node of the tree not counted yet adds its steps, its
    /// time and its spilled bytes.
    #[must_use]
    pub fn counted(mut self, stats: &Rc<PlanStats>, operator: usize) -> Self {
        self.probe_all(stats, operator, true);
        self
    }

    /// This tree with each of its nodes counted in `stats` as its own operator, numbered after the operators of its
    /// inputs (each node after its children, in their order) from 0: what a leaf fragment counts of the chain it runs
    /// (the reader, the filter, the projection, the partial half, the limit) and sends its coordinator for
    /// `EXPLAIN ANALYZE` (FR-039). A node already counted keeps its number and takes none.
    #[must_use]
    pub fn counted_each(mut self, stats: &Rc<PlanStats>) -> Self {
        let mut next = 0;
        self.probe_each(stats, &mut next);
        self
    }

    fn probe_each(&mut self, stats: &Rc<PlanStats>, next: &mut usize) {
        for child in &mut self.children {
            child.probe_each(stats, next);
        }
        if self.probe.is_none() {
            self.probe = Some(Probe { stats: Rc::clone(stats), operator: *next, top: true });
            *next += 1;
        }
    }

    fn probe_all(&mut self, stats: &Rc<PlanStats>, operator: usize, top: bool) {
        if self.probe.is_some() {
            return;
        }
        self.probe = Some(Probe { stats: Rc::clone(stats), operator, top });
        for child in &mut self.children {
            child.probe_all(stats, operator, false);
        }
    }
}

/// What one operator of a plan did (`EXPLAIN ANALYZE`, FR-039): over all the nodes it was built into.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OperatorStats {
    /// Rows it gave.
    pub rows: u64,
    /// Batches it gave.
    pub batches: u64,
    /// Times it was stepped.
    pub steps: u64,
    /// Microseconds it ran, as the driver's clock measured them; 0 for a driver without a clock.
    pub time_micros: u64,
    /// Bytes it spilled to disk.
    pub spilled_bytes: u64,
    /// Blocks its scan ruled out by their zone maps.
    pub blocks_pruned: u64,
    /// Archived files its scan ruled out by their manifest's bounds without opening them (025 FR-067).
    pub files_pruned: u64,
}

impl OperatorStats {
    /// The sum of `self` and `other`.
    #[must_use]
    pub fn plus(&self, other: &Self) -> Self {
        Self {
            rows: self.rows + other.rows,
            batches: self.batches + other.batches,
            steps: self.steps + other.steps,
            time_micros: self.time_micros + other.time_micros,
            spilled_bytes: self.spilled_bytes + other.spilled_bytes,
            blocks_pruned: self.blocks_pruned + other.blocks_pruned,
            files_pruned: self.files_pruned + other.files_pruned,
        }
    }
}

/// What the operators of a plan did, by their number in the plan; filled by the steps of the trees built with
/// [`Node::counted`].
#[derive(Debug, Default)]
pub struct PlanStats {
    by_operator: RefCell<Vec<OperatorStats>>,
}

impl PlanStats {
    /// What operator `operator` did.
    pub fn get(&self, operator: usize) -> OperatorStats {
        self.by_operator.borrow().get(operator).copied().unwrap_or_default()
    }

    /// What every operator did, by its number.
    pub fn all(&self) -> Vec<OperatorStats> {
        self.by_operator.borrow().clone()
    }

    fn update(&self, operator: usize, change: impl FnOnce(&mut OperatorStats)) {
        let mut all = self.by_operator.borrow_mut();
        if all.len() <= operator {
            all.resize(operator + 1, OperatorStats::default());
        }
        change(&mut all[operator]);
    }
}

/// Where the steps of a node are counted.
#[derive(Debug)]
struct Probe {
    stats: Rc<PlanStats>,
    operator: usize,
    /// Whether the node is the root of its operator's tree, whose batches are the operator's.
    top: bool,
}

/// The files of a statement's temporary store, in memory.
#[derive(Debug, Default)]
pub struct MemorySpillStore {
    files: BTreeMap<u64, Vec<Vec<u8>>>,
    /// The bytes written.
    pub written_bytes: u64,
    /// The largest chunk written or read.
    pub largest_chunk: usize,
    /// The most files open at once.
    pub most_files: usize,
    /// With `Some(bytes)`, a write that would take the store past `bytes` fails with `OutOfDiskSpace`.
    pub disk_bytes: Option<u64>,
}

impl MemorySpillStore {
    /// The files open now.
    pub fn open_files(&self) -> usize {
        self.files.len()
    }

    /// The bytes the open files hold.
    pub fn held_bytes(&self) -> u64 {
        self.files.values().flatten().map(|chunk| chunk.len() as u64).sum()
    }

    /// Executes a disk request.
    pub fn execute(&mut self, request: IoRequest) -> IoResult {
        match request {
            IoRequest::SpillWrite { file, chunk } => {
                if chunk.len() > SPILL_CHUNK_BYTES {
                    return IoResult::Failed {
                        code: error::INTERNAL_ERROR,
                        message: format!(
                            "a chunk of {} bytes is over the limit of a spill chunk",
                            chunk.len()
                        ),
                    };
                }
                if self.disk_bytes.is_some_and(|disk| self.held_bytes() + chunk.len() as u64 > disk)
                {
                    return IoResult::Failed {
                        code: error::OUT_OF_DISK_SPACE,
                        message: "the temporary store is full".to_owned(),
                    };
                }
                self.largest_chunk = self.largest_chunk.max(chunk.len());
                self.written_bytes += chunk.len() as u64;
                let chunks = self.files.entry(file.0).or_default();
                chunks.push(chunk);
                self.most_files = self.most_files.max(self.files.len());
                IoResult::Written { file, chunk: (self.files[&file.0].len() - 1) as u32 }
            }
            IoRequest::SpillRead { file, chunk } => {
                match self.files.get(&file.0).and_then(|chunks| chunks.get(chunk as usize)) {
                    Some(bytes) => {
                        self.largest_chunk = self.largest_chunk.max(bytes.len());
                        IoResult::Bytes(bytes.clone())
                    }
                    None => IoResult::Failed {
                        code: error::INTERNAL_ERROR,
                        message: format!("no chunk {chunk} in spill file {}", file.0),
                    },
                }
            }
            IoRequest::SpillDelete { file } => {
                self.files.remove(&file.0);
                IoResult::Deleted
            }
            IoRequest::ArchiveRead { file, .. } => IoResult::Failed {
                code: error::INTERNAL_ERROR,
                message: format!("no archive file {file}"),
            },
        }
    }
}

/// What the steps of a run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StepStats {
    /// The steps taken.
    pub steps: u64,
    /// The steps that yielded.
    pub yields: u64,
    /// The steps that asked for a disk operation.
    pub io_requests: u64,
    /// The most rows one step charged.
    pub most_rows: u64,
    /// The most units one step spent.
    pub most_units: u64,
    /// The steps that spent more than their budget on more than one row: none, if every operator cuts in time.
    pub over_budget: u64,
}

/// What one step of a tree did, as [`Stepper::advance`] tells it.
#[derive(Debug)]
pub enum Advance {
    /// The root gave a batch.
    Batch(Batch),
    /// The root ended.
    Done,
    /// An operator below the root stepped, or the root yielded or asked for a disk operation: call again.
    Stepped(StepKind),
}

/// What one step of a tree did, as [`Stepper::advance_to_io`] tells it.
#[derive(Debug)]
pub enum Stepping {
    /// What [`Stepper::advance`] tells.
    Advanced(Advance),
    /// The operator whose turn it is asked for this disk operation: its result goes to [`Stepper::complete_io`].
    Io(IoRequest),
}

/// What the step of one operator answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// A batch.
    Output,
    /// A batch of one of its inputs.
    NeedInput,
    /// A disk operation, done before the next step.
    NeedIo,
    /// Its budget ran out.
    Yield,
    /// Its end.
    Done,
}

/// Steps a tree of operators one operator step at a time, so that whoever drives it can give the core back between
/// two steps (FR-028): the shard's coroutine yields to the engine, a plain loop calls again. It keeps which operator
/// steps next; the tree, the environment, the budget and the disk are the caller's at each call.
#[derive(Debug, Default)]
pub struct Stepper {
    /// The inputs taken from the root down to the operator that steps next.
    path: Vec<usize>,
    /// The path of the operator that stepped last, whose time [`Stepper::charge`] adds.
    stepped: Vec<usize>,
}

impl Stepper {
    /// A stepper at the root of its tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// The name of the operator that steps next.
    pub fn operator(&self, root: &Node) -> &'static str {
        self.path.iter().fold(root, |node, &i| &node.children[i]).op.name()
    }

    /// Takes one step of the operator whose turn it is, with `budget`; a disk operation it asks for is done by `io`
    /// and its result handed to the operator's next step.
    ///
    /// # Errors
    ///
    /// The error an operator failed with, or an input asked for that the operator does not have.
    pub fn advance(
        &mut self,
        root: &mut Node,
        env: &StatementEnv,
        budget: &mut Budget,
        io: &mut dyn FnMut(IoRequest) -> IoResult,
    ) -> Result<Advance> {
        match self.advance_to_io(root, env, budget)? {
            Stepping::Advanced(advance) => Ok(advance),
            Stepping::Io(request) => {
                self.complete_io(root, io(request));
                Ok(Advance::Stepped(StepKind::NeedIo))
            }
        }
    }

    /// [`Stepper::advance`] for a driver that does its disk operations asynchronously (the shard's coroutine, which
    /// waits for the engine's disk executor without blocking the core): a disk operation the operator asks for is
    /// given back, and its result goes to [`Stepper::complete_io`] before the next call.
    ///
    /// # Errors
    ///
    /// The error an operator failed with, or an input asked for that the operator does not have.
    pub fn advance_to_io(
        &mut self,
        root: &mut Node,
        env: &StatementEnv,
        budget: &mut Budget,
    ) -> Result<Stepping> {
        self.stepped.clone_from(&self.path);
        let node = descend(root, &self.path);
        let step = {
            let _entered = env.memory.enter();
            node.op.step(budget, &mut node.inputs, env)
        };
        let step = match step {
            // Faulty variant (025 FR-039, EXPLAIN ANALYZE): a counted operator gives its batches without their last
            // row; the counters must never change the rows, and the simulator's `sql-exchange` workload, which
            // counts some statements, catches it.
            Step::Output(batch)
                if cfg!(teseladb_bug = "sql_analyze_changes_rows")
                    && node.probe.is_some()
                    && batch.num_rows() > 1 =>
            {
                Step::Output(batch.slice(0, batch.num_rows() - 1))
            }
            step => step,
        };
        if let Some(probe) = &node.probe {
            let pruned = node.op.blocks_pruned();
            let files = node.op.files_pruned();
            probe.stats.update(probe.operator, |stats| {
                stats.steps += 1;
                stats.blocks_pruned = stats.blocks_pruned.max(pruned);
                stats.files_pruned = stats.files_pruned.max(files);
                match &step {
                    Step::Output(batch) if probe.top => {
                        stats.batches += 1;
                        stats.rows += batch.num_rows() as u64;
                    }
                    Step::NeedIo(IoRequest::SpillWrite { chunk, .. }) => {
                        stats.spilled_bytes += chunk.len() as u64;
                    }
                    _ => {}
                }
            });
        }
        let advanced = |advance: Advance| -> Result<Stepping> { Ok(Stepping::Advanced(advance)) };
        match step {
            Step::Output(batch) => match self.path.pop() {
                None => advanced(Advance::Batch(batch)),
                Some(id) => {
                    descend(root, &self.path).inputs.push(InputId(id), batch);
                    advanced(Advance::Stepped(StepKind::Output))
                }
            },
            Step::Done => match self.path.pop() {
                None => advanced(Advance::Done),
                Some(id) => {
                    descend(root, &self.path).inputs.finish(InputId(id));
                    advanced(Advance::Stepped(StepKind::Done))
                }
            },
            Step::NeedInput(id) => {
                if id.0 >= node.children.len() {
                    return Err(SqlError::Internal(format!(
                        "{} asked for input {} it does not have",
                        node.op.name(),
                        id.0
                    )));
                }
                self.path.push(id.0);
                advanced(Advance::Stepped(StepKind::NeedInput))
            }
            // The operator that asked keeps its turn: its next step takes the result.
            Step::NeedIo(request) => Ok(Stepping::Io(request)),
            Step::Yield => advanced(Advance::Stepped(StepKind::Yield)),
            Step::Failed(error) => Err(error),
        }
    }

    /// Hands `result`, that of the disk operation [`Stepper::advance_to_io`] gave, to the operator that asked for it.
    pub fn complete_io(&self, root: &mut Node, result: IoResult) {
        descend(root, &self.path).inputs.complete_io(result);
    }

    /// Adds `micros` to the time of the operator that stepped last, when its steps are counted
    /// ([`Node::counted`]): the driver that has a clock measures each step and charges it here.
    pub fn charge(&self, root: &Node, micros: u64) {
        let node = self.stepped.iter().try_fold(root, |node, &i| node.children.get(i));
        if let Some(probe) = node.and_then(|node| node.probe.as_ref()) {
            probe.stats.update(probe.operator, |stats| stats.time_micros += micros);
        }
    }
}

/// The operator `path` leads to from `root`.
fn descend<'n>(root: &'n mut Node, path: &[usize]) -> &'n mut Node {
    path.iter().fold(root, |node, &i| &mut node.children[i])
}

/// Drives a tree of operators to its end.
pub struct Driver<'a> {
    env: &'a StatementEnv,
    budget: Box<dyn FnMut() -> Budget + 'a>,
    stepper: Stepper,
    /// The temporary store.
    pub store: MemorySpillStore,
    /// What the steps did.
    pub stats: StepStats,
}

impl std::fmt::Debug for Driver<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Driver").field("store", &self.store).field("stats", &self.stats).finish()
    }
}

impl<'a> Driver<'a> {
    /// A driver that gives each step the budget `budget` makes.
    pub fn new(env: &'a StatementEnv, budget: impl FnMut() -> Budget + 'a) -> Self {
        Self {
            env,
            budget: Box::new(budget),
            stepper: Stepper::new(),
            store: MemorySpillStore::default(),
            stats: StepStats::default(),
        }
    }

    /// A driver that gives each step `units` units.
    pub fn with_units(env: &'a StatementEnv, units: u64) -> Self {
        Self::new(env, move || Budget::new(units))
    }

    /// Runs the tree to its end and gives every batch of its root.
    pub fn run(&mut self, root: &mut Node) -> Result<Vec<Batch>> {
        let mut out = Vec::new();
        while let Some(batch) = self.pull(root)? {
            out.push(batch);
        }
        Ok(out)
    }

    /// Steps the tree under `root` until `root` gives a batch or ends. A driver drives one tree: it keeps which of
    /// its operators steps next between calls.
    pub fn pull(&mut self, root: &mut Node) -> Result<Option<Batch>> {
        loop {
            let mut budget = (self.budget)();
            let store = &mut self.store;
            let advance = self
                .stepper
                .advance(root, self.env, &mut budget, &mut |request| store.execute(request))?;
            let kind = match advance {
                Advance::Batch(batch) => {
                    self.stats.count(&budget, StepKind::Output);
                    return Ok(Some(batch));
                }
                Advance::Done => {
                    self.stats.count(&budget, StepKind::Done);
                    return Ok(None);
                }
                Advance::Stepped(kind) => kind,
            };
            self.stats.count(&budget, kind);
        }
    }
}

impl StepStats {
    /// Counts a step that spent `budget` and answered `kind`.
    pub fn count(&mut self, budget: &Budget, kind: StepKind) {
        self.steps += 1;
        self.most_rows = self.most_rows.max(budget.rows());
        self.most_units = self.most_units.max(budget.spent());
        if budget.spent() > budget.limit() && budget.rows() > 1 {
            self.over_budget += 1;
        }
        match kind {
            StepKind::Yield => self.yields += 1,
            StepKind::NeedIo => self.io_requests += 1,
            StepKind::Output | StepKind::NeedInput | StepKind::Done => {}
        }
    }
}
