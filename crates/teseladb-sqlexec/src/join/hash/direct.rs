//! The hash join through a direct table (025 FR-049): the build row of each key at the place of the key.
//!
//! An inner join on one key of whole numbers keeps its build side together, as it comes, while its keys may be those
//! of a direct table: one a row and close together, as the identifiers a foreign key names often are. With the side
//! whole and such keys, the join fills an array with the row of each key at the place of the key, puts the side
//! together in one batch, and joins the probe rows as they come: no key is hashed, no row is taken to the partition
//! of its hash, and a probe row finds its build row with one read. A build side whose keys are not such, or that
//! does not fit, goes to the partitions and their tables as it always did, in steps its budget pays for.
//!
//! Through the tables of sixteen partitions a join of ten million rows took 12.3 ns a probe row with a million build
//! rows and 18.5 with five million; through a direct table, 3.9 and 7.6 (examples `join_floor` and `direct_floor`).

use std::collections::VecDeque;

use teseladb_columns::compute::select::take::OneLength;
use teseladb_columns::compute::take;

use super::*;
use crate::error::Invariant;

/// The places a direct table may have for each key of its build side: with more its keys are not close together,
/// and the tables of their hashes are smaller.
const SPREAD: u64 = 4;

/// The most places of a direct table, whatever its build side: 512 MiB of them.
const MOST_PLACES: u64 = 1 << 27;

/// The build side of a join kept together, as it came, with what its keys say of a direct table.
#[derive(Debug)]
pub(super) struct Together {
    batches: VecDeque<RecordBatch>,
    rows: u64,
    /// The rows whose key is not null, and the least and the most of their keys, each as a word.
    keys: u64,
    least: u64,
    most: u64,
}

impl Default for Together {
    fn default() -> Self {
        Self { batches: VecDeque::new(), rows: 0, keys: 0, least: u64::MAX, most: 0 }
    }
}

impl Together {
    /// The places a direct table of its keys has.
    fn span(&self) -> u64 {
        match self.keys {
            0 => 0,
            _ => (self.most - self.least).saturating_add(1),
        }
    }

    /// Whether a direct table may still be that of its keys: they are not too far apart, and each of its rows has
    /// a number of 32 bits.
    fn may_be_direct(&self) -> bool {
        self.span() <= MOST_PLACES && self.rows < u64::from(u32::MAX)
    }

    /// Whether its keys, the side whole, may be one a row and are close together.
    fn is_dense(&self) -> bool {
        let span = self.span();
        self.keys > 0
            && self.may_be_direct()
            && self.keys <= span
            && span <= self.keys.saturating_mul(SPREAD)
    }
}

/// Where the taking of the build rows kept together to their partitions goes on: the row of the first batch
/// still kept, and whether the build side is whole.
#[derive(Debug, Clone, Copy)]
pub(super) struct Scattering {
    row: usize,
    whole: bool,
}

/// The filling of a direct table: the batch and the row it goes on from, the rows before that batch, and the
/// table so far.
#[derive(Debug)]
pub(super) struct Filling {
    batch: usize,
    row: usize,
    base: usize,
    least: u64,
    places: Vec<u32>,
}

/// The direct table of a build side: for the key `least + n`, at place `n`, its row of `build` plus one, or zero
/// when no row has that key; and the build side in one batch.
#[derive(Debug)]
pub(super) struct Direct {
    pub(super) least: u64,
    pub(super) places: Vec<u32>,
    pub(super) build: RecordBatch,
    /// For each column of `build` the join gives: the column as one of texts or binary values of one length,
    /// when it is one ([`OneLength`]).
    one_length: Vec<Option<OneLength>>,
}

impl HashJoin {
    /// Whether the join goes through a direct table when its build side allows one: an inner join on one key of
    /// numbers, with no other condition.
    pub(super) fn may_go_direct(&self) -> bool {
        self.direct_allowed
            && self.kind == JoinType::Inner
            && self.numbers.is_some()
            && self.filter.is_none()
            && !self.null_aware
    }

    /// Keeps the rows of `batch` of the build side together, as they come, and sees what their keys say of a
    /// direct table.
    pub(super) fn keep_together(&mut self, batch: &RecordBatch) -> Result<()> {
        self.note_build(batch)?;
        let bytes = self.numbers.invariant("a direct table of keys that are not numbers")?;
        let key = *self.build_keys().first().invariant("a direct table without a key")?;
        let data = normalize_floats(batch.column(key)).to_data();
        let words = words_of(&data, bytes)?;
        let nulls = data.nulls().filter(|nulls| nulls.null_count() > 0);
        self.build_has_null |= nulls.is_some();
        self.buffers.count_batch(batch);
        let together = self.together.as_mut().invariant("no build side kept together")?;
        for (row, &word) in words.iter().enumerate() {
            if nulls.is_none_or(|nulls| nulls.is_valid(row)) {
                together.keys += 1;
                together.least = together.least.min(word);
                together.most = together.most.max(word);
            }
        }
        together.rows += batch.num_rows() as u64;
        together.batches.push_back(batch.clone());
        Ok(())
    }

    /// Whether the build rows kept together must go to their partitions now: their keys are too far apart for a
    /// direct table, or they pass what the operator may hold, or the statement's memory is under pressure. Asked
    /// once a whole batch is in, so that the answer does not depend on where the budget cut the steps.
    pub(super) fn outgrew_together(&mut self, env: &StatementEnv) -> bool {
        let Some(together) = &self.together else { return false };
        if !together.may_be_direct() || self.held() > env.operator_memory_limit {
            return true;
        }
        self.hold_outside(env);
        env.memory.check().is_err()
    }

    /// The phase that takes the build rows kept together to their partitions while the side still comes.
    pub(super) fn scattering() -> Phase {
        Phase::Scattering(Scattering { row: 0, whole: false })
    }

    /// What the join does with its build side kept together once it is whole: it fills a direct table when the
    /// keys allow one and it fits, and takes the rows to their partitions when they do not.
    pub(super) fn after_together(&mut self, env: &StatementEnv) -> Result<Phase> {
        let together = self.together.as_ref().invariant("no build side kept together")?;
        let (dense, least, places) = (together.is_dense(), together.least, together.span());
        let table = usize::try_from(places).unwrap_or(usize::MAX).saturating_mul(size_of::<u32>());
        if !dense || self.held().saturating_add(table) > env.operator_memory_limit {
            return Ok(Phase::Scattering(Scattering { row: 0, whole: true }));
        }
        self.send_bounds()?;
        let places = vec![0; places as usize];
        Ok(Phase::Filling(Box::new(Filling { batch: 0, row: 0, base: 0, least, places })))
    }

    /// Takes some of the build rows kept together to their partitions, as many of the first batch kept as the
    /// budget pays for; the phase that follows. With every row in its partition the join goes on as one that
    /// never kept them together: it reads the rest of its build side, or links the partitions when it is whole.
    pub(super) fn scatter_some(
        &mut self,
        at: Scattering,
        budget: &mut Budget,
        env: &StatementEnv,
    ) -> Result<Phase> {
        let together = self.together.as_mut().invariant("no build side kept together")?;
        let Some(batch) = together.batches.front().cloned() else {
            self.together = None;
            if !at.whole {
                return Ok(Phase::Build);
            }
            self.gather_build()?;
            self.send_bounds()?;
            return Ok(Phase::Linking(Linking::default()));
        };
        let left = batch.num_rows() - at.row;
        let rows = rows_within(&batch, at.row, budget).clamp(1, left.max(1)).min(left);
        if rows > 0 {
            budget.charge(rows, rows_bytes(&batch, at.row, at.row + rows));
            self.part_build(&batch.slice(at.row, rows))?;
        }
        if rows < left {
            return Ok(Phase::Scattering(Scattering { row: at.row + rows, ..at }));
        }
        // The batch is in its partitions whole: it is kept no more, and what the partitions hold is weighed as
        // when their rows come.
        if let Some(together) = &mut self.together {
            together.batches.pop_front();
        }
        self.buffers.uncount_batch(&batch);
        while self.held() > env.operator_memory_limit && self.spill_largest(env)? {}
        self.relieve_statement(env)?;
        Ok(Phase::Scattering(Scattering { row: 0, ..at }))
    }

    /// Writes in the direct table `fill` the places of some of the build rows kept together, as many as the
    /// budget pays for; the phase that follows. A key of two rows ends it: the rows go to their partitions, whose
    /// tables keep the chain of each key. With every row in its place the side goes into one batch, where the
    /// table says its rows are, and the probe side is read.
    pub(super) fn fill_some(&mut self, mut fill: Filling, budget: &mut Budget) -> Result<Phase> {
        let bytes = self.numbers.invariant("a direct table of keys that are not numbers")?;
        let key = *self.build_keys().first().invariant("a direct table without a key")?;
        let together = self.together.as_mut().invariant("no build side kept together")?;
        let Some(batch) = together.batches.get(fill.batch) else {
            let kept = std::mem::take(&mut together.batches);
            let kept = Vec::from(kept);
            let schema = kept.first().invariant("a direct table of no row")?.schema();
            let build = concat_batches(&schema, &kept)?;
            for batch in &kept {
                self.buffers.uncount_batch(batch);
            }
            self.buffers.count_batch(&build);
            self.together = None;
            // The columns of texts of one length, which the join then takes by the place of each value.
            let one_length = build
                .columns()
                .iter()
                .enumerate()
                .map(|(at, column)| self.gives_build(at).then(|| OneLength::of(column)).flatten())
                .collect();
            self.direct =
                Some(Direct { least: fill.least, places: fill.places, build, one_length });
            return Ok(Phase::Probe);
        };
        let left = batch.num_rows() - fill.row;
        let rows = left.min(usize::try_from(budget.remaining().max(1)).unwrap_or(usize::MAX));
        let data = normalize_floats(batch.column(key)).slice(fill.row, rows).to_data();
        let words = words_of(&data, bytes)?;
        let nulls = data.nulls();
        for (row, &word) in words.iter().enumerate() {
            if nulls.is_some_and(|nulls| nulls.is_null(row)) {
                continue;
            }
            let place = fill
                .places
                .get_mut(word.wrapping_sub(fill.least) as usize)
                .invariant("a build key outside the keys of its side")?;
            if *place != 0 {
                return Ok(Phase::Scattering(Scattering { row: 0, whole: true }));
            }
            *place = (fill.base + fill.row + row) as u32 + 1;
        }
        budget.charge_units(rows as u64);
        fill.row += rows;
        if fill.row == batch.num_rows() {
            fill.base += fill.row;
            fill.batch += 1;
            fill.row = 0;
        }
        Ok(Phase::Filling(Box::new(fill)))
    }

    /// Joins the probe rows of `batch` through the direct table, from the row `from` says and as many as the
    /// budget pays for; where it goes on, when rows are left. Each row reads the place of its key: the rows that
    /// find a build row there are the pairs, in their order. The probe columns go out as they came when every
    /// row found one, and the build columns are taken from the one batch of the side.
    pub(super) fn probe_direct(
        &mut self,
        batch: &RecordBatch,
        budget: &mut Budget,
        from: Option<Resume>,
    ) -> Result<Option<Resume>> {
        let bytes = self.numbers.invariant("a direct table of keys that are not numbers")?;
        let key = *self.probe_keys().first().invariant("a direct table without a key")?;
        let first = from.map_or(0, |at| at.row);
        let left = batch.num_rows() - first;
        let rows = left.min(usize::try_from(budget.remaining().max(1)).unwrap_or(usize::MAX));
        let slice = batch.slice(first, rows);
        let data = normalize_floats(slice.column(key)).to_data();
        let words = words_of(&data, bytes)?;
        let nulls = data.nulls().filter(|nulls| nulls.null_count() > 0);
        let direct = self.direct.as_ref().invariant("no direct table")?;
        // What the place of each key says, zero for a key without a build row: one read a row, and nothing
        // written for the row but that. The rows are listed only when some found none.
        let (least, places) = (direct.least, direct.places.as_slice());
        let mut entries: Vec<u32> = words
            .iter()
            .map(|&word| places.get(word.wrapping_sub(least) as usize).copied().unwrap_or(0))
            .collect();
        if let Some(nulls) = nulls {
            for (row, entry) in entries.iter_mut().enumerate() {
                if nulls.is_null(row) {
                    *entry = 0;
                }
            }
        }
        budget.charge_units(rows as u64);
        let pairs = entries.iter().filter(|&&entry| entry != 0).count();
        if pairs > 0 {
            let probe_side = match pairs == rows {
                true => slice.columns().to_vec(),
                false => {
                    let found: Vec<u32> = (0..rows as u32)
                        .zip(&entries)
                        .filter(|&(_, &entry)| entry != 0)
                        .map(|(row, _)| row)
                        .collect();
                    entries.retain(|&entry| entry != 0);
                    let found = UInt32Array::from(found);
                    self.taken(slice.columns(), &found, |column| self.gives_probe(column))?
                }
            };
            for entry in &mut entries {
                *entry -= 1;
            }
            let entries = UInt32Array::from(entries);
            let build_side = direct
                .build
                .columns()
                .iter()
                .zip(&direct.one_length)
                .enumerate()
                .map(|(at, (column, one_length))| match (self.gives_build(at), one_length) {
                    // A column the join does not give stays as it is, and is read by nothing.
                    (false, _) => Ok(Rc::clone(column)),
                    (true, Some(one_length)) => {
                        taken_by_place(pairs);
                        Ok(one_length.take(entries.values())?)
                    }
                    (true, None) => Ok(take(column.as_ref(), &entries, None)?),
                })
                .collect::<Result<Vec<_>>>()?;
            let out = self.give(probe_side, build_side, pairs)?;
            self.push_out(out)?;
        }
        let next = first + rows;
        Ok((next < batch.num_rows()).then_some(Resume { row: next, entry: NONE, found: false }))
    }

    /// Gives back the direct table and the batch of its build side: the probe side ended.
    pub(super) fn end_direct(&mut self) {
        if let Some(direct) = self.direct.take() {
            self.buffers.uncount_batch(&direct.build);
        }
    }

    /// The bytes of the places of the direct table, filled or being filled.
    pub(super) fn direct_bytes(&self) -> usize {
        let filling = match &self.phase {
            Phase::Filling(fill) => fill.places.len(),
            _ => 0,
        };
        let filled = self.direct.as_ref().map_or(0, |direct| direct.places.len());
        (filling + filled) * size_of::<u32>()
    }
}
