//! The aggregation by hash (025 FR-032), with its partial and final halves.
//!
//! The algorithm is the original's: the group keys of each row become bytes in the row format, a hash table maps
//! them to the number of their group, and the accumulators of the aggregate functions keep the state of every group
//! (`GroupsAccumulator`); the partial half gives the states, the final half merges them and evaluates. The wrapper is
//! the node's:
//!
//! - the groups are split into partitions by the hash of their keys, each with its table and its accumulators;
//! - a step reads as many rows as its budget pays for, and the table grows in stretches;
//! - a partial half whose first rows were nearly all new groups stops grouping and gives the rest as states, a row a
//!   state, which the final half merges: its table would hold a group a row and reduce nothing;
//! - past its memory limit, the partial half gives its states early and starts again, and the final half writes the
//!   largest partition to the temporary store in chunks of at most 1 MiB; at the end each written partition is read
//!   back and merged alone, so the memory of the merge is that of one partition;
//! - a written partition that does not fit when merged back is split again: its states are merged into a new set of
//!   partitions hashed with another seed, which spill in turn, level after level, until each fits (FR-034);
//! - the result comes out partition by partition in batches of `batch_rows` rows: the accumulators of a partition
//!   give all their groups once, and each step gives the stretch of them its budget pays for.

pub(crate) mod groups;
mod limited;
mod single;
mod spilled;
pub(crate) mod weigh;

pub use limited::{DistinctLimit, TopKAggregate};

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::account::{Charge, MemoryError};
use teseladb_columns::array::{ArrayRef, AsArray, UInt32Array, new_empty_array, new_null_array};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::{take, take_record_batch};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::{EmitTo, GroupsAccumulator};

use self::groups::{GroupTable, KeyRows};
use self::weigh::{StateWeight, TakenBytes, is_variable, state_weight};
use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error;
use crate::error::Invariant;
use crate::operator::{Batch, InputId, Inputs, Operator, SpillFile, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::aggregate::AggregateFunctionExpr;
use crate::physical_expr::aggregate::groups_accumulator::GroupsAccumulatorAdapter;
use crate::spill::{ReadStep, SpillCodec, SpillReader, SpillWriter};

const INPUT: InputId = InputId(0);
/// The most groups whose states one step sends to the temporary store when the groups kept together are split.
const SPLIT_STRETCH: usize = 65_536;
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
    /// The partitions its groups are in now: one while they are kept together.
    fanout: usize,
    /// The partitions its groups are split among when its memory is short ([`HashAggregate::split_some`]).
    spread: usize,
    /// The split of its groups under way: the next group to split and the file of each partition to come.
    splitting: Option<(usize, Vec<Option<SpillFile>>)>,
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
    /// The rows of a batch, each its own number: those of the one partition while the groups are kept together,
    /// kept from a batch to the next.
    every: Vec<usize>,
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
    /// Whether the partial half stopped grouping: nearly every one of its first rows was a new group, so it gives the
    /// rest as states ([`HashAggregate::pass`]).
    passing: bool,
    /// The states of the rows passed on, gathered into batches of `batch_rows` rows.
    passed: Option<BatchCoalescer>,
}

/// The rows a partial half groups before it decides whether grouping reduces them.
const PROBE_ROWS: u64 = 16_384;
/// The new groups among those rows, as a fraction, from which the partial half stops grouping: four of every five.
/// Its table would hold nearly a group a row, and the final half groups the states again.
const PASS_FROM: (u64, u64) = (4, 5);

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
        // The partitions are what the final half writes to the temporary store one at a time. The partial half
        // gives all its states early instead, so it keeps its groups together: split among partitions, each of its
        // batches was taken apart by the hash of its keys and the values of every aggregate copied for each one.
        // The other halves keep them together too while they fit, and split them when their memory is short.
        let together = group_by.is_empty() || mode == AggregateMode::Partial;
        let spread = if together { 1 } else { DEFAULT_FANOUT };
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
            fanout: 1,
            spread,
            splitting: None,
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
            every: Vec::new(),
            out: None,
            groups: Vec::new(),
            queue: VecDeque::new(),
            level: 0,
            emitted: Vec::new(),
            state_bytes,
            weighs,
            scalar_fields,
            merged: 0,
            passing: false,
            passed: None,
        })
    }

    /// The same aggregation, which splits its groups among `fanout` partitions when its memory is short.
    pub fn with_fanout(mut self, fanout: usize) -> Self {
        if !self.group_by.is_empty() {
            self.spread = fanout.max(1);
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
                .map(|aggregate| groups_accumulator(aggregate, self.group_by.is_empty()))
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
        self.keys.as_ref().invariant("aggregation not started")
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

    /// The arguments of aggregate `index` over `batch`: its expressions, or its state columns in the final half. With
    /// a `FILTER` (`mask`), the expressions are evaluated only on the rows it admits, as the original evaluates them,
    /// so a row the filter rejects cannot fail them (`SUM(10 / v) FILTER (WHERE v <> 0)`); the other rows are NULL,
    /// which the accumulator does not read since it takes the same mask.
    fn arguments(
        &self,
        index: usize,
        batch: &RecordBatch,
        mask: Option<&ArrayRef>,
    ) -> Result<Vec<ArrayRef>> {
        match self.mode {
            // The input of the final half is the output of the partial half: the keys, then the states.
            AggregateMode::Final => self.state_arguments(index, batch),
            _ => inputs_of(&self.aggregates[index])
                .iter()
                .map(|expr| match mask {
                    Some(mask) => expr
                        .evaluate_selection(batch, mask.as_boolean())?
                        .into_array(batch.num_rows()),
                    None => expr.evaluate(batch)?.into_array(batch.num_rows()),
                })
                .collect(),
        }
    }

    /// Adds the rows of `batch` to their groups: rows of the input, or states read back from the temporary store
    /// when `merge`, whose keys are their first columns.
    fn consume(&mut self, batch: &RecordBatch, merge: bool) -> Result<()> {
        let rows = batch.num_rows();
        // An aggregation without keys has one group, which every row is of: its key is written once and the table
        // of groups is asked once for its number. Asked for every row, the table was 54 % of the CPU of three sums
        // over ten million rows (025 campaign, profiled pass `n1-all`).
        let keyless = self.group_by.is_empty();
        let key_columns = if keyless {
            vec![new_null_array(&DataType::Null, rows.min(1))]
        } else if merge {
            batch.columns()[..self.group_by.len()].to_vec()
        } else {
            self.group_by
                .iter()
                .map(|(expr, _)| expr.evaluate(batch)?.into_array(rows))
                .collect::<Result<Vec<_>>>()?
        };
        let mut hashes = std::mem::take(&mut self.hashes);
        let keys = self.keys.as_ref().invariant("aggregation not started")?;
        // While the groups are kept together every row goes to their one table, and no hash chooses its
        // partition: the table may then hash only the keys it searches for.
        let key_rows = match (self.fanout, self.partitions.first()) {
            (1, Some(only)) if !keyless => {
                keys.rows_of_one_table(&key_columns, &only.groups, &mut hashes)?
            }
            _ => keys.rows(&key_columns, &mut hashes)?,
        };
        let masks =
            if merge { vec![None; self.aggregates.len()] } else { self.filter_masks(batch)? };
        let arguments = (0..self.aggregates.len())
            .map(|index| {
                if merge {
                    self.state_arguments(index, batch)
                } else {
                    self.arguments(index, batch, masks[index].as_ref())
                }
            })
            .collect::<Result<Vec<_>>>()?;
        // The rows of each partition. Those of the one partition of groups kept together are the rows of the
        // batch, whose numbers are kept from a batch to the next: written again for every batch, a number a row,
        // they were 13 % of the time of an aggregation by a text of five values (025 campaign, sampled run of
        // `aggregate_floor`, line `device`).
        let mut every = std::mem::take(&mut self.every);
        let mut which: Vec<Vec<usize>> = Vec::new();
        if self.fanout == 1 {
            let known = every.len();
            every.extend(known..rows);
        } else {
            which = vec![Vec::new(); self.fanout];
            if keyless {
                if let Some(hash) = hashes.first() {
                    which[partition_of(*hash, self.fanout)] = (0..rows).collect();
                }
            } else {
                for (row, hash) in hashes.iter().enumerate() {
                    which[partition_of(*hash, self.fanout)].push(row);
                }
            }
        }
        let parts: Vec<&[usize]> = match self.fanout {
            1 => vec![&every[..rows]],
            _ => which.iter().map(Vec::as_slice).collect(),
        };
        let mut groups = std::mem::take(&mut self.groups);
        let merging = merge || self.mode == AggregateMode::Final;
        for (part, &rows_of) in parts.iter().enumerate() {
            if rows_of.is_empty() {
                continue;
            }
            let partition = &mut self.partitions[part];
            if keyless {
                partition.groups.intern(&key_rows, &[0], &hashes, &mut groups)?;
                let group = groups.first().copied().unwrap_or(0);
                groups.clear();
                groups.resize(rows, group);
            } else {
                partition.groups.intern(&key_rows, rows_of, &hashes, &mut groups)?;
            }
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
        drop(parts);
        self.every = every;
        self.groups = groups;
        self.hashes = hashes;
        Ok(())
    }

    /// The state columns of aggregate `index` in a batch of states, as the spill writes them.
    fn state_arguments(&self, index: usize, batch: &RecordBatch) -> Result<Vec<ArrayRef>> {
        let (first, count) = self.state_columns[index];
        Ok(batch.columns()[first..first + count].to_vec())
    }

    /// The keys and the states of every group of partition `part`. Emitting everything resets the accumulators, as
    /// their contract says, so the partition is left empty.
    fn take_states(&mut self, part: usize) -> Result<RecordBatch> {
        let keys = self.keys.as_ref().invariant("aggregation not started")?;
        let partition = &mut self.partitions[part];
        let rows = partition.groups.len();
        partition.taken = TakenBytes::default();
        let mut columns = keys.take_columns(&mut partition.groups)?;
        if self.group_by.is_empty() {
            // The null key of the one group is not a column of the output.
            columns.clear();
        }
        for accumulator in &mut partition.accumulators {
            columns.extend(accumulator.state(EmitTo::All)?);
        }
        Ok(RecordBatch::try_new_with_options(
            self.state_schema.clone(),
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
        let keys = self.keys.as_ref().invariant("aggregation not started")?;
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

    fn read(&mut self, budget: &mut Budget, env: &StatementEnv) -> Result<Option<Step>> {
        let Some((batch, from)) = self.pending.take() else { return Ok(None) };
        let rows = rows_within(&batch, from, budget);
        if rows == 0 {
            self.pending = Some((batch, from));
            return Ok(Some(Step::Yield));
        }
        // A partial half decides whether it goes on grouping at the same row under any budget: the slices before it
        // end there.
        let probing = self.probes();
        let rows = if probing {
            rows.min(usize::try_from(PROBE_ROWS - self.input_rows).unwrap_or(usize::MAX))
        } else {
            rows
        };
        budget.charge(rows, rows_bytes(&batch, from, from + rows));
        self.input_rows += rows as u64;
        let slice = batch.slice(from, rows);
        if from + rows < batch.num_rows() {
            self.pending = Some((batch, from + rows));
        }
        if self.passing {
            self.pass(&slice, env)?;
            return Ok(None);
        }
        self.consume(&slice, false)?;
        if probing && self.input_rows == PROBE_ROWS {
            let groups: u64 = self.partitions.iter().map(|p| p.groups.len() as u64).sum();
            self.passing = groups * PASS_FROM.1 >= PROBE_ROWS * PASS_FROM.0;
        }
        // The groups and the accumulators are not buffers: their bytes are charged to the statement here.
        self.outside.hold(&env.memory, self.held());
        // The memory is weighed once a whole batch is in, so what spills or goes out early does not depend on where
        // the budget cut the steps: the batches are the same under any budget.
        if self.pending.is_some() {
            return Ok(None);
        }
        if self.keys()?.outgrew() {
            self.stop_coding(env)?;
        }
        if let Some(early) = self.relieve(env)? {
            self.emit_ready(early, env);
        }
        Ok(None)
    }

    /// Stops telling the texts of the keys by their codes, once a key column has more texts than its codes are
    /// for: the texts told by codes are kept for as long as the aggregation runs, and no spill gives them back.
    /// The groups go out as they are, to the next operator from a partial half and to the temporary store from any
    /// other, as when the memory is short, and the keys that come after are written with their texts. The hash of
    /// a key does not change with it, so every group stays in its partition.
    fn stop_coding(&mut self, env: &StatementEnv) -> Result<()> {
        if self.mode == AggregateMode::Partial {
            let mut early = Vec::new();
            for part in 0..self.fanout {
                if self.partitions[part].groups.len() > 0 {
                    early.push(self.take_states(part)?);
                }
            }
            self.emit_ready(early, env);
        } else {
            for part in 0..self.fanout {
                self.spill(part, env)?;
            }
        }
        let keys = self.keys.as_mut().invariant("aggregation not started")?;
        keys.stop_coding();
        for partition in &mut self.partitions {
            partition.groups = keys.table();
        }
        self.outside.hold(&env.memory, self.held());
        Ok(())
    }

    /// Splits some of the groups kept together among the partitions the aggregation spills one by one: the states
    /// of the groups the budget pays for go to the temporary store, each to the file of the partition of its key,
    /// and once every group is there the rows that come are grouped by partition. A step writes one stretch, so
    /// what waits to be written is never more than it.
    fn split_some(&mut self, budget: &mut Budget, env: &StatementEnv) -> Result<()> {
        let Some((from, mut files)) = self.splitting.take() else { return Ok(()) };
        let total = self.partitions[0].groups.len();
        let most = usize::try_from(budget.remaining().max(1)).unwrap_or(usize::MAX);
        let count = most.min(SPLIT_STRETCH).min(total - from);
        if count > 0 {
            let states = self.take_stretch(0, false, from, count)?;
            budget.charge_units(count as u64);
            let mut hashes = std::mem::take(&mut self.hashes);
            self.keys()?.rows(&states.columns()[..self.group_by.len()], &mut hashes)?;
            let mut which: Vec<Vec<u32>> = vec![Vec::new(); self.spread];
            for (row, hash) in hashes.iter().enumerate() {
                which[partition_of(*hash, self.spread)].push(row as u32);
            }
            self.hashes = hashes;
            for (part, rows) in which.into_iter().enumerate() {
                if rows.is_empty() {
                    continue;
                }
                let slice = take_record_batch(&states, &UInt32Array::from(rows))?;
                let codec = match &mut self.codec {
                    Some(codec) => codec,
                    None => self.codec.insert(SpillCodec::try_new(self.state_schema.clone())?),
                };
                let mut bytes = Vec::new();
                codec.encode_into(&slice, &mut bytes)?;
                let file = *files[part].get_or_insert_with(|| env.new_spill_file());
                self.writer.queue(file, bytes);
            }
        }
        if from + count < total {
            self.splitting = Some((from + count, files));
            return Ok(());
        }
        // Every group is in the store: the partitions take their files and the rows that come.
        self.fanout = self.spread;
        self.partitions =
            (0..self.fanout).map(|_| self.new_partition()).collect::<Result<Vec<_>>>()?;
        for (partition, file) in self.partitions.iter_mut().zip(files) {
            partition.spilled = file;
        }
        self.outside.hold(&env.memory, self.held());
        Ok(())
    }

    /// Whether this is a partial half still reading the rows it decides on: an aggregation with keys, whose final
    /// half merges whatever states it is given.
    fn probes(&self) -> bool {
        self.mode == AggregateMode::Partial
            && !self.group_by.is_empty()
            && !self.passing
            && self.input_rows < PROBE_ROWS
    }

    /// Gives the rows of `batch` as states, each row the state of a group of its own, without grouping them: the
    /// keys as the row has them and what each aggregate's state is for one row. The final half merges them as it
    /// merges any states. They go out gathered into batches of `batch_rows` rows, the same under any budget.
    fn pass(&mut self, batch: &RecordBatch, env: &StatementEnv) -> Result<()> {
        let rows = batch.num_rows();
        let mut columns = self
            .group_by
            .iter()
            .map(|(expr, _)| expr.evaluate(batch)?.into_array(rows))
            .collect::<Result<Vec<_>>>()?;
        let masks = self.filter_masks(batch)?;
        for (index, mask) in masks.iter().enumerate() {
            let values = self.arguments(index, batch, mask.as_ref())?;
            let mask = mask.as_ref().map(|m| m.as_boolean());
            columns.extend(self.partitions[0].accumulators[index].convert_to_state(&values, mask)?);
        }
        let states = RecordBatch::try_new_with_options(
            self.state_schema.clone(),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(rows)),
        )?;
        let schema = self.state_schema.clone();
        let gathered =
            self.passed.get_or_insert_with(|| BatchCoalescer::new(schema, env.batch_rows));
        gathered.push_batch(states)?;
        let mut ready = Vec::new();
        while let Some(batch) = gathered.next_completed_batch() {
            ready.push(batch);
        }
        self.emit_ready(ready, env);
        Ok(())
    }

    /// Gives the last states passed on, which did not fill a batch, once the input ends; whether there were any.
    fn flush_passed(&mut self, env: &StatementEnv) -> Result<bool> {
        let Some(mut gathered) = self.passed.take() else { return Ok(false) };
        gathered.finish_buffered_batch()?;
        let mut ready = Vec::new();
        while let Some(batch) = gathered.next_completed_batch() {
            ready.push(batch);
        }
        let any = !ready.is_empty();
        self.emit_ready(ready, env);
        Ok(any)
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
        )?;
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

/// The accumulator by groups of `aggregate`: in an aggregation without groups (`single`), the function's accumulator
/// of one group, as the original runs such an aggregation; otherwise its own by groups when the function has one, and
/// one accumulator of a group for each group, through the adapter, as the original does.
fn groups_accumulator(
    aggregate: &Rc<AggregateFunctionExpr>,
    single: bool,
) -> Result<Box<dyn GroupsAccumulator>> {
    if single {
        return Ok(Box::new(single::SingleGroup::try_new(aggregate)?));
    }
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
                if self.splitting.is_some() {
                    if budget.is_exhausted() {
                        return Ok(Step::Yield);
                    }
                    self.split_some(budget, env)?;
                    continue;
                }
                if self.pending.is_none() {
                    match input.take(INPUT) {
                        Some(batch) if batch.num_rows() == 0 => continue,
                        Some(batch) => self.pending = Some((batch, 0)),
                        None if input.is_finished(INPUT) => {
                            // The states passed on that did not fill a batch go out before the groups.
                            if self.flush_passed(env)? {
                                continue;
                            }
                            return self.finish(budget, input, env);
                        }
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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::Int64Array;
    use teseladb_columns::datatypes::Schema;

    use super::*;
    use crate::driver::{Driver, Node};
    use crate::source::BatchSource;

    /// An aggregation without keys has one group, which every row is of: its table of groups is asked for that
    /// group once for each piece of a batch it takes, not for every row. Asked for every row, the table was 54 %
    /// of the CPU of three sums over ten million rows.
    #[test]
    fn an_aggregation_without_keys_asks_its_table_of_groups_once_a_batch() {
        let schema = Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
        let numbers: ArrayRef = Rc::new(Int64Array::from_iter_values(0..10_000));
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![numbers]).expect("a batch");
        let aggregate =
            HashAggregate::try_new(AggregateMode::Single, Vec::new(), Vec::new(), schema.clone())
                .expect("an aggregation");
        let source = BatchSource::new(schema, vec![batch.clone(), batch]);
        let mut root = Node::new(Box::new(aggregate), vec![Node::leaf(Box::new(source))]);
        let env = StatementEnv::new(0, 1, MemoryAccount::new(usize::MAX));
        let _ = groups::rows_asked();
        let out = Driver::new(&env, Budget::unlimited).run(&mut root).expect("the run ends");
        assert_eq!(out.iter().map(RecordBatch::num_rows).sum::<usize>(), 1, "its one group");
        let asked = groups::rows_asked();
        assert!(asked <= 4, "{asked} rows asked of the table of groups for two batches");
    }

    /// The groups of two batches of ten thousand rows each, whose keys are the columns `keys` of `columns`.
    fn groups_of_two_batches(columns: Vec<(&str, ArrayRef)>, keys: &[&str]) -> usize {
        let fields: Vec<Field> = columns
            .iter()
            .map(|(name, column)| Field::new(*name, column.data_type().clone(), true))
            .collect();
        let schema = Rc::new(Schema::new(fields));
        let batch = RecordBatch::try_new(
            Rc::clone(&schema),
            columns.into_iter().map(|(_, column)| column).collect(),
        )
        .expect("a batch");
        let group_by = keys
            .iter()
            .map(|key| {
                let column = crate::physical_expr::expressions::col(key, &schema).expect("a key");
                (column, (*key).to_owned())
            })
            .collect();
        let aggregate =
            HashAggregate::try_new(AggregateMode::Single, group_by, Vec::new(), schema.clone())
                .expect("an aggregation");
        let source = BatchSource::new(schema, vec![batch.clone(), batch]);
        let mut root = Node::new(Box::new(aggregate), vec![Node::leaf(Box::new(source))]);
        let env = StatementEnv::new(0, 1, MemoryAccount::new(usize::MAX));
        let out = Driver::new(&env, Budget::unlimited).run(&mut root).expect("the run ends");
        out.iter().map(RecordBatch::num_rows).sum()
    }

    /// The rows of a key of one text of a few values, a country or a segment, find their group by the bytes of
    /// their text among the texts seen last: only a text that was not there is hashed, to search it in its table.
    /// Hashed for every row, to choose among partitions that are one while the groups fit, and searched with that
    /// hash, the keys of an aggregation by a text of five values were 83 % of its time (025 campaign, sampled run
    /// of `aggregate_floor`, line `device`).
    #[test]
    fn an_aggregation_by_a_text_of_a_few_values_hashes_the_texts_it_has_not_seen_and_no_row_more() {
        use teseladb_columns::array::StringArray;

        let countries = ["ES", "FR", "PT", "IT", "DE"];
        let texts: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..10_000).map(|n| countries[(n * 7) % 5])));
        let _ = groups::texts_hashed();
        assert_eq!(groups_of_two_batches(vec![("country", texts)], &["country"]), 5);
        let hashed = groups::texts_hashed();
        assert!(hashed <= 100, "{hashed} texts hashed for 20,000 rows of five values");
    }

    /// The same inside a key of several columns, whose texts are told by codes: the hash of a text seen last comes
    /// with its code.
    #[test]
    fn a_key_of_a_number_and_a_text_of_a_few_values_hashes_the_texts_it_has_not_seen_and_no_row_more()
     {
        use teseladb_columns::array::StringArray;

        let devices = ["mobile", "desktop", "tablet", "tv", "watch"];
        let texts: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..10_000).map(|n| devices[(n * 7) % 5])));
        let numbers: ArrayRef = Rc::new(Int64Array::from_iter_values((0..10_000).map(|n| n % 101)));
        let _ = groups::texts_hashed();
        let _ = groups::keys_converted();
        let groups =
            groups_of_two_batches(vec![("n", numbers), ("device", texts)], &["n", "device"]);
        assert_eq!(groups, 505, "every number with every text");
        let hashed = groups::texts_hashed();
        assert!(hashed <= 100, "{hashed} texts hashed for 20,000 rows of five values");
        // A key of a number and a text told by its code is a word and a tag: it is not written in the row
        // format, where it took 29 to 31 ns a row with 4.3 million groups (example `aggregate_floor`).
        let converted = groups::keys_converted();
        assert_eq!(converted, 0, "keys of a number and a text written in the row format");
    }
}
