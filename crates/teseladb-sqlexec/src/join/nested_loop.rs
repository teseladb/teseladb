//! The nested loop join (025 FR-050): a join whose condition is not an equality, and the cross join.
//!
//! The right side, the small one the stage receives by broadcast, is kept whole; each row of the left side is paired
//! with every right row and the condition decides which pairs stay. A step takes as many left rows as its budget pays
//! for, counting each pair it evaluates, and at least one; the pairs come out in the order of the left rows, so the
//! batches do not depend on where a step cut.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, BooleanArray, UInt32Array, new_null_array};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::select::take::OneLength;
use teseladb_columns::compute::{concat_batches, interleave_record_batch, take, take_record_batch};
use teseladb_columns::datatypes::{Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::tree_node::{Transformed, TransformedResult, TreeNode};
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryCounter;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};

use super::JoinType;
use super::ranges::Ranges;
use crate::budget::Budget;
use crate::error;
use crate::error::Invariant;
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::{Column, Literal};

const LEFT: InputId = InputId(0);
const RIGHT: InputId = InputId(1);

/// The join of a left input (0) with a right input (1) kept whole, by a condition.
#[derive(Debug)]
pub struct NestedLoopJoin {
    kind: JoinType,
    right_schema: SchemaRef,
    schema: SchemaRef,
    filter: Option<Rc<dyn PhysicalExpr>>,
    /// Which columns of the pairs the condition reads: only those are gathered for every pair.
    read: Vec<bool>,
    /// The columns of the pairs, the left ones then the right ones, as the condition is given them: each may be
    /// null, as the ones it does not read are.
    candidate_schema: SchemaRef,
    right: Vec<RecordBatch>,
    /// The bytes of the buffers the right batches keep, each buffer once: batches of one input (the slices of a
    /// batch an operator gives in steps) share their buffers.
    right_held: RecordBatchMemoryCounter,
    built: Option<RecordBatch>,
    /// The columns of the left side: those of a pair before the right ones.
    left_columns: usize,
    /// The condition once for each row of the right side, with the values of that row where it names a right
    /// column, when the right side has few enough rows ([`MOST_ROWS_BY_VALUE`]): it reads the left rows alone.
    by_row: Vec<Rc<dyn PhysicalExpr>>,
    /// The columns the operator after it asked for alone, among the left ones followed by the right ones
    /// ([`Operator::give_only`]): the join gathers no other.
    given: Option<Vec<usize>>,
    /// For each column of the right side kept, the column as one of values of one length when it is of texts
    /// or binary values that are so: its rows are taken by their place.
    one_length: Vec<Option<OneLength>>,
    /// The condition as the spans each right row admits of the left columns it compares, when it is one of
    /// ranges and the right side has few enough rows ([`MOST_ROWS_BY_VALUE`]): no expression is asked then.
    ranges: Option<Ranges>,
    pending: Option<(Batch, usize)>,
    out: Option<BatchCoalescer>,
    flushed: bool,
}

/// The most rows of a right side whose condition is asked once for each of them, of the left rows alone, with the
/// row's values in place of its columns. The condition decided every pair over columns gathered for the pair, a
/// copy of each value of both sides for each pair: with a right side of ten rows the join spent 8.4 ns a pair,
/// 71 % of its statement's CPU (025 campaign, profiled pass `n1-all`). Each row keeps a copy of the condition.
const MOST_ROWS_BY_VALUE: usize = 4096;

/// How the pairs of some left rows with every right row are admitted.
enum Admitted {
    /// A join without a condition: every pair.
    All,
    /// By the condition over every pair, a left row after another.
    Pairs(BooleanArray),
    /// By the condition of each right row over the left rows.
    Rows(Vec<BooleanArray>),
}

fn booleans(mask: ArrayRef) -> Result<BooleanArray> {
    mask.as_any()
        .downcast_ref::<BooleanArray>()
        .cloned()
        .ok_or_else(|| SqlError::Internal("a join condition gave no booleans".into()))
}

/// Which of the `columns` columns of the pairs the condition `filter` reads.
fn read_by(filter: &Rc<dyn PhysicalExpr>, columns: usize) -> Result<Vec<bool>> {
    let mut read = vec![false; columns];
    Rc::clone(filter).transform_down(|expr| {
        if let Some(slot) =
            expr.downcast_ref::<Column>().and_then(|column| read.get_mut(column.index()))
        {
            *slot = true;
        }
        Ok(Transformed::no(expr))
    })?;
    Ok(read)
}

#[cfg(test)]
thread_local! {
    /// The values this thread's joins gathered for pairs whose condition was not decided yet ([`gathered`]).
    static GATHERED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// The pairs this thread's joins asked one by one whether they were admitted ([`asked`]).
    static ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, a pair asked on its own whether it is admitted.
#[inline]
fn asked() {
    #[cfg(test)]
    ASKED.with(|pairs| pairs.set(pairs.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// The pairs this thread's joins listed before they put their rows together ([`listed`]).
    static LISTED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the pairs a join listed to put its rows together from the list.
#[inline]
fn listed(_pairs: usize) {
    #[cfg(test)]
    LISTED.with(|pairs| pairs.set(pairs.get() + _pairs as u64));
}

#[cfg(test)]
thread_local! {
    /// The right values this thread's joins took by their place in a column of one length ([`taken_by_place`]).
    static BY_PLACE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the values of a right column of one length taken by their place.
#[inline]
fn taken_by_place(_values: usize) {
    #[cfg(test)]
    BY_PLACE.with(|values| values.set(values.get() + _values as u64));
}

/// The right row of no pair.
const NO_ROW: u32 = u32::MAX;

/// The right row each of `rows` left rows is admitted with by `masks`, the answer of each right row's condition
/// for every left row, when no left row is admitted with two: [`NO_ROW`] for a left row admitted with none.
/// `None` when a left row is admitted with more than one right row. The masks are read a row admitted at a
/// time: asked pair by pair, a million rows against ten ranges were ten million questions for a million
/// answers, 21 % of the CPU of such a join (025 campaign, profiled pass `t1-all`).
fn one_right_row(masks: &[BooleanArray], rows: usize) -> Option<Vec<u32>> {
    let mut right_of = vec![NO_ROW; rows];
    for (right_row, mask) in masks.iter().enumerate() {
        let admitted = match mask.nulls() {
            Some(nulls) => mask.values() & nulls.inner(),
            None => mask.values().clone(),
        };
        for offset in admitted.set_indices() {
            if right_of[offset] != NO_ROW {
                return None;
            }
            right_of[offset] = right_row as u32;
        }
    }
    Some(right_of)
}

/// The columns of `side` for the pairs of rows `index`: those the condition reads (`read`) with the values of
/// their rows, the others without any value, which nobody reads before the condition decides.
fn gathered(side: &RecordBatch, index: &UInt32Array, read: &[bool]) -> Result<Vec<ArrayRef>> {
    side.columns()
        .iter()
        .zip(read)
        .map(|(column, read)| {
            if !*read {
                return Ok(new_null_array(column.data_type(), index.len()));
            }
            #[cfg(test)]
            GATHERED.with(|values| values.set(values.get() + index.len() as u64));
            Ok(take(column.as_ref(), index, None)?)
        })
        .collect()
}

impl NestedLoopJoin {
    /// The join `kind` (inner, left, cross, semi or anti) of `left` and `right` by `filter` over their joined
    /// columns. A semi or an anti join decides each left row with the whole right side, so it spreads over the
    /// partitions of its left side as an inner join does.
    pub fn try_new(
        kind: JoinType,
        left: SchemaRef,
        right: SchemaRef,
        filter: Option<Rc<dyn PhysicalExpr>>,
    ) -> Result<Self> {
        if !matches!(
            kind,
            JoinType::Inner | JoinType::Left | JoinType::Cross | JoinType::Semi | JoinType::Anti
        ) {
            return Err(SqlError::NotImplemented(format!("a nested loop join of kind {kind:?}")));
        }
        let mut fields: Vec<FieldRef> = left.fields().iter().cloned().collect();
        fields.extend(
            right
                .fields()
                .iter()
                .map(|field| Rc::new(Field::new(field.name(), field.data_type().clone(), true))),
        );
        let pair_schema = Rc::new(Schema::new(fields));
        let read = match &filter {
            Some(filter) => read_by(filter, pair_schema.fields().len())?,
            None => Vec::new(),
        };
        let candidate_schema = Rc::new(Schema::new(
            pair_schema
                .fields()
                .iter()
                .map(|field| Field::new(field.name(), field.data_type().clone(), true))
                .collect::<Vec<_>>(),
        ));
        // A semi or an anti join gives the left rows alone.
        let schema = if matches!(kind, JoinType::Semi | JoinType::Anti) {
            Rc::clone(&left)
        } else {
            Rc::clone(&pair_schema)
        };
        Ok(Self {
            kind,
            right_schema: right,
            schema,
            filter,
            read,
            candidate_schema,
            right: Vec::new(),
            right_held: RecordBatchMemoryCounter::new(),
            built: None,
            left_columns: left.fields().len(),
            by_row: Vec::new(),
            given: None,
            one_length: Vec::new(),
            ranges: None,
            pending: None,
            out: None,
            flushed: false,
        })
    }

    /// The condition once for each row of the right side kept, with the values of the row in place of the right
    /// columns it names; none without a condition or with more rows than [`MOST_ROWS_BY_VALUE`].
    fn conditions_by_row(&self) -> Result<Vec<Rc<dyn PhysicalExpr>>> {
        let (Some(filter), Some(built)) = (&self.filter, &self.built) else {
            return Ok(Vec::new());
        };
        if built.num_rows() > MOST_ROWS_BY_VALUE {
            return Ok(Vec::new());
        }
        let left = self.left_columns;
        (0..built.num_rows())
            .map(|row| {
                Rc::clone(filter)
                    .transform_up(|node| match node.downcast_ref::<Column>() {
                        Some(column) if column.index() >= left => {
                            let values = built.column(column.index() - left);
                            let value = ScalarValue::try_from_array(values.as_ref(), row)?;
                            let literal: Rc<dyn PhysicalExpr> = Rc::new(Literal::new(value));
                            Ok(Transformed::yes(literal))
                        }
                        _ => Ok(Transformed::no(node)),
                    })
                    .data()
            })
            .collect()
    }

    /// Pairs the rows `[from, from + rows)` of `left` with every right row.
    fn pair(&mut self, left: &RecordBatch, from: usize, rows: usize) -> Result<()> {
        let built = self.built.as_ref().invariant("no right side")?;
        let right_rows = built.num_rows();
        let mut pairs: Vec<(u32, Option<u32>)> = Vec::new();
        if right_rows > 0 {
            let admitted = if let Some(ranges) = self.ranges.as_mut() {
                // A condition of ranges: each left value is told inside or outside the span of each right row.
                Admitted::Rows(ranges.admitted(&left.slice(from, rows))?)
            } else if !self.by_row.is_empty() {
                // The condition of each right row over the left rows alone: nothing is gathered for a pair.
                let slice = left.slice(from, rows);
                let masks = self
                    .by_row
                    .iter()
                    .map(|condition| booleans(condition.evaluate(&slice)?.into_array(rows)?))
                    .collect::<Result<Vec<_>>>()?;
                Admitted::Rows(masks)
            } else if let Some(filter) = &self.filter {
                let left_index = UInt32Array::from_iter_values(
                    (from..from + rows).flat_map(|row| std::iter::repeat_n(row as u32, right_rows)),
                );
                let right_index =
                    UInt32Array::from_iter_values((0..rows).flat_map(|_| 0..right_rows as u32));
                // Only the columns the condition reads are gathered for every pair. The others, the texts of a
                // side among them, are gathered below for the pairs it admits: with a right side of ten rows
                // that is a tenth of the copies when every left row finds one match.
                let (left_read, right_read) = self.read.split_at(left.num_columns());
                let mut columns = gathered(left, &left_index, left_read)?;
                columns.extend(gathered(built, &right_index, right_read)?);
                let candidates = RecordBatch::try_new_with_options(
                    self.candidate_schema.clone(),
                    columns,
                    &RecordBatchOptions::new().with_row_count(Some(left_index.len())),
                )?;
                Admitted::Pairs(booleans(
                    filter.evaluate(&candidates)?.into_array(left_index.len())?,
                )?)
            } else {
                Admitted::All
            };
            let admits = |offset: usize, right_row: usize| match &admitted {
                Admitted::All => true,
                Admitted::Pairs(mask) => {
                    let at = offset * right_rows + right_row;
                    mask.is_valid(at) && mask.value(at)
                }
                Admitted::Rows(masks) => {
                    let mask = &masks[right_row];
                    mask.is_valid(offset) && mask.value(offset)
                }
            };
            let semi = matches!(self.kind, JoinType::Semi | JoinType::Anti);
            // With the answers of each right row for the left rows, the right row of each left row is read from
            // them when none has two.
            let one = match &admitted {
                Admitted::Rows(masks) => one_right_row(masks, rows),
                _ => None,
            };
            // Every left row with its one right row, in a join that gives pairs: its rows are the left rows as
            // they are, each with the right row the answers say. No pair is listed: the list of a million pairs,
            // its growth and the look through it for this very case were 15.7 % of the CPU of such a join (025
            // campaign, profiled pass `g9-all`).
            let one = match one {
                Some(right_of) if !semi && !right_of.contains(&NO_ROW) => {
                    let out = self.each_once(
                        built,
                        &left.slice(from, rows),
                        &UInt32Array::from(right_of),
                    )?;
                    return Ok(self.out.as_mut().invariant("no coalescer")?.push_batch(out)?);
                }
                one => one,
            };
            for offset in 0..rows {
                let mut found = false;
                match &one {
                    Some(right_of) => {
                        found = right_of[offset] != NO_ROW;
                        if found && !semi {
                            pairs.push(((from + offset) as u32, Some(right_of[offset])));
                        }
                    }
                    None => {
                        for right_row in 0..right_rows {
                            asked();
                            if admits(offset, right_row) {
                                found = true;
                                if semi {
                                    break;
                                }
                                pairs.push(((from + offset) as u32, Some(right_row as u32)));
                            }
                        }
                    }
                }
                let kept = match self.kind {
                    JoinType::Left | JoinType::Anti => !found,
                    JoinType::Semi => found,
                    _ => false,
                };
                if kept {
                    pairs.push(((from + offset) as u32, None));
                }
            }
        } else if matches!(self.kind, JoinType::Left | JoinType::Anti) {
            pairs.extend((from..from + rows).map(|row| (row as u32, None)));
        }
        if pairs.is_empty() {
            return Ok(());
        }
        listed(pairs.len());
        if matches!(self.kind, JoinType::Semi | JoinType::Anti) {
            let kept = take_record_batch(
                left,
                &UInt32Array::from_iter_values(pairs.iter().map(|(row, _)| *row)),
            )?;
            return Ok(self.out.as_mut().invariant("no coalescer")?.push_batch(kept)?);
        }
        // Every left row once, in its order and with a right row: the left rows go as they are and the right
        // rows are taken from the right side, with no copy of a left row and no row of nulls to choose from.
        let each_once = pairs.len() == rows
            && pairs
                .iter()
                .enumerate()
                .all(|(offset, (row, right))| *row as usize == from + offset && right.is_some());
        if each_once {
            let right_rows =
                UInt32Array::from_iter_values(pairs.iter().filter_map(|(_, right)| *right));
            let out = self.each_once(built, &left.slice(from, rows), &right_rows)?;
            self.out.as_mut().invariant("no coalescer")?.push_batch(out)?;
            return Ok(());
        }
        let left_side = take_record_batch(
            left,
            &UInt32Array::from_iter_values(pairs.iter().map(|(row, _)| *row)),
        )?;
        // Either side may have no column (`SELECT count(*) FROM a, b`): every batch keeps its rows by their count.
        let null_row = RecordBatch::try_new_with_options(
            Rc::new(Schema::new(
                self.right_schema
                    .fields()
                    .iter()
                    .map(|f| Field::new(f.name(), f.data_type().clone(), true))
                    .collect::<Vec<_>>(),
            )),
            self.right_schema
                .fields()
                .iter()
                .map(|field| new_null_array(field.data_type(), 1))
                .collect(),
            &RecordBatchOptions::new().with_row_count(Some(1)),
        )?;
        let right_nullable = RecordBatch::try_new_with_options(
            null_row.schema(),
            built.columns().to_vec(),
            &RecordBatchOptions::new().with_row_count(Some(built.num_rows())),
        )?;
        let indices: Vec<(usize, usize)> =
            pairs.iter().map(|(_, right)| right.map_or((1, 0), |row| (0, row as usize))).collect();
        let right_side = interleave_record_batch(&[&right_nullable, &null_row], &indices)?;
        let mut columns: Vec<ArrayRef> = left_side.columns().to_vec();
        columns.extend(right_side.columns().iter().cloned());
        if let Some(given) = &self.given {
            columns = given.iter().map(|&column| Rc::clone(&columns[column])).collect();
        }
        let out = RecordBatch::try_new_with_options(
            self.schema.clone(),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(pairs.len())),
        )?;
        self.out.as_mut().invariant("no coalescer")?.push_batch(out)?;
        Ok(())
    }

    /// The rows of the join for the left rows `left`, each once and in its order, with the row of `built`, the
    /// right side, that `right_rows` says for each: the left columns go as they are, with no copy, and the
    /// right ones are taken, those of values of one length by the place of each.
    fn each_once(
        &self,
        built: &RecordBatch,
        left: &RecordBatch,
        right_rows: &UInt32Array,
    ) -> Result<RecordBatch> {
        let right = |column: usize| -> Result<ArrayRef> {
            Ok(match self.one_length.get(column).and_then(Option::as_ref) {
                Some(one_length) => {
                    taken_by_place(right_rows.len());
                    one_length.take(right_rows.values())?
                }
                None => take(built.column(column).as_ref(), right_rows, None)?,
            })
        };
        let columns: Vec<ArrayRef> = match &self.given {
            // The columns asked for alone: those of the left side as they are, those of the right taken.
            Some(given) => given
                .iter()
                .map(|&column| match column.checked_sub(self.left_columns) {
                    Some(column) => right(column),
                    None => Ok(Rc::clone(left.column(column))),
                })
                .collect::<Result<Vec<_>>>()?,
            None => {
                let mut columns = left.columns().to_vec();
                for column in 0..built.num_columns() {
                    columns.push(right(column)?);
                }
                columns
            }
        };
        Ok(RecordBatch::try_new_with_options(
            self.schema.clone(),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(left.num_rows())),
        )?)
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        if self.out.is_none() {
            self.out = Some(BatchCoalescer::new(self.schema.clone(), env.batch_rows));
        }
        loop {
            if let Some(batch) = self.out.as_mut().and_then(BatchCoalescer::next_completed_batch) {
                return Ok(Step::Output(batch));
            }
            if self.built.is_none() {
                match input.take(RIGHT) {
                    Some(batch) => {
                        // Keeping a batch of the right side is handing it over: a unit, not its rows.
                        budget.charge_units(1);
                        self.right_held.count_batch(&batch);
                        self.right.push(batch);
                        if self.right_held.memory_usage() > env.operator_memory_limit {
                            return Err(error::exceeded_memory_limit(
                                "the side a nested loop join keeps whole does not fit",
                            ));
                        }
                        continue;
                    }
                    None if input.is_finished(RIGHT) => {
                        let built = concat_batches(&self.right_schema, &self.right)?;
                        self.one_length = built.columns().iter().map(OneLength::of).collect();
                        self.built = Some(built);
                        self.by_row = self.conditions_by_row()?;
                        self.ranges = match (&self.filter, &self.built, self.by_row.is_empty()) {
                            (Some(filter), Some(built), false) => {
                                Ranges::of(filter, &self.candidate_schema, self.left_columns, built)
                            }
                            _ => None,
                        };
                        if self.ranges.is_some() {
                            self.by_row.clear();
                        }
                        self.right.clear();
                        self.right_held = RecordBatchMemoryCounter::new();
                        continue;
                    }
                    None => return Ok(Step::NeedInput(RIGHT)),
                }
            }
            let (batch, from) = match self.pending.take() {
                Some(pending) => pending,
                None => match input.take(LEFT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => (batch, 0),
                    None if input.is_finished(LEFT) => {
                        if self.flushed {
                            return Ok(Step::Done);
                        }
                        self.flushed = true;
                        if let Some(out) = self.out.as_mut() {
                            out.finish_buffered_batch()?;
                        }
                        continue;
                    }
                    None => return Ok(Step::NeedInput(LEFT)),
                },
            };
            if budget.is_exhausted() {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            // Each left row costs one unit for each pair it makes.
            let per_row = self.built.as_ref().map_or(1, |built| built.num_rows().max(1)) as u64;
            let affordable = (budget.remaining() / per_row) as usize;
            if affordable == 0 && budget.spent() > 0 {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            let rows = affordable.clamp(1, batch.num_rows() - from);
            budget.charge(rows, 0);
            budget.charge_units(
                (rows as u64 * per_row).saturating_sub(rows as u64).min(budget.remaining()),
            );
            if from + rows < batch.num_rows() {
                self.pending = Some((batch.clone(), from + rows));
            }
            self.pair(&batch, from, rows)?;
        }
    }
}

impl Operator for NestedLoopJoin {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.step_inner(budget, input, env).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn give_only(&mut self, columns: &[usize]) -> bool {
        // Asked once, before the first step, of a join whose rows are those of its two sides.
        let started = self.out.is_some() || self.given.is_some();
        if started || matches!(self.kind, JoinType::Semi | JoinType::Anti) {
            return false;
        }
        let Some(fields) = columns
            .iter()
            .map(|&column| self.schema.fields().get(column).cloned())
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        self.given = Some(columns.to_vec());
        self.schema = Rc::new(Schema::new(fields));
        true
    }

    fn inputs(&self) -> usize {
        2
    }

    fn name(&self) -> &'static str {
        "NestedLoopJoin"
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::Int64Array;
    use teseladb_columns::datatypes::DataType;

    use super::*;
    use crate::physical_expr::expressions::{Column, lit};

    fn side(name: &str) -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new(name, DataType::Int64, false)]))
    }

    fn batch(name: &str, values: &[i64]) -> RecordBatch {
        let column: ArrayRef = Rc::new(Int64Array::from(values.to_vec()));
        RecordBatch::try_new(side(name), vec![column]).expect("a batch")
    }

    fn env() -> StatementEnv {
        StatementEnv::new(0, 0, MemoryAccount::new(1 << 30))
    }

    /// Runs `join` over `left` and `right` with `units` for each step: its rows, as (left, right) pairs or left
    /// values alone, and the steps that yielded.
    fn run(
        join: &mut NestedLoopJoin,
        left: Vec<RecordBatch>,
        right: Vec<RecordBatch>,
        env: &StatementEnv,
        units: u64,
    ) -> Result<(Vec<Vec<Option<i64>>>, usize)> {
        let mut inputs = Inputs::new(2);
        for batch in right {
            inputs.push(RIGHT, batch);
        }
        inputs.finish(RIGHT);
        for batch in left {
            inputs.push(LEFT, batch);
        }
        inputs.finish(LEFT);
        let mut rows = Vec::new();
        let mut yields = 0;
        loop {
            let mut budget = Budget::new(units);
            match join.step(&mut budget, &mut inputs, env) {
                Step::Output(out) => {
                    for row in 0..out.num_rows() {
                        let values = out
                            .columns()
                            .iter()
                            .map(|column| {
                                let column = column.as_any().downcast_ref::<Int64Array>()?;
                                column.is_valid(row).then(|| column.value(row))
                            })
                            .collect();
                        rows.push(values);
                    }
                }
                Step::Yield => yields += 1,
                Step::Done => return Ok((rows, yields)),
                Step::Failed(error) => return Err(error),
                other => panic!("{other:?}"),
            }
        }
    }

    /// The condition of a join decides every pair of its rows, and was given for each every column of both sides:
    /// the texts of a row copied once for each row of the other side, most of them for pairs the condition then
    /// refused (`take` of texts, a quarter of the CPU of a join of a million rows with ten: 025 campaign, profiled
    /// pass t2-all). Only the columns the condition reads are gathered for every pair, and with a right side of
    /// few rows none is: the condition is asked of the left rows once for each right row, with that row's values
    /// in place of its columns (8.4 ns a pair gathered and compared, profiled pass n1-all).
    #[test]
    fn a_pair_is_decided_without_a_copy_of_its_rows_when_the_right_side_is_small() -> Result<()> {
        use teseladb_columns::array::StringArray;
        use teseladb_sqlplan::expr::Operator;

        use crate::physical_expr::expressions::binary;

        let left_schema = Rc::new(Schema::new(vec![
            Field::new("score", DataType::Int64, false),
            Field::new("tag", DataType::Utf8, false),
        ]));
        let right_schema = Rc::new(Schema::new(vec![
            Field::new("lo", DataType::Int64, false),
            Field::new("hi", DataType::Int64, false),
            Field::new("name", DataType::Utf8, false),
        ]));
        // score >= lo AND score < hi, over the columns of the pairs: score, tag, lo, hi, name.
        let pairs = Schema::new(
            left_schema
                .fields()
                .iter()
                .chain(right_schema.fields().iter())
                .cloned()
                .collect::<Vec<_>>(),
        );
        let column =
            |name: &str, index| -> Rc<dyn PhysicalExpr> { Rc::new(Column::new(name, index)) };
        // A hundred scores against `segments` segments of ten scores each: the values gathered for every pair,
        // and the rows the join gives, each score in its segment with the texts of both rows.
        let joined = |segments: i64| -> Result<u64> {
            let scores: ArrayRef = Rc::new(Int64Array::from_iter_values(0..100));
            let tags: ArrayRef =
                Rc::new(StringArray::from_iter_values((0..100).map(|n| format!("t{n}"))));
            let left =
                RecordBatch::try_new(Rc::clone(&left_schema), vec![scores, tags]).expect("a batch");
            let lows: ArrayRef =
                Rc::new(Int64Array::from_iter_values((0..segments).map(|n| n * 10)));
            let highs: ArrayRef =
                Rc::new(Int64Array::from_iter_values((0..segments).map(|n| n * 10 + 10)));
            let names: ArrayRef =
                Rc::new(StringArray::from_iter_values((0..segments).map(|n| format!("g{n}"))));
            let right = RecordBatch::try_new(Rc::clone(&right_schema), vec![lows, highs, names])
                .expect("a batch");
            let from = binary(column("score", 0), Operator::GtEq, column("lo", 2), &pairs)?;
            let under = binary(column("score", 0), Operator::Lt, column("hi", 3), &pairs)?;
            let condition = binary(from, Operator::And, under, &pairs)?;
            let mut join = NestedLoopJoin::try_new(
                JoinType::Inner,
                Rc::clone(&left_schema),
                Rc::clone(&right_schema),
                Some(condition),
            )?;
            let mut inputs = Inputs::new(2);
            inputs.push(RIGHT, right);
            inputs.finish(RIGHT);
            inputs.push(LEFT, left);
            inputs.finish(LEFT);

            GATHERED.with(|values| values.set(0));
            ASKED.with(|pairs| pairs.set(0));
            let env = env();
            let mut out = Vec::new();
            loop {
                match join.step(&mut Budget::unlimited(), &mut inputs, &env) {
                    Step::Output(batch) => out.push(batch),
                    Step::Done => break,
                    Step::Yield => {}
                    other => panic!("{other:?}"),
                }
            }
            let rows: usize = out.iter().map(RecordBatch::num_rows).sum();
            assert_eq!(rows, 100, "{segments} segments");
            for batch in &out {
                let scores = batch.column(0).as_any().downcast_ref::<Int64Array>().expect("scores");
                let tags = batch.column(1).as_any().downcast_ref::<StringArray>().expect("tags");
                let names = batch.column(4).as_any().downcast_ref::<StringArray>().expect("names");
                for row in 0..batch.num_rows() {
                    let score = scores.value(row);
                    assert_eq!(tags.value(row), format!("t{score}"));
                    assert_eq!(names.value(row), format!("g{}", score / 10));
                }
            }
            Ok(GATHERED.with(std::cell::Cell::get))
        };
        // Ten segments: a thousand pairs, and no value gathered to decide them. Each score is in one segment:
        // its segment is read from the answers of the segments, and no pair is asked on its own.
        assert_eq!(joined(10)?, 0);
        assert_eq!(ASKED.with(std::cell::Cell::get), 0, "pairs asked one by one");
        // More segments than the join keeps a condition for: three columns read of five for each of the
        // half million pairs.
        let many = MOST_ROWS_BY_VALUE as i64 + 904;
        assert_eq!(joined(many)?, 100 * many as u64 * 3);
        Ok(())
    }

    /// The rows of a join whose left rows have each one right row were put together from a list of its pairs,
    /// written a pair at a time and then looked through to tell that very case: the list, its growth and the
    /// look were 15.7 % of the CPU of a join of a million rows with ten ranges, and taking the name of the range
    /// of each another 11.6 % (025 campaign, profiled pass `g9-all`). The right row of each left row, read from
    /// the answers of the right rows, is the list; and a right column of texts of one length is taken by the
    /// place of each.
    #[test]
    fn the_rows_of_a_join_whose_left_rows_have_each_one_right_row_are_not_listed_as_pairs()
    -> Result<()> {
        use teseladb_columns::array::StringArray;
        use teseladb_sqlplan::expr::Operator;

        use crate::physical_expr::expressions::binary;

        const SEGMENTS: i64 = 10;
        let left_schema = Rc::new(Schema::new(vec![Field::new("score", DataType::Int64, false)]));
        let right_schema = Rc::new(Schema::new(vec![
            Field::new("lo", DataType::Int64, false),
            Field::new("hi", DataType::Int64, false),
            Field::new("name", DataType::Utf8, false),
        ]));
        // score >= lo AND score < hi, over the columns of the pairs: score, lo, hi, name.
        let pairs = Schema::new(
            left_schema
                .fields()
                .iter()
                .chain(right_schema.fields().iter())
                .cloned()
                .collect::<Vec<_>>(),
        );
        let column =
            |name: &str, index| -> Rc<dyn PhysicalExpr> { Rc::new(Column::new(name, index)) };
        // The name of segment `n`: of two bytes, or longer from the segment `long_from` on.
        let name = |n: i64, long_from: i64| {
            if n < long_from { format!("g{n}") } else { format!("segment {n}") }
        };
        type Rows = Vec<(i64, Option<String>)>;
        // The scores up to `scores` against ten segments of ten scores each, with `units` for each step: the
        // pairs listed, the values taken by their place, and the rows, each a score and the name of its segment.
        let joined = |kind: JoinType,
                      scores: i64,
                      long_from: i64,
                      units: u64|
         -> Result<(u64, u64, Rows)> {
            let values: ArrayRef = Rc::new(Int64Array::from_iter_values(0..scores));
            let left = RecordBatch::try_new(Rc::clone(&left_schema), vec![values])?;
            let lows: ArrayRef =
                Rc::new(Int64Array::from_iter_values((0..SEGMENTS).map(|n| n * 10)));
            let highs: ArrayRef =
                Rc::new(Int64Array::from_iter_values((0..SEGMENTS).map(|n| n * 10 + 10)));
            let names: ArrayRef =
                Rc::new(StringArray::from_iter_values((0..SEGMENTS).map(|n| name(n, long_from))));
            let right = RecordBatch::try_new(Rc::clone(&right_schema), vec![lows, highs, names])?;
            let from = binary(column("score", 0), Operator::GtEq, column("lo", 1), &pairs)?;
            let under = binary(column("score", 0), Operator::Lt, column("hi", 2), &pairs)?;
            let condition = binary(from, Operator::And, under, &pairs)?;
            let mut join = NestedLoopJoin::try_new(
                kind,
                Rc::clone(&left_schema),
                Rc::clone(&right_schema),
                Some(condition),
            )?;
            let mut inputs = Inputs::new(2);
            inputs.push(RIGHT, right);
            inputs.finish(RIGHT);
            inputs.push(LEFT, left);
            inputs.finish(LEFT);
            LISTED.with(|pairs| pairs.set(0));
            BY_PLACE.with(|values| values.set(0));
            let env = env();
            let mut rows = Vec::new();
            loop {
                match join.step(&mut Budget::new(units), &mut inputs, &env) {
                    Step::Output(batch) => {
                        let scores =
                            batch.column(0).as_any().downcast_ref::<Int64Array>().expect("scores");
                        let names =
                            batch.column(3).as_any().downcast_ref::<StringArray>().expect("names");
                        for row in 0..batch.num_rows() {
                            let name = names.is_valid(row).then(|| names.value(row).to_string());
                            rows.push((scores.value(row), name));
                        }
                    }
                    Step::Done => break,
                    Step::Yield => {}
                    Step::Failed(error) => return Err(error),
                    other => panic!("{other:?}"),
                }
            }
            Ok((LISTED.with(std::cell::Cell::get), BY_PLACE.with(std::cell::Cell::get), rows))
        };
        // The rows of the join: each score under a hundred with its segment, and in a left join the others alone.
        let wanted = |kind: JoinType, scores: i64, long_from: i64| -> Rows {
            (0..scores)
                .filter_map(|score| match (score < SEGMENTS * 10, kind) {
                    (true, _) => Some((score, Some(name(score / 10, long_from)))),
                    (false, JoinType::Left) => Some((score, None)),
                    (false, _) => None,
                })
                .collect()
        };
        const WHOLE: u64 = 1_000_000;
        for kind in [JoinType::Inner, JoinType::Left] {
            // Each score in one segment: no pair listed, and the names of two bytes taken by their place.
            let (listed, by_place, rows) = joined(kind, 100, SEGMENTS, WHOLE)?;
            assert_eq!(
                (listed, by_place),
                (0, 100),
                "{kind:?}: pairs listed, names by their place"
            );
            assert_eq!(rows, wanted(kind, 100, SEGMENTS), "{kind:?}");
            // Names of two lengths are taken as any text.
            let (listed, by_place, rows) = joined(kind, 100, 5, WHOLE)?;
            assert_eq!((listed, by_place), (0, 0), "{kind:?}: pairs listed, names of two lengths");
            assert_eq!(rows, wanted(kind, 100, 5), "{kind:?}, names of two lengths");
            // Ten scores in no segment: the pairs of a step that has one of them are listed.
            let (listed, by_place, rows) = joined(kind, 110, SEGMENTS, WHOLE)?;
            let pairs = if kind == JoinType::Left { 110 } else { 100 };
            assert_eq!(
                (listed, by_place),
                (pairs, 0),
                "{kind:?}: pairs listed, scores in no segment"
            );
            assert_eq!(rows, wanted(kind, 110, SEGMENTS), "{kind:?}, scores in no segment");
            // And the rows are the same with steps of one left row, of three and of all.
            for units in [10, 30, 250] {
                let (_, _, rows) = joined(kind, 110, SEGMENTS, units)?;
                assert_eq!(rows, wanted(kind, 110, SEGMENTS), "{kind:?}, {units} units a step");
            }
        }
        Ok(())
    }

    /// A condition that puts each left row in the ranges of the right rows was asked of the left rows as an
    /// expression for each right row, 44.5 % of the CPU of a join of a million rows with ten ranges (025
    /// campaign, profiled pass `g9-all`). Each left value is told inside or outside the span of each right row.
    #[test]
    fn a_condition_of_ranges_is_told_by_the_span_of_each_right_row() -> Result<()> {
        let pairs = Schema::new(vec![
            Field::new("a", DataType::Int64, false),
            Field::new("b", DataType::Int64, true),
        ]);
        let column =
            |name: &str, index| -> Rc<dyn PhysicalExpr> { Rc::new(Column::new(name, index)) };
        let compare = |op| {
            crate::physical_expr::expressions::binary(column("a", 0), op, column("b", 1), &pairs)
        };
        // a < b, of ranges; and a <> b, which is not and is asked as an expression.
        for (op, told, wanted) in [
            (teseladb_sqlplan::expr::Operator::Lt, 6, vec![[1, 2], [1, 3], [2, 3]]),
            (teseladb_sqlplan::expr::Operator::NotEq, 0, vec![[1, 2], [1, 3], [2, 3], [3, 2]]),
        ] {
            let mut join =
                NestedLoopJoin::try_new(JoinType::Inner, side("a"), side("b"), Some(compare(op)?))?;
            crate::join::ranges::values_told();
            let left = vec![batch("a", &[1, 2, 3])];
            let (rows, _) = run(&mut join, left, vec![batch("b", &[2, 3])], &env(), 1_000)?;
            let wanted: Vec<Vec<Option<i64>>> =
                wanted.iter().map(|pair| pair.iter().map(|value| Some(*value)).collect()).collect();
            assert_eq!(rows, wanted, "a {op} b");
            assert_eq!(
                crate::join::ranges::values_told(),
                told,
                "left values told by spans, a {op} b"
            );
        }
        Ok(())
    }

    #[test]
    fn a_join_of_a_kind_it_does_not_run_is_not_implemented() {
        for kind in [JoinType::Right, JoinType::Full] {
            let error =
                NestedLoopJoin::try_new(kind, side("a"), side("b"), None).expect_err("refused");
            assert!(matches!(error, SqlError::NotImplemented(_)), "{error}");
        }
    }

    #[test]
    fn a_left_join_keeps_its_unmatched_rows_over_any_budget_and_skips_empty_batches() -> Result<()>
    {
        // a < b over left [1, 2, 3] and right [2, 3].
        let condition: Rc<dyn PhysicalExpr> = crate::physical_expr::expressions::binary(
            Rc::new(Column::new("a", 0)),
            teseladb_sqlplan::expr::Operator::Lt,
            Rc::new(Column::new("b", 1)),
            &Schema::new(vec![
                Field::new("a", DataType::Int64, false),
                Field::new("b", DataType::Int64, true),
            ]),
        )?;
        let want = vec![
            vec![Some(1), Some(2)],
            vec![Some(1), Some(3)],
            vec![Some(2), Some(3)],
            vec![Some(3), None],
        ];
        for units in [1, 2, 1_000] {
            let mut join = NestedLoopJoin::try_new(
                JoinType::Left,
                side("a"),
                side("b"),
                Some(Rc::clone(&condition)),
            )?;
            let left = vec![batch("a", &[]), batch("a", &[1, 2]), batch("a", &[3])];
            let (rows, yields) = run(&mut join, left, vec![batch("b", &[2, 3])], &env(), units)?;
            assert_eq!(rows, want, "{units} units");
            // One unit pays for no left row of two pairs: the step yields before it pairs any.
            assert!(units > 1 || yields > 0, "{units} units: {yields} yields");
        }
        assert_eq!(Operator::name(&join_of(JoinType::Left)), "NestedLoopJoin");
        assert_eq!(Operator::inputs(&join_of(JoinType::Left)), 2);
        assert_eq!(Operator::schema(&join_of(JoinType::Semi)), side("a"));
        Ok(())
    }

    fn join_of(kind: JoinType) -> NestedLoopJoin {
        NestedLoopJoin::try_new(kind, side("a"), side("b"), None).expect("a join")
    }

    /// A join whose next operator reads only some of its columns gives those alone, in the order asked: when
    /// every left row has its one right row, and when some have several or none. The join of a million rows with
    /// ten ranges gave its three right columns and the left one for a projection that kept the name of the range
    /// (025 campaign, profiled pass `g9-all`).
    #[test]
    fn a_nested_loop_join_asked_for_some_of_its_columns_gives_those_alone() -> Result<()> {
        // a < b: over a right side of [10] every left row has one right row; over [2, 3] they have two, one
        // and none.
        let condition: Rc<dyn PhysicalExpr> = crate::physical_expr::expressions::binary(
            Rc::new(Column::new("a", 0)),
            teseladb_sqlplan::expr::Operator::Lt,
            Rc::new(Column::new("b", 1)),
            &Schema::new(vec![
                Field::new("a", DataType::Int64, false),
                Field::new("b", DataType::Int64, true),
            ]),
        )?;
        type Pairs = Vec<[Option<i64>; 2]>;
        let cases: [(JoinType, &[i64], Pairs); 2] = [
            (
                JoinType::Inner,
                &[10],
                vec![[Some(1), Some(10)], [Some(2), Some(10)], [Some(3), Some(10)]],
            ),
            (
                JoinType::Left,
                &[2, 3],
                vec![[Some(1), Some(2)], [Some(1), Some(3)], [Some(2), Some(3)], [Some(3), None]],
            ),
        ];
        for (kind, right, whole) in cases {
            for units in [1, 1_000] {
                for columns in [&[1_usize, 0][..], &[1][..], &[][..]] {
                    let mut join = NestedLoopJoin::try_new(
                        kind,
                        side("a"),
                        side("b"),
                        Some(Rc::clone(&condition)),
                    )?;
                    assert!(join.give_only(columns), "{kind:?} gives the columns asked for");
                    assert_eq!(Operator::schema(&join).fields().len(), columns.len());
                    let left = vec![batch("a", &[1, 2]), batch("a", &[3])];
                    let (rows, _) = run(&mut join, left, vec![batch("b", right)], &env(), units)?;
                    let want: Vec<Vec<Option<i64>>> = whole
                        .iter()
                        .map(|row| columns.iter().map(|&column| row[column]).collect())
                        .collect();
                    assert_eq!(rows, want, "{kind:?}, {units} units, columns {columns:?}");
                }
            }
        }
        // A join that gives the rows of one side, a column it does not have, and a second asking: refused.
        assert!(!join_of(JoinType::Semi).give_only(&[0]));
        let mut asked = join_of(JoinType::Inner);
        assert!(!asked.give_only(&[2]));
        assert!(asked.give_only(&[1]));
        assert!(!asked.give_only(&[0]));
        Ok(())
    }

    #[test]
    fn an_anti_join_over_an_empty_right_side_keeps_every_left_row() -> Result<()> {
        let mut join = join_of(JoinType::Anti);
        let (rows, _) = run(&mut join, vec![batch("a", &[4, 5])], Vec::new(), &env(), 1_000)?;
        assert_eq!(rows, vec![vec![Some(4)], vec![Some(5)]]);
        Ok(())
    }

    #[test]
    fn a_condition_that_gives_no_booleans_fails_the_join() {
        let mut join =
            NestedLoopJoin::try_new(JoinType::Inner, side("a"), side("b"), Some(lit(7_i64)))
                .expect("a join");
        let error = run(&mut join, vec![batch("a", &[1])], vec![batch("b", &[1])], &env(), 1_000)
            .expect_err("no booleans");
        assert!(matches!(&error, SqlError::Internal(m) if m.contains("no booleans")), "{error}");
    }

    #[test]
    fn a_right_side_over_the_operator_s_memory_is_refused_with_its_code() {
        let mut join = join_of(JoinType::Cross);
        let env = env().with_operator_memory_limit(8);
        let right = vec![batch("b", &(0..1_000).collect::<Vec<_>>())];
        let error =
            run(&mut join, vec![batch("a", &[1])], right, &env, 1_000).expect_err("too big");
        assert_eq!(error::code_of(&error), Some(error::EXCEEDED_MEMORY_LIMIT), "{error}");
    }
}
