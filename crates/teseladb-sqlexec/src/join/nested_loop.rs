//! The nested loop join (025 FR-050): a join whose condition is not an equality, and the cross join.
//!
//! The right side, the small one the stage receives by broadcast, is kept whole; each row of the left side is paired
//! with every right row and the condition decides which pairs stay. A step takes as many left rows as its budget pays
//! for, counting each pair it evaluates, and at least one; the pairs come out in the order of the left rows, so the
//! batches do not depend on where a step cut.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, BooleanArray, UInt32Array, new_null_array};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::{concat_batches, interleave_record_batch, take_record_batch};
use teseladb_columns::datatypes::{Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::utils::memory::RecordBatchMemoryCounter;
use teseladb_sqlplan::common::{Result, SqlError};

use super::JoinType;
use crate::budget::Budget;
use crate::error;
use crate::error::Invariant;
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;

const LEFT: InputId = InputId(0);
const RIGHT: InputId = InputId(1);

/// The join of a left input (0) with a right input (1) kept whole, by a condition.
#[derive(Debug)]
pub struct NestedLoopJoin {
    kind: JoinType,
    right_schema: SchemaRef,
    /// The left columns and the right ones, which the condition reads.
    pair_schema: SchemaRef,
    schema: SchemaRef,
    filter: Option<Rc<dyn PhysicalExpr>>,
    right: Vec<RecordBatch>,
    /// The bytes of the buffers the right batches keep, each buffer once: batches of one input (the slices of a
    /// batch an operator gives in steps) share their buffers.
    right_held: RecordBatchMemoryCounter,
    built: Option<RecordBatch>,
    pending: Option<(Batch, usize)>,
    out: Option<BatchCoalescer>,
    flushed: bool,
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
        // A semi or an anti join gives the left rows alone.
        let schema = if matches!(kind, JoinType::Semi | JoinType::Anti) {
            Rc::clone(&left)
        } else {
            Rc::clone(&pair_schema)
        };
        Ok(Self {
            kind,
            right_schema: right,
            pair_schema,
            schema,
            filter,
            right: Vec::new(),
            right_held: RecordBatchMemoryCounter::new(),
            built: None,
            pending: None,
            out: None,
            flushed: false,
        })
    }

    /// Pairs the rows `[from, from + rows)` of `left` with every right row.
    fn pair(&mut self, left: &RecordBatch, from: usize, rows: usize) -> Result<()> {
        let built = self.built.as_ref().invariant("no right side")?;
        let right_rows = built.num_rows();
        let mut pairs: Vec<(u32, Option<u32>)> = Vec::new();
        if right_rows > 0 {
            let left_index = UInt32Array::from_iter_values(
                (from..from + rows).flat_map(|row| std::iter::repeat_n(row as u32, right_rows)),
            );
            let right_index =
                UInt32Array::from_iter_values((0..rows).flat_map(|_| 0..right_rows as u32));
            let mask = match &self.filter {
                Some(filter) => {
                    let mut columns = take_record_batch(left, &left_index)?.columns().to_vec();
                    columns
                        .extend(take_record_batch(built, &right_index)?.columns().iter().cloned());
                    let candidates = RecordBatch::try_new_with_options(
                        self.pair_schema.clone(),
                        columns,
                        &RecordBatchOptions::new().with_row_count(Some(left_index.len())),
                    )?;
                    let mask = filter.evaluate(&candidates)?.into_array(left_index.len())?;
                    Some(
                        mask.as_any()
                            .downcast_ref::<BooleanArray>()
                            .ok_or_else(|| {
                                SqlError::Internal("a join condition gave no booleans".into())
                            })?
                            .clone(),
                    )
                }
                None => None,
            };
            let semi = matches!(self.kind, JoinType::Semi | JoinType::Anti);
            for offset in 0..rows {
                let mut found = false;
                for right_row in 0..right_rows {
                    let at = offset * right_rows + right_row;
                    if mask.as_ref().is_none_or(|mask| mask.is_valid(at) && mask.value(at)) {
                        found = true;
                        if semi {
                            break;
                        }
                        pairs.push(((from + offset) as u32, Some(right_row as u32)));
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
        if matches!(self.kind, JoinType::Semi | JoinType::Anti) {
            let kept = take_record_batch(
                left,
                &UInt32Array::from_iter_values(pairs.iter().map(|(row, _)| *row)),
            )?;
            return Ok(self.out.as_mut().invariant("no coalescer")?.push_batch(kept)?);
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
        let out = RecordBatch::try_new_with_options(
            self.schema.clone(),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(pairs.len())),
        )?;
        self.out.as_mut().invariant("no coalescer")?.push_batch(out)?;
        Ok(())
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
                        self.built = Some(concat_batches(&self.right_schema, &self.right)?);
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
