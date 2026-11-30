//! `UNNEST` (025 FR-054): a row per element of the lists of a row, the other columns repeated, and the fields of a
//! struct as columns of their own.
//!
//! The algorithm is the original's `UnnestExec` at one level: the longest list of a row gives its number of output
//! rows, the shorter lists of the row are padded with nulls, a null list gives one row with a null unless nulls are
//! dropped, and an empty list gives none unless asked to give a null. The wrapper is the node's: a step takes the
//! input rows whose output its budget pays for, and at least one.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, BooleanArray, UInt32Array};
use teseladb_columns::compute::{is_null, nullif, take};
use teseladb_columns::datatypes::{DataType, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::{Result, SqlError};

use crate::budget::Budget;
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};

const INPUT: InputId = InputId(0);

/// The values of a list column and, for each row, where its elements start and how many it has, `None` when the
/// list is null.
type ListSpans = (ArrayRef, Vec<Option<(usize, usize)>>);

/// The spans of the lists of a list column.
fn list_spans(column: &dyn Array) -> Result<ListSpans> {
    let span = |valid: bool, start: usize, end: usize| valid.then_some((start, end - start));
    Ok(match column.data_type() {
        DataType::List(_) => {
            let list = column.as_list::<i32>();
            let offsets = list.value_offsets();
            let spans = (0..list.len())
                .map(|row| {
                    span(list.is_valid(row), offsets[row] as usize, offsets[row + 1] as usize)
                })
                .collect();
            (Rc::clone(list.values()), spans)
        }
        DataType::LargeList(_) => {
            let list = column.as_list::<i64>();
            let offsets = list.value_offsets();
            let spans = (0..list.len())
                .map(|row| {
                    span(list.is_valid(row), offsets[row] as usize, offsets[row + 1] as usize)
                })
                .collect();
            (Rc::clone(list.values()), spans)
        }
        DataType::FixedSizeList(_, size) => {
            let list = column.as_fixed_size_list();
            let size = *size as usize;
            let spans = (0..list.len())
                .map(|row| {
                    let start = list.value_offset_at(row);
                    span(list.is_valid(row), start, start + size)
                })
                .collect();
            (Rc::clone(list.values()), spans)
        }
        DataType::Null => (
            Rc::clone(&teseladb_columns::array::new_null_array(&DataType::Null, 0)),
            vec![None; column.len()],
        ),
        other => return Err(SqlError::Internal(format!("UNNEST of a column of type {other}"))),
    })
}

/// A row per element of the list columns, the struct columns as their fields.
#[derive(Debug)]
pub struct Unnest {
    lists: Vec<usize>,
    structs: Vec<usize>,
    preserve_nulls: bool,
    expand_empty: bool,
    schema: SchemaRef,
    pending: Option<(Batch, usize)>,
    /// The output rows of each row of the pending batch and the spans of its lists.
    spans: Option<Rc<Spans>>,
    ready: VecDeque<Batch>,
}

/// The output rows of each row of a batch, and the values and the span of each row of each list column.
type Spans = (Vec<usize>, Vec<ListSpans>);

impl Unnest {
    /// The unnest of the list columns `lists` and the struct columns `structs` of its input, giving `schema`.
    pub fn new(
        lists: Vec<usize>,
        structs: Vec<usize>,
        preserve_nulls: bool,
        expand_empty: bool,
        schema: SchemaRef,
    ) -> Self {
        Self {
            lists,
            structs,
            preserve_nulls,
            expand_empty,
            schema,
            pending: None,
            spans: None,
            ready: VecDeque::new(),
        }
    }

    /// The output rows of each row of `batch` and the spans of its lists.
    fn lengths(&self, batch: &RecordBatch) -> Result<Spans> {
        let spans = self
            .lists
            .iter()
            .map(|&column| list_spans(batch.column(column).as_ref()))
            .collect::<Result<Vec<_>>>()?;
        let lengths = (0..batch.num_rows())
            .map(|row| {
                let longest = spans.iter().filter_map(|(_, s)| s[row].map(|(_, len)| len)).max();
                match longest {
                    // Without lists, only structs are taken apart: each row stays one row.
                    _ if spans.is_empty() => 1,
                    Some(0) if self.expand_empty => 1,
                    Some(len) => len,
                    None if self.preserve_nulls => 1,
                    None => 0,
                }
            })
            .collect();
        Ok((lengths, spans))
    }

    /// The output of the rows `rows` of `batch`, whose lists give `lengths` rows each.
    fn unnest(
        &self,
        batch: &RecordBatch,
        rows: std::ops::Range<usize>,
        lengths: &[usize],
        spans: &[ListSpans],
    ) -> Result<Batch> {
        let mut repeat: Vec<u32> = Vec::new();
        let mut element: Vec<usize> = Vec::new();
        for row in rows {
            for k in 0..lengths[row] {
                repeat.push(row as u32);
                element.push(k);
            }
        }
        let out_rows = repeat.len();
        let repeat = UInt32Array::from(repeat);
        let mut columns: Vec<ArrayRef> = Vec::with_capacity(self.schema.fields().len());
        for (index, column) in batch.columns().iter().enumerate() {
            let column = match self.lists.iter().position(|&list| list == index) {
                Some(list) => {
                    let (values, spans) = &spans[list];
                    let indices: UInt32Array = repeat
                        .values()
                        .iter()
                        .zip(&element)
                        .map(|(&row, &k)| match spans[row as usize] {
                            Some((start, len)) if k < len => Some((start + k) as u32),
                            _ => None,
                        })
                        .collect();
                    take(values.as_ref(), &indices, None)?
                }
                None => take(column.as_ref(), &repeat, None)?,
            };
            if self.structs.contains(&index) {
                let parts = column.as_struct();
                let nulls: Option<BooleanArray> =
                    parts.nulls().map(|_| is_null(&column)).transpose()?;
                for field in parts.columns() {
                    columns.push(match &nulls {
                        Some(nulls) => nullif(field.as_ref(), nulls)?,
                        None => Rc::clone(field),
                    });
                }
            } else {
                columns.push(column);
            }
        }
        let options = RecordBatchOptions::new().with_row_count(Some(out_rows));
        Ok(RecordBatch::try_new_with_options(Rc::clone(&self.schema), columns, &options)?)
    }

    fn step_inner(
        &mut self,
        budget: &mut Budget,
        input: &mut Inputs,
        env: &StatementEnv,
    ) -> Result<Step> {
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Ok(Step::Output(batch));
            }
            if self.pending.is_none() {
                match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => self.pending = Some((batch, 0)),
                    None if input.is_finished(INPUT) => return Ok(Step::Done),
                    None => return Ok(Step::NeedInput(INPUT)),
                }
            }
            if budget.is_exhausted() {
                return Ok(Step::Yield);
            }
            let Some((batch, from)) = self.pending.take() else { continue };
            if from == 0 || self.spans.is_none() {
                self.spans = Some(Rc::new(self.lengths(&batch)?));
            }
            let Some(spans) = self.spans.clone() else { continue };
            let (lengths, spans) = spans.as_ref();
            // The input rows whose output rows the budget pays for, and at least one when the step spent nothing.
            let mut to = from;
            let mut out = 0u64;
            while to < batch.num_rows() {
                let next = out + lengths[to].max(1) as u64;
                if next > budget.remaining() && (to > from || budget.spent() > 0) {
                    break;
                }
                out = next;
                to += 1;
            }
            if to == from {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            // The rows of one input row with a list longer than the budget go out in its step: charged as units.
            budget.charge_units(out);
            let unnested = self.unnest(&batch, from..to, lengths, spans)?;
            let mut at = 0;
            while at < unnested.num_rows() {
                let len = env.batch_rows.min(unnested.num_rows() - at);
                self.ready.push_back(unnested.slice(at, len));
                at += len;
            }
            if to < batch.num_rows() {
                self.pending = Some((batch, to));
            }
        }
    }
}

impl Operator for Unnest {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        self.step_inner(budget, input, env).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "Unnest"
    }
}
