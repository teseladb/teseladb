//! The probe side of the hash join: each row looks up its key, the pairs become output batches, and the rows of the
//! build side without a match are given at the end for the outer kinds.

use teseladb_columns::compute::take;

use super::*;
use crate::error::Invariant;

impl HashJoin {
    pub(super) fn output_batch(
        &self,
        probe: &RecordBatch,
        pairs: &[(u32, Option<BuildRef>)],
    ) -> Result<Batch> {
        // Every probe row once and in its order, as when each finds the one build row of its key: the batch is
        // given as it is, with no copy of its rows.
        let whole = pairs.len() == probe.num_rows()
            && pairs.iter().enumerate().all(|(at, (row, _))| *row as usize == at);
        let probe_side = match whole {
            true => probe.clone(),
            false => {
                let rows = UInt32Array::from(pairs.iter().map(|(row, _)| *row).collect::<Vec<_>>());
                take_record_batch(probe, &rows)?
            }
        };
        if matches!(self.kind, JoinType::Semi | JoinType::Anti) {
            return Ok(RecordBatch::try_new_with_options(
                self.schema.clone(),
                probe_side.columns().to_vec(),
                &RecordBatchOptions::new().with_row_count(Some(pairs.len())),
            )?);
        }
        let build_schema = match self.build {
            BuildSide::Left => &self.left_schema,
            BuildSide::Right => &self.right_schema,
        };
        let build_side =
            build_columns(build_schema, &self.parts, pairs.iter().map(|(_, build)| *build))?;
        self.give(probe_side.columns().to_vec(), build_side, pairs.len())
    }

    /// The batch of `rows` pairs the join gives, of the columns of its probe and its build side: all of them, or
    /// those the operator after it asked for alone, whatever the others hold.
    pub(super) fn give(
        &self,
        probe: Vec<ArrayRef>,
        build: Vec<ArrayRef>,
        rows: usize,
    ) -> Result<Batch> {
        let Some(given) = &self.given else {
            return self.assemble(&self.schema, probe, build, rows);
        };
        let (left, right) = match self.build {
            BuildSide::Left => (build, probe),
            BuildSide::Right => (probe, build),
        };
        let columns = given
            .columns
            .iter()
            .map(|&column| match column.checked_sub(left.len()) {
                Some(of_right) => Rc::clone(&right[of_right]),
                None => Rc::clone(&left[column]),
            })
            .collect();
        Ok(RecordBatch::try_new_with_options(
            self.schema.clone(),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(rows)),
        )?)
    }

    /// Whether the join gives column `column` of its probe side: a column it does not give is not gathered.
    pub(super) fn gives_probe(&self, column: usize) -> bool {
        self.given.as_ref().is_none_or(|given| given.probe[column])
    }

    /// Whether the join gives column `column` of its build side.
    pub(super) fn gives_build(&self, column: usize) -> bool {
        self.given.as_ref().is_none_or(|given| given.build[column])
    }

    /// The rows `rows` of the columns `columns` of one side that the join gives, each taken; a column it does
    /// not give stays as it is, and is read by nothing.
    pub(super) fn taken(
        &self,
        columns: &[ArrayRef],
        rows: &UInt32Array,
        gives: impl Fn(usize) -> bool,
    ) -> Result<Vec<ArrayRef>> {
        columns
            .iter()
            .enumerate()
            .map(|(at, column)| match gives(at) {
                true => Ok(take(column.as_ref(), rows, None)?),
                false => Ok(Rc::clone(column)),
            })
            .collect()
    }

    pub(super) fn assemble(
        &self,
        schema: &SchemaRef,
        probe: Vec<ArrayRef>,
        build: Vec<ArrayRef>,
        rows: usize,
    ) -> Result<Batch> {
        let columns = match self.build {
            BuildSide::Left => build.into_iter().chain(probe).collect(),
            BuildSide::Right => probe.into_iter().chain(build).collect(),
        };
        Ok(RecordBatch::try_new_with_options(
            schema.clone(),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(rows)),
        )?)
    }

    /// Which pairs of `candidates` (a probe row of `batch`, a partition and an entry of its build side) meet the
    /// condition of the join.
    fn admitted(
        &self,
        filter: &Rc<dyn PhysicalExpr>,
        batch: &RecordBatch,
        candidates: &[(u32, usize, u32)],
    ) -> Result<Vec<bool>> {
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let probe_rows =
            UInt32Array::from(candidates.iter().map(|(row, _, _)| *row).collect::<Vec<_>>());
        let probe = take_record_batch(batch, &probe_rows)?.columns().to_vec();
        let build_schema = match self.build {
            BuildSide::Left => &self.left_schema,
            BuildSide::Right => &self.right_schema,
        };
        let refs = candidates.iter().map(|&(_, index, entry)| {
            let (batch, at) = self.parts[index].rows[entry as usize];
            Some((index, batch, at))
        });
        let build = build_columns(build_schema, &self.parts, refs)?;
        let pairs = self.assemble(&self.pair_schema, probe, build, candidates.len())?;
        let mask = filter.evaluate(&pairs)?.into_array(candidates.len())?;
        let mask = mask.as_any().downcast_ref::<BooleanArray>().ok_or_else(|| {
            SqlError::Internal(format!("a join condition gave {}", mask.data_type()))
        })?;
        Ok((0..candidates.len()).map(|i| mask.is_valid(i) && mask.value(i)).collect())
    }

    /// Joins the probe rows of `batch` with partition `index` in memory, or with every partition in memory when
    /// `index` is `None`, sending the rows of spilled partitions to their files. It walks at most as many matches as
    /// the budget pays for: when it stops inside the chain of a row, it gives where to resume, `from` of the next
    /// call: that row, the next entry of its chain and whether the row already found a match.
    pub(super) fn probe(
        &mut self,
        batch: &RecordBatch,
        only: Option<usize>,
        budget: &mut Budget,
        from: Option<Resume>,
    ) -> Result<Option<Resume>> {
        if self.direct.is_some() {
            return self.probe_direct(batch, budget, from);
        }
        let probe_keys = self.probe_keys().to_vec();
        let (keys, hashes, valid) = self.keys_of(batch, &probe_keys)?;
        if let (Some(index), true) = (only, from.is_none())
            && self.kind == JoinType::Inner
            && self.filter.is_none()
            && self.chunk_probe.is_none()
            && self.probe_unique(batch, index, (&keys, &hashes, &valid), budget)?
        {
            return Ok(None);
        }
        let semi_like = matches!(self.kind, JoinType::Semi | JoinType::Anti);
        let marks_build = self.marks_build();
        // A semi or anti join without a condition that probes with its left rows needs one match of a row, not all of
        // them. One that builds its left side marks every build row of the key instead, and a chain whose head is
        // already marked was marked whole by an earlier probe row, so it is not walked again.
        let first_only = semi_like && !marks_build && self.filter.is_none();
        let skip_marked = marks_build && self.filter.is_none();
        // Which build rows found a match is read by the kinds that give them, or the others, at the end; an inner
        // join reads it nowhere and does not write it, a place of its own in memory for each match.
        let marks = marks_build || self.build_outer();
        let cap = budget.remaining().max(1) as usize;
        let (first, mut resumed_entry, mut carried) = match from {
            Some(Resume { row, entry, found }) => (row, Some(entry), found),
            None => (0, None, false),
        };
        let mut probed: Vec<u32> = Vec::with_capacity(batch.num_rows() - first);
        let mut candidates: Vec<(u32, usize, u32)> = Vec::new();
        let mut spilled: Vec<Vec<u32>> = vec![Vec::new(); FANOUT];
        let mut stop: Option<(usize, u32)> = None;
        for row in first..batch.num_rows() {
            // A spilled stretch is joined in one partition; its rows were put together by the hash of their level.
            let index = only.unwrap_or_else(|| Self::partition(hashes[row]));
            let resumed = resumed_entry.take();
            if resumed.is_none() && only.is_none() && self.parts[index].probe_file.is_some() {
                spilled[index].push(row as u32);
                continue;
            }
            probed.push(row as u32);
            let part = &self.parts[index];
            // The head of the row's chain and, when the table knows it, that the chain is that row alone: its next
            // one is then not read.
            let (mut entry, alone) = match (resumed, &part.keys) {
                (Some(entry), _) => (entry, false),
                (None, Some(stored)) if valid[row] => part
                    .table
                    .head(hashes[row], stored, &keys, row)
                    .filter(|&(head, _)| !(skip_marked && part.matched[head as usize]))
                    .unwrap_or((NONE, false)),
                _ => (NONE, false),
            };
            while entry != NONE {
                if candidates.len() >= cap {
                    stop = Some((row, entry));
                    break;
                }
                walked();
                candidates.push((row as u32, index, entry));
                if first_only || alone {
                    break;
                }
                touched();
                entry = part.next[entry as usize];
            }
            if stop.is_some() {
                break;
            }
        }
        let admitted = match &self.filter {
            Some(filter) => self.admitted(filter, batch, &candidates)?,
            None => vec![true; candidates.len()],
        };
        // The output follows the order of the probe rows, each with its matches: it does not depend on where a step
        // cut the probe side.
        let mut pairs: Vec<(u32, Option<BuildRef>)> = Vec::new();
        let mut next = 0;
        let mut resume = None;
        for &row in &probed {
            // A row resumed from the last call keeps what it found there.
            let mut found = std::mem::take(&mut carried) && row as usize == first;
            while next < candidates.len() && candidates[next].0 == row {
                let (_, index, entry) = candidates[next];
                if admitted[next] {
                    found = true;
                    let part = &mut self.parts[index];
                    if marks {
                        touched();
                        part.matched[entry as usize] = true;
                    }
                    if !semi_like {
                        let (batch, at) = part.place(entry);
                        pairs.push((row, Some((index, batch, at))));
                    }
                }
                next += 1;
            }
            if let Some((stopped, entry)) = stop
                && stopped == row as usize
            {
                // The rest of its chain comes in the next call, which decides whether it is given alone.
                resume = Some(Resume { row: stopped, entry, found });
                break;
            }
            // In a stretch joined in chunks, whether a probe row found a match in an earlier chunk.
            let earlier = match &mut self.chunk_probe {
                Some(seen) if !marks_build => Some(seen.mark(row as usize, found)),
                _ => None,
            };
            let give_alone = match (self.kind, earlier) {
                // The build rows of a join that builds its left side are given at the end.
                (JoinType::Semi | JoinType::Anti, _) if marks_build => false,
                // Across chunks, a semi join gives a row at its first match; the rows without one come in the tail.
                (JoinType::Semi, Some(earlier)) => found && !earlier,
                (_, Some(_)) => false,
                (JoinType::Semi, None) => found,
                (JoinType::Anti, None) => self.anti_keeps(found, valid[row as usize]),
                (_, None) => !found && self.probe_outer(),
            };
            if give_alone {
                pairs.push((row, None));
            }
        }
        for (index, rows) in spilled.into_iter().enumerate() {
            if let (false, Some(file)) = (rows.is_empty(), self.parts[index].probe_file) {
                let slice = take_record_batch(batch, &UInt32Array::from(rows))?;
                let mut bytes = Vec::new();
                self.probe_codec.encode_into(&slice, &mut bytes)?;
                self.writer.gather(file, &bytes);
            }
        }
        // The matches walked: at most what the budget paid for, the rest of a chain waits for the next step.
        budget.charge_units(candidates.len() as u64);
        if !pairs.is_empty() {
            let out = self.output_batch(batch, &pairs)?;
            self.push_out(out)?;
        }
        if resume.is_none()
            && let Some(seen) = &mut self.chunk_probe
        {
            // The batch was probed whole: the next one's rows come after its rows.
            seen.advance(batch.num_rows());
        }
        Ok(resume)
    }

    /// With the build side whole: when its tables do not fit the cache, the probe rows are kept by partition as
    /// they come and joined a partition after another once the probe side ends, each against a table that stays
    /// in the cache while its rows are joined.
    pub(super) fn start_deferring(&mut self, env: &StatementEnv) {
        let tables: usize = self.parts.iter().map(|part| part.table.allocated_bytes()).sum();
        if tables < DEFER_FROM_BYTES {
            return;
        }
        let schema = match self.build {
            BuildSide::Left => &self.right_schema,
            BuildSide::Right => &self.left_schema,
        };
        self.deferred = (0..FANOUT)
            .map(|_| Deferred {
                gathered: BatchCoalescer::new(schema.clone(), env.batch_rows),
                whole: Vec::new(),
            })
            .collect();
    }

    /// Keeps the probe rows of `batch` for their partitions; those of a spilled partition go to its file, as when
    /// a batch is probed as it comes. Past the operator's limit the rows kept are joined now, a partition after
    /// another, and the rows that come after are kept again: a probe side that does not fit kept whole is joined
    /// in rounds. Probed as it came once the limit was reached, a join of ten million rows with a million under
    /// 100 MiB took 37.6 ns a probe row where it takes 17.9 with all the memory (example `join_floor`).
    pub(super) fn defer(&mut self, batch: &RecordBatch, env: &StatementEnv) -> Result<()> {
        let probe_keys = self.probe_keys().to_vec();
        let (_, hashes, _) = self.keys_of(batch, &probe_keys)?;
        let mut rows: Vec<Vec<u32>> = vec![Vec::new(); FANOUT];
        for (row, hash) in hashes.iter().enumerate() {
            rows[Self::partition(*hash)].push(row as u32);
        }
        for (index, rows) in rows.into_iter().enumerate() {
            if rows.is_empty() {
                continue;
            }
            let slice = take_record_batch(batch, &UInt32Array::from(rows))?;
            if let Some(file) = self.parts[index].probe_file {
                let mut bytes = Vec::new();
                self.probe_codec.encode_into(&slice, &mut bytes)?;
                self.writer.gather(file, &bytes);
                continue;
            }
            self.deferred_bytes += slice.get_array_memory_size();
            kept_for_later(slice.num_rows());
            let kept = &mut self.deferred[index];
            kept.gathered.push_batch(slice)?;
            while let Some(whole) = kept.gathered.next_completed_batch() {
                kept.whole.push(whole);
            }
        }
        if self.held().saturating_add(self.deferred_bytes) > env.operator_memory_limit {
            self.join_deferred()?;
            self.start_deferring(env);
        }
        Ok(())
    }

    /// Queues the probe rows kept to be joined, the batches of a partition one after another, and keeps no more.
    pub(super) fn join_deferred(&mut self) -> Result<()> {
        for (index, mut kept) in std::mem::take(&mut self.deferred).into_iter().enumerate() {
            kept.gathered.finish_buffered_batch()?;
            while let Some(whole) = kept.gathered.next_completed_batch() {
                kept.whole.push(whole);
            }
            self.to_probe.extend(kept.whole.into_iter().map(|batch| (batch, index, 0)));
        }
        self.deferred_bytes = 0;
        Ok(())
    }

    /// The probe of an inner join without a condition against one partition whose build rows are in one batch and
    /// whose table keeps each key beside its chain, when every chain the batch finds is of one row, as the keys of
    /// the table a foreign key names are. The table alone says the build row of each probe row: the pairs are the
    /// rows that found one, in their order, the probe batch is given as it is when all did, and the build columns
    /// are taken from the partition's batch. `false`, with nothing done, when it is not such a probe: a chain of
    /// several rows, a table that keeps its keys apart, or a budget that does not pay for the batch. Walked row by
    /// row and pair by pair, such a probe took 8.4 ns a probe row to find its pairs, 2.4 to list them and 5.3 to
    /// give them, of the 28.8 of the join (example `join_floor`).
    fn probe_unique(
        &mut self,
        batch: &RecordBatch,
        index: usize,
        (keys, hashes, valid): (&Keys, &[u64], &[bool]),
        budget: &mut Budget,
    ) -> Result<bool> {
        let part = &self.parts[index];
        let [build] = part.batches.as_slice() else {
            return Ok(false);
        };
        let rows = batch.num_rows();
        if rows as u64 > budget.remaining().max(1) {
            return Ok(false);
        }
        let alone = match (&part.table, keys) {
            (Table::Inline { table, bytes }, Keys::Rows(keys)) => find_alone(rows, valid, |row| {
                if let Some(&ahead) = hashes.get(row + ASKED_AHEAD) {
                    table.prefetch(ahead);
                }
                let key = inline_key(keys.row(row).data(), *bytes);
                table.find(hashes[row], |slot| slot.key == key).map(|slot| (slot.head, slot.alone))
            }),
            (Table::Numbers(table), Keys::Numbers(words)) => find_alone(rows, valid, |row| {
                if let Some(&ahead) = hashes.get(row + ASKED_AHEAD) {
                    table.prefetch(ahead);
                }
                let word = words[row];
                table
                    .find(hashes[row], |slot| slot.word == word)
                    .map(|slot| (slot.head, slot.alone))
            }),
            _ => return Ok(false),
        };
        let Some((found, entries)) = alone else {
            return Ok(false);
        };
        budget.charge_units(entries.len() as u64);
        if entries.is_empty() {
            return Ok(true);
        }
        let pairs = entries.len();
        let probe_side = match pairs == rows {
            true => batch.columns().to_vec(),
            false => {
                let found = UInt32Array::from(found);
                self.taken(batch.columns(), &found, |column| self.gives_probe(column))?
            }
        };
        let entries = UInt32Array::from(entries);
        let build_side =
            self.taken(build.columns(), &entries, |column| self.gives_build(column))?;
        let out = self.give(probe_side, build_side, pairs)?;
        self.push_out(out)?;
        Ok(true)
    }

    pub(super) fn push_out(&mut self, batch: Batch) -> Result<()> {
        let coalescer = self.out.as_mut().invariant("no coalescer")?;
        coalescer.push_batch(batch)?;
        while let Some(batch) = coalescer.next_completed_batch() {
            self.ready.push_back(batch);
        }
        Ok(())
    }

    /// The build rows of partition `index` that found no match, with nulls on the probe side; for a semi or anti join
    /// that builds its left side, its matched build rows (semi) or the others (anti), alone.
    pub(super) fn unmatched(&mut self, index: usize) -> Result<()> {
        let marks_build = self.marks_build();
        if !self.build_outer() && !marks_build {
            return Ok(());
        }
        let keep_matched = marks_build && self.kind == JoinType::Semi;
        let part = &self.parts[index];
        let refs: Vec<Option<BuildRef>> = part
            .matched
            .iter()
            .enumerate()
            .filter(|(_, matched)| **matched == keep_matched)
            .map(|(entry, _)| {
                let (batch, row) = part.rows[entry];
                Some((index, batch, row))
            })
            .collect();
        if refs.is_empty() {
            return Ok(());
        }
        if marks_build {
            let build = build_columns(&self.left_schema, &self.parts, refs.iter().copied())?;
            let out = RecordBatch::try_new_with_options(
                self.schema.clone(),
                build,
                &RecordBatchOptions::new().with_row_count(Some(refs.len())),
            )?;
            return self.push_out(out);
        }
        let probe_schema = match self.build {
            BuildSide::Left => &self.right_schema,
            BuildSide::Right => &self.left_schema,
        };
        let build_schema = match self.build {
            BuildSide::Left => &self.left_schema,
            BuildSide::Right => &self.right_schema,
        };
        let probe = probe_schema
            .fields()
            .iter()
            .map(|field| new_null_array(field.data_type(), refs.len()))
            .collect();
        let build = build_columns(build_schema, &self.parts, refs.iter().copied())?;
        let out = self.give(probe, build, refs.len())?;
        self.push_out(out)
    }
}

/// The build columns of `refs` from the batches of `parts`, nulls where a reference is `None`.
fn build_columns(
    schema: &SchemaRef,
    parts: &[Part],
    refs: impl Iterator<Item = Option<BuildRef>>,
) -> Result<Vec<ArrayRef>> {
    let refs: Vec<Option<BuildRef>> = refs.collect();
    // Every row from one batch, as when a partition is joined on its own and keeps its build rows in one: its
    // columns are taken from that batch, with no walk over the batches of every partition.
    let one = refs.first().copied().flatten().filter(|&(part, batch, _)| {
        refs.iter().all(|build| matches!(build, Some((p, b, _)) if (*p, *b) == (part, batch)))
    });
    if let Some((part, batch, _)) = one {
        let rows = UInt32Array::from_iter_values(refs.iter().flatten().map(|&(_, _, row)| row));
        let batch = &parts[part].batches[batch as usize];
        return (0..schema.fields().len())
            .map(|column| Ok(take(batch.column(column).as_ref(), &rows, None)?))
            .collect();
    }
    gathered_from_many(refs.len());
    let refs = refs.into_iter();
    // Where the batches of each partition start among those of all of them. One more source, of a single null row,
    // stands for the missing build rows.
    let mut offsets = Vec::with_capacity(parts.len());
    let mut sources = 0;
    for part in parts {
        offsets.push(sources);
        sources += part.batches.len();
    }
    let null_slot = sources;
    let indices: Vec<(usize, usize)> = refs
        .map(|build| match build {
            Some((part, batch, row)) => (offsets[part] + batch as usize, row as usize),
            None => (null_slot, 0),
        })
        .collect();
    // Column by column over the batches as they are held: a build side without columns gives none, and its rows are
    // kept by their count.
    schema
        .fields()
        .iter()
        .enumerate()
        .map(|(column, field)| {
            let null_row = new_null_array(field.data_type(), 1);
            let arrays: Vec<&dyn Array> = parts
                .iter()
                .flat_map(|part| &part.batches)
                .map(|batch| batch.column(column).as_ref())
                .chain(std::iter::once(null_row.as_ref()))
                .collect();
            Ok(interleave(&arrays, &indices)?)
        })
        .collect()
}

/// The rows of a batch of `rows` rows that find their key, and the build row of each, when every chain found
/// is of one row: `None` as soon as one is of more. `slot_of` gives, for the key of a row, the head of its
/// chain and whether the chain is that row alone, if the table has the key.
fn find_alone(
    rows: usize,
    valid: &[bool],
    mut slot_of: impl FnMut(usize) -> Option<(u32, bool)>,
) -> Option<(Vec<u32>, Vec<u32>)> {
    let mut found: Vec<u32> = Vec::with_capacity(rows);
    let mut entries: Vec<u32> = Vec::with_capacity(rows);
    for row in (0..rows).filter(|&row| valid[row]) {
        if let Some((head, alone)) = slot_of(row) {
            if !alone {
                return None;
            }
            found.push(row as u32);
            entries.push(head);
        }
    }
    Some((found, entries))
}
