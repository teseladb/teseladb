//! The projection (025 FR-031): the expressions of the select list over each row of its input.
//!
//! A step evaluates as many rows as its budget pays for; the computed columns go to a coalescer that gives batches of
//! `batch_rows` rows, so the batches do not depend on where a step cut. A value over 16 MiB ends the statement with
//! `BSONObjectTooLarge` (FR-034).

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::Result;

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error::Invariant;
use crate::error::{MAX_VALUE_BYTES, value_too_large};
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;

const INPUT: InputId = InputId(0);

/// The largest value of a column of strings or bytes, or 0 for other types.
pub fn largest_value(column: &dyn Array) -> usize {
    fn widest<O: Copy + Into<i64>>(offsets: &[O]) -> usize {
        offsets.windows(2).map(|pair| (pair[1].into() - pair[0].into()) as usize).max().unwrap_or(0)
    }
    match column.data_type() {
        DataType::Utf8 => widest(column.as_string::<i32>().value_offsets()),
        DataType::LargeUtf8 => widest(column.as_string::<i64>().value_offsets()),
        DataType::Binary => widest(column.as_binary::<i32>().value_offsets()),
        DataType::LargeBinary => widest(column.as_binary::<i64>().value_offsets()),
        DataType::Utf8View => column
            .as_string_view()
            .views()
            .iter()
            .map(|view| *view as u32 as usize)
            .max()
            .unwrap_or(0),
        DataType::BinaryView => column
            .as_binary_view()
            .views()
            .iter()
            .map(|view| *view as u32 as usize)
            .max()
            .unwrap_or(0),
        _ => 0,
    }
}

/// Fails with `BSONObjectTooLarge` when a value of `column` is over 16 MiB.
pub fn check_value_sizes(column: &dyn Array) -> Result<()> {
    let largest = largest_value(column);
    if largest > MAX_VALUE_BYTES {
        return Err(value_too_large(largest));
    }
    Ok(())
}

/// Gives, for each row of its input, the values of its expressions.
#[derive(Debug)]
pub struct Projection {
    exprs: Vec<(Rc<dyn PhysicalExpr>, String)>,
    schema: SchemaRef,
    coalescer: Option<BatchCoalescer>,
    pending: Option<(Batch, usize)>,
    flushed: bool,
}

impl Projection {
    /// A projection of an input with `input_schema` by `exprs`, each with the name of its column.
    pub fn try_new(
        exprs: Vec<(Rc<dyn PhysicalExpr>, String)>,
        input_schema: &Schema,
    ) -> Result<Self> {
        let fields = exprs
            .iter()
            .map(|(expr, name)| {
                let field = expr.return_field(input_schema)?;
                Ok(Field::new(name, field.data_type().clone(), field.is_nullable()))
            })
            .collect::<Result<Vec<_>>>()?;
        let schema = Rc::new(Schema::new(fields));
        Ok(Self { exprs, schema, coalescer: None, pending: None, flushed: false })
    }

    /// Projects the rows of `batch` from `from` the budget pays for; false when it pays for none and the step
    /// must yield.
    fn project_rows(&mut self, budget: &mut Budget, batch: Batch, from: usize) -> Result<bool> {
        let rows = rows_within(&batch, from, budget);
        if rows == 0 {
            self.pending = Some((batch, from));
            return Ok(false);
        }
        budget.charge(rows, rows_bytes(&batch, from, from + rows));
        let slice = batch.slice(from, rows);
        let columns = self
            .exprs
            .iter()
            .map(|(expr, _)| {
                let column: ArrayRef = expr.evaluate(&slice)?.into_array(rows)?;
                check_value_sizes(column.as_ref())?;
                Ok(column)
            })
            .collect::<Result<Vec<_>>>()?;
        if from + rows < batch.num_rows() {
            self.pending = Some((batch, from + rows));
        }
        let out = RecordBatch::try_new_with_options(
            self.schema.clone(),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(rows)),
        )?;
        let coalescer = self.coalescer.as_mut().invariant("no coalescer")?;
        coalescer.push_batch(out)?;
        Ok(true)
    }
}

impl Operator for Projection {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        if self.coalescer.is_none() {
            self.coalescer = Some(BatchCoalescer::new(self.schema.clone(), env.batch_rows));
        }
        loop {
            if let Some(batch) =
                self.coalescer.as_mut().and_then(BatchCoalescer::next_completed_batch)
            {
                return Step::Output(batch);
            }
            let (batch, from) = match self.pending.take() {
                Some(pending) => pending,
                None => match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => (batch, 0),
                    None if input.is_finished(INPUT) => {
                        if self.flushed {
                            return Step::Done;
                        }
                        self.flushed = true;
                        if let Some(coalescer) = self.coalescer.as_mut()
                            && let Err(error) = coalescer.finish_buffered_batch()
                        {
                            return Step::Failed(error.into());
                        }
                        continue;
                    }
                    None => return Step::NeedInput(INPUT),
                },
            };
            if budget.is_exhausted() {
                self.pending = Some((batch, from));
                return Step::Yield;
            }
            match self.project_rows(budget, batch, from) {
                Ok(true) => {}
                Ok(false) => return Step::Yield,
                Err(error) => return Step::Failed(error),
            }
        }
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "Projection"
    }
}
