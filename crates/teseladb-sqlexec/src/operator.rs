//! The operator as a state machine with one entry, `step` (025 FR-027, `contracts/operator-api.md`).
//!
//! An operator does no I/O, reads no clock and holds no waker. Whoever drives it, a coroutine of the engine on a
//! reactor or a plain loop on a fold thread, gives it a [`Budget`], the batches it already received in [`Inputs`]
//! and the [`StatementEnv`], and the operator answers with a [`Step`]: a batch, a request for a batch of one of its
//! inputs, a request for a disk operation, a yield when it spent its budget, its end or its failure. The same
//! operator with the same input and environment gives the same batches in the same order under any sequence of
//! budgets.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::time::{DateTime, Utc};
pub use teseladb_sqlfn::env::StatementEnv as FunctionEnv;
use teseladb_sqlplan::common::SqlError;

use crate::budget::Budget;

/// A batch: columns of the same number of rows, at most `sqlBatchRows` of them.
pub type Batch = RecordBatch;

/// The rows of a batch on a reactor (FR-029): those of a run of column blocks (010 FR-033), which a scan gives as
/// one batch, so the operator after it takes it as it comes. An operator still cuts a batch to what its step's
/// budget pays for. With 1,024 rows the 13 operator queries took 14 % longer (025 campaign, series `b1-rows-*`).
pub const REACTOR_BATCH_ROWS: usize = 8192;
/// The rows of a batch on a fold thread and on a dedicated node (FR-029).
pub const FOLD_BATCH_ROWS: usize = 8192;
/// What an operator may hold before it spills, `sqlStatementMemoryLimitBytes` (FR-034).
pub const OPERATOR_MEMORY_LIMIT: usize = 100 * 1024 * 1024;
/// The largest piece of a spill written or read in one request (FR-035, operator contract).
pub const SPILL_CHUNK_BYTES: usize = 1024 * 1024;

/// Which input of an operator a request names, from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InputId(pub usize);

/// A file of the statement's temporary store, numbered by the statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpillFile(pub u64);

/// A disk operation an operator asks its driver for; the result comes back in [`Inputs`] at the next step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoRequest {
    /// Appends a chunk of at most [`SPILL_CHUNK_BYTES`] to a file of the temporary store.
    SpillWrite {
        /// The file.
        file: SpillFile,
        /// The bytes of the chunk.
        chunk: Vec<u8>,
    },
    /// Reads the chunk number `chunk` of a file of the temporary store.
    SpillRead {
        /// The file.
        file: SpillFile,
        /// The number of the chunk, from 0.
        chunk: u32,
    },
    /// Removes a file of the temporary store.
    SpillDelete {
        /// The file.
        file: SpillFile,
    },
    /// Reads a range of a file of the archive.
    ArchiveRead {
        /// The key of the file in the archive.
        file: Rc<str>,
        /// Where the range starts.
        offset: u64,
        /// How many bytes it has.
        len: u32,
        /// Whether it is of the file's footer or page index, which a reader may keep: the files never change.
        metadata: bool,
    },
}

/// What a disk operation gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IoResult {
    /// The chunk was appended with this number.
    Written {
        /// The file.
        file: SpillFile,
        /// The number of the chunk.
        chunk: u32,
    },
    /// The bytes of a chunk of the temporary store, or of a range of the archive.
    Bytes(Vec<u8>),
    /// The file was removed.
    Deleted,
    /// The operation failed, with the code the statement ends with (as 14031 when the disk is full).
    Failed {
        /// The code.
        code: i32,
        /// What happened.
        message: String,
    },
}

/// What one step of an operator gives.
#[derive(Debug)]
pub enum Step {
    /// A batch ready for the next operator.
    Output(Batch),
    /// The operator needs a batch of that input.
    NeedInput(InputId),
    /// The operator needs a disk operation.
    NeedIo(IoRequest),
    /// The operator spent its budget and has more work.
    Yield,
    /// The operator gives no more batches.
    Done,
    /// The operator failed.
    Failed(SqlError),
}

/// The batches the driver already handed to an operator, and the result of its last disk operation.
#[derive(Debug, Default)]
pub struct Inputs {
    queues: Vec<VecDeque<Batch>>,
    finished: Vec<bool>,
    io: Option<IoResult>,
}

impl Inputs {
    /// The inputs of an operator with `count` inputs, all empty and open.
    pub fn new(count: usize) -> Self {
        Self {
            queues: (0..count).map(|_| VecDeque::new()).collect(),
            finished: vec![false; count],
            io: None,
        }
    }

    /// The number of inputs.
    pub fn count(&self) -> usize {
        self.queues.len()
    }

    /// Hands a batch of input `id` to the operator.
    pub fn push(&mut self, id: InputId, batch: Batch) {
        self.queues[id.0].push_back(batch);
    }

    /// Input `id` gives no more batches.
    pub fn finish(&mut self, id: InputId) {
        self.finished[id.0] = true;
    }

    /// The next batch of input `id`, if the driver handed one.
    pub fn take(&mut self, id: InputId) -> Option<Batch> {
        self.queues[id.0].pop_front()
    }

    /// Puts back in front a batch the operator took and could not use yet.
    pub fn put_back(&mut self, id: InputId, batch: Batch) {
        self.queues[id.0].push_front(batch);
    }

    /// Whether input `id` has a batch waiting.
    pub fn has(&self, id: InputId) -> bool {
        !self.queues[id.0].is_empty()
    }

    /// Whether input `id` ended: it gives no more batches, though some may still wait.
    pub fn is_finished(&self, id: InputId) -> bool {
        self.finished[id.0]
    }

    /// Whether input `id` ended and every batch of it was taken.
    pub fn is_exhausted(&self, id: InputId) -> bool {
        self.finished[id.0] && self.queues[id.0].is_empty()
    }

    /// The driver gives the result of the disk operation the operator asked for.
    pub fn complete_io(&mut self, result: IoResult) {
        self.io = Some(result);
    }

    /// The result of the last disk operation, once.
    pub fn take_io(&mut self) -> Option<IoResult> {
        self.io.take()
    }
}

/// What a statement runs with, the same in every operator and every shard: none of it is read from the system.
/// The instant, the seed and the zone are those the functions see (`teseladb_sqlfn::env`); the execution adds the
/// memory account, the size of a batch, the limit of an operator and the files of the temporary store.
#[derive(Debug, Clone)]
pub struct StatementEnv {
    /// The instant, the seed and the zone of the statement, as the functions take them.
    pub functions: FunctionEnv,
    /// The memory of the statement in this shard.
    pub memory: MemoryAccount,
    /// The rows of a batch.
    pub batch_rows: usize,
    /// What one operator may hold before it spills.
    pub operator_memory_limit: usize,
    /// `sqlBatchRows` as the client set it, `None` when it set none: the fragments carry it, so a fold thread knows
    /// whether to take its own 8,192 rows (FR-029).
    pub client_batch_rows: Option<usize>,
    next_spill_file: Rc<Cell<u64>>,
}

impl StatementEnv {
    /// The environment of a statement at `now_micros` (microseconds since 1970, as the node fixes `$$NOW`) with
    /// `seed`, in UTC, with its account and the batches of a reactor.
    pub fn new(now_micros: i64, seed: u64, memory: MemoryAccount) -> Self {
        let instant = DateTime::<Utc>::from_timestamp_micros(now_micros)
            .unwrap_or_else(|| DateTime::<Utc>::from_timestamp_nanos(0));
        Self::with_functions(FunctionEnv::new(instant, seed, None), memory)
    }

    /// The environment of a statement whose functions see `functions`, with its account and the batches of a
    /// reactor.
    pub fn with_functions(functions: FunctionEnv, memory: MemoryAccount) -> Self {
        Self {
            functions,
            memory,
            batch_rows: REACTOR_BATCH_ROWS,
            operator_memory_limit: OPERATOR_MEMORY_LIMIT,
            client_batch_rows: None,
            next_spill_file: Rc::new(Cell::new(0)),
        }
    }

    /// The same environment with the `sqlBatchRows` the client set, `None` for none; it does not change
    /// [`StatementEnv::batch_rows`].
    pub fn with_client_batch_rows(mut self, rows: Option<usize>) -> Self {
        self.client_batch_rows = rows.filter(|&rows| rows > 0);
        self
    }

    /// The instant of the statement, in microseconds since 1970.
    pub fn now_micros(&self) -> i64 {
        self.functions.instant().timestamp_micros()
    }

    /// The seed of the statement: of `random()` and of the hash of its tables and partitions.
    pub fn seed(&self) -> u64 {
        self.functions.seed()
    }

    /// The time zone of the session, `None` for UTC.
    pub fn time_zone(&self) -> Option<&str> {
        self.functions.zone()
    }

    /// The same environment with batches of `rows` rows.
    pub fn with_batch_rows(mut self, rows: usize) -> Self {
        self.batch_rows = rows.max(1);
        self
    }

    /// The same environment with an operator limit of `bytes`.
    pub fn with_operator_memory_limit(mut self, bytes: usize) -> Self {
        self.operator_memory_limit = bytes;
        self
    }

    /// The same environment in the time zone `zone`.
    pub fn with_time_zone(mut self, zone: &str) -> Self {
        self.functions = FunctionEnv::new(
            self.functions.instant(),
            self.functions.seed(),
            Some(zone.to_owned()),
        );
        self
    }

    /// A new file of the statement's temporary store.
    pub fn new_spill_file(&self) -> SpillFile {
        let file = self.next_spill_file.get();
        self.next_spill_file.set(file + 1);
        SpillFile(file)
    }
}

/// What an operator that keeps rows took, for whoever asks once it ended.
#[derive(Debug, Default)]
pub struct Took {
    /// The rows that came, in a sort.
    pub rows: Cell<u64>,
    /// The most bytes it held.
    pub peak: Cell<usize>,
    /// The runs of a sort, or the partitions of a build side, that went to disk.
    pub runs: Cell<usize>,
    /// The bytes of the runs of a sort.
    pub written: Cell<u64>,
    /// Among how many partitions the rows of a build side were.
    pub parts: Cell<usize>,
}

impl Took {
    /// It holds these bytes now.
    pub fn held(&self, bytes: usize) {
        self.peak.set(self.peak.get().max(bytes));
    }
}

/// An operator of the execution.
pub trait Operator: fmt::Debug {
    /// Advances the operator by at most `budget`, with the batches in `input` and the environment `env`.
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step;

    /// The schema of the batches the operator gives.
    fn schema(&self) -> SchemaRef;

    /// The number of inputs the operator reads.
    fn inputs(&self) -> usize;

    /// The name of the operator, as metrics and `EXPLAIN` show it.
    fn name(&self) -> &'static str;

    /// The blocks a reader of a table ruled out so far by their zone maps, which `EXPLAIN ANALYZE` shows; none for
    /// the other operators.
    fn blocks_pruned(&self) -> u64 {
        0
    }

    /// Asks the operator to give only the columns `columns` of its batches, in that order; whether it does, from
    /// then on with the schema of those columns. An operator that gathers the rows it gives, a join, then gathers
    /// those columns alone. Asked before its first step, by a plan whose next operator reads no other column.
    fn give_only(&mut self, _columns: &[usize]) -> bool {
        false
    }

    /// The archived files a reader of a table with released windows ruled out so far without opening them, by the
    /// least and greatest values its manifest keeps of each (025 FR-067), which `EXPLAIN ANALYZE` shows; none for
    /// the other operators.
    fn files_pruned(&self) -> u64 {
        0
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn inputs_hand_batches_in_order_and_end_once_taken() {
        let schema = Rc::new(teseladb_columns::datatypes::Schema::empty());
        let batch = RecordBatch::new_empty(schema);
        let mut inputs = Inputs::new(2);
        assert_eq!(inputs.count(), 2);
        inputs.push(InputId(1), batch.clone());
        assert!(inputs.has(InputId(1)) && !inputs.has(InputId(0)));
        inputs.finish(InputId(1));
        assert!(inputs.is_finished(InputId(1)) && !inputs.is_exhausted(InputId(1)));
        let taken = inputs.take(InputId(1)).expect("a batch");
        inputs.put_back(InputId(1), taken);
        assert!(inputs.take(InputId(1)).is_some());
        assert!(inputs.is_exhausted(InputId(1)));
        inputs.complete_io(IoResult::Deleted);
        assert_eq!(inputs.take_io(), Some(IoResult::Deleted));
        assert_eq!(inputs.take_io(), None);
    }

    #[test]
    fn the_environment_numbers_the_spill_files_of_its_statement() {
        let env = StatementEnv::new(0, 7, MemoryAccount::new(1 << 20))
            .with_batch_rows(0)
            .with_time_zone("Europe/Madrid");
        let copy = env.clone();
        assert_eq!(env.new_spill_file(), SpillFile(0));
        assert_eq!(copy.new_spill_file(), SpillFile(1));
        assert_eq!(env.batch_rows, 1);
        assert_eq!(env.time_zone(), Some("Europe/Madrid"));
        assert_eq!((env.seed(), env.now_micros()), (7, 0));
        assert_eq!(env.with_operator_memory_limit(5).operator_memory_limit, 5);
    }
}
