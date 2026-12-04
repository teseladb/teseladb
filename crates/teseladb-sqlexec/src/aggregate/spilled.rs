//! The aggregation when its groups do not fit: partitions to the temporary store, the step once the input ended, and
//! the levels each spilled partition is merged back through.

use super::*;
use crate::error::Invariant;

impl HashAggregate {
    /// Gives the partitions in pressure to the temporary store or downstream; true when it wrote something.
    pub(super) fn relieve(&mut self, env: &StatementEnv) -> Result<Option<Vec<Batch>>> {
        let weight = self.weight();
        let pressure = match env.memory.check() {
            Err(error @ MemoryError::StatementLimit { .. }) => {
                return Err(error::from_memory(&error));
            }
            Err(_) => true,
            Ok(()) => weight > env.operator_memory_limit,
        };
        if !pressure {
            return Ok(None);
        }
        if self.mode == AggregateMode::Partial {
            let mut early = Vec::new();
            for part in 0..self.fanout {
                if self.partitions[part].groups.len() > 0 {
                    early.push(self.take_states(part)?);
                }
            }
            self.outside.hold(&env.memory, self.held());
            return Ok(Some(early));
        }
        if self.group_by.is_empty() {
            // One group cannot spill: past the operator's limit or the share's ceiling it goes on, and only the
            // statement's limit, checked above, ends it with 146 (FR-034), as the original ends when its pool is full.
            return Ok(None);
        }
        if self.fanout < self.spread && self.partitions[0].spilled.is_none() {
            // The groups were kept together while they fitted: they are split among the partitions, a stretch a
            // step, before any other row is read.
            self.splitting = Some((0, vec![None; self.spread]));
            return Ok(Some(Vec::new()));
        }
        // Groups kept together that already went to the store whole, when their keys stopped being told by codes,
        // go on to the one file: it holds keys of every partition, and is split when it is merged back.
        let largest =
            (0..self.fanout).max_by_key(|&part| self.partitions[part].groups.len()).unwrap_or(0);
        self.spill(largest, env)?;
        Ok(Some(Vec::new()))
    }

    pub(super) fn spill(&mut self, part: usize, env: &StatementEnv) -> Result<()> {
        if self.partitions[part].groups.len() == 0 {
            return Ok(());
        }
        let states = self.take_states(part)?;
        // The accumulators gave their states, which are buffers now: what they held is given back to the statement
        // before the states are encoded, not at the next rows read.
        self.outside.hold(&env.memory, self.held());
        let codec = match &mut self.codec {
            Some(codec) => codec,
            None => self.codec.insert(SpillCodec::try_new(self.state_schema.clone())?),
        };
        let mut bytes = Vec::new();
        codec.encode_into(&states, &mut bytes)?;
        let file = *self.partitions[part].spilled.get_or_insert_with(|| env.new_spill_file());
        self.writer.queue(file, bytes);
        Ok(())
    }

    /// The step once the input ended: spill what remains of a spilled partition, merge it back, give it.
    ///
    /// The early states of the partial half (`next` = `usize::MAX`) are never its phase: the step gives them and
    /// reads again before it finishes, and nothing here gives states early.
    pub(super) fn finish(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        loop {
            // A partition written while merging back goes to disk before the next chunk is read: the reader and
            // the writer never wait for a result at the same time.
            if matches!(self.phase, Phase::Merging { .. }) && self.writer.is_busy() {
                if let Some(request) = self.writer.advance(input.take_io())? {
                    return Ok(Step::NeedIo(request));
                }
                continue;
            }
            match &mut self.phase {
                Phase::Reading => {
                    self.ensure_group_for_empty_input()?;
                    self.close_level(env)?;
                }
                Phase::Emitting { next, given, ready } => {
                    if let Some(batch) = ready.pop_front() {
                        return Ok(Step::Output(batch));
                    }
                    let position = *next;
                    let Some(&part) = self.order.get(position) else {
                        // The written partitions are merged back once their last chunks are on disk.
                        if self.writer.is_busy() {
                            if let Some(request) = self.writer.advance(input.take_io())? {
                                return Ok(Step::NeedIo(request));
                            }
                            continue;
                        }
                        if let Some((file, level)) = self.queue.pop_front() {
                            self.open_level(file, level, env)?;
                            continue;
                        }
                        // The last rows the coalescer held go out before the end.
                        let rest = match self.out.take() {
                            Some(mut coalescer) => {
                                coalescer.finish_buffered_batch()?;
                                let mut rest = VecDeque::new();
                                while let Some(batch) = coalescer.next_completed_batch() {
                                    rest.push_back(batch);
                                }
                                rest
                            }
                            None => VecDeque::new(),
                        };
                        self.phase = if rest.is_empty() {
                            Phase::Done
                        } else {
                            Phase::Emitting { next: position, given: 0, ready: rest }
                        };
                        continue;
                    };
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    let total = self.partitions[part].groups.len();
                    let from = *given;
                    if from >= total {
                        self.phase = Phase::Emitting {
                            next: position + 1,
                            given: 0,
                            ready: VecDeque::new(),
                        };
                        continue;
                    }
                    // A stretch of the partition: the groups the budget pays for, at most a batch.
                    let count = usize::try_from(budget.remaining())
                        .unwrap_or(usize::MAX)
                        .clamp(1, env.batch_rows);
                    let values = self.mode != AggregateMode::Partial;
                    let out = self.take_stretch(part, values, from, count)?;
                    if from == 0 {
                        // The accumulators gave all the groups of the partition as columns: their hold is given
                        // back, the columns are buffers.
                        self.outside.hold(&env.memory, self.held());
                    }
                    budget.charge_units(out.num_rows() as u64);
                    let given = from + out.num_rows();
                    let (next, given) =
                        if given >= total { (position + 1, 0) } else { (position, given) };
                    // The stretches are coalesced into batches of `batch_rows` rows, so the batches do not depend
                    // on the budget.
                    let schema = out.schema();
                    let coalescer =
                        self.out.get_or_insert_with(|| BatchCoalescer::new(schema, env.batch_rows));
                    coalescer.push_batch(out)?;
                    let mut ready_batches = VecDeque::new();
                    while let Some(batch) = coalescer.next_completed_batch() {
                        ready_batches.push_back(batch);
                    }
                    self.phase = Phase::Emitting { next, given, ready: ready_batches };
                }
                Phase::Merging { reader, read } => {
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    if let Some((states, from)) = read.take() {
                        // The states of a chunk merge in slices the budget pays for, cut at every `batch_rows` rows
                        // merged: the merge is weighed there, at the same rows whatever the budget and however the
                        // reader decoded the chunks.
                        let to_mark = env.batch_rows.max(1) - self.merged % env.batch_rows.max(1);
                        let rows = rows_within(&states, from, budget).min(to_mark);
                        if rows == 0 {
                            *read = Some((states, from));
                            return Ok(Step::Yield);
                        }
                        budget.charge(rows, rows_bytes(&states, from, from + rows));
                        if from + rows < states.num_rows() {
                            *read = Some((states.clone(), from + rows));
                        }
                        self.consume_states(&states.slice(from, rows))?;
                        self.merged += rows;
                        if rows == to_mark {
                            self.relieve_merge(env)?;
                        }
                        continue;
                    }
                    let codec = self.codec.as_ref().invariant("no spill codec")?;
                    // A chunk is decoded in the rows the step pays for, not whole.
                    reader.set_max_rows(usize::try_from(budget.remaining()).unwrap_or(usize::MAX));
                    match reader.advance(codec, input.take_io())? {
                        ReadStep::Io(request) => return Ok(Step::NeedIo(request)),
                        ReadStep::Batch(None) => {}
                        ReadStep::Batch(Some(states)) => *read = Some((states, 0)),
                        ReadStep::Done => {
                            // The rows after the last mark are weighed at the end of the file.
                            if !self.merged.is_multiple_of(env.batch_rows.max(1)) {
                                self.relieve_merge(env)?;
                            }
                            self.close_level(env)?;
                        }
                    }
                }
                Phase::Done => return Ok(Step::Done),
            }
        }
    }

    /// Ends a level: what a written partition gathered since joins its file and the file waits in the queue; the
    /// partitions in memory are given first and free their memory, and each written one is merged after, alone.
    fn close_level(&mut self, env: &StatementEnv) -> Result<()> {
        let mut spilled = Vec::new();
        let mut kept = Vec::new();
        for part in 0..self.fanout {
            match self.partitions[part].spilled {
                Some(file) => spilled.push((part, file)),
                None => kept.push(part),
            }
        }
        for (part, file) in spilled {
            // The rest of the partition joins the file it was written to.
            self.spill(part, env)?;
            self.partitions[part].spilled = None;
            self.queue.push_back((file, self.level));
        }
        self.order = kept;
        self.phase = Phase::Emitting { next: 0, given: 0, ready: VecDeque::new() };
        Ok(())
    }

    /// Starts merging back `file`, written from a partition of `level`, into new partitions hashed with the seed of
    /// the next level: a partition that still does not fit is split again among them.
    fn open_level(&mut self, file: SpillFile, level: u32, env: &StatementEnv) -> Result<()> {
        let level = level + 1;
        let chunks = self.writer.chunks_of(file);
        self.level = level;
        // What is merged back did not fit: it is split among the partitions, also when it was kept together.
        self.fanout = self.spread;
        // The states read back are of groups that did not fit: their keys are written as they are.
        let keys = KeyRows::try_new(&self.key_types, level_seed(env.seed(), level))?;
        self.keys = Some(keys.without_codes());
        self.partitions = (0..self.fanout).map(|_| self.new_partition()).collect::<Result<_>>()?;
        self.order.clear();
        self.merged = 0;
        self.phase = Phase::Merging { reader: SpillReader::new(file, chunks), read: None };
        Ok(())
    }

    /// Merges a batch of states read back from the temporary store, all of one partition.
    fn consume_states(&mut self, states: &RecordBatch) -> Result<()> {
        self.consume(states, true)
    }

    /// Past the operator's limit while merging back, writes the largest of the new partitions to the temporary store,
    /// to be split again in its turn. A part of one group cannot be split: like the one group of an aggregation
    /// without keys, it may pass the operator's limit and is bounded by the statement's only. Past [`MAX_LEVEL`]
    /// splits the statement ends with `ExceededMemoryLimit`.
    fn relieve_merge(&mut self, env: &StatementEnv) -> Result<()> {
        self.outside.hold(&env.memory, self.held());
        if let Err(error @ MemoryError::StatementLimit { .. }) = env.memory.check() {
            return Err(error::from_memory(&error));
        }
        let held = self.weight();
        if held <= env.operator_memory_limit {
            return Ok(());
        }
        let largest =
            (0..self.fanout).max_by_key(|&part| self.partitions[part].groups.len()).unwrap_or(0);
        let groups = self.partitions[largest].groups.len();
        if groups <= 1 {
            return Ok(());
        }
        if self.level >= MAX_LEVEL {
            return Err(error::exceeded_memory_limit(format!(
                "a spilled partition of the aggregation holds {held} bytes merged, over the limit of {} bytes, \
                 with {groups} groups in its largest part after {} splits",
                env.operator_memory_limit, self.level
            )));
        }
        self.spill(largest, env)
    }
}
