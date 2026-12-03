//! The spilled stretches of the hash join (025 FR-034).
//!
//! A partition of the inputs that went to the temporary store is a stretch of level 0: its build rows and its probe
//! rows in two files. Each stretch is joined alone, in partition [`WORK`]: its build rows are read back into memory,
//! then a pass over its probe rows probes them.
//!
//! A stretch whose build rows do not fit is split as the aggregation splits a partition: its build rows, then its probe
//! rows, are written again into 16 stretches by the hash of the next level's seed, up to [`MAX_LEVEL`] levels. Rows
//! whose key matches nothing are dealt in turn, since no lookup needs them in their hash's stretch.
//!
//! A stretch that a split could not divide (every build row whose key may match went to one stretch: their keys share
//! one hash, as the rows of one key do) or that reached the last level is joined in chunks: as many build rows as fit, then a pass over all
//! of its probe rows, again for each chunk. Each build row is in one chunk, so what a build row gives (the outer join
//! that keeps it, a semi or anti join that builds its left side) is given after its chunk's pass. What a probe row
//! gives by whether it found a match (a semi or anti join that probes with its left rows, an outer join that keeps the
//! probe rows) is decided across the chunks: each pass marks the rows that found one, and a last pass over the probe
//! rows gives those that found none. So no input ends in `ExceededMemoryLimit` while the temporary store takes the
//! files. The mark is one bit per probe row of the stretch, outside the operator's limit and charged to the statement
//! with the join's other memory outside its buffers.

use teseladb_columns::array::UInt32Array;
use teseladb_columns::compute::take_record_batch;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::Result;

use super::{BuildRef, FANOUT, HashJoin, JoinType, Phase};
use crate::aggregate::{MAX_LEVEL, level_seed};
use crate::budget::Budget;
use crate::error::Invariant;
use crate::operator::{Inputs, SpillFile, StatementEnv, Step};
use crate::spill::{ReadStep, SpillReader};

/// The partition a stretch is joined in: when stretches start, the partitions of the inputs were all given or written.
const WORK: usize = 0;

/// A spilled stretch of the hash: its build rows and its probe rows in the temporary store.
#[derive(Debug, Clone, Copy)]
pub(super) struct Stretch {
    pub(super) build: SpillFile,
    pub(super) probe: SpillFile,
    /// The level of the seed whose hash put its rows together: 0 for the partitions of the inputs.
    pub(super) level: u32,
    /// Whether a split could not divide its build rows: they are joined in chunks.
    pub(super) chunked: bool,
}

/// The join of one stretch.
#[derive(Debug)]
pub(super) struct Joining {
    stretch: Stretch,
    /// The build rows, read chunk by chunk when the stretch is joined in chunks.
    build: SpillReader,
    build_done: bool,
    /// A pass over the probe rows, while one runs.
    probe: Option<SpillReader>,
    chunked: bool,
    /// Whether the pass is the last one of a stretch joined in chunks, which gives the probe rows without a match.
    tail: bool,
}

/// The split of a stretch that does not fit into the stretches of the next level.
#[derive(Debug)]
pub(super) struct Splitting {
    stretch: Stretch,
    /// The build rows, then the probe rows, of the stretch split.
    reader: SpillReader,
    building: bool,
    parts: Vec<Stretch>,
    build_rows: [u64; FANOUT],
    probe_rows: [u64; FANOUT],
    /// The build rows whose key may match, by stretch: whether the split divided them.
    keyed_rows: [u64; FANOUT],
    /// The rows so far whose key matches nothing, dealt in turn among the stretches.
    unmatchable: usize,
}

/// Which probe rows of a stretch joined in chunks found a match, one bit per row in the order of the probe file.
#[derive(Debug, Default)]
pub(super) struct ChunkProbe {
    found: Vec<u64>,
    /// The place in the probe file of the first row of the batch being probed.
    base: usize,
}

impl ChunkProbe {
    /// Marks row `row` of the batch being probed as having found a match when `found`, and gives whether it had found
    /// one in an earlier chunk.
    pub(super) fn mark(&mut self, row: usize, found: bool) -> bool {
        let at = self.base + row;
        let (word, bit) = (at / 64, 1_u64 << (at % 64));
        if word >= self.found.len() {
            self.found.resize(word + 1, 0);
        }
        let earlier = self.found[word] & bit != 0;
        if found {
            self.found[word] |= bit;
        }
        earlier
    }

    /// Whether row `row` of the batch being read found a match in a chunk.
    fn found(&self, row: usize) -> bool {
        let at = self.base + row;
        self.found.get(at / 64).is_some_and(|word| word & (1_u64 << (at % 64)) != 0)
    }

    /// The batch of `rows` rows was probed whole: the next batch's rows come after them.
    pub(super) fn advance(&mut self, rows: usize) {
        self.base += rows;
    }

    /// A new pass starts at the first probe row.
    fn restart(&mut self) {
        self.base = 0;
        if cfg!(teseladb_bug = "sql_chunk_unmatched_bit_lost") {
            // Faulty variant (025 FR-034, lane SIM1): the marks of the chunks before are lost at each pass, so a probe
            // row matched in an earlier chunk counts as unmatched (or as a first match again); the simulator's
            // `sql-exchange` workload joins heavy keys in chunks under tiny limits and finds rows other than one
            // core's without a limit.
            self.found.clear();
        }
    }

    /// The bytes the marks hold, which the join charges to the statement.
    pub(super) fn bytes(&self) -> usize {
        self.found.capacity() * std::mem::size_of::<u64>()
    }
}

impl HashJoin {
    /// Whether the join gives probe rows by whether they found a match, which across the chunks of a stretch must be
    /// remembered.
    fn tracks_probe_rows(&self) -> bool {
        !self.marks_build()
            && (matches!(self.kind, JoinType::Semi | JoinType::Anti) || self.probe_outer())
    }

    /// One step of the phases of the stretches: `Some` with what the step gives, or `None` to go on.
    pub(super) fn step_stretch(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Option<Step>> {
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::NextStretch => {
                self.phase = self.start_stretch(env);
                Ok(None)
            }
            Phase::Joining(joining) => self.step_joining(joining, budget, input, env),
            Phase::Splitting(splitting) => self.step_splitting(splitting, budget, input),
            other => {
                self.phase = other;
                Ok(None)
            }
        }
    }

    /// The phase that joins the next stretch, or the end. The writes of the files are done: the loop of the steps
    /// finishes them before a phase goes on.
    fn start_stretch(&mut self, env: &StatementEnv) -> Phase {
        let Some(stretch) = self.stretches.pop_front() else {
            return Phase::Done;
        };
        self.keyed = Some(Keyed::new(level_seed(env.seed(), stretch.level)));
        self.chunk_probe = (stretch.chunked && self.tracks_probe_rows()).then(ChunkProbe::default);
        let chunks = self.writer.chunks_of(stretch.build);
        Phase::Joining(Box::new(Joining {
            stretch,
            build: SpillReader::new(stretch.build, chunks),
            build_done: false,
            probe: None,
            chunked: stretch.chunked,
            tail: false,
        }))
    }

    fn step_joining(
        &mut self,
        mut joining: Box<Joining>,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Option<Step>> {
        if budget.is_exhausted() {
            self.phase = Phase::Joining(joining);
            return Ok(Some(Step::Yield));
        }
        if joining.probe.is_some() {
            return self.step_pass(joining, budget, input);
        }
        // The build rows come back in the rows the step pays for.
        joining.build.set_max_rows(usize::try_from(budget.remaining()).unwrap_or(usize::MAX));
        match joining.build.advance(&self.build_codec, input.take_io())? {
            ReadStep::Io(request) => {
                self.phase = Phase::Joining(joining);
                return Ok(Some(Step::NeedIo(request)));
            }
            ReadStep::Batch(None) => {}
            ReadStep::Batch(Some(batch)) => {
                budget.charge(batch.num_rows(), 0);
                let (keys, hashes, valid) = self.keys_of(&batch, self.build_keys())?;
                let rows: Vec<(usize, u64, bool)> =
                    (0..batch.num_rows()).map(|row| (row, hashes[row], valid[row])).collect();
                self.insert_gathered(WORK, batch, &keys, &rows, env.batch_rows)?;
                if self.held() > env.operator_memory_limit {
                    if !joining.chunked && joining.stretch.level + 1 < MAX_LEVEL {
                        self.start_split(*joining, env)?;
                        return Ok(None);
                    }
                    if !joining.chunked {
                        // The last level: what was read is the first chunk.
                        joining.chunked = true;
                        self.chunk_probe = self.tracks_probe_rows().then(ChunkProbe::default);
                    }
                    self.start_pass(&mut joining)?;
                }
            }
            ReadStep::Done => {
                joining.build_done = true;
                self.start_pass(&mut joining)?;
            }
        }
        self.phase = Phase::Joining(joining);
        Ok(None)
    }

    /// Starts a pass over the probe rows of the stretch against the build rows read.
    fn start_pass(&mut self, joining: &mut Joining) -> Result<()> {
        self.finish_gathered(WORK)?;
        let file = joining.stretch.probe;
        let chunks = self.writer.chunks_of(file);
        let empty = self.parts[WORK].rows.is_empty();
        if let Some(seen) = &mut self.chunk_probe {
            seen.restart();
        }
        if joining.chunked && joining.build_done && empty && self.chunk_probe.is_some() {
            // The last chunk has no row: the pass that gives the probe rows without a match follows.
            joining.tail = true;
            joining.probe = Some(SpillReader::new(file, chunks));
            return Ok(());
        }
        // Without build rows a pass gives nothing, unless the join gives its probe rows without a match.
        let gives_nothing = empty && (joining.chunked || !self.tracks_probe_rows());
        // The last pass removes the file; the others leave it for the next.
        let last = !joining.chunked || (joining.build_done && self.chunk_probe.is_none());
        joining.probe = Some(match (last, gives_nothing) {
            (true, true) => SpillReader::new(file, 0),
            (true, false) => SpillReader::new(file, chunks),
            (false, _) => SpillReader::keeping(file, chunks),
        });
        Ok(())
    }

    /// One step of a pass over the probe rows of the stretch.
    fn step_pass(
        &mut self,
        mut joining: Box<Joining>,
        budget: &mut Budget,
        input: &mut Inputs,
    ) -> Result<Option<Step>> {
        // `step_stretch` steps a pass only once `start_pass` or the last pass set its reader.
        let reader = joining.probe.as_mut().invariant("the reader of a pass of a hash join")?;
        // Half the budget: the other half pays for the rows its matches give. A step that spent all but a unit has
        // none left for a row and its match: the pass goes on in the next one. (A chunk of a few rows used to end the
        // step with its read before the budget ran that low; a chunk now holds the rows of many batches.)
        let rows = budget.remaining() / 2;
        if rows == 0 && budget.spent() > 0 {
            self.phase = Phase::Joining(joining);
            return Ok(Some(Step::Yield));
        }
        reader.set_max_rows(usize::try_from(rows.max(1)).unwrap_or(usize::MAX));
        match reader.advance(&self.probe_codec, input.take_io())? {
            ReadStep::Io(request) => {
                self.phase = Phase::Joining(joining);
                return Ok(Some(Step::NeedIo(request)));
            }
            ReadStep::Batch(None) => {}
            ReadStep::Batch(Some(batch)) => {
                budget.charge(batch.num_rows(), 0);
                if joining.tail {
                    self.give_probe_rows_without_match(&batch)?;
                } else if let Some(at) = self.probe(&batch, Some(WORK), budget, None)? {
                    self.resume = Some((batch, Some(WORK), at));
                }
            }
            ReadStep::Done => {
                joining.probe = None;
                if joining.tail {
                    self.chunk_probe = None;
                    self.phase = Phase::NextStretch;
                    return Ok(None);
                }
                // The build rows read were probed by every probe row: what they give alone is given now.
                self.unmatched(WORK)?;
                self.take_part(WORK);
                if joining.build_done {
                    if !joining.chunked || self.chunk_probe.is_none() {
                        self.chunk_probe = None;
                        self.phase = Phase::NextStretch;
                        return Ok(None);
                    }
                    joining.tail = true;
                    let chunks = self.writer.chunks_of(joining.stretch.probe);
                    joining.probe = Some(SpillReader::new(joining.stretch.probe, chunks));
                    // A chunked join that tracks its probe rows has their marks: the test above.
                    self.chunk_probe
                        .as_mut()
                        .invariant("the marks of a chunked hash join")?
                        .restart();
                }
            }
        }
        self.phase = Phase::Joining(joining);
        Ok(None)
    }

    /// The rows of `batch`, probe rows of a stretch joined in chunks, that the join gives because no chunk matched them.
    fn give_probe_rows_without_match(&mut self, batch: &RecordBatch) -> Result<()> {
        let probe_keys = self.probe_keys().to_vec();
        let (_, _, valid) = self.keys_of(batch, &probe_keys)?;
        // The last pass starts only when the join tracks its probe rows (`start_pass`, `step_pass`).
        let seen =
            self.chunk_probe.as_ref().invariant("the marks of the last pass of a hash join")?;
        let pairs: Vec<(u32, Option<BuildRef>)> = (0..batch.num_rows())
            .filter(|&row| {
                let found = seen.found(row);
                match self.kind {
                    JoinType::Anti => self.anti_keeps(found, valid[row]),
                    JoinType::Semi => false,
                    _ => !found && self.probe_outer(),
                }
            })
            .map(|row| (row as u32, None))
            .collect();
        self.chunk_probe
            .as_mut()
            .invariant("the marks of the last pass of a hash join")?
            .advance(batch.num_rows());
        if !pairs.is_empty() {
            let out = self.output_batch(batch, &pairs)?;
            self.push_out(out)?;
        }
        Ok(())
    }

    /// Starts splitting the stretch of `joining`, whose build rows read so far do not fit: they go first to the
    /// stretches of the next level, then the rest of its build rows, then its probe rows.
    fn start_split(&mut self, joining: Joining, env: &StatementEnv) -> Result<()> {
        self.finish_gathered(WORK)?;
        let held = self.take_part(WORK);
        let level = joining.stretch.level + 1;
        self.keyed = Some(Keyed::new(level_seed(env.seed(), level)));
        let parts = (0..FANOUT)
            .map(|_| Stretch {
                build: env.new_spill_file(),
                probe: env.new_spill_file(),
                level,
                chunked: false,
            })
            .collect();
        let mut splitting = Box::new(Splitting {
            stretch: joining.stretch,
            reader: joining.build,
            building: true,
            parts,
            build_rows: [0; FANOUT],
            probe_rows: [0; FANOUT],
            keyed_rows: [0; FANOUT],
            unmatchable: 0,
        });
        for batch in &held.batches {
            self.split_rows(&mut splitting, batch)?;
        }
        self.phase = Phase::Splitting(splitting);
        Ok(())
    }

    fn step_splitting(
        &mut self,
        mut splitting: Box<Splitting>,
        budget: &mut Budget,
        input: &mut Inputs,
    ) -> Result<Option<Step>> {
        if budget.is_exhausted() {
            self.phase = Phase::Splitting(splitting);
            return Ok(Some(Step::Yield));
        }
        let codec = if splitting.building { &self.build_codec } else { &self.probe_codec };
        splitting.reader.set_max_rows(usize::try_from(budget.remaining()).unwrap_or(usize::MAX));
        match splitting.reader.advance(codec, input.take_io())? {
            ReadStep::Io(request) => {
                self.phase = Phase::Splitting(splitting);
                return Ok(Some(Step::NeedIo(request)));
            }
            ReadStep::Batch(None) => {}
            ReadStep::Batch(Some(batch)) => {
                budget.charge(batch.num_rows(), 0);
                self.split_rows(&mut splitting, &batch)?;
            }
            ReadStep::Done if splitting.building => {
                splitting.building = false;
                let file = splitting.stretch.probe;
                splitting.reader = SpillReader::new(file, self.writer.chunks_of(file));
            }
            ReadStep::Done => {
                self.queue_split(&splitting);
                // The stretches of the next level are read once what was gathered for them is written.
                self.writer.flush();
                self.phase = Phase::NextStretch;
                return Ok(None);
            }
        }
        self.phase = Phase::Splitting(splitting);
        Ok(None)
    }

    /// Writes the rows of `batch`, build rows or probe rows of the stretch being split, to the stretches of the next
    /// level by their hash with its seed.
    fn split_rows(&mut self, splitting: &mut Splitting, batch: &RecordBatch) -> Result<()> {
        let building = splitting.building;
        let columns = (if building { self.build_keys() } else { self.probe_keys() }).to_vec();
        let (_, hashes, valid) = self.keys_of(batch, &columns)?;
        let mut by_part: Vec<Vec<u32>> = vec![Vec::new(); FANOUT];
        for (row, hash) in hashes.iter().enumerate() {
            let index = if valid[row] {
                let index = Self::partition(*hash);
                if building {
                    splitting.keyed_rows[index] += 1;
                }
                index
            } else {
                let index = splitting.unmatchable % FANOUT;
                splitting.unmatchable += 1;
                index
            };
            by_part[index].push(row as u32);
        }
        for (index, rows) in by_part.into_iter().enumerate() {
            if rows.is_empty() {
                continue;
            }
            let count = rows.len() as u64;
            let slice = take_record_batch(batch, &UInt32Array::from(rows))?;
            let (codec, file) = if building {
                (&self.build_codec, splitting.parts[index].build)
            } else {
                (&self.probe_codec, splitting.parts[index].probe)
            };
            let mut bytes = Vec::new();
            codec.encode_into(&slice, &mut bytes)?;
            self.writer.gather(file, &bytes);
            if building {
                splitting.build_rows[index] += count;
            } else {
                splitting.probe_rows[index] += count;
            }
        }
        Ok(())
    }

    /// Queues the stretches a split wrote, before the others, in their order. When every build row whose key may
    /// match went to one stretch, splitting again would write them again: that stretch is joined in chunks. The rows
    /// whose key matches nothing are dealt in turn and land beside them too, so they do not count: counted, they
    /// would have the heavy rows written again at each level until too few of them were left to reach that stretch.
    fn queue_split(&mut self, splitting: &Splitting) {
        let total: u64 = splitting.keyed_rows.iter().sum();
        let undivided = total > 0 && splitting.keyed_rows.contains(&total);
        for index in (0..FANOUT).rev() {
            if splitting.build_rows[index] == 0 && splitting.probe_rows[index] == 0 {
                // Neither file was written.
                continue;
            }
            let mut stretch = splitting.parts[index];
            stretch.chunked = undivided && splitting.keyed_rows[index] == total;
            self.stretches.push_front(stretch);
        }
    }
}
