//! A reference driver of a tree of operators, with the temporary store in memory.
//!
//! The shard drives the operators from a coroutine of the engine and executes their disk requests with the engine's
//! disk executor (FR-028, FR-035); this driver does the same in a plain loop, with the files of the temporary store in
//! memory. The tests, the simulator and a fold thread use it. It enters the statement's memory account around each
//! step, so the buffers an operator reserves are charged to its statement.

use std::collections::BTreeMap;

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
}

impl Node {
    /// An operator fed by `children`, one per input.
    pub fn new(op: Box<dyn Operator>, children: Vec<Node>) -> Self {
        let inputs = Inputs::new(op.inputs());
        assert_eq!(inputs.count(), children.len(), "{} reads {} inputs", op.name(), inputs.count());
        Self { op, inputs, children }
    }

    /// An operator with no input.
    pub fn leaf(op: Box<dyn Operator>) -> Self {
        Self::new(op, Vec::new())
    }

    /// The operator.
    pub fn op(&self) -> &dyn Operator {
        self.op.as_ref()
    }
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

/// Drives a tree of operators to its end.
pub struct Driver<'a> {
    env: &'a StatementEnv,
    budget: Box<dyn FnMut() -> Budget + 'a>,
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

    /// Steps `node` until it gives a batch or ends.
    pub fn pull(&mut self, node: &mut Node) -> Result<Option<Batch>> {
        loop {
            let mut budget = (self.budget)();
            let step = {
                let _entered = self.env.memory.enter();
                node.op.step(&mut budget, &mut node.inputs, self.env)
            };
            self.count(&budget, &step);
            match step {
                Step::Output(batch) => return Ok(Some(batch)),
                Step::NeedInput(id) => self.feed(node, id)?,
                Step::NeedIo(request) => {
                    let result = self.store.execute(request);
                    node.inputs.complete_io(result);
                }
                Step::Yield => {}
                Step::Done => return Ok(None),
                Step::Failed(error) => return Err(error),
            }
        }
    }

    fn feed(&mut self, node: &mut Node, id: InputId) -> Result<()> {
        let Some(child) = node.children.get_mut(id.0) else {
            return Err(SqlError::Internal(format!(
                "{} asked for input {} it does not have",
                node.op.name(),
                id.0
            )));
        };
        match self.pull(child)? {
            Some(batch) => node.inputs.push(id, batch),
            None => node.inputs.finish(id),
        }
        Ok(())
    }

    fn count(&mut self, budget: &Budget, step: &Step) {
        let stats = &mut self.stats;
        stats.steps += 1;
        stats.most_rows = stats.most_rows.max(budget.rows());
        stats.most_units = stats.most_units.max(budget.spent());
        if budget.spent() > budget.limit() && budget.rows() > 1 {
            stats.over_budget += 1;
        }
        match step {
            Step::Yield => stats.yields += 1,
            Step::NeedIo(_) => stats.io_requests += 1,
            _ => {}
        }
    }
}
