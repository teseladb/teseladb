//! The build side of the hash join: its rows into the chained table of their partition, its keys gathered, and its
//! largest partitions to the temporary store when the side does not fit.

use super::*;

impl HashJoin {
    /// Adds the rows of `batch` to the build side of their partitions, or to the files of the spilled ones.
    pub(super) fn add_build(&mut self, batch: &RecordBatch) -> Result<()> {
        self.note_build(batch)?;
        self.part_build(batch)
    }

    /// Counts the rows of `batch` of the build side and takes the bounds of their keys.
    pub(super) fn note_build(&mut self, batch: &RecordBatch) -> Result<()> {
        if let Some((_, tracker)) = &mut self.bounds {
            let columns: Vec<ArrayRef> = match self.build {
                BuildSide::Left => &self.left_keys,
                BuildSide::Right => &self.right_keys,
            }
            .iter()
            .map(|&column| Rc::clone(batch.column(column)))
            .collect();
            tracker.add(&columns)?;
        }
        self.build_rows += batch.num_rows() as u64;
        Ok(())
    }

    /// Takes the rows of `batch`, already counted, to the build side of their partitions, or to the files of the
    /// spilled ones.
    pub(super) fn part_build(&mut self, batch: &RecordBatch) -> Result<()> {
        // The keys say the partition of each row; the rows are linked into its table once the side is whole.
        let (_, hashes, valid) = self.keys_of(batch, self.build_keys())?;
        self.build_has_null |= valid.iter().any(|valid| !valid);
        let mut by_part: Vec<Vec<u32>> = vec![Vec::new(); FANOUT];
        for (row, hash) in hashes.iter().enumerate() {
            // A row whose key matches nothing is never looked up, so any partition holds it: the rows are dealt in
            // turn instead of by their hash, which is the same for every null key and would put them all in one
            // partition, too large to join when it comes back from the spill (FR-034). The turn follows the rows'
            // order, so the spill points do not depend on the budget.
            let index = if valid[row] {
                Self::partition(*hash)
            } else {
                let index = self.unmatchable % FANOUT;
                self.unmatchable += 1;
                index
            };
            by_part[index].push(row as u32);
        }
        parted(batch.num_rows());
        for (index, rows) in by_part.into_iter().enumerate() {
            if rows.is_empty() {
                continue;
            }
            let slice = take_record_batch(batch, &UInt32Array::from(rows.clone()))?;
            if let Some(file) = self.parts[index].build_file {
                let mut bytes = Vec::new();
                self.build_codec.encode_into(&slice, &mut bytes)?;
                // A few rows of each batch: gathered into whole chunks of the partition's file.
                self.writer.gather(file, &bytes);
                continue;
            }
            self.keep(index, slice);
        }
        Ok(())
    }

    /// Keeps the build rows `slice` in partition `index`, not linked yet. Linked as they came, the rows of a batch
    /// went to the tables of all the partitions, in use at once: with five million build rows an insertion took
    /// 31 ns, 16 ns for each probe row of a join of ten million (example `join_floor`). They are linked when the
    /// side is whole ([`HashJoin::link_some`]), each partition's against its table alone.
    fn keep(&mut self, index: usize, slice: RecordBatch) {
        self.buffers.count_batch(&slice);
        let part = &mut self.parts[index];
        part.held += rows_bytes(&slice, 0, slice.num_rows());
        part.unlinked += slice.num_rows();
        part.batches.push(slice);
    }

    /// Links some of the build rows kept in memory into the table of their partition, from `at` on, as many as
    /// the budget pays for; where the linking goes on, or `None` once every row is linked.
    pub(super) fn link_some(
        &mut self,
        mut at: Linking,
        budget: &mut Budget,
    ) -> Result<Option<Linking>> {
        loop {
            let Some(part) = self.parts.get(at.index) else { return Ok(None) };
            let batch = match part.batches.get(at.batch) {
                Some(batch) if part.build_file.is_none() && part.unlinked > 0 => batch.clone(),
                _ => {
                    at = Linking { index: at.index + 1, batch: 0, row: 0 };
                    continue;
                }
            };
            let left = batch.num_rows() - at.row;
            if left == 0 {
                at = Linking { batch: at.batch + 1, row: 0, ..at };
                continue;
            }
            let rows = left.min(usize::try_from(budget.remaining().max(1)).unwrap_or(usize::MAX));
            let slice = batch.slice(at.row, rows);
            let (keys, hashes, valid) = self.keys_of(&slice, self.build_keys())?;
            let linked: Vec<(usize, u64, bool)> =
                (0..rows).map(|row| (row, hashes[row], valid[row])).collect();
            let (batch_index, first) = (at.batch as u32, at.row);
            self.link(at.index, &keys, &linked, |position| {
                (batch_index, (first + position) as u32)
            });
            self.parts[at.index].unlinked -= rows;
            budget.charge_units(rows as u64);
            return Ok(Some(Linking { row: at.row + rows, ..at }));
        }
    }

    /// Links every build row kept in memory, whatever it costs.
    #[cfg(test)]
    pub(super) fn link_all(&mut self) -> Result<()> {
        let mut at = Linking::default();
        while let Some(next) = self.link_some(at, &mut Budget::unlimited())? {
            at = next;
        }
        Ok(())
    }

    /// Gathers the build rows of each partition in memory into one batch, once the side is whole. The rows come in
    /// the batches of their input, each split among the partitions, so a partition holds thousands of batches of a
    /// few rows, and the output of every probe batch reads the list of all of them: a join of two large tables spent
    /// 99 % of its time there (025 campaign, profiled pass j1-base). The rows keep their order, and each is linked
    /// after, where it is in the batch. A partition whose rows the links of one batch cannot number stays as it is.
    pub(super) fn gather_build(&mut self) -> Result<()> {
        for part in &mut self.parts {
            if part.batches.len() < 2 {
                continue;
            }
            let rows: usize = part.batches.iter().map(RecordBatch::num_rows).sum();
            if u32::try_from(rows).is_err() {
                continue;
            }
            let gathered = concat_batches(&part.batches[0].schema(), &part.batches)?;
            for batch in &part.batches {
                self.buffers.uncount_batch(batch);
            }
            self.buffers.count_batch(&gathered);
            part.batches = vec![gathered];
        }
        Ok(())
    }

    /// Adds the rows of `piece`, read back from a spilled partition in the rows a step pays for, gathered into
    /// batches of `target` rows: kept as they come, thousands of small batches would hold more than their rows.
    /// Each row is linked where it will be once gathered, which the probe only reads after the last piece.
    pub(super) fn insert_gathered(
        &mut self,
        index: usize,
        piece: RecordBatch,
        keys: &Keys,
        rows: &[(usize, u64, bool)],
        target: usize,
    ) -> Result<()> {
        let base = self.parts[index].rows.len();
        self.link(index, keys, rows, |position| {
            (((base + position) / target) as u32, ((base + position) % target) as u32)
        });
        let part = &mut self.parts[index];
        let gather = part.gather.get_or_insert_with(|| BatchCoalescer::new(piece.schema(), target));
        gather.push_batch(piece)?;
        while let Some(batch) = gather.next_completed_batch() {
            self.buffers.count_batch(&batch);
            part.held += rows_bytes(&batch, 0, batch.num_rows());
            part.batches.push(batch);
        }
        Ok(())
    }

    /// The last rows gathered from a spilled partition, once all of it was read.
    pub(super) fn finish_gathered(&mut self, index: usize) -> Result<()> {
        let part = &mut self.parts[index];
        if let Some(mut gather) = part.gather.take() {
            gather.finish_buffered_batch()?;
            while let Some(batch) = gather.next_completed_batch() {
                self.buffers.count_batch(&batch);
                part.held += rows_bytes(&batch, 0, batch.num_rows());
                part.batches.push(batch);
            }
        }
        Ok(())
    }

    /// Takes partition `index` out of memory, leaving an empty one: its batches' buffers are no longer held by it.
    pub(super) fn take_part(&mut self, index: usize) -> Part {
        let part = std::mem::take(&mut self.parts[index]);
        for batch in &part.batches {
            self.buffers.uncount_batch(batch);
        }
        part
    }

    /// Links the build rows `rows` of `keys` into the table of partition `index`, each stored at `place(position)`.
    fn link(
        &mut self,
        index: usize,
        keys: &Keys,
        rows: &[(usize, u64, bool)],
        place: impl Fn(usize) -> (u32, u32),
    ) {
        let converter = &self.converter;
        let part = &mut self.parts[index];
        // A partition without rows takes the table its keys ask for: with them beside their chains when they are
        // short and of one length. The rows it is to link are known once the side is whole, and the table takes
        // the room of all of them: grown as the rows came, it moved each entry once more.
        if part.rows.is_empty() {
            let room = part.unlinked;
            part.table = match (self.numbers, self.inline) {
                (Some(_), _) => Table::Numbers(HashTable::with_capacity(room)),
                (None, Some(bytes)) => {
                    Table::Inline { table: HashTable::with_capacity(room), bytes }
                }
                (None, None) => Table::Kept(HashTable::with_capacity(room)),
            };
            part.rows.reserve(room);
            part.next.reserve(room);
            part.matched.reserve(room);
        }
        // A table that keeps each key beside its chain reads none from the keys kept: they are not kept.
        let kept_apart = match (&part.table, keys) {
            (Table::Kept(_), Keys::Rows(rows)) => Some(rows),
            _ => None,
        };
        let stored = part.keys.get_or_insert_with(|| converter.empty_rows(0, 0));
        for (position, &(row, hash, valid)) in rows.iter().enumerate() {
            if let Some(&(_, ahead, _)) = rows.get(position + ASKED_AHEAD) {
                part.table.prefetch(ahead);
            }
            let entry = part.rows.len() as u32;
            part.rows.push(place(position));
            if let Some(apart) = kept_apart {
                stored.push(apart.row(row));
            }
            part.matched.push(false);
            if !valid {
                part.next.push(NONE);
                continue;
            }
            // The chain of the key: the new row goes first and points to the previous head.
            let head = part.table.link(hash, entry, stored, keys, row);
            part.next.push(head);
        }
        part.held += rows.len() * 16;
    }

    /// The bytes the partitions in memory hold: the buffers of their batches, each once, and the links, keys and
    /// table of each.
    pub(super) fn held(&self) -> usize {
        self.buffers.memory_usage()
            + self
                .parts
                .iter()
                .map(|part| {
                    part.rows.len() * 16
                        + part.unlinked * UNLINKED_BYTES
                        + part.keys.as_ref().map_or(0, Rows::size)
                        + part.table.allocated_bytes()
                })
                .sum::<usize>()
            + self.direct_bytes()
    }

    /// Sends the largest partition in memory to the temporary store.
    pub(super) fn spill_largest(&mut self, env: &StatementEnv) -> Result<bool> {
        let Some(index) = (0..FANOUT)
            .filter(|&index| {
                self.parts[index].build_file.is_none() && !self.parts[index].batches.is_empty()
            })
            .max_by_key(|&index| self.parts[index].held)
        else {
            return Ok(false);
        };
        let file = env.new_spill_file();
        let part = self.take_part(index);
        let mut bytes = Vec::new();
        for batch in &part.batches {
            self.build_codec.encode_into(batch, &mut bytes)?;
        }
        self.writer.queue(file, bytes);
        self.parts[index].build_file = Some(file);
        if let Some(told) = &self.told {
            told.runs.set(told.runs.get() + 1);
        }
        self.parts[index].probe_file = Some(env.new_spill_file());
        Ok(true)
    }
}
