//! `UNNEST` (025 FR-054): a row per element of the lists of a row, the other columns repeated, and the fields of a
//! struct as columns of their own.
//!
//! The algorithm is the original's `UnnestExec` at one level: the longest list of a row gives its number of output
//! rows, the shorter lists of the row are padded with nulls, a null list gives one row with a null unless nulls are
//! dropped, and an empty list gives none unless asked to give a null. The wrapper is the node's: a step gives the
//! output rows its budget pays for, and at least one; a row whose list is longer than the budget goes out over
//! several steps, each resuming at the element where the last one stopped.
//!
//! Lists of lists (`unnest(unnest(l))`) are taken apart one level at a time, from the deepest down, as the original
//! does: [`plan_levels`] builds a chain of one-level unnests, each bounded like this one.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, AsArray, BooleanArray, UInt32Array};
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::{is_null, nullif, take};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::{Result, SqlError};

use crate::budget::Budget;
use crate::driver::Node;
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::expressions::Column;
use crate::physical_planner::UnnestSpec;
use crate::project::Projection;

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
        // A list view keeps the start and the length of each list.
        DataType::ListView(_) => {
            let list = column.as_list_view::<i32>();
            let (offsets, sizes) = (list.value_offsets(), list.value_sizes());
            let spans = (0..list.len())
                .map(|row| {
                    let start = offsets[row] as usize;
                    span(list.is_valid(row), start, start + sizes[row] as usize)
                })
                .collect();
            (Rc::clone(list.values()), spans)
        }
        DataType::LargeListView(_) => {
            let list = column.as_list_view::<i64>();
            let (offsets, sizes) = (list.value_offsets(), list.value_sizes());
            let spans = (0..list.len())
                .map(|row| {
                    let start = offsets[row] as usize;
                    span(list.is_valid(row), start, start + sizes[row] as usize)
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
    /// The output rows of the first pending input row already given.
    within: usize,
    coalescer: Option<BatchCoalescer>,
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
            within: 0,
            coalescer: None,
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

    /// The output rows `pieces` of `batch`: for each, an input row and the range of the output rows of that row.
    fn unnest(
        &self,
        batch: &RecordBatch,
        pieces: &[(usize, std::ops::Range<usize>)],
        spans: &[ListSpans],
    ) -> Result<Batch> {
        let mut repeat: Vec<u32> = Vec::new();
        let mut element: Vec<usize> = Vec::new();
        for (row, range) in pieces {
            for k in range.clone() {
                repeat.push(*row as u32);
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
            let (batch, from) = match self.pending.take() {
                Some(pending) => pending,
                None => match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => (batch, 0),
                    None if input.is_finished(INPUT) => {
                        // The last rows the coalescer held go out before the end.
                        if let Some(mut coalescer) = self.coalescer.take() {
                            coalescer.finish_buffered_batch()?;
                            while let Some(batch) = coalescer.next_completed_batch() {
                                self.ready.push_back(batch);
                            }
                            continue;
                        }
                        return Ok(Step::Done);
                    }
                    None => return Ok(Step::NeedInput(INPUT)),
                },
            };
            if budget.is_exhausted() {
                self.pending = Some((batch, from));
                return Ok(Step::Yield);
            }
            // The spans of a batch are computed when it starts, and kept while its rows go out.
            let spans = match &self.spans {
                Some(spans) if !(from == 0 && self.within == 0) => Rc::clone(spans),
                _ => {
                    let spans = Rc::new(self.lengths(&batch)?);
                    self.spans = Some(Rc::clone(&spans));
                    spans
                }
            };
            let (lengths, spans) = spans.as_ref();
            // The output rows the budget pays for: a row whose list is longer than the budget goes out over several
            // steps, from the element where the last one stopped. The step is not exhausted, so it pays for at least
            // one unit, and `from` is a row of the batch: the first turn takes an element or an empty row.
            let mut pieces = Vec::new();
            let (mut row, mut within) = (from, self.within);
            let mut out = 0u64;
            let mut units = 0u64;
            while row < batch.num_rows() {
                let can = budget.remaining().saturating_sub(units);
                if can == 0 {
                    break;
                }
                let left = lengths[row] - within;
                if left == 0 {
                    // A row that gives no output still costs its unit.
                    units += 1;
                    row += 1;
                    within = 0;
                    continue;
                }
                let take = left.min(usize::try_from(can).unwrap_or(usize::MAX));
                pieces.push((row, within..within + take));
                out += take as u64;
                units += take as u64;
                within += take;
                if within == lengths[row] {
                    row += 1;
                    within = 0;
                }
            }
            budget.charge(usize::try_from(out).unwrap_or(usize::MAX), 0);
            budget.charge_units(units - out);
            if !pieces.is_empty() {
                let unnested = self.unnest(&batch, &pieces, spans)?;
                // The output is coalesced into batches of `batch_rows` rows, so the batches do not depend on where
                // the budget cut the steps.
                let schema = unnested.schema();
                let coalescer = self
                    .coalescer
                    .get_or_insert_with(|| BatchCoalescer::new(schema, env.batch_rows));
                coalescer.push_batch(unnested)?;
                while let Some(batch) = coalescer.next_completed_batch() {
                    self.ready.push_back(batch);
                }
            }
            self.within = within;
            if row < batch.num_rows() {
                self.pending = Some((batch, row));
            }
        }
    }
}

/// The field of the elements of a list field, nullable: a shorter list of a row is padded with nulls.
fn element_field(field: &Field) -> Result<Field> {
    let element = match field.data_type() {
        DataType::List(inner)
        | DataType::LargeList(inner)
        | DataType::FixedSizeList(inner, _)
        | DataType::ListView(inner)
        | DataType::LargeListView(inner) => inner.as_ref().clone(),
        DataType::Null => Field::new(field.name(), DataType::Null, true),
        other => return Err(SqlError::Internal(format!("UNNEST of a column of type {other}"))),
    };
    Ok(element.with_name(field.name()).with_nullable(true))
}

/// The columns of `fields` as they are, then `extra` with their names.
fn projection_of(fields: &[FieldRef], extra: &[(usize, String)]) -> ProjectionExprs {
    let same = fields.iter().enumerate().map(|(index, field)| {
        (Rc::new(Column::new(field.name(), index)) as Rc<dyn PhysicalExpr>, field.name().clone())
    });
    let added = extra.iter().map(|(index, name)| {
        (
            Rc::new(Column::new(&fields[*index].name().clone(), *index)) as Rc<dyn PhysicalExpr>,
            name.clone(),
        )
    });
    same.chain(added).collect()
}

type ProjectionExprs = Vec<(Rc<dyn PhysicalExpr>, String)>;

/// The operators of an `UNNEST` with lists of lists: the original's algorithm as a chain of one-level unnests.
///
/// The levels go from the deepest down to 1. At the level where an unnest starts, a projection appends a copy of
/// its list column (the original column stays, repeated, for the unnests that start lower); at each level every
/// started copy loses one level of lists, the longest list of the row giving its rows and the other columns
/// repeated. A last projection puts each unnested copy in the place of its column, in the order of the plan, and
/// the struct columns are then taken apart.
pub fn plan_levels(spec: &UnnestSpec, input_schema: &SchemaRef, child: Node) -> Result<Node> {
    let deepest = spec.lists.iter().map(|&(_, depth)| depth).max().unwrap_or(1);
    let mut fields: Vec<FieldRef> = input_schema.fields().iter().cloned().collect();
    let original = fields.len();
    // Where the copy of each unnest is, once it started.
    let mut copies: Vec<Option<usize>> = vec![None; spec.lists.len()];
    let mut node = child;
    for level in (1..=deepest).rev() {
        let starting: Vec<(usize, String)> = spec
            .lists
            .iter()
            .enumerate()
            .filter(|(_, (_, depth))| *depth == level)
            .map(|(which, (column, _))| (*column, format!("__unnest_{which}")))
            .collect();
        if !starting.is_empty() {
            let exprs = projection_of(&fields, &starting);
            let projection = Projection::try_new(exprs, &Schema::new(fields.clone()))?;
            for (which, (_, depth)) in spec.lists.iter().enumerate() {
                if *depth == level {
                    copies[which] = Some(fields.len());
                    fields.push(Rc::clone(&fields[spec.lists[which].0]));
                }
            }
            node = Node::new(Box::new(projection), vec![node]);
        }
        let lists: Vec<usize> = copies.iter().flatten().copied().collect();
        for &at in &lists {
            fields[at] = Rc::new(element_field(&fields[at])?);
        }
        let schema = Rc::new(Schema::new(fields.clone()));
        let unnest = Unnest::new(lists, Vec::new(), spec.preserve_nulls, spec.expand_empty, schema);
        node = Node::new(Box::new(unnest), vec![node]);
    }
    // Each column in its place: its unnested copies in the order of the plan, or itself.
    let mut order = Vec::new();
    for column in 0..original {
        let unnested: Vec<usize> = spec
            .lists
            .iter()
            .enumerate()
            .filter(|(_, (list, _))| *list == column)
            .filter_map(|(which, _)| copies[which])
            .collect();
        if unnested.is_empty() {
            order.push(column);
        } else {
            order.extend(unnested);
        }
    }
    let structs: Vec<usize> = order
        .iter()
        .enumerate()
        .filter(|(_, column)| **column < original && spec.structs.contains(column))
        .map(|(at, _)| at)
        .collect();
    let names: Vec<String> = if structs.is_empty() {
        spec.schema.fields().iter().map(|field| field.name().clone()).collect()
    } else {
        order.iter().map(|&column| fields[column].name().clone()).collect()
    };
    let exprs = order
        .iter()
        .zip(names)
        .map(|(&column, name)| {
            (Rc::new(Column::new(fields[column].name(), column)) as Rc<dyn PhysicalExpr>, name)
        })
        .collect();
    let projection = Projection::try_new(exprs, &Schema::new(fields))?;
    node = Node::new(Box::new(projection), vec![node]);
    if structs.is_empty() {
        return Ok(node);
    }
    let unnest = Unnest::new(
        Vec::new(),
        structs,
        spec.preserve_nulls,
        spec.expand_empty,
        Rc::clone(&spec.schema),
    );
    Ok(Node::new(Box::new(unnest), vec![node]))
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

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::{
        FixedSizeListArray, Int64Array, LargeListArray, LargeListViewArray, ListViewArray,
        StringArray, StructArray,
    };
    use teseladb_columns::buffer::NullBuffer;
    use teseladb_columns::datatypes::{Fields, Int64Type};

    use super::*;
    use crate::driver::Driver;
    use crate::source::BatchSource;

    /// The rows `unnest` gives over `batch`, each column's value as text ("NULL" for a null).
    fn rows(unnest: Unnest, batch: RecordBatch) -> Vec<String> {
        let source = Node::leaf(Box::new(BatchSource::new(batch.schema(), vec![batch])));
        let mut root = Node::new(Box::new(unnest), vec![source]);
        let env = StatementEnv::new(0, 0, MemoryAccount::new(1 << 30));
        let batches = Driver::with_units(&env, 2).run(&mut root).expect("rows");
        let mut out = Vec::new();
        for batch in batches {
            for row in 0..batch.num_rows() {
                let values: Vec<String> = batch
                    .columns()
                    .iter()
                    .map(|column| {
                        if column.is_null(row) {
                            return "NULL".to_owned();
                        }
                        if let Some(ints) = column.as_any().downcast_ref::<Int64Array>() {
                            return ints.value(row).to_string();
                        }
                        column.as_string::<i32>().value(row).to_owned()
                    })
                    .collect();
                out.push(values.join("|"));
            }
        }
        out
    }

    fn element_schema(name: &str) -> SchemaRef {
        Rc::new(Schema::new(vec![Field::new(name, DataType::Int64, true)]))
    }

    #[test]
    fn large_and_fixed_size_lists_give_a_row_per_element() {
        let large: ArrayRef =
            Rc::new(LargeListArray::from_iter_primitive::<Int64Type, _, _>(vec![
                Some(vec![Some(1), Some(2)]),
                None,
                Some(vec![]),
                Some(vec![Some(3)]),
            ]));
        let batch = RecordBatch::try_new(
            Rc::new(Schema::new(vec![Field::new("l", large.data_type().clone(), true)])),
            vec![Rc::clone(&large)],
        )
        .expect("a batch");
        // Nulls and empty lists dropped, as the original does by default.
        let plain = Unnest::new(vec![0], Vec::new(), false, false, element_schema("l"));
        assert_eq!(rows(plain, batch.clone()), vec!["1", "2", "3"]);
        // A null list gives a null when nulls are kept, an empty one when empty lists are expanded.
        let kept = Unnest::new(vec![0], Vec::new(), true, true, element_schema("l"));
        assert_eq!(rows(kept, batch), vec!["1", "2", "NULL", "NULL", "3"]);
        let fixed: ArrayRef = Rc::new(FixedSizeListArray::from_iter_primitive::<Int64Type, _, _>(
            vec![Some(vec![Some(4), Some(5)]), None, Some(vec![Some(6), None])],
            2,
        ));
        let batch = RecordBatch::try_new(
            Rc::new(Schema::new(vec![Field::new("f", fixed.data_type().clone(), true)])),
            vec![fixed],
        )
        .expect("a batch");
        let unnest = Unnest::new(vec![0], Vec::new(), false, false, element_schema("f"));
        assert_eq!(rows(unnest, batch), vec!["4", "5", "6", "NULL"]);
    }

    #[test]
    fn an_empty_batch_gives_nothing_and_each_batch_its_own_rows() {
        let list = |values: Vec<Option<Vec<Option<i64>>>>| -> ArrayRef {
            Rc::new(LargeListArray::from_iter_primitive::<Int64Type, _, _>(values))
        };
        let first = list(vec![Some(vec![Some(1), Some(2), Some(3)])]);
        let schema = Rc::new(Schema::new(vec![Field::new("l", first.data_type().clone(), true)]));
        let batch = |column: ArrayRef| {
            RecordBatch::try_new(Rc::clone(&schema), vec![column]).expect("a batch")
        };
        let batches = vec![
            RecordBatch::new_empty(Rc::clone(&schema)),
            batch(first),
            batch(list(vec![Some(vec![Some(4)]), Some(vec![Some(5), Some(6)])])),
        ];
        let source = Node::leaf(Box::new(BatchSource::new(Rc::clone(&schema), batches)));
        let unnest = Unnest::new(vec![0], Vec::new(), false, false, element_schema("l"));
        let mut root = Node::new(Box::new(unnest), vec![source]);
        let env = StatementEnv::new(0, 0, MemoryAccount::new(1 << 30));
        let out = Driver::with_units(&env, 100).run(&mut root).expect("rows");
        let values: Vec<i64> = out
            .iter()
            .flat_map(|batch| {
                let ints = batch.column(0).as_any().downcast_ref::<Int64Array>().expect("ints");
                ints.values().to_vec()
            })
            .collect();
        assert_eq!(values, vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn list_views_give_a_row_per_element() {
        let view: ArrayRef = Rc::new(ListViewArray::from_iter_primitive::<Int64Type, _, _>(vec![
            Some(vec![Some(1), Some(2)]),
            None,
            Some(vec![Some(3)]),
        ]));
        let large: ArrayRef =
            Rc::new(LargeListViewArray::from_iter_primitive::<Int64Type, _, _>(vec![
                Some(vec![Some(4)]),
                Some(vec![]),
                Some(vec![Some(5), None]),
            ]));
        for (column, expected) in [(view, vec!["1", "2", "3"]), (large, vec!["4", "5", "NULL"])] {
            let field = Field::new("v", column.data_type().clone(), true);
            assert_eq!(element_field(&field).expect("an element").data_type(), &DataType::Int64);
            let batch = RecordBatch::try_new(Rc::new(Schema::new(vec![field])), vec![column])
                .expect("a batch");
            let unnest = Unnest::new(vec![0], Vec::new(), false, false, element_schema("v"));
            assert_eq!(rows(unnest, batch), expected);
        }
    }

    #[test]
    fn a_null_struct_gives_null_fields() {
        let fields = Fields::from(vec![
            Field::new("a", DataType::Int64, true),
            Field::new("b", DataType::Utf8, true),
        ]);
        let parts: Vec<ArrayRef> = vec![
            Rc::new(Int64Array::from(vec![Some(1), Some(2)])),
            Rc::new(StringArray::from(vec![Some("x"), Some("y")])),
        ];
        let nulls = Some(NullBuffer::from(vec![true, false]));
        let structs: ArrayRef = Rc::new(StructArray::new(fields.clone(), parts, nulls));
        let batch = RecordBatch::try_new(
            Rc::new(Schema::new(vec![Field::new("s", structs.data_type().clone(), true)])),
            vec![structs],
        )
        .expect("a batch");
        let schema = Rc::new(Schema::new(fields.iter().cloned().collect::<Vec<_>>()));
        let unnest = Unnest::new(Vec::new(), vec![0], false, false, schema);
        assert_eq!(Operator::name(&unnest), "Unnest");
        assert_eq!(Operator::inputs(&unnest), 1);
        assert_eq!(Operator::schema(&unnest).fields().len(), 2);
        assert_eq!(rows(unnest, batch), vec!["1|x", "NULL|NULL"]);
    }

    #[test]
    fn a_column_that_is_no_list_is_refused_as_internal() {
        let column = Int64Array::from(vec![1]);
        let error = list_spans(&column).expect_err("no list");
        assert!(matches!(error, SqlError::Internal(_)), "{error}");
        let error = element_field(&Field::new("n", DataType::Int64, true)).expect_err("no list");
        assert!(matches!(error, SqlError::Internal(_)), "{error}");
        let nulls = element_field(&Field::new("n", DataType::Null, true)).expect("a null field");
        assert_eq!(nulls.data_type(), &DataType::Null);
    }
}
