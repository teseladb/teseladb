//! The external sort (025 FR-033) and the merge of sorted inputs (FR-053).
//!
//! The algorithm is the original's: each batch is sorted when it arrives, by its keys in the row format; the sorted
//! batches are merged by a tree of losers; past the memory limit the sorted batches in memory are merged into one run
//! on the temporary store, and at the end the runs are merged, in passes of at most `fan-in` runs when there are more.
//! A sort with room merges its sorted batches into runs in memory, a run every [`RUN_BYTES`], so that its last
//! merge reads a few runs and not every batch.
//! The wrapper is the node's: every piece, the sort of a slice, the merge of a run and the read or write of a chunk,
//! advances as far as the budget of a step pays for and resumes where it stopped.

pub mod keys;
pub mod merge;

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::account::{Charge, MemoryError};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::row::Rows;
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryCounter;
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

use self::keys::{SortKeys, sort_batch};
use self::merge::{MergeStep, Merger, RunSource};
use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error;
use crate::error::Invariant;
use crate::operator::{
    Batch, InputId, Inputs, Operator, SPILL_CHUNK_BYTES, SpillFile, StatementEnv, Step, Took,
};
use crate::spill::{SpillCodec, SpillReader, SpillWriter};

const INPUT: InputId = InputId(0);
/// The most runs one merge reads at once.
pub const MAX_FAN_IN: usize = 64;

/// The bytes of sorted batches a sort holds before it merges them into one run, when its limit would let it hold
/// more. Every batch is a run of its own until then, and the last merge reads every run at once: with all the
/// memory a sort of ten million rows asked for, it merged 1,221 batches at once and took 4.0 s where it took 2.4
/// merging them 100 MiB at a time into runs (025 campaign, chain `t3e-operators`). The run stays in memory when it
/// fits beside the batches it is merged from, and goes to the temporary store when it does not. Runs of 12 to 50
/// MiB sort the same ten million rows in 112 ns a row, of 100 MiB in 116 and of 200 MiB in 120 (example
/// `sort_floor`).
pub const RUN_BYTES: usize = 50 * 1024 * 1024;

/// Where the sort goes once a spill ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    Reading,
    Finishing,
}

#[derive(Debug)]
enum Phase {
    Reading,
    /// Merges the sorted batches in memory into `run`, a run in memory.
    Gathering {
        merger: Box<Merger>,
        run: VecDeque<(Batch, Rows)>,
        after: After,
    },
    /// Merges runs into `file`: the sorted batches in memory, or a pass over runs on disk.
    Spilling {
        merger: Box<Merger>,
        file: SpillFile,
        after: After,
    },
    Output(Box<Merger>),
    Done,
}

/// The sort of its input by its keys, with the temporary store when it does not fit.
#[derive(Debug)]
pub struct ExternalSort {
    keys: Rc<SortKeys>,
    schema: SchemaRef,
    codec: Rc<SpillCodec>,
    fetch: Option<usize>,
    runs: VecDeque<(Batch, Rows)>,
    /// The buffers of the sorted runs in memory, each counted once: `take` shares the data buffers of view columns
    /// and the values of dictionaries between the runs cut from one batch.
    buffers: RecordBatchMemoryCounter,
    keys_held: usize,
    /// The runs in memory merged from sorted batches, in the order of the input, and the bytes of their batches
    /// and of their keys.
    merged: Vec<VecDeque<(Batch, Rows)>>,
    merged_buffers: usize,
    merged_keys: usize,
    outside: Charge,
    disk_runs: VecDeque<(SpillFile, u32)>,
    /// The runs at the front of `disk_runs` that the round of merges under way has not merged yet; zero between
    /// rounds.
    round_left: usize,
    files: Vec<SpillFile>,
    writer: SpillWriter,
    pending: Option<(Batch, usize)>,
    phase: Phase,
    /// The bytes of sorted batches it merges into one run ([`RUN_BYTES`]).
    run_bytes: usize,
    /// Where it says what it took, for whoever asked.
    told: Option<Rc<Took>>,
}

impl ExternalSort {
    /// The sort of an input with `schema` by `exprs`.
    pub fn try_new(exprs: Vec<PhysicalSortExpr>, schema: SchemaRef) -> Result<Self> {
        let keys = SortKeys::try_new(exprs, &schema)?;
        let codec = Rc::new(SpillCodec::try_new(schema.clone())?);
        Ok(Self {
            keys,
            schema,
            codec,
            fetch: None,
            runs: VecDeque::new(),
            buffers: RecordBatchMemoryCounter::new(),
            keys_held: 0,
            merged: Vec::new(),
            merged_buffers: 0,
            merged_keys: 0,
            outside: Charge::default(),
            disk_runs: VecDeque::new(),
            round_left: 0,
            files: Vec::new(),
            writer: SpillWriter::default(),
            pending: None,
            phase: Phase::Reading,
            run_bytes: RUN_BYTES,
            told: None,
        })
    }

    /// The same sort, giving only its first `fetch` rows.
    pub fn with_fetch(mut self, fetch: Option<usize>) -> Self {
        self.fetch = fetch;
        self
    }

    /// The same sort, merging its sorted batches into a run every `bytes` of them, and not every [`RUN_BYTES`].
    pub fn with_run_bytes(mut self, bytes: usize) -> Self {
        self.run_bytes = bytes.max(1);
        self
    }

    /// The same sort, which leaves in `told` what it took.
    pub fn with_took(mut self, told: Rc<Took>) -> Self {
        self.told = Some(told);
        self
    }

    fn fan_in(env: &StatementEnv) -> usize {
        (env.operator_memory_limit / (4 * SPILL_CHUNK_BYTES)).clamp(2, MAX_FAN_IN)
    }

    /// The bytes the runs in memory hold: their buffers, each once, and their keys.
    fn held(&self) -> usize {
        self.unmerged() + self.merged_buffers + self.merged_keys
    }

    /// The bytes of the sorted batches not merged into a run yet, and of their keys.
    fn unmerged(&self) -> usize {
        self.buffers.memory_usage() + self.keys_held
    }

    /// Every run in memory, in the order of the input: those merged from sorted batches, then each sorted batch
    /// not merged yet.
    fn memory_runs(&mut self) -> Vec<RunSource> {
        self.buffers = RecordBatchMemoryCounter::new();
        self.keys_held = 0;
        self.merged_buffers = 0;
        self.merged_keys = 0;
        self.outside.resize(0);
        let merged = self.merged.drain(..).map(RunSource::Memory);
        let batches = self.runs.drain(..).map(|run| RunSource::Memory(VecDeque::from([run])));
        merged.chain(batches).collect()
    }

    /// The runs in memory merged from sorted batches, the oldest rows the sort holds, leaving the batches not
    /// merged yet where they are.
    fn merged_runs(&mut self) -> Vec<RunSource> {
        self.merged_buffers = 0;
        self.merged_keys = 0;
        self.outside.resize(self.keys_held);
        self.merged.drain(..).map(RunSource::Memory).collect()
    }

    /// Whether a run merged from the batches not merged yet fits beside them under the operator's limit.
    fn fits_merged(&self, env: &StatementEnv) -> bool {
        self.held().saturating_add(self.unmerged()) <= env.operator_memory_limit
    }

    /// Merges the sorted batches not merged yet into one run in memory, then goes on as `after` says. A sort
    /// that gives its first rows only keeps those of each run: no other row of a run is among them.
    fn gather(&mut self, env: &StatementEnv, after: After) {
        let sources =
            self.runs.drain(..).map(|run| RunSource::Memory(VecDeque::from([run]))).collect();
        let merger = Merger::new(
            self.keys.clone(),
            None,
            self.schema.clone(),
            sources,
            env.batch_rows,
            self.fetch,
        )
        .keeping_keys();
        self.phase = Phase::Gathering { merger: Box::new(merger), run: VecDeque::new(), after };
    }

    fn merger(
        &self,
        sources: Vec<RunSource>,
        env: &StatementEnv,
        fetch: Option<usize>,
    ) -> Box<Merger> {
        Box::new(Merger::new(
            self.keys.clone(),
            Some(self.codec.clone()),
            self.schema.clone(),
            sources,
            env.batch_rows,
            fetch,
        ))
    }

    /// Sorts the rows of `batch` from `from` the budget pays for into a run; false when it pays for none and
    /// the step must yield.
    fn sort_slice(
        &mut self,
        budget: &mut Budget,
        env: &StatementEnv,
        batch: Batch,
        from: usize,
    ) -> Result<bool> {
        // Sorting a row costs its pass and one more unit for its place: the slice takes half the budget's rows.
        if rows_within(&batch, from, budget) < 2 && budget.spent() > 0 {
            self.pending = Some((batch, from));
            return Ok(false);
        }
        let rows = rows_within(&batch, from, &Budget::new((budget.remaining() / 2).max(1)));
        budget.charge(rows, rows_bytes(&batch, from, from + rows));
        budget.charge_units(rows as u64);
        let slice = batch.slice(from, rows);
        if from + rows < batch.num_rows() {
            self.pending = Some((batch, from + rows));
        }
        let (sorted, keys) = sort_batch(&self.keys, &slice)?;
        self.buffers.count_batch(&sorted);
        // The keys are not buffers: their bytes are charged to the statement here, the batches by their buffers.
        self.keys_held += keys.size();
        self.outside.hold(&env.memory, self.keys_held + self.merged_keys);
        self.runs.push_back((sorted, keys));
        if let Some(told) = &self.told {
            told.rows.set(told.rows.get() + rows as u64);
            told.held(self.held());
        }
        let pressure = match env.memory.check() {
            Err(error @ MemoryError::StatementLimit { .. }) => {
                return Err(error::from_memory(&error));
            }
            Err(_) => true,
            Ok(()) => self.held() > env.operator_memory_limit,
        };
        // A run's worth of sorted batches is merged into one run: in memory while the input may still fit, that
        // is, while nothing went to the temporary store and the run fits beside its batches. Without room, the
        // runs already merged go to the store first, the oldest rows in a merge of a few runs, and from then on
        // each run's worth of batches goes there as it comes.
        let a_run = self.unmerged() > self.run_bytes && self.runs.len() > 1;
        if pressure {
            if self.runs.len() > 1 || !self.merged.is_empty() {
                let sources = self.memory_runs();
                self.spill_to(sources, env, After::Reading);
            }
        } else if a_run && self.disk_runs.is_empty() && self.fits_merged(env) {
            self.gather(env, After::Reading);
        } else if a_run && !self.merged.is_empty() {
            let sources = self.merged_runs();
            self.spill_to(sources, env, After::Reading);
        } else if a_run {
            let sources = self.memory_runs();
            self.spill_to(sources, env, After::Reading);
        }
        Ok(true)
    }

    /// Merges `sources` into a new run on the temporary store, then goes on as `after` says.
    fn spill_to(&mut self, sources: Vec<RunSource>, env: &StatementEnv, after: After) {
        let file = env.new_spill_file();
        self.files.push(file);
        if let Some(told) = &self.told {
            told.runs.set(told.runs.get() + 1);
        }
        self.phase = Phase::Spilling { merger: self.merger(sources, env, None), file, after };
    }

    /// The step once the input ended.
    fn finish(&mut self, env: &StatementEnv) {
        if self.disk_runs.is_empty() {
            // Everything is in memory. With runs already merged, the batches not merged yet become one more
            // first: the last merge then reads a few runs, and not those and every one of the batches.
            if !self.merged.is_empty() && self.runs.len() > 1 && self.fits_merged(env) {
                self.gather(env, After::Finishing);
                return;
            }
            let sources = self.memory_runs();
            self.phase = Phase::Output(self.merger(sources, env, self.fetch));
        } else if !self.runs.is_empty() || !self.merged.is_empty() {
            let sources = self.memory_runs();
            self.spill_to(sources, env, After::Finishing);
        } else {
            self.next_pass(env);
        }
    }

    /// Merges the runs on disk: all of them when they are no more than the fan-in, and otherwise in rounds. A round
    /// merges the runs it found from the first, `fan-in` at a time, and each merged run goes after the others, so
    /// that once the round ends the runs are again in the order of the input. The merge gives rows with the same keys
    /// in the order of their runs, so the sort keeps the order its input gave them whatever the passes its memory
    /// asked for (025 FR-007, FR-034).
    fn next_pass(&mut self, env: &StatementEnv) {
        let fan_in = Self::fan_in(env);
        if self.round_left == 1 {
            // The last run of a round has none to merge with: it goes after the runs the round made.
            if let Some(last) = self.disk_runs.pop_front() {
                self.disk_runs.push_back(last);
            }
            self.round_left = 0;
        }
        if self.round_left == 0 && self.disk_runs.len() <= fan_in {
            let sources = self.disk_runs.drain(..).map(disk_source).collect();
            self.phase = Phase::Output(self.merger(sources, env, self.fetch));
            return;
        }
        if self.round_left == 0 {
            self.round_left = self.disk_runs.len();
        }
        let take = fan_in.min(self.round_left);
        self.round_left -= take;
        let pass = self.disk_runs.drain(..take).map(disk_source).collect();
        self.spill_to(pass, env, After::Finishing);
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        loop {
            if self.writer.is_busy() {
                if let Some(request) = self.writer.advance(input.take_io())? {
                    return Ok(Step::NeedIo(request));
                }
                continue;
            }
            match &mut self.phase {
                Phase::Reading => {
                    let (batch, from) = match self.pending.take() {
                        Some(pending) => pending,
                        None => match input.take(INPUT) {
                            Some(batch) if batch.num_rows() == 0 => continue,
                            Some(batch) => (batch, 0),
                            None if input.is_finished(INPUT) => {
                                self.finish(env);
                                continue;
                            }
                            None => return Ok(Step::NeedInput(INPUT)),
                        },
                    };
                    if budget.is_exhausted() {
                        self.pending = Some((batch, from));
                        return Ok(Step::Yield);
                    }
                    if !self.sort_slice(budget, env, batch, from)? {
                        return Ok(Step::Yield);
                    }
                }
                Phase::Gathering { merger, run, after } => match merger.step(budget, input)? {
                    MergeStep::Batch(batch) => {
                        let keys =
                            merger.take_keys().invariant("a merge in memory keeps its keys")?;
                        self.merged_buffers += batch.get_array_memory_size();
                        self.merged_keys += keys.size();
                        self.outside.hold(&env.memory, self.keys_held + self.merged_keys);
                        run.push_back((batch, keys));
                    }
                    MergeStep::Io(_) | MergeStep::Input(_) => {
                        return Err(SqlError::Internal("a merge in memory read outside it".into()));
                    }
                    MergeStep::Yield => return Ok(Step::Yield),
                    MergeStep::Done => {
                        let after = *after;
                        self.merged.push(std::mem::take(run));
                        // The sorted batches the run was merged from went with the merge.
                        self.buffers = RecordBatchMemoryCounter::new();
                        self.keys_held = 0;
                        self.outside.hold(&env.memory, self.merged_keys);
                        match after {
                            After::Reading => self.phase = Phase::Reading,
                            After::Finishing => self.finish(env),
                        }
                    }
                },
                Phase::Spilling { merger, file, after } => match merger.step(budget, input)? {
                    MergeStep::Batch(batch) => {
                        let mut bytes = Vec::new();
                        self.codec.encode_into(&batch, &mut bytes)?;
                        if let Some(told) = &self.told {
                            told.written.set(told.written.get() + bytes.len() as u64);
                        }
                        self.writer.queue(*file, bytes);
                    }
                    MergeStep::Io(request) => return Ok(Step::NeedIo(request)),
                    MergeStep::Input(_) => {
                        return Err(SqlError::Internal("a spill merge read the input".into()));
                    }
                    MergeStep::Yield => return Ok(Step::Yield),
                    MergeStep::Done => {
                        let (file, after) = (*file, *after);
                        self.disk_runs.push_back((file, self.writer.chunks_of(file)));
                        match after {
                            After::Reading => self.phase = Phase::Reading,
                            After::Finishing => self.finish(env),
                        }
                    }
                },
                Phase::Output(merger) => {
                    return Ok(match merger.step(budget, input)? {
                        MergeStep::Batch(batch) => Step::Output(batch),
                        MergeStep::Io(request) => Step::NeedIo(request),
                        MergeStep::Input(_) => {
                            return Err(SqlError::Internal("a sort merge read the input".into()));
                        }
                        MergeStep::Yield => Step::Yield,
                        MergeStep::Done => {
                            self.phase = Phase::Done;
                            continue;
                        }
                    });
                }
                Phase::Done => {
                    // A merge that stopped at its limit left runs unread: their files are removed. Removing a file
                    // already removed is nothing.
                    let _ = input.take_io();
                    if self.fetch.is_some()
                        && let Some(file) = self.files.pop()
                    {
                        return Ok(Step::NeedIo(crate::operator::IoRequest::SpillDelete { file }));
                    }
                    return Ok(Step::Done);
                }
            }
        }
    }
}

fn disk_source((file, chunks): (SpillFile, u32)) -> RunSource {
    RunSource::Disk(SpillReader::new(file, chunks))
}

impl Operator for ExternalSort {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.step_inner(budget, input, env).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "Sort"
    }
}

/// The merge of inputs each sorted by the same keys, as the coordinator does with the sorted runs its partitions
/// send (FR-053): it gives the merged order and stops once it gave `fetch` rows.
#[derive(Debug)]
pub struct SortedMerge {
    schema: SchemaRef,
    inputs: usize,
    exprs: Vec<PhysicalSortExpr>,
    fetch: Option<usize>,
    merger: Option<Box<Merger>>,
}

impl SortedMerge {
    /// The merge of `inputs` inputs with `schema`, sorted by `exprs`.
    pub fn try_new(
        exprs: Vec<PhysicalSortExpr>,
        schema: SchemaRef,
        inputs: usize,
        fetch: Option<usize>,
    ) -> Result<Self> {
        SortKeys::try_new(exprs.clone(), &schema)?;
        Ok(Self { schema, inputs, exprs, fetch, merger: None })
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        if self.merger.is_none() {
            let keys = SortKeys::try_new(self.exprs.clone(), &self.schema)?;
            let sources = (0..self.inputs).map(|index| RunSource::Input(InputId(index))).collect();
            self.merger = Some(Box::new(Merger::new(
                keys,
                None,
                self.schema.clone(),
                sources,
                env.batch_rows,
                self.fetch,
            )));
        }
        let merger = self.merger.as_mut().invariant("no merger")?;
        Ok(match merger.step(budget, input)? {
            MergeStep::Batch(batch) => Step::Output(batch),
            MergeStep::Io(_) => {
                return Err(SqlError::Internal("a merge of inputs asked for the disk".into()));
            }
            MergeStep::Input(id) => Step::NeedInput(id),
            MergeStep::Yield => Step::Yield,
            MergeStep::Done => Step::Done,
        })
    }
}

impl Operator for SortedMerge {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.step_inner(budget, input, env).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        self.inputs
    }

    fn name(&self) -> &'static str {
        "SortedMerge"
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::{ArrayRef, AsArray, Int64Array, StringViewArray};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_columns::record_batch::RecordBatch;
    use teseladb_columns::schema::SortOptions;

    use super::*;
    use crate::physical_expr::expressions::col;

    #[test]
    fn the_runs_cut_from_one_batch_count_the_view_data_they_share_once() -> Result<()> {
        let schema = Rc::new(Schema::new(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("v", DataType::Utf8View, false),
        ]));
        let keys: ArrayRef = Rc::new(Int64Array::from_iter_values((0..1_000).rev()));
        // Values longer than a view holds: they live in the data buffers every run sorted from the batch keeps.
        let views: ArrayRef =
            Rc::new(StringViewArray::from_iter_values((0..1_000).map(|v| format!("{v:0>200}"))));
        let data: usize =
            views.as_string_view().data_buffers().iter().map(|buffer| buffer.capacity()).sum();
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![keys, views]).expect("a batch");
        let by_k = vec![PhysicalSortExpr {
            expr: col("k", &schema).expect("k"),
            options: SortOptions::default(),
        }];
        let mut sort = ExternalSort::try_new(by_k, Rc::clone(&schema))?;
        let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34))
            .with_operator_memory_limit(usize::MAX);

        // The batch sorted in the runs small budgets pay for.
        sort.pending = Some((batch, 0));
        while let Some((batch, from)) = sort.pending.take() {
            sort.sort_slice(&mut Budget::new(200), &env, batch, from)?;
        }

        assert!(sort.runs.len() > 1, "{} runs", sort.runs.len());
        assert!(
            sort.held() < 2 * data,
            "{} bytes held for {data} bytes of data in {} runs",
            sort.held(),
            sort.runs.len()
        );
        Ok(())
    }

    /// A sort whose input fits in its memory merges its sorted batches into runs in memory, a run every so many
    /// bytes of them, and merges those runs at the end: nothing goes to the temporary store and no merge reads
    /// every batch. Merged on the store, a sort of ten million rows wrote and read them all once more than it
    /// needed (025 campaign, chain `t3f-operators`).
    #[test]
    fn a_sort_that_fits_in_its_memory_merges_its_batches_into_runs_without_the_store() -> Result<()>
    {
        use teseladb_columns::datatypes::Int64Type;

        use crate::driver::{Driver, Node};
        use crate::source::BatchSource;

        const ROWS: i64 = 100_000;
        const PER_BATCH: i64 = 1_000;
        let schema = Rc::new(Schema::new(vec![Field::new("k", DataType::Int64, false)]));
        // Every number once, far from its place: 7,919 shares no factor with the count.
        let batches: Vec<RecordBatch> = (0..ROWS)
            .step_by(PER_BATCH as usize)
            .map(|first| {
                let keys: ArrayRef = Rc::new(Int64Array::from_iter_values(
                    (first..first + PER_BATCH).map(|n| (n * 7_919) % ROWS),
                ));
                RecordBatch::try_new(Rc::clone(&schema), vec![keys]).expect("a batch")
            })
            .collect();
        let by_k = vec![PhysicalSortExpr {
            expr: col("k", &schema).expect("k"),
            options: SortOptions::default(),
        }];
        let sort = ExternalSort::try_new(by_k, Rc::clone(&schema))?.with_run_bytes(256 << 10);
        let env = StatementEnv::new(1_700_000_000_000_000, 42, MemoryAccount::new(1 << 34))
            .with_operator_memory_limit(usize::MAX);
        let source = BatchSource::new(Rc::clone(&schema), batches);
        let mut root = Node::new(Box::new(sort), vec![Node::leaf(Box::new(source))]);
        let mut driver = Driver::with_units(&env, 4_096);
        merge::MOST_RUNS.with(|most| most.set(0));

        let out = driver.run(&mut root)?;

        assert_eq!(driver.store.written_bytes, 0, "a sort that fits went to the store");
        let most = merge::MOST_RUNS.with(std::cell::Cell::get);
        assert!(most > 1 && most < 50, "{most} runs in the largest merge of 100 sorted batches");
        let sorted: Vec<i64> = out
            .iter()
            .flat_map(|batch| batch.column(0).as_primitive::<Int64Type>().values().to_vec())
            .collect();
        assert_eq!(sorted, (0..ROWS).collect::<Vec<_>>());
        Ok(())
    }
}
