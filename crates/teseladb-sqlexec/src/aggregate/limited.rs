//! The aggregations a limit above them bounds (025 FR-047), as the original's physical optimizer bounds them:
//!
//! - [`DistinctLimit`]: groups without aggregates under a limit of `n` rows, the original's
//!   `LimitedDistinctAggregation`. Any `n` distinct groups answer, so it gives each group the first time it sees it
//!   and stops reading once it gave `n`.
//! - [`TopKAggregate`]: the first `k` groups in the order of their single `min` or `max` (or of their key, when there
//!   is no aggregate), the original's `TopKAggregation`. It keeps at most `k` groups: a new group enters only when its
//!   value comes before the last of them, which leaves. A group that left and comes back comes back with a value
//!   before every one it had, so the `k` it keeps at the end are the first `k` of the whole aggregation, with their
//!   values.
//!
//! Keys and values are compared in the row format, as the sort compares them, so a null value follows the order's
//! nulls. The planner applies the top-k only where that order agrees with `min` and `max`: ascending for `min`,
//! descending for `max`, and nulls last unless the argument has none.

use std::collections::{BTreeSet, VecDeque};
use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, UInt32Array};
use teseladb_columns::compute::SortOptions;
use teseladb_columns::compute::select::coalesce::BatchCoalescer;
use teseladb_columns::compute::take_record_batch;
use teseladb_columns::datatypes::{Schema, SchemaRef};
use teseladb_columns::hash_table::{HashMap, HashSet};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::row::{RowConverter, SortField};
use teseladb_sqlplan::common::float_semantics::normalize_floats;
use teseladb_sqlplan::common::{Result, SqlError};

use crate::budget::Budget;
use crate::cut::{rows_bytes, rows_within};
use crate::error::Invariant;
use crate::operator::{Batch, InputId, Inputs, Operator, StatementEnv, Step};
use crate::physical_expr::PhysicalExpr;

const INPUT: InputId = InputId(0);

/// The values of `exprs` over `batch`, as arrays.
fn evaluate(exprs: &[Rc<dyn PhysicalExpr>], batch: &RecordBatch) -> Result<Vec<ArrayRef>> {
    exprs.iter().map(|expr| expr.evaluate(batch)?.into_array(batch.num_rows())).collect()
}

/// The first `limit` distinct groups of its input, each given when first seen, without aggregates.
#[derive(Debug)]
pub struct DistinctLimit {
    group_by: Vec<Rc<dyn PhysicalExpr>>,
    schema: SchemaRef,
    converter: RowConverter,
    seen: HashSet<Box<[u8]>>,
    limit: usize,
    coalescer: Option<BatchCoalescer>,
    pending: Option<(Batch, usize)>,
    flushed: bool,
}

impl DistinctLimit {
    /// The first `limit` groups by `group_by` over an input with `input_schema`, given with `schema` (the keys, as the
    /// aggregation gives them).
    ///
    /// # Errors
    ///
    /// A key whose type the row format does not take, or a `limit` of zero.
    pub fn try_new(
        group_by: Vec<Rc<dyn PhysicalExpr>>,
        input_schema: &Schema,
        schema: SchemaRef,
        limit: usize,
    ) -> Result<Self> {
        if limit == 0 || group_by.is_empty() || group_by.len() != schema.fields().len() {
            return Err(SqlError::Internal("a distinct limit has keys and a limit".into()));
        }
        let fields = group_by
            .iter()
            .map(|expr| Ok(SortField::new(expr.data_type(input_schema)?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            group_by,
            schema,
            converter: RowConverter::new(fields)?,
            seen: HashSet::default(),
            limit,
            coalescer: None,
            pending: None,
            flushed: false,
        })
    }

    /// Whether it gave its `limit` groups and reads no more.
    fn full(&self) -> bool {
        self.seen.len() >= self.limit
    }

    /// Takes the new groups of the rows the budget pays for; false when it pays for none.
    fn take_rows(&mut self, budget: &mut Budget) -> Result<bool> {
        let Some((batch, from)) = self.pending.take() else { return Ok(true) };
        let rows = rows_within(&batch, from, budget);
        if rows == 0 {
            self.pending = Some((batch, from));
            return Ok(false);
        }
        budget.charge(rows, rows_bytes(&batch, from, from + rows));
        let slice = batch.slice(from, rows);
        if from + rows < batch.num_rows() {
            self.pending = Some((batch, from + rows));
        }
        // A float key is normalized (`-0.0` is `0.0`), as the groups of the unlimited aggregation are.
        let keys: Vec<ArrayRef> =
            evaluate(&self.group_by, &slice)?.iter().map(normalize_floats).collect();
        let converted = self.converter.convert_columns(&keys)?;
        let mut new_rows: Vec<u32> = Vec::new();
        for row in 0..rows {
            if self.full() {
                break;
            }
            let bytes = converted.row(row).data();
            if !self.seen.contains(bytes) {
                self.seen.insert(bytes.into());
                new_rows.push(row as u32);
            }
        }
        if self.full() {
            // The groups it gave are all the limit needs: nothing more is read.
            self.pending = None;
        }
        if new_rows.is_empty() {
            return Ok(true);
        }
        let keys = RecordBatch::try_new_with_options(
            self.schema.clone(),
            keys,
            &RecordBatchOptions::new().with_row_count(Some(rows)),
        )?;
        let picked = take_record_batch(&keys, &UInt32Array::from(new_rows))?;
        let coalescer = self.coalescer.as_mut().invariant("no coalescer")?;
        coalescer.push_batch(picked)?;
        Ok(true)
    }

    fn step_inner(&mut self, budget: &mut Budget, input: &mut Inputs) -> Result<Step> {
        loop {
            if let Some(batch) =
                self.coalescer.as_mut().and_then(BatchCoalescer::next_completed_batch)
            {
                return Ok(Step::Output(batch));
            }
            if self.pending.is_none() {
                let finished = self.full() || input.is_finished(INPUT);
                let next = if self.full() { None } else { input.take(INPUT) };
                match next {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => self.pending = Some((batch, 0)),
                    None if finished => {
                        if self.flushed {
                            return Ok(Step::Done);
                        }
                        self.flushed = true;
                        if let Some(coalescer) = self.coalescer.as_mut() {
                            coalescer.finish_buffered_batch()?;
                        }
                        continue;
                    }
                    None => return Ok(Step::NeedInput(INPUT)),
                }
            }
            if budget.is_exhausted() {
                return Ok(Step::Yield);
            }
            if !self.take_rows(budget)? {
                return Ok(Step::Yield);
            }
        }
    }
}

impl Operator for DistinctLimit {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        if self.coalescer.is_none() {
            self.coalescer = Some(BatchCoalescer::new(self.schema.clone(), env.batch_rows));
        }
        self.step_inner(budget, input).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "DistinctLimit"
    }
}

/// The first `limit` groups by one key in the order of one value per group: the `min` or `max` of an argument, or
/// the key itself when the aggregation has no aggregate.
#[derive(Debug)]
pub struct TopKAggregate {
    key: Rc<dyn PhysicalExpr>,
    /// The argument of the `min` or `max`; `None` when the key orders the groups.
    value: Option<Rc<dyn PhysicalExpr>>,
    schema: SchemaRef,
    key_converter: RowConverter,
    value_converter: RowConverter,
    limit: usize,
    /// The value of each group kept, in the row format of the order.
    groups: HashMap<Vec<u8>, Vec<u8>>,
    /// The groups kept by their value: the first is the best, the last leaves when a better one comes.
    ranked: BTreeSet<(Vec<u8>, Vec<u8>)>,
    pending: Option<(Batch, usize)>,
    ready: VecDeque<Batch>,
    emitted: bool,
}

impl TopKAggregate {
    /// The first `limit` groups by `key` over an input with `input_schema`, in the order `options` of `value` (of the
    /// key when `None`), given with `schema`: the key, then the value when there is one.
    ///
    /// # Errors
    ///
    /// A type the row format does not take, a `limit` of zero or a schema that does not fit.
    pub fn try_new(
        key: Rc<dyn PhysicalExpr>,
        value: Option<Rc<dyn PhysicalExpr>>,
        options: SortOptions,
        input_schema: &Schema,
        schema: SchemaRef,
        limit: usize,
    ) -> Result<Self> {
        let width = 1 + usize::from(value.is_some());
        if limit == 0 || schema.fields().len() != width {
            return Err(SqlError::Internal("a top-k aggregation has a key and a limit".into()));
        }
        let key_type = key.data_type(input_schema)?;
        let value_type = match &value {
            Some(value) => value.data_type(input_schema)?,
            None => key_type.clone(),
        };
        Ok(Self {
            key,
            value,
            schema,
            key_converter: RowConverter::new(vec![SortField::new(key_type)])?,
            value_converter: RowConverter::new(vec![SortField::new_with_options(
                value_type, options,
            )])?,
            limit,
            groups: HashMap::default(),
            ranked: BTreeSet::new(),
            pending: None,
            ready: VecDeque::new(),
            emitted: false,
        })
    }

    /// Offers the group `key` with `value`: it updates the group it keeps, or enters in place of the last.
    fn offer(&mut self, key: &[u8], value: &[u8]) {
        if let Some(old) = self.groups.get_mut(key) {
            if value < old.as_slice() {
                let previous = std::mem::replace(old, value.to_vec());
                self.ranked.remove(&(previous, key.to_vec()));
                self.ranked.insert((value.to_vec(), key.to_vec()));
            }
            return;
        }
        if self.groups.len() >= self.limit {
            let better = self.ranked.last().is_some_and(|(worst, _)| value < worst.as_slice());
            if !better {
                return;
            }
            if let Some((_, gone)) = self.ranked.pop_last() {
                self.groups.remove(&gone);
            }
        }
        self.groups.insert(key.to_vec(), value.to_vec());
        self.ranked.insert((value.to_vec(), key.to_vec()));
    }

    /// Offers the rows the budget pays for; false when it pays for none.
    fn take_rows(&mut self, budget: &mut Budget) -> Result<bool> {
        let Some((batch, from)) = self.pending.take() else { return Ok(true) };
        let rows = rows_within(&batch, from, budget);
        if rows == 0 {
            self.pending = Some((batch, from));
            return Ok(false);
        }
        budget.charge(rows, rows_bytes(&batch, from, from + rows));
        let slice = batch.slice(from, rows);
        if from + rows < batch.num_rows() {
            self.pending = Some((batch, from + rows));
        }
        let key = self.key.evaluate(&slice)?.into_array(rows)?;
        let value = match &self.value {
            Some(value) => value.evaluate(&slice)?.into_array(rows)?,
            None => Rc::clone(&key),
        };
        let keys = self.key_converter.convert_columns(&[key])?;
        let values = self.value_converter.convert_columns(&[value])?;
        for row in 0..rows {
            self.offer(keys.row(row).data(), values.row(row).data());
        }
        Ok(true)
    }

    /// The groups kept, best first, as one batch.
    fn emit(&mut self) -> Result<()> {
        if self.ranked.is_empty() {
            return Ok(());
        }
        let key_parser = self.key_converter.parser();
        let mut columns = self
            .key_converter
            .convert_rows(self.ranked.iter().map(|(_, key)| key_parser.parse(key)))?;
        if self.value.is_some() {
            let value_parser = self.value_converter.parser();
            columns
                .extend(self.value_converter.convert_rows(
                    self.ranked.iter().map(|(value, _)| value_parser.parse(value)),
                )?);
        }
        // The row format gives a dictionary back as its values: such a column takes the schema's type again.
        let columns = columns
            .into_iter()
            .zip(self.schema.fields().iter())
            .map(|(column, field)| {
                if column.data_type() == field.data_type() {
                    Ok(column)
                } else {
                    Ok(teseladb_columns::compute::cast(column.as_ref(), field.data_type())?)
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let batch = RecordBatch::try_new_with_options(
            self.schema.clone(),
            columns,
            &RecordBatchOptions::new().with_row_count(Some(self.ranked.len())),
        )?;
        self.ready.push_back(batch);
        self.groups.clear();
        self.ranked.clear();
        Ok(())
    }

    fn step_inner(&mut self, budget: &mut Budget, input: &mut Inputs) -> Result<Step> {
        loop {
            if let Some(batch) = self.ready.pop_front() {
                return Ok(Step::Output(batch));
            }
            if self.emitted {
                return Ok(Step::Done);
            }
            if self.pending.is_none() {
                match input.take(INPUT) {
                    Some(batch) if batch.num_rows() == 0 => continue,
                    Some(batch) => self.pending = Some((batch, 0)),
                    None if input.is_finished(INPUT) => {
                        self.emitted = true;
                        self.emit()?;
                        continue;
                    }
                    None => return Ok(Step::NeedInput(INPUT)),
                }
            }
            if budget.is_exhausted() {
                return Ok(Step::Yield);
            }
            if !self.take_rows(budget)? {
                return Ok(Step::Yield);
            }
        }
    }
}

impl Operator for TopKAggregate {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, _env: &StatementEnv) -> Step {
        self.step_inner(budget, input).unwrap_or_else(Step::Failed)
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn inputs(&self) -> usize {
        1
    }

    fn name(&self) -> &'static str {
        "TopKAggregate"
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::account::MemoryAccount;
    use teseladb_columns::array::Int64Array;
    use teseladb_columns::datatypes::{DataType, Field};

    use super::*;
    use crate::physical_expr::expressions::Column;

    fn env() -> StatementEnv {
        StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX)).with_batch_rows(2)
    }

    fn schema(names: &[&str]) -> SchemaRef {
        Rc::new(Schema::new(
            names.iter().map(|name| Field::new(*name, DataType::Int64, true)).collect::<Vec<_>>(),
        ))
    }

    fn column(name: &str, index: usize) -> Rc<dyn PhysicalExpr> {
        Rc::new(Column::new(name, index))
    }

    /// A batch of `columns`, one vector of values each, under the names `k`, `v`.
    fn batch(columns: Vec<Vec<i64>>) -> RecordBatch {
        let names = ["k", "v"];
        let arrays: Vec<ArrayRef> = columns
            .iter()
            .map(|values| Rc::new(Int64Array::from(values.clone())) as ArrayRef)
            .collect();
        RecordBatch::try_new(schema(&names[..columns.len()]), arrays).expect("a batch")
    }

    fn values(batch: &RecordBatch, column: usize) -> Vec<i64> {
        batch
            .column(column)
            .as_any()
            .downcast_ref::<Int64Array>()
            .expect("integers")
            .values()
            .to_vec()
    }

    /// Steps `op` over `batches` with steps of `units`, and gives the values of each column of its output.
    fn run(op: &mut dyn Operator, batches: Vec<RecordBatch>, units: u64) -> Vec<Vec<i64>> {
        let mut input = Inputs::new(1);
        for batch in batches {
            input.push(INPUT, batch);
        }
        input.finish(INPUT);
        let width = op.schema().fields().len();
        let mut out = vec![Vec::new(); width];
        loop {
            match op.step(&mut Budget::new(units), &mut input, &env()) {
                Step::Output(batch) => {
                    for (column, values_out) in out.iter_mut().enumerate() {
                        values_out.extend(values(&batch, column));
                    }
                }
                Step::Yield => {}
                Step::Done => return out,
                other => panic!("unexpected step {other:?}"),
            }
        }
    }

    #[test]
    fn a_distinct_limit_needs_keys_that_fit_and_a_limit() {
        let input = schema(&["k"]);
        for (group_by, out, limit) in [
            (vec![column("k", 0)], schema(&["k"]), 0),
            (vec![], schema(&["k"]), 1),
            (vec![column("k", 0)], schema(&["k", "v"]), 1),
        ] {
            let err = DistinctLimit::try_new(group_by, &input, out, limit).unwrap_err();
            assert!(matches!(err, SqlError::Internal(ref m) if m.contains("has keys and a limit")));
        }
    }

    #[test]
    fn a_distinct_limit_gives_each_group_once_and_stops_at_the_limit() -> Result<()> {
        for units in [1, u64::MAX] {
            let mut op =
                DistinctLimit::try_new(vec![column("k", 0)], &schema(&["k"]), schema(&["k"]), 3)?;
            let out = run(
                &mut op,
                vec![
                    batch(vec![vec![4, 4, 7]]),
                    batch(vec![vec![]]),
                    batch(vec![vec![7, 1, 9, 2]]),
                    batch(vec![vec![5]]),
                ],
                units,
            );
            assert_eq!(out, vec![vec![4, 7, 1]], "steps of {units}");
            assert_eq!((op.inputs(), op.name()), (1, "DistinctLimit"));
            assert_eq!(op.schema(), schema(&["k"]));
        }
        Ok(())
    }

    #[test]
    fn a_distinct_limit_asks_for_input_and_yields_a_spent_budget() -> Result<()> {
        let mut op =
            DistinctLimit::try_new(vec![column("k", 0)], &schema(&["k"]), schema(&["k"]), 5)?;
        let mut input = Inputs::new(1);
        assert!(matches!(
            op.step(&mut Budget::unlimited(), &mut input, &env()),
            Step::NeedInput(_)
        ));
        input.push(INPUT, batch(vec![vec![1, 2]]));
        assert!(matches!(op.step(&mut Budget::new(0), &mut input, &env()), Step::Yield));
        input.finish(INPUT);
        let mut rows = Vec::new();
        loop {
            match op.step(&mut Budget::unlimited(), &mut input, &env()) {
                Step::Output(batch) => rows.extend(values(&batch, 0)),
                Step::Done => break,
                other => panic!("unexpected step {other:?}"),
            }
        }
        assert_eq!(rows, vec![1, 2]);
        Ok(())
    }

    #[test]
    fn a_top_k_needs_a_limit_and_a_schema_of_its_key_and_value() {
        let input = schema(&["k", "v"]);
        let options = SortOptions::default();
        let err = TopKAggregate::try_new(column("k", 0), None, options, &input, schema(&["k"]), 0)
            .unwrap_err();
        assert!(matches!(err, SqlError::Internal(ref m) if m.contains("has a key and a limit")));
        let err = TopKAggregate::try_new(
            column("k", 0),
            Some(column("v", 1)),
            options,
            &input,
            schema(&["k"]),
            2,
        )
        .unwrap_err();
        assert!(matches!(err, SqlError::Internal(ref m) if m.contains("has a key and a limit")));
    }

    #[test]
    fn a_top_k_of_keys_keeps_the_first_keys_in_order() -> Result<()> {
        let options = SortOptions { descending: false, nulls_first: false };
        for units in [1, u64::MAX] {
            let mut op = TopKAggregate::try_new(
                column("k", 0),
                None,
                options,
                &schema(&["k"]),
                schema(&["k"]),
                2,
            )?;
            let out =
                run(&mut op, vec![batch(vec![vec![5, 3, 9]]), batch(vec![vec![1, 3]])], units);
            assert_eq!(out, vec![vec![1, 3]], "steps of {units}");
            assert_eq!((op.inputs(), op.name()), (1, "TopKAggregate"));
        }
        Ok(())
    }

    #[test]
    fn a_top_k_of_maximums_keeps_the_groups_with_the_largest_values() -> Result<()> {
        let options = SortOptions { descending: true, nulls_first: false };
        let mut op = TopKAggregate::try_new(
            column("k", 0),
            Some(column("v", 1)),
            options,
            &schema(&["k", "v"]),
            schema(&["k", "v"]),
            2,
        )?;
        // 3 does not beat the worst kept; 1 improves; 2 does not; 4 beats 2, which leaves; 2 then cannot come back.
        let out = run(
            &mut op,
            vec![
                batch(vec![vec![1, 2, 3], vec![10, 20, 5]]),
                batch(vec![vec![1, 2, 4], vec![30, 15, 25]]),
                batch(vec![vec![2], vec![22]]),
            ],
            u64::MAX,
        );
        assert_eq!(out, vec![vec![1, 4], vec![30, 25]]);
        Ok(())
    }

    #[test]
    fn a_top_k_over_no_rows_gives_nothing() -> Result<()> {
        let mut op = TopKAggregate::try_new(
            column("k", 0),
            None,
            SortOptions::default(),
            &schema(&["k"]),
            schema(&["k"]),
            2,
        )?;
        let mut input = Inputs::new(1);
        assert!(matches!(
            op.step(&mut Budget::unlimited(), &mut input, &env()),
            Step::NeedInput(_)
        ));
        input.push(INPUT, batch(vec![vec![]]));
        input.push(INPUT, batch(vec![vec![8]]));
        assert!(matches!(op.step(&mut Budget::new(0), &mut input, &env()), Step::Yield));
        assert_eq!(run(&mut op, vec![], u64::MAX), vec![vec![8]]);

        let mut empty = TopKAggregate::try_new(
            column("k", 0),
            None,
            SortOptions::default(),
            &schema(&["k"]),
            schema(&["k"]),
            2,
        )?;
        assert_eq!(run(&mut empty, vec![], u64::MAX), vec![Vec::<i64>::new()]);
        Ok(())
    }
}
