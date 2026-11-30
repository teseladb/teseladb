//! The aggregation by hash (025 FR-032), with its partial and final halves.
//!
//! The algorithm is the original's: the group keys of each row become bytes in the row format, a hash table maps
//! them to the number of their group, and the accumulators of the aggregate functions keep the state of every group
//! (`GroupsAccumulator`); the partial half gives the states, the final half merges them and evaluates. The wrapper is
//! the node's:
//!
//! - the groups are split into partitions by the hash of their keys, each with its table and its accumulators;
//! - a step reads as many rows as its budget pays for, and the table grows in stretches;
//! - past its memory limit, the partial half gives its states early and starts again, and the final half writes the
//!   largest partition to the temporary store in chunks of at most 1 MiB; at the end each written partition is read
//!   back and merged alone, so the memory of the merge is that of one partition;
//! - a written partition that does not fit when merged back is split again: its states are merged into a new set of
//!   partitions hashed with another seed, which spill in turn, level after level, until each fits (FR-034);
//! - the result comes out partition by partition in batches of `batch_rows` rows: the accumulators of a partition
//!   give all their groups once, and each step gives the stretch of them its budget pays for.

mod groups;
mod limited;
pub(crate) mod weigh;

pub use limited::{DistinctLimit, TopKAggregate};

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::account::{Charge, MemoryError};
use teseladb_columns::array::{ArrayRef, AsArray, UInt32Array, new_empty_array, new_null_array};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::take;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::{Result, SqlError};
use teseladb_sqlplan::expr::{EmitTo, GroupsAccumulator};

use self::groups::{GroupTable, KeyRows};
use self::weigh::{StateWeight, TakenBytes, is_variable, state_weight};
use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error;
use crate::operator::{Batch, InputId, Inputs, Operator, SpillFile, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::aggregate::AggregateFunctionExpr;
use crate::physical_expr::aggregate::groups_accumulator::GroupsAccumulatorAdapter;
use crate::spill::{ReadStep, SpillCodec, SpillReader, SpillWriter};

const INPUT: InputId = InputId(0);
/// The partitions of the groups of an aggregation with keys.
pub const DEFAULT_FANOUT: usize = 16;

/// Which half of the aggregation an operator runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateMode {
    /// Reads rows and gives the state of each group.
    Partial,
    /// Reads states and gives the value of each group.
    Final,
    /// Reads rows and gives the value of each group.
    Single,
}

/// The groups and accumulators of one partition, and where it was spilled.
struct Partition {
    groups: GroupTable,
    accumulators: Vec<Box<dyn GroupsAccumulator>>,
    spilled: Option<SpillFile>,
    /// The bytes of variable length its states took in since it was last emptied (`weigh`).
    taken: TakenBytes,
}

impl std::fmt::Debug for Partition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Partition")
            .field("groups", &self.groups.len())
            .field("accumulators", &self.accumulators.len())
            .field("spilled", &self.spilled)
            .finish()
    }
}

#[derive(Debug)]
enum Phase {
    /// Reads its input.
    Reading,
    /// Gives the partitions one by one: `next` is the position, in `order`, of the partition to give after `ready`;
    /// `usize::MAX` marks the states the partial half gives early, after which it reads again. `given` is how many
    /// groups of that partition went out already: a partition goes out by stretches the budget pays for.
    Emitting { next: usize, given: usize, ready: VecDeque<Batch> },
    /// Merges back from the temporary store a written partition into a new set of partitions; `read` holds the
    /// states of the last chunk and the first of them not merged yet.
    Merging { reader: SpillReader, read: Option<(Batch, usize)> },
    /// Gave everything.
    Done,
}

/// The aggregation by hash.
#[derive(Debug)]
pub struct HashAggregate {
    mode: AggregateMode,
    group_by: Vec<(Rc<dyn PhysicalExpr>, String)>,
    key_types: Vec<DataType>,
    aggregates: Vec<Rc<AggregateFunctionExpr>>,
    /// The `FILTER (WHERE ...)` of each aggregate: only the rows it admits reach the aggregate.
    filters: Vec<Option<Rc<dyn PhysicalExpr>>>,
    /// The first column of the state of each aggregate in an input of the final half, and how many it has.
    state_columns: Vec<(usize, usize)>,
    input_schema: SchemaRef,
    schema: SchemaRef,
    state_schema: SchemaRef,
    fanout: usize,
    keys: Option<KeyRows>,
    partitions: Vec<Partition>,
    codec: Option<SpillCodec>,
    writer: SpillWriter,
    pending: Option<(Batch, usize)>,
    phase: Phase,
    order: Vec<usize>,
    outside: Charge,
    input_rows: u64,
    hashes: Vec<u64>,
    /// The batches of the final emission, coalesced from its stretches.
    out: Option<BatchCoalescer>,
    groups: Vec<usize>,
    /// The written partitions still to merge back, with the level of the partitions they came from.
    queue: VecDeque<(SpillFile, u32)>,
    /// The level of the partitions held now: 0 for those of the input, one more each time a written partition is
    /// split again.
    level: u32,
    /// The values or states of every group of the partition being given, which its stretches slice.
    emitted: Vec<ArrayRef>,
    /// The bytes the states of one group are weighed at, from the types of the states.
    state_bytes: usize,
    /// How the states of each aggregate are weighed, and how many string or binary state fields keep one value per
    /// group: the states of variable length are weighed by the values they take in (`weigh`).
    weighs: Vec<StateWeight>,
    scalar_fields: usize,
    /// The rows of states merged back at the current level, weighed every `batch_rows` of them.
    merged: usize,
}

/// The bytes a state of variable length is weighed at: a string or binary value of a few words.
const VARIABLE_STATE_BYTES: usize = 32;
/// The bytes a nested state (a list, a struct) is weighed at.
const NESTED_STATE_BYTES: usize = 64;

/// The bytes one group's value of `data_type` is weighed at when the aggregation decides what to spill. The weight is
/// made of the types, so it does not depend on what the accumulators' vectors reserved for the slices the budget
/// cut, and the same input spills at the same rows under any budget.
fn state_width(data_type: &DataType) -> usize {
    if let Some(width) = data_type.primitive_width() {
        return width;
    }
    match data_type {
        DataType::Null => 0,
        DataType::Boolean => 1,
        DataType::Utf8
        | DataType::LargeUtf8
        | DataType::Utf8View
        | DataType::Binary
        | DataType::LargeBinary
        | DataType::BinaryView => VARIABLE_STATE_BYTES,
        _ => NESTED_STATE_BYTES,
    }
}

/// The most times a written partition is split again before the aggregation gives up: 16⁸ times the limit. The hash
/// join splits a written partition as many times.
pub(crate) const MAX_LEVEL: u32 = 8;

/// The seed of the hash of the partitions of `level`: the statement's at level 0, another at each level after.
pub(crate) fn level_seed(seed: u64, level: u32) -> u64 {
    seed ^ u64::from(level).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

impl HashAggregate {
    /// The aggregation in `mode` of an input with `input_schema`, by the keys `group_by`, of `aggregates`.
    pub fn try_new(
        mode: AggregateMode,
        group_by: Vec<(Rc<dyn PhysicalExpr>, String)>,
        aggregates: Vec<Rc<AggregateFunctionExpr>>,
        input_schema: SchemaRef,
    ) -> Result<Self> {
        let key_fields = group_by
            .iter()
            .map(|(expr, name)| {
                let field = expr.return_field(&input_schema)?;
                Ok(Field::new(name, field.data_type().clone(), field.is_nullable()))
            })
            .collect::<Result<Vec<_>>>()?;
        // Without keys every row is in one group: the key of all of them is one null.
        let key_types = if group_by.is_empty() {
            vec![DataType::Null]
        } else {
            key_fields.iter().map(|field| field.data_type().clone()).collect()
        };
        let mut state_fields: Vec<FieldRef> = key_fields.iter().cloned().map(Rc::new).collect();
        let mut state_columns = Vec::with_capacity(aggregates.len());
        let mut state_bytes = 0;
        let mut weighs = Vec::with_capacity(aggregates.len());
        let mut scalar_fields = 0;
        for aggregate in &aggregates {
            let fields = aggregate.state_fields()?;
            state_columns.push((state_fields.len(), fields.len()));
            state_bytes += fields.iter().map(|field| state_width(field.data_type())).sum::<usize>();
            let weigh = state_weight(&fields);
            if weigh == StateWeight::Scalar {
                scalar_fields +=
                    fields.iter().filter(|field| is_variable(field.data_type())).count();
            }
            weighs.push(weigh);
            state_fields.extend(fields);
        }
        let state_schema = Rc::new(Schema::new(state_fields));
        let schema = match mode {
            AggregateMode::Partial => state_schema.clone(),
            AggregateMode::Final | AggregateMode::Single => {
                let mut fields: Vec<FieldRef> = key_fields.into_iter().map(Rc::new).collect();
                fields.extend(aggregates.iter().map(|aggregate| aggregate.field()));
                Rc::new(Schema::new(fields))
            }
        };
        let fanout = if group_by.is_empty() { 1 } else { DEFAULT_FANOUT };
        let filters = vec![None; aggregates.len()];
        Ok(Self {
            mode,
            group_by,
            key_types,
            aggregates,
            filters,
            state_columns,
            input_schema,
            schema,
            state_schema,
            fanout,
            keys: None,
            partitions: Vec::new(),
            codec: None,
            writer: SpillWriter::default(),
            pending: None,
            phase: Phase::Reading,
            order: Vec::new(),
            outside: Charge::default(),
            input_rows: 0,
            hashes: Vec::new(),
            out: None,
            groups: Vec::new(),
            queue: VecDeque::new(),
            level: 0,
            emitted: Vec::new(),
            state_bytes,
            weighs,
            scalar_fields,
            merged: 0,
        })
    }

    /// The same aggregation with `fanout` partitions of its groups.
    pub fn with_fanout(mut self, fanout: usize) -> Self {
        if !self.group_by.is_empty() {
            self.fanout = fanout.max(1);
        }
        self
    }

    /// The same aggregation where aggregate `i` reads only the rows `filters[i]` admits; the final half reads states
    /// the partial half already filtered.
    pub fn with_filters(mut self, filters: Vec<Option<Rc<dyn PhysicalExpr>>>) -> Self {
        if filters.len() == self.aggregates.len() {
            self.filters = filters;
        }
        self
    }

    /// The rows of `batch` the filter of each aggregate admits, `None` when it has none or reads states.
    fn filter_masks(&self, batch: &RecordBatch) -> Result<Vec<Option<ArrayRef>>> {
        if self.mode == AggregateMode::Final {
            return Ok(vec![None; self.aggregates.len()]);
        }
        self.filters
            .iter()
            .map(|filter| {
                filter
                    .as_ref()
                    .map(|filter| filter.evaluate(batch)?.into_array(batch.num_rows()))
                    .transpose()
            })
            .collect()
    }

    fn new_partition(&self) -> Result<Partition> {
        Ok(Partition {
            groups: self.keys()?.table(),
            accumulators: self
                .aggregates
                .iter()
                .map(|aggregate| groups_accumulator(aggregate))
                .collect::<Result<Vec<_>>>()?,
            spilled: None,
            taken: TakenBytes::default(),
        })
    }

    fn start(&mut self, env: &StatementEnv) -> Result<()> {
        if self.keys.is_none() {
            self.keys = Some(KeyRows::try_new(&self.key_types, env.seed())?);
            self.partitions =
                (0..self.fanout).map(|_| self.new_partition()).collect::<Result<Vec<_>>>()?;
        }
        Ok(())
    }

    fn keys(&self) -> Result<&KeyRows> {
        self.keys.as_ref().ok_or_else(|| SqlError::Internal("aggregation not started".into()))
    }

    fn held(&self) -> usize {
        self.keys.as_ref().map_or(0, KeyRows::size)
            + self
                .partitions
                .iter()
                .map(|part| {
                    part.groups.size()
                        + part.accumulators.iter().map(|acc| acc.size()).sum::<usize>()
                })
                .sum::<usize>()
    }

    /// The memory the aggregation is weighed at when it decides what to spill or give early: the key rows and the
    /// tables of the groups, which grow one group at a time whatever the slices, and the states of each group by the
    /// width of their types (`state_width`). What the accumulators really hold is charged to the statement apart
    /// (`held`). The states of variable length add the bytes of the values they took in (`weigh`), so a string or a
    /// list state does not hold more than the operator's limit before the aggregation spills.
    fn weight(&self) -> usize {
        self.keys.as_ref().map_or(0, KeyRows::size)
            + self
                .partitions
                .iter()
                .map(|part| {
                    let groups = part.groups.len();
                    part.groups.size()
                        + groups * self.state_bytes
                        + part.taken.weight(groups, self.scalar_fields)
                })
                .sum::<usize>()
    }

    /// The arguments of aggregate `index` over `batch`: its expressions, or its state columns in the final half.
    fn arguments(&self, index: usize, batch: &RecordBatch) -> Result<Vec<ArrayRef>> {
        match self.mode {
            // The input of the final half is the output of the partial half: the keys, then the states.
            AggregateMode::Final => self.state_arguments(index, batch),
            _ => inputs_of(&self.aggregates[index])
                .iter()
                .map(|expr| expr.evaluate(batch)?.into_array(batch.num_rows()))
                .collect(),
        }
    }

    /// Adds the rows of `batch` to their groups: rows of the input, or states read back from the temporary store
    /// when `merge`, whose keys are their first columns.
    fn consume(&mut self, batch: &RecordBatch, merge: bool) -> Result<()> {
        let rows = batch.num_rows();
        let key_columns = if self.group_by.is_empty() {
            vec![new_null_array(&DataType::Null, rows)]
        } else if merge {
            batch.columns()[..self.group_by.len()].to_vec()
        } else {
            self.group_by
                .iter()
                .map(|(expr, _)| expr.evaluate(batch)?.into_array(rows))
                .collect::<Result<Vec<_>>>()?
        };
        let mut hashes = std::mem::take(&mut self.hashes);
        let keys = self
            .keys
            .as_ref()
            .ok_or_else(|| SqlError::Internal("aggregation not started".into()))?;
        let key_rows = keys.rows(&key_columns, &mut hashes)?;
        let arguments = (0..self.aggregates.len())
            .map(|index| {
                if merge {
                    self.state_arguments(index, batch)
                } else {
                    self.arguments(index, batch)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let masks =
            if merge { vec![None; self.aggregates.len()] } else { self.filter_masks(batch)? };
        let mut which: Vec<Vec<usize>> = vec![Vec::new(); self.fanout];
        for (row, hash) in hashes.iter().enumerate() {
            which[partition_of(*hash, self.fanout)].push(row);
        }
        let mut groups = std::mem::take(&mut self.groups);
        let merging = merge || self.mode == AggregateMode::Final;
        for (part, rows_of) in which.iter().enumerate() {
            if rows_of.is_empty() {
                continue;
            }
            let partition = &mut self.partitions[part];
            partition.groups.intern(&key_rows, rows_of, &hashes, &mut groups);
            let total = partition.groups.len();
            let indices = (rows_of.len() != rows)
                .then(|| UInt32Array::from_iter_values(rows_of.iter().map(|&r| r as u32)));
            for (((accumulator, values), mask), weigh) in
                partition.accumulators.iter_mut().zip(&arguments).zip(&masks).zip(&self.weighs)
            {
                let (values, mask) = match &indices {
                    Some(indices) => (
                        values
                            .iter()
                            .map(|v| take(v.as_ref(), indices, None))
                            .collect::<std::result::Result<Vec<_>, _>>()?,
                        mask.as_ref().map(|m| take(m.as_ref(), indices, None)).transpose()?,
                    ),
                    None => (values.clone(), mask.clone()),
                };
                partition.taken.take_in(*weigh, &values);
                if merging {
                    accumulator.merge_batch(&values, &groups, total)?;
                } else {
                    let mask = mask.as_ref().map(|m| m.as_boolean());
                    accumulator.update_batch(&values, &groups, mask, total)?;
                }
            }
        }
        self.groups = groups;
        self.hashes = hashes;
        Ok(())
    }

    /// The state columns of aggregate `index` in a batch of states, as the spill writes them.
    fn state_arguments(&self, index: usize, batch: &RecordBatch) -> Result<Vec<ArrayRef>> {
        let (first, count) = self.state_columns[index];
        Ok(batch.columns()[first..first + count].to_vec())
    }

    /// The keys and the states of every group of partition `part`, which is left empty.
    fn take_states(&mut self, part: usize) -> Result<RecordBatch> {
        self.take(part, false)
    }

    /// The keys of every group of partition `part` with its values or its states. Emitting everything resets the
    /// accumulators, as their contract says, so the partition is left empty.
    fn take(&mut self, part: usize, values: bool) -> Result<RecordBatch> {
        let keys = self
            .keys
            .as_ref()
            .ok_or_else(|| SqlError::Internal("aggregation not started".into()))?;
        let partition = &mut self.partitions[part];
        let rows = partition.groups.len();
        partition.taken = TakenBytes::default();
        let mut columns = keys.take_columns(&mut partition.groups)?;
        if self.group_by.is_empty() {
            // The null key of the one group is not a column of the output.
            columns.clear();
        }
        for accumulator in &mut partition.accumulators {
            if values {
                columns.push(accumulator.evaluate(EmitTo::All)?);
            } else {
                columns.extend(accumulator.state(EmitTo::All)?);
            }
        }
        let schema = if values { self.schema.clone() } else { self.state_schema.clone() };
        Ok(RecordBatch::try_new_with_options(
            schema,
            columns,
            &RecordBatchOptions::new().with_row_count(Some(rows)),
        )?)
    }

    /// The keys of the groups `from..from + count` of partition `part` with their values or states. At the first
    /// stretch the accumulators give all their groups at once, which moves each state once (their vectors become the
    /// columns); every stretch slices those columns and converts only its own keys, so a step costs the groups it
    /// gives. Giving the first `count` groups each time would move all the groups left behind at every stretch. Once
    /// the last group is given the partition is left empty.
    fn take_stretch(
        &mut self,
        part: usize,
        values: bool,
        from: usize,
        count: usize,
    ) -> Result<RecordBatch> {
        let keys = self
            .keys
            .as_ref()
            .ok_or_else(|| SqlError::Internal("aggregation not started".into()))?;
        let partition = &mut self.partitions[part];
        let total = partition.groups.len();
        let count = count.min(total - from);
        if from == 0 {
            self.emitted.clear();
            for accumulator in &mut partition.accumulators {
                if values {
                    self.emitted.push(accumulator.evaluate(EmitTo::All)?);
                } else {
                    self.emitted.extend(accumulator.state(EmitTo::All)?);
                }
            }
        }
        let mut columns = if self.group_by.is_empty() {
            // The null key of the one group is not a column of the output.
            Vec::new()
        } else {
            keys.columns_of(&partition.groups, from, count)?
        };
        columns.extend(self.emitted.iter().map(|column| column.slice(from, count)));
        if from + count == total {
            partition.groups = keys.table();
            partition.taken = TakenBytes::default();
            self.emitted.clear();
        }
        let schema = if values { self.schema.clone() } else { self.state_schema.clone() };
        Ok(RecordBatch::try_new_with_options(
            schema,
            columns,
            &RecordBatchOptions::new().with_row_count(Some(count)),
        )?)
    }

    /// Gives the partitions in pressure to the temporary store or downstream; true when it wrote something.
    fn relieve(&mut self, env: &StatementEnv) -> Result<Option<Vec<Batch>>> {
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
        let largest =
            (0..self.fanout).max_by_key(|&part| self.partitions[part].groups.len()).unwrap_or(0);
        self.spill(largest, env)?;
        Ok(Some(Vec::new()))
    }

    fn spill(&mut self, part: usize, env: &StatementEnv) -> Result<()> {
        if self.partitions[part].groups.len() == 0 {
            return Ok(());
        }
        let states = self.take_states(part)?;
        // The accumulators gave their states, which are buffers now: what they held is given back to the statement
        // before the states are encoded, not at the next rows read.
        self.outside.hold(&env.memory, self.held());
        if self.codec.is_none() {
            self.codec = Some(SpillCodec::try_new(self.state_schema.clone())?);
        }
        let file = *self.partitions[part].spilled.get_or_insert_with(|| env.new_spill_file());
        let mut bytes = Vec::new();
        if let Some(codec) = &self.codec {
            codec.encode_into(&states, &mut bytes)?;
        }
        self.writer.queue(file, bytes);
        Ok(())
    }

    fn read(&mut self, budget: &mut Budget, env: &StatementEnv) -> Result<Option<Step>> {
        let Some((batch, from)) = self.pending.take() else { return Ok(None) };
        let rows = rows_within(&batch, from, budget);
        if rows == 0 {
            self.pending = Some((batch, from));
            return Ok(Some(Step::Yield));
        }
        budget.charge(rows, rows_bytes(&batch, from, from + rows));
        self.input_rows += rows as u64;
        let slice = batch.slice(from, rows);
        if from + rows < batch.num_rows() {
            self.pending = Some((batch, from + rows));
        }
        self.consume(&slice, false)?;
        // The groups and the accumulators are not buffers: their bytes are charged to the statement here.
        self.outside.hold(&env.memory, self.held());
        // The memory is weighed once a whole batch is in, so what spills or goes out early does not depend on where
        // the budget cut the steps: the batches are the same under any budget.
        if self.pending.is_some() {
            return Ok(None);
        }
        if let Some(early) = self.relieve(env)? {
            self.emit_ready(early, env);
        }
        Ok(None)
    }

    fn emit_ready(&mut self, batches: Vec<Batch>, env: &StatementEnv) {
        let ready = slices(batches, env.batch_rows);
        if ready.is_empty() {
            return;
        }
        match &mut self.phase {
            Phase::Emitting { ready: queue, .. } => queue.extend(ready),
            _ => {
                self.phase = Phase::Emitting { next: usize::MAX, given: 0, ready: ready.into() };
            }
        }
    }

    /// The step once the input ended: spill what remains of a spilled partition, merge it back, give it.
    fn finish(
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
                    if *next == usize::MAX {
                        // Early states of the partial half: the input goes on.
                        self.phase = Phase::Reading;
                        return Ok(Step::Yield);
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
                    let codec = self
                        .codec
                        .as_ref()
                        .ok_or_else(|| SqlError::Internal("no spill codec".into()))?;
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
        let (spilled, kept): (Vec<usize>, Vec<usize>) =
            (0..self.fanout).partition(|&part| self.partitions[part].spilled.is_some());
        for part in spilled {
            self.spill(part, env)?;
            if let Some(file) = self.partitions[part].spilled.take() {
                self.queue.push_back((file, self.level));
            }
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
        self.keys = Some(KeyRows::try_new(&self.key_types, level_seed(env.seed(), level))?);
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

    fn ensure_group_for_empty_input(&mut self) -> Result<()> {
        if !self.group_by.is_empty() || self.partitions[0].groups.len() > 0 {
            return Ok(());
        }
        // The one group of an aggregation without keys, whose key is a null. Its accumulators see no value.
        let empty_args =
            |aggregate: &Rc<AggregateFunctionExpr>, input: &SchemaRef| -> Result<Vec<ArrayRef>> {
                inputs_of(aggregate)
                    .iter()
                    .map(|expr| Ok(new_empty_array(&expr.data_type(input)?)))
                    .collect()
            };
        let mut hashes = Vec::new();
        let key_rows = self.keys()?.rows(&[new_null_array(&DataType::Null, 1)], &mut hashes)?;
        let mut groups = Vec::new();
        let input_schema = self.input_schema.clone();
        let partition = &mut self.partitions[0];
        partition.groups.intern(
            &key_rows,
            &[0],
            &[hashes.first().copied().unwrap_or(0)],
            &mut groups,
        );
        for (index, accumulator) in partition.accumulators.iter_mut().enumerate() {
            match self.mode {
                AggregateMode::Final => {
                    let (first, count) = self.state_columns[index];
                    let values = (first..first + count)
                        .map(|column| new_empty_array(self.state_schema.field(column).data_type()))
                        .collect::<Vec<_>>();
                    accumulator.merge_batch(&values, &[], 1)?;
                }
                _ => accumulator.update_batch(
                    &empty_args(&self.aggregates[index], &input_schema)?,
                    &[],
                    None,
                    1,
                )?,
            }
        }
        Ok(())
    }
}

/// The accumulator by groups of `aggregate`: its own when the function has one, and otherwise one accumulator of a
/// group for each group, through the adapter, as the original does.
fn groups_accumulator(aggregate: &Rc<AggregateFunctionExpr>) -> Result<Box<dyn GroupsAccumulator>> {
    if aggregate.groups_accumulator_supported() {
        return aggregate.create_groups_accumulator();
    }
    let factory = Rc::clone(aggregate);
    Ok(Box::new(GroupsAccumulatorAdapter::new(move || factory.create_accumulator())))
}

/// The partition of a group whose keys hash to `hash`: by its top bits, which the table does not use for its slots.
pub(crate) fn partition_of(hash: u64, fanout: usize) -> usize {
    if fanout == 1 { 0 } else { ((hash >> 40) as usize) % fanout }
}

/// `batches` cut into batches of at most `rows` rows; cutting is free, the columns are shared.
/// What an aggregate's accumulator takes for each row: its arguments, then the expressions of its `ORDER BY`, as the
/// original's aggregation hands them (`first_value` and `last_value` order by them; `DISTINCT ON` plans to them).
fn inputs_of(aggregate: &AggregateFunctionExpr) -> Vec<Rc<dyn PhysicalExpr>> {
    let mut inputs = aggregate.expressions();
    inputs.extend(aggregate.order_bys().iter().map(|sort| Rc::clone(&sort.expr)));
    inputs
}

fn slices(batches: Vec<Batch>, rows: usize) -> Vec<Batch> {
    let mut out = Vec::new();
    for batch in batches {
        let mut from = 0;
        while from < batch.num_rows() {
            let len = rows.min(batch.num_rows() - from);
            out.push(batch.slice(from, len));
            from += len;
        }
    }
    out
}

impl Operator for HashAggregate {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        let result = (|| -> Result<Step> {
            self.start(env)?;
            loop {
                match &mut self.phase {
                    Phase::Emitting { next, ready, .. } if *next == usize::MAX => {
                        match ready.pop_front() {
                            Some(batch) => return Ok(Step::Output(batch)),
                            None => self.phase = Phase::Reading,
                        }
                    }
                    Phase::Reading => {}
                    _ => return self.finish(budget, input, env),
                }
                if self.writer.is_busy() {
                    if let Some(request) = self.writer.advance(input.take_io())? {
                        return Ok(Step::NeedIo(request));
                    }
                    continue;
                }
                if self.pending.is_none() {
                    match input.take(INPUT) {
                        Some(batch) if batch.num_rows() == 0 => continue,
                        Some(batch) => self.pending = Some((batch, 0)),
                        None if input.is_finished(INPUT) => return self.finish(budget, input, env),
                        None => return Ok(Step::NeedInput(INPUT)),
                    }
                }
                if budget.is_exhausted() {
                    return Ok(Step::Yield);
                }
                if let Some(step) = self.read(budget, env)? {
                    return Ok(step);
                }
            }
        })();
        result.unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        match self.mode {
            AggregateMode::Partial => "PartialAggregate",
            AggregateMode::Final => "FinalAggregate",
            AggregateMode::Single => "HashAggregate",
        }
    }
}
