//! The build side of the hash join: its rows into the chained table of their partition, its keys gathered, and its
//! largest partitions to the temporary store when the side does not fit.

use super::*;

impl HashJoin {
    /// Adds the rows of `batch` to the build side of their partitions, or to the files of the spilled ones.
    pub(super) fn add_build(&mut self, batch: &RecordBatch) -> Result<()> {
        let (keys, hashes, valid) = self.keys_of(batch, self.build_keys())?;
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
            let keys_of_part: Vec<(usize, u64, bool)> = rows
                .iter()
                .map(|&row| (row as usize, hashes[row as usize], valid[row as usize]))
                .collect();
            self.insert(index, slice, &keys, &keys_of_part);
        }
        Ok(())
    }

    fn insert(
        &mut self,
        index: usize,
        slice: RecordBatch,
        keys: &Rows,
        rows: &[(usize, u64, bool)],
    ) {
        self.buffers.count_batch(&slice);
        let part = &mut self.parts[index];
        let batch = part.batches.len() as u32;
        part.held += rows_bytes(&slice, 0, slice.num_rows());
        part.batches.push(slice);
        self.link(index, keys, rows, |position| (batch, position as u32));
    }

    /// Gathers the build rows of each partition in memory into one batch, once the side is whole. The rows come in
    /// the batches of their input, each split among the partitions, so a partition holds thousands of batches of a
    /// few rows, and the output of every probe batch reads the list of all of them: a join of two large tables spent
    /// 99 % of its time there (025 campaign, profiled pass j1-base). The rows keep their order, and the link of each
    /// follows it to its place in the batch. A partition whose rows the links of one batch cannot number stays as it
    /// is.
    pub(super) fn gather_build(&mut self) -> Result<()> {
        for part in &mut self.parts {
            if part.batches.len() < 2 {
                continue;
            }
            let mut starts = Vec::with_capacity(part.batches.len());
            let mut rows = 0_usize;
            for batch in &part.batches {
                starts.push(rows);
                rows += batch.num_rows();
            }
            if u32::try_from(rows).is_err() {
                continue;
            }
            let gathered = concat_batches(&part.batches[0].schema(), &part.batches)?;
            for batch in &part.batches {
                self.buffers.uncount_batch(batch);
            }
            self.buffers.count_batch(&gathered);
            part.batches = vec![gathered];
            for place in &mut part.rows {
                *place = (0, (starts[place.0 as usize] + place.1 as usize) as u32);
            }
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
        keys: &Rows,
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
        keys: &Rows,
        rows: &[(usize, u64, bool)],
        place: impl Fn(usize) -> (u32, u32),
    ) {
        let converter = &self.converter;
        let part = &mut self.parts[index];
        // A partition without rows takes the table its keys ask for: with them beside their chains when they are
        // short and of one length.
        if let (true, Some(bytes)) = (part.rows.is_empty(), self.inline) {
            part.table = Table::Inline { table: HashTable::new(), bytes };
        }
        let stored = part.keys.get_or_insert_with(|| converter.empty_rows(0, 0));
        for (position, &(row, hash, valid)) in rows.iter().enumerate() {
            if let Some(&(_, ahead, _)) = rows.get(position + ASKED_AHEAD) {
                part.table.prefetch(ahead);
            }
            let entry = part.rows.len() as u32;
            part.rows.push(place(position));
            stored.push(keys.row(row));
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
                        + part.keys.as_ref().map_or(0, Rows::size)
                        + part.table.allocated_bytes()
                })
                .sum::<usize>()
    }

    /// Sends the largest partition in memory to the temporary store.
    pub(super) fn spill_largest(&mut self, env: &StatementEnv) -> Result<bool> {
        let Some(index) = (0..FANOUT)
            .filter(|&index| {
                self.parts[index].build_file.is_none() && !self.parts[index].rows.is_empty()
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
        self.parts[index].probe_file = Some(env.new_spill_file());
        Ok(true)
    }
}
