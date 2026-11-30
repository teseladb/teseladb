//! The hash join (025 FR-049, FR-050).
//!
//! The algorithm is the original's: the build side goes into a hash table from the hash of its keys to its rows,
//! chained, and each row of the probe side looks up its key; the kinds of join differ in what they give for the rows
//! without a match. The wrapper is the node's: both sides are split into stretches of the hash (16 partitions); a step
//! reads the rows its budget pays for; when the build side does not fit, its largest partitions go to the temporary
//! store, the probe rows of those partitions follow them there, and each spilled partition is joined alone at the end.
//! Keys are compared as bytes in the row format; a null key never matches. A cross join is a join on no key.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, BooleanArray, UInt32Array, new_null_array};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::{interleave_record_batch, take_record_batch};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::hash_table::HashTable;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::row::{RowConverter, Rows, SortField};
use teseladb_hash::Keyed;
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryTracker;
use teseladb_sqlplan::common::{Result, SqlError};

use super::{BoundsSink, BoundsTracker, BuildSide, JoinType, drops_unmatched_probe_rows};
use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error;
use crate::operator::{Batch, InputId, Inputs, Operator, SpillFile, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;
use crate::spill::{ReadStep, SpillCodec, SpillReader, SpillWriter};

const FANOUT: usize = 16;
const NONE: u32 = u32::MAX;

/// The rows of the build side of one partition, its table and which rows found a match.
#[derive(Debug, Default)]
struct Part {
    batches: Vec<RecordBatch>,
    rows: Vec<(u32, u32)>,
    keys: Option<Rows>,
    table: HashTable<u32>,
    next: Vec<u32>,
    matched: Vec<bool>,
    /// The bytes of its rows and of their links, which choose the partition to spill; what the operator holds is
    /// counted by buffer (`HashJoin::buffers`).
    held: usize,
    build_file: Option<SpillFile>,
    probe_file: Option<SpillFile>,
    /// The build rows read back from the spill, gathered into whole batches.
    gather: Option<BatchCoalescer>,
}

#[derive(Debug)]
enum Phase {
    Build,
    Probe,
    /// Gives the build rows without a match of the partitions in memory.
    Unmatched(usize),
    /// Joins the spilled partition `part`: reads its build rows, then its probe rows.
    Spilled {
        part: usize,
        reader: SpillReader,
        building: bool,
    },
    Done,
}

/// The hash join of a left input (0) and a right input (1).
#[derive(Debug)]
pub struct HashJoin {
    kind: JoinType,
    build: BuildSide,
    left_keys: Vec<usize>,
    right_keys: Vec<usize>,
    left_schema: SchemaRef,
    right_schema: SchemaRef,
    schema: SchemaRef,
    converter: RowConverter,
    keyed: Option<Keyed>,
    parts: Vec<Part>,
    /// The buffers the batches of the partitions in memory keep, each counted once for the whole operator: the
    /// parts of a batch split by `take` share the data buffers of its view columns and the values of its
    /// dictionaries, and a batch read back is shared by nothing else.
    buffers: RecordBatchMemoryTracker,
    build_codec: SpillCodec,
    probe_codec: SpillCodec,
    writer: SpillWriter,
    pending: Option<(Batch, usize)>,
    phase: Phase,
    out: Option<BatchCoalescer>,
    flushed: bool,
    ready: VecDeque<Batch>,
    /// The condition a pair with equal keys must also meet, over the left columns followed by the right ones.
    filter: Option<Rc<dyn PhysicalExpr>>,
    /// The schema the condition reads: the left columns and the right ones, all admitting nulls.
    pair_schema: SchemaRef,
    /// Whether a null key equals a null key.
    null_equal: bool,
    /// Whether an anti join keeps the semantics of `NOT IN`.
    null_aware: bool,
    /// The rows of the build side, and whether one of them has a null key.
    build_rows: u64,
    build_has_null: bool,
    /// The build rows so far whose key matches nothing, dealt in turn among the partitions.
    unmatchable: usize,
    /// A probe batch whose walk stopped inside the chain of a row, the partition it probes (all, when `None`) and
    /// where it resumes.
    resume: Option<(RecordBatch, Option<usize>, Resume)>,
    /// Where the bounds of the build side's keys go once it is whole, and what it gathered of them (025 FR-052).
    bounds: Option<(BoundsSink, BoundsTracker)>,
}

fn nullable(schema: &Schema, nullable: bool) -> Vec<FieldRef> {
    schema
        .fields()
        .iter()
        .map(|field| {
            Rc::new(Field::new(
                field.name(),
                field.data_type().clone(),
                nullable || field.is_nullable(),
            ))
        })
        .collect()
}

impl HashJoin {
    /// The join `kind` of `left` and `right` on the pairs of columns `left_keys[i] = right_keys[i]`, building
    /// `build`.
    pub fn try_new(
        kind: JoinType,
        left: SchemaRef,
        right: SchemaRef,
        left_keys: Vec<usize>,
        right_keys: Vec<usize>,
        build: BuildSide,
    ) -> Result<Self> {
        if left_keys.len() != right_keys.len() {
            return Err(SqlError::Plan("a hash join has as many keys on each side".into()));
        }
        let (left_keys, right_keys) = if kind == JoinType::Cross {
            (Vec::new(), Vec::new())
        } else {
            (left_keys, right_keys)
        };
        let fields = if left_keys.is_empty() {
            vec![SortField::new(DataType::Null)]
        } else {
            left_keys
                .iter()
                .map(|&column| SortField::new(left.field(column).data_type().clone()))
                .collect()
        };
        let schema = match kind {
            JoinType::Semi | JoinType::Anti => left.clone(),
            _ => {
                let left_null = matches!(kind, JoinType::Right | JoinType::Full);
                let right_null = matches!(kind, JoinType::Left | JoinType::Full);
                let mut fields = nullable(&left, left_null);
                fields.extend(nullable(&right, right_null));
                Rc::new(Schema::new(fields))
            }
        };
        let (build_schema, probe_schema) = match build {
            BuildSide::Left => (left.clone(), right.clone()),
            BuildSide::Right => (right.clone(), left.clone()),
        };
        let mut pair_fields = nullable(&left, true);
        pair_fields.extend(nullable(&right, true));
        Ok(Self {
            filter: None,
            pair_schema: Rc::new(Schema::new(pair_fields)),
            null_equal: false,
            null_aware: false,
            build_rows: 0,
            build_has_null: false,
            unmatchable: 0,
            resume: None,
            bounds: None,
            kind,
            build,
            left_keys,
            right_keys,
            left_schema: left,
            right_schema: right,
            schema,
            converter: RowConverter::new(fields)?,
            keyed: None,
            parts: (0..FANOUT).map(|_| Part::default()).collect(),
            buffers: RecordBatchMemoryTracker::new(),
            build_codec: SpillCodec::try_new(build_schema)?,
            probe_codec: SpillCodec::try_new(probe_schema)?,
            writer: SpillWriter::default(),
            pending: None,
            phase: Phase::Build,
            out: None,
            flushed: false,
            ready: VecDeque::new(),
        })
    }

    /// The same join, whose pairs with equal keys must also meet `filter`, over the left columns followed by the
    /// right ones; the rows whose pairs it all refused count as rows without a match.
    pub fn with_filter(mut self, filter: Option<Rc<dyn PhysicalExpr>>) -> Self {
        self.filter = filter;
        self
    }

    /// The same join, where a null key matches a null key when `null_equal`, as the set operations want.
    pub fn with_null_equal(mut self, null_equal: bool) -> Self {
        self.null_equal = null_equal;
        self
    }

    /// The same join, which as an anti join keeps the semantics of `NOT IN` when `null_aware`: no row when the
    /// right side has a null key, and no left row with a null key unless the right side is empty.
    pub fn with_null_aware(mut self, null_aware: bool) -> Self {
        self.null_aware = null_aware;
        self
    }

    /// The same join, which sends the bounds of its build side's keys to `sink` once the build side is whole (025
    /// FR-052), named by the probe side's key columns. Only a join that never gives a probe row without a match
    /// ([`drops_unmatched_probe_rows`]) sends them: set the null semantics first; for any other the sink is dropped.
    ///
    /// # Errors
    ///
    /// A key type the row format does not take.
    pub fn with_build_bounds(mut self, sink: Option<BoundsSink>) -> Result<Self> {
        let Some(sink) = sink else { return Ok(self) };
        if self.build_keys().is_empty()
            || !drops_unmatched_probe_rows(self.kind, self.build, self.null_equal, self.null_aware)
        {
            return Ok(self);
        }
        let (build_schema, probe_schema) = match self.build {
            BuildSide::Left => (&self.left_schema, &self.right_schema),
            BuildSide::Right => (&self.right_schema, &self.left_schema),
        };
        let names =
            self.probe_keys().iter().map(|&k| probe_schema.field(k).name().clone()).collect();
        let types: Vec<DataType> =
            self.build_keys().iter().map(|&k| build_schema.field(k).data_type().clone()).collect();
        let tracker = BoundsTracker::try_new(names, &types)?;
        self.bounds = Some((sink, tracker));
        Ok(self)
    }

    /// Sends the bounds of the build side's keys, once: the build side is whole.
    fn send_bounds(&mut self) -> Result<()> {
        if let Some((sink, tracker)) = self.bounds.take() {
            (sink.0)(&tracker.bounds()?);
        }
        Ok(())
    }

    /// Whether an anti join gives a probe row: one without a match, under the semantics of `NOT IN` when the join
    /// is null aware.
    fn anti_keeps(&self, found: bool, valid: bool) -> bool {
        if !self.null_aware {
            return !found;
        }
        if self.build_rows == 0 {
            return true;
        }
        !self.build_has_null && valid && !found
    }

    fn build_input(&self) -> InputId {
        match self.build {
            BuildSide::Left => InputId(0),
            BuildSide::Right => InputId(1),
        }
    }

    fn probe_input(&self) -> InputId {
        InputId(1 - self.build_input().0)
    }

    fn build_keys(&self) -> &[usize] {
        match self.build {
            BuildSide::Left => &self.left_keys,
            BuildSide::Right => &self.right_keys,
        }
    }

    fn probe_keys(&self) -> &[usize] {
        match self.build {
            BuildSide::Left => &self.right_keys,
            BuildSide::Right => &self.left_keys,
        }
    }

    /// Whether this is a semi or anti join that builds its left side: the probe rows only mark the build rows they
    /// match, and the build rows are given at the end, the matched ones (semi) or the others (anti).
    fn marks_build(&self) -> bool {
        self.build == BuildSide::Left && matches!(self.kind, JoinType::Semi | JoinType::Anti)
    }

    /// Whether the build rows without a match are given, with nulls on the probe side.
    fn build_outer(&self) -> bool {
        match self.build {
            BuildSide::Left => matches!(self.kind, JoinType::Left | JoinType::Full),
            BuildSide::Right => matches!(self.kind, JoinType::Right | JoinType::Full),
        }
    }

    /// Whether the probe rows without a match are given, with nulls on the build side.
    fn probe_outer(&self) -> bool {
        match self.build {
            BuildSide::Left => matches!(self.kind, JoinType::Right | JoinType::Full),
            BuildSide::Right => matches!(self.kind, JoinType::Left | JoinType::Full),
        }
    }

    /// The key rows of `batch` on `columns`, their hashes and whether each key has no null.
    fn keys_of(
        &self,
        batch: &RecordBatch,
        columns: &[usize],
    ) -> Result<(Rows, Vec<u64>, Vec<bool>)> {
        let keyed =
            self.keyed.as_ref().ok_or_else(|| SqlError::Internal("join not started".into()))?;
        if columns.is_empty() {
            // A join on no key, the cross join: every row has the same key, one null that matches.
            let rows = self
                .converter
                .convert_columns(&[new_null_array(&DataType::Null, batch.num_rows())])?;
            let hashes = rows.iter().map(|row| keyed.bytes(row.data())).collect();
            return Ok((rows, hashes, vec![true; batch.num_rows()]));
        }
        let arrays: Vec<ArrayRef> =
            columns.iter().map(|&column| batch.column(column).clone()).collect();
        let rows = self.converter.convert_columns(&arrays)?;
        let hashes = rows.iter().map(|row| keyed.bytes(row.data())).collect();
        // A null key matches nothing, unless nulls are equal: the row format then compares them as equal bytes.
        let valid = (0..batch.num_rows())
            .map(|row| self.null_equal || arrays.iter().all(|array| array.is_valid(row)))
            .collect();
        Ok((rows, hashes, valid))
    }

    fn partition(hash: u64) -> usize {
        ((hash >> 40) as usize) % FANOUT
    }

    /// Adds the rows of `batch` to the build side of their partitions, or to the files of the spilled ones.
    fn add_build(&mut self, batch: &RecordBatch) -> Result<()> {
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
                self.writer.queue(file, bytes);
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

    /// Adds the rows of `piece`, read back from a spilled partition in the rows a step pays for, gathered into
    /// batches of `target` rows: kept as they come, thousands of small batches would hold more than their rows.
    /// Each row is linked where it will be once gathered, which the probe only reads after the last piece.
    fn insert_gathered(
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
    fn finish_gathered(&mut self, index: usize) -> Result<()> {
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
    fn take_part(&mut self, index: usize) -> Part {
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
        let stored = part.keys.get_or_insert_with(|| converter.empty_rows(0, 0));
        for (position, &(row, hash, valid)) in rows.iter().enumerate() {
            let entry = part.rows.len() as u32;
            part.rows.push(place(position));
            stored.push(keys.row(row));
            part.matched.push(false);
            if !valid {
                part.next.push(NONE);
                continue;
            }
            // The chain of the key: the new row goes first and points to the previous head.
            let head =
                match part.table.find_mut(hash, |&head| stored_row_eq(stored, head, keys, row)) {
                    Some(head) => std::mem::replace(head, entry),
                    None => {
                        part.table.insert(hash, entry);
                        NONE
                    }
                };
            part.next.push(head);
        }
        part.held += rows.len() * 16;
    }

    /// The bytes the partitions in memory hold: the buffers of their batches, each once, and the links, keys and
    /// table of each.
    fn held(&self) -> usize {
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
    fn spill_largest(&mut self, env: &StatementEnv) -> Result<bool> {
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

    fn output_batch(
        &self,
        probe: &RecordBatch,
        pairs: &[(u32, Option<BuildRef>)],
    ) -> Result<Batch> {
        let probe_rows = UInt32Array::from(pairs.iter().map(|(row, _)| *row).collect::<Vec<_>>());
        let probe_side = take_record_batch(probe, &probe_rows)?;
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
        self.assemble(&self.schema, probe_side.columns().to_vec(), build_side, pairs.len())
    }

    fn assemble(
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
    fn probe(
        &mut self,
        batch: &RecordBatch,
        only: Option<usize>,
        budget: &mut Budget,
        from: Option<Resume>,
    ) -> Result<Option<Resume>> {
        let probe_keys = self.probe_keys().to_vec();
        let (keys, hashes, valid) = self.keys_of(batch, &probe_keys)?;
        let semi_like = matches!(self.kind, JoinType::Semi | JoinType::Anti);
        let marks_build = self.marks_build();
        // A semi or anti join without a condition that probes with its left rows needs one match of a row, not all of
        // them. One that builds its left side marks every build row of the key instead, and a chain whose head is
        // already marked was marked whole by an earlier probe row, so it is not walked again.
        let first_only = semi_like && !marks_build && self.filter.is_none();
        let skip_marked = marks_build && self.filter.is_none();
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
            let index = Self::partition(hashes[row]);
            let resumed = resumed_entry.take();
            if resumed.is_none() && only.is_none() && self.parts[index].probe_file.is_some() {
                spilled[index].push(row as u32);
                continue;
            }
            probed.push(row as u32);
            let part = &self.parts[index];
            let mut entry = match (resumed, &part.keys) {
                (Some(entry), _) => entry,
                (None, Some(stored)) if valid[row] => part
                    .table
                    .find(hashes[row], |&head| stored_row_eq(stored, head, &keys, row))
                    .copied()
                    .filter(|&head| !(skip_marked && part.matched[head as usize]))
                    .unwrap_or(NONE),
                _ => NONE,
            };
            while entry != NONE {
                if candidates.len() >= cap {
                    stop = Some((row, entry));
                    break;
                }
                candidates.push((row as u32, index, entry));
                if first_only {
                    break;
                }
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
                    part.matched[entry as usize] = true;
                    if !semi_like {
                        let (batch, at) = part.rows[entry as usize];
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
            let give_alone = match self.kind {
                // The build rows of a join that builds its left side are given at the end.
                JoinType::Semi | JoinType::Anti if marks_build => false,
                JoinType::Semi => found,
                JoinType::Anti => self.anti_keeps(found, valid[row as usize]),
                _ => !found && self.probe_outer(),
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
                self.writer.queue(file, bytes);
            }
        }
        // The matches walked: at most what the budget paid for, the rest of a chain waits for the next step.
        budget.charge_units(candidates.len() as u64);
        if !pairs.is_empty() {
            let out = self.output_batch(batch, &pairs)?;
            self.push_out(out)?;
        }
        Ok(resume)
    }

    fn push_out(&mut self, batch: Batch) -> Result<()> {
        let coalescer =
            self.out.as_mut().ok_or_else(|| SqlError::Internal("no coalescer".into()))?;
        coalescer.push_batch(batch)?;
        while let Some(batch) = coalescer.next_completed_batch() {
            self.ready.push_back(batch);
        }
        Ok(())
    }

    /// The build rows of partition `index` that found no match, with nulls on the probe side; for a semi or anti join
    /// that builds its left side, its matched build rows (semi) or the others (anti), alone.
    fn unmatched(&mut self, index: usize) -> Result<()> {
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
        let out = self.assemble(&self.schema, probe, build, refs.len())?;
        self.push_out(out)
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        if self.keyed.is_none() {
            if self.null_aware && self.marks_build() {
                // `NOT IN` decides a left row by whether the right side has a null key, known only once it is
                // built: the original never swaps it either.
                return Err(SqlError::Plan("a null-aware anti join builds its right side".into()));
            }
            self.keyed = Some(Keyed::new(env.seed()));
            self.out = Some(BatchCoalescer::new(self.schema.clone(), env.batch_rows));
        }
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Ok(Step::Output(batch));
            }
            if self.writer.is_busy() {
                if let Some(request) = self.writer.advance(input.take_io())? {
                    return Ok(Step::NeedIo(request));
                }
                continue;
            }
            if let Some((slice, only, at)) = self.resume.take() {
                // The chain of a probe row goes on where the last step stopped.
                if budget.is_exhausted() {
                    self.resume = Some((slice, only, at));
                    return Ok(Step::Yield);
                }
                if let Some(next) = self.probe(&slice, only, budget, Some(at))? {
                    self.resume = Some((slice, only, next));
                }
                continue;
            }
            match &mut self.phase {
                Phase::Build | Phase::Probe => {
                    let building = matches!(self.phase, Phase::Build);
                    let id = if building { self.build_input() } else { self.probe_input() };
                    if self.pending.is_none() {
                        match input.take(id) {
                            Some(batch) if batch.num_rows() == 0 => continue,
                            Some(batch) => self.pending = Some((batch, 0)),
                            None if input.is_finished(id) => {
                                self.phase =
                                    if building { Phase::Probe } else { Phase::Unmatched(0) };
                                if building {
                                    // The build side is whole: its bounds go to the probe side's leaves.
                                    self.send_bounds()?;
                                }
                                continue;
                            }
                            None => return Ok(Step::NeedInput(id)),
                        }
                    }
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    let Some((batch, from)) = self.pending.take() else { continue };
                    // The probe side takes half the budget: the other half pays for the rows its matches give.
                    let rows = if building || budget.spent() == 0 {
                        rows_within(&batch, from, &Budget::new((budget.remaining() / 2).max(1)))
                    } else {
                        0
                    };
                    let rows = if building { rows_within(&batch, from, budget) } else { rows };
                    if rows == 0 {
                        self.pending = Some((batch, from));
                        return Ok(Step::Yield);
                    }
                    budget.charge(rows, rows_bytes(&batch, from, from + rows));
                    let slice = batch.slice(from, rows);
                    if from + rows < batch.num_rows() {
                        self.pending = Some((batch, from + rows));
                    }
                    if building {
                        self.add_build(&slice)?;
                        while self.held() > env.operator_memory_limit {
                            if !self.spill_largest(env)? {
                                return Err(error::exceeded_memory_limit(
                                    "the build side of a hash join does not fit and has nothing left to spill",
                                ));
                            }
                        }
                    } else if let Some(at) = self.probe(&slice, None, budget, None)? {
                        self.resume = Some((slice, None, at));
                    }
                }
                Phase::Unmatched(index) => {
                    let index = *index;
                    if index >= FANOUT {
                        self.phase = self.next_spilled(0);
                        continue;
                    }
                    if self.parts[index].probe_file.is_none() {
                        self.unmatched(index)?;
                        self.take_part(index);
                    }
                    self.phase = Phase::Unmatched(index + 1);
                }
                Phase::Spilled { part, reader, building } => {
                    let (index, is_build) = (*part, *building);
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    let codec = if is_build { &self.build_codec } else { &self.probe_codec };
                    // A chunk comes back in the rows the step pays for: all of the budget when building, half of it
                    // when probing, the other half paying for the rows its matches give.
                    let share = if is_build { budget.remaining() } else { budget.remaining() / 2 };
                    reader.set_max_rows(usize::try_from(share).unwrap_or(usize::MAX));
                    match reader.advance(codec, input.take_io())? {
                        ReadStep::Io(request) => return Ok(Step::NeedIo(request)),
                        ReadStep::Batch(None) => {}
                        ReadStep::Batch(Some(batch)) => {
                            budget.charge(batch.num_rows(), 0);
                            if is_build {
                                let (keys, hashes, valid) =
                                    self.keys_of(&batch, self.build_keys())?;
                                let rows: Vec<(usize, u64, bool)> = (0..batch.num_rows())
                                    .map(|row| (row, hashes[row], valid[row]))
                                    .collect();
                                self.insert_gathered(index, batch, &keys, &rows, env.batch_rows)?;
                                if self.held() > env.operator_memory_limit {
                                    return Err(error::exceeded_memory_limit(format!(
                                        "a spilled stretch of a hash join holds {} bytes when joined, over the \
                                         limit of {} bytes ({} rows, {} batches)",
                                        self.held(),
                                        env.operator_memory_limit,
                                        self.parts[index].rows.len(),
                                        self.parts[index].batches.len()
                                    )));
                                }
                            } else if let Some(at) =
                                self.probe(&batch, Some(index), budget, None)?
                            {
                                self.resume = Some((batch, Some(index), at));
                            }
                        }
                        ReadStep::Done => {
                            if is_build {
                                self.finish_gathered(index)?;
                                let file =
                                    self.parts[index].probe_file.unwrap_or(SpillFile(u64::MAX));
                                let chunks = self.writer.chunks_of(file);
                                self.phase = Phase::Spilled {
                                    part: index,
                                    reader: SpillReader::new(file, chunks),
                                    building: false,
                                };
                            } else {
                                self.unmatched(index)?;
                                self.take_part(index);
                                self.phase = self.next_spilled(index + 1);
                            }
                        }
                    }
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                }
                Phase::Done => {
                    if !self.flushed {
                        self.flushed = true;
                        let coalescer = self
                            .out
                            .as_mut()
                            .ok_or_else(|| SqlError::Internal("no coalescer".into()))?;
                        coalescer.finish_buffered_batch()?;
                        while let Some(batch) = coalescer.next_completed_batch() {
                            self.ready.push_back(batch);
                        }
                        continue;
                    }
                    return Ok(Step::Done);
                }
            }
        }
    }

    /// The phase that joins the first spilled partition from `from`, or the end.
    fn next_spilled(&mut self, from: usize) -> Phase {
        for index in from..FANOUT {
            if let Some(file) = self.parts[index].build_file.take() {
                let chunks = self.writer.chunks_of(file);
                return Phase::Spilled {
                    part: index,
                    reader: SpillReader::new(file, chunks),
                    building: true,
                };
            }
        }
        Phase::Done
    }
}

/// Whether the stored key `entry` of a partition equals the key `row` of `keys`.
fn stored_row_eq(stored: &Rows, entry: u32, keys: &Rows, row: usize) -> bool {
    stored.row(entry as usize).data() == keys.row(row).data()
}

/// A row of the build side: its partition, its batch in the partition and its place in the batch.
type BuildRef = (usize, u32, u32);

/// Where the probe of a batch resumes: the row whose chain it was walking, the next entry of the chain and whether
/// the row already found a match.
#[derive(Debug, Clone, Copy)]
struct Resume {
    row: usize,
    entry: u32,
    found: bool,
}

/// The build columns of `refs` from the batches of `parts`, nulls where a reference is `None`.
fn build_columns(
    schema: &SchemaRef,
    parts: &[Part],
    refs: impl Iterator<Item = Option<BuildRef>>,
) -> Result<Vec<ArrayRef>> {
    // One more source, of a single null row, stands for the missing build rows; its schema admits the nulls.
    let fields: Vec<FieldRef> = nullable(schema, true);
    let null_schema = Rc::new(Schema::new(fields));
    // A build side without columns keeps its rows by their count.
    let null_row = RecordBatch::try_new_with_options(
        null_schema.clone(),
        null_schema.fields().iter().map(|field| new_null_array(field.data_type(), 1)).collect(),
        &RecordBatchOptions::new().with_row_count(Some(1)),
    )?;
    let mut offsets = Vec::with_capacity(parts.len());
    let mut sources: Vec<RecordBatch> = Vec::new();
    for part in parts {
        offsets.push(sources.len());
        for batch in &part.batches {
            sources.push(RecordBatch::try_new_with_options(
                null_schema.clone(),
                batch.columns().to_vec(),
                &RecordBatchOptions::new().with_row_count(Some(batch.num_rows())),
            )?);
        }
    }
    sources.push(null_row);
    let null_slot = sources.len() - 1;
    let indices: Vec<(usize, usize)> = refs
        .map(|build| match build {
            Some((part, batch, row)) => (offsets[part] + batch as usize, row as usize),
            None => (null_slot, 0),
        })
        .collect();
    let sources: Vec<&RecordBatch> = sources.iter().collect();
    Ok(interleave_record_batch(&sources, &indices)?.columns().to_vec())
}

impl Operator for HashJoin {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.step_inner(budget, input, env).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        2
    }

    fn name(&self) -> &'static str {
        "HashJoin"
    }
}

#[cfg(test)]
mod tests {
    use teseladb_columns::array::{AsArray, Int64Array, StringViewArray};

    use super::*;

    #[test]
    fn the_parts_of_a_build_batch_count_the_view_data_they_share_once() -> Result<()> {
        let schema = Rc::new(Schema::new(vec![
            Field::new("k", DataType::Int64, false),
            Field::new("v", DataType::Utf8View, false),
        ]));
        let keys: ArrayRef = Rc::new(Int64Array::from_iter_values(0..1_000));
        // Values longer than a view holds: they live in the data buffers every part of the batch keeps.
        let views: ArrayRef =
            Rc::new(StringViewArray::from_iter_values((0..1_000).map(|v| format!("{v:0>200}"))));
        let data: usize =
            views.as_string_view().data_buffers().iter().map(|buffer| buffer.capacity()).sum();
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![keys, views]).expect("a batch");
        let mut join = HashJoin::try_new(
            JoinType::Inner,
            Rc::clone(&schema),
            Rc::clone(&schema),
            vec![0],
            vec![0],
            BuildSide::Right,
        )?;
        join.keyed = Some(Keyed::new(42));
        join.add_build(&batch)?;

        let parts = join.parts.iter().filter(|part| !part.batches.is_empty()).count();
        assert!(parts > 1, "the batch is split into {parts} parts");
        // The data once, plus the views and keys each part copied.
        assert!(
            join.buffers.memory_usage() < 2 * data,
            "{} bytes held for {data} bytes of data in {parts} parts",
            join.buffers.memory_usage()
        );
        for index in 0..FANOUT {
            join.take_part(index);
        }
        assert_eq!(join.buffers.memory_usage(), 0);
        Ok(())
    }
}
