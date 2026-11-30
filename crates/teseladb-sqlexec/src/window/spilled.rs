//! The evaluation of a window partition larger than the memory of the operator whose frames reach the end of the
//! partition, in two passes over its rows written to the temporary store (025 FR-027, FR-035, FR-051).
//!
//! The first pass sees the rows as they come and writes them: it counts them and feeds the aggregates whose frames
//! end at the end of the partition. The second pass reads the rows back in their order and gives each its values:
//!
//! - an aggregate over the whole partition has one value, the first pass's;
//! - an aggregate from a start to the end of the partition is the whole partition less the rows before its start:
//!   the second pass takes those rows out of the first pass's accumulator (`retract_batch`) as the start moves, a
//!   number of rows before or after the current one (`ROWS`) or the start of its peers (`RANGE`, `GROUPS` from the
//!   current row), whose value it computes once;
//! - `ntile` and `percent_rank` need only the number of rows of the partition, known after the first pass, and the
//!   peers of each row;
//! - the functions of bounded frames go through the stream of the bounded window operator (`stream`).
//!
//! So no partition is held whole: the second pass holds the rows a frame start has not passed yet, at most the offset
//! of a `ROWS` frame, and the rows of a stretch. The other frames that reach the end (`cume_dist`, `first_value`,
//! `last_value` and `nth_value` over them, `RANGE` and `GROUPS` from an offset) keep their partition in memory.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, BooleanArray, Float64Array, UInt64Array};
use teseladb_columns::compute::{concat, concat_batches, filter};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::row::{OwnedRow, RowConverter, SortField};
use teseladb_sqlplan::common::cast::as_boolean_array;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{Accumulator, WindowFrameBound, WindowFrameUnits};

use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::window::{
    AggregateWindowExpr, PlainAggregateWindowExpr, SlidingAggregateWindowExpr, StandardWindowExpr,
    WindowExpr,
};
use crate::window::expr::WindowUDFExpr;
use crate::window::stream::PartitionStream;

/// How an expression gets its values when its partition is spilled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A bounded frame: the stream of the second pass.
    Streamed,
    /// An aggregate over the whole partition.
    Whole,
    /// An aggregate from `back` rows before the current one to the end.
    RowsBack(u64),
    /// An aggregate from `ahead` rows after the current one to the end.
    RowsAhead(u64),
    /// An aggregate from the first of the current row's peers to the end.
    PeersOn,
    /// `ntile` with its number of buckets.
    Ntile(u64),
    /// `percent_rank`.
    PercentRank,
}

/// The kind of `expr` when its partition is spilled; `None` when it must keep its partition in memory.
fn kind_of(expr: &Rc<dyn WindowExpr>) -> Option<Kind> {
    if expr.uses_bounded_memory() {
        return Some(Kind::Streamed);
    }
    let any = expr.as_any();
    let frame = expr.get_window_frame();
    if any.downcast_ref::<PlainAggregateWindowExpr>().is_some() {
        // A plain aggregate starts at the first row: ending at the last, its frame is the whole partition.
        return Some(Kind::Whole);
    }
    if any.downcast_ref::<SlidingAggregateWindowExpr>().is_some() {
        return match (&frame.units, &frame.start_bound) {
            (WindowFrameUnits::Rows, WindowFrameBound::Preceding(rows)) => {
                rows_of(rows).map(Kind::RowsBack)
            }
            (WindowFrameUnits::Rows, WindowFrameBound::CurrentRow) => Some(Kind::RowsBack(0)),
            (WindowFrameUnits::Rows, WindowFrameBound::Following(rows)) => {
                rows_of(rows).map(Kind::RowsAhead)
            }
            (WindowFrameUnits::Range | WindowFrameUnits::Groups, WindowFrameBound::CurrentRow) => {
                Some(Kind::PeersOn)
            }
            _ => None,
        };
    }
    let standard = any.downcast_ref::<StandardWindowExpr>()?;
    let function = standard.get_standard_func_expr();
    let udf = function.as_any().downcast_ref::<WindowUDFExpr>()?;
    match udf.fun().name() {
        "percent_rank" => Some(Kind::PercentRank),
        "ntile" => {
            let literal = udf.args().first()?;
            let batch = RecordBatch::try_new_with_options(
                Rc::new(teseladb_columns::datatypes::Schema::empty()),
                vec![],
                &RecordBatchOptions::new().with_row_count(Some(1)),
            )
            .ok()?;
            match literal.evaluate(&batch).ok()? {
                teseladb_sqlplan::expr::ColumnarValue::Scalar(value) => {
                    rows_of(&value).filter(|&n| n > 0).map(Kind::Ntile)
                }
                teseladb_sqlplan::expr::ColumnarValue::Array(_) => None,
            }
        }
        _ => None,
    }
}

/// A count of rows written as a constant of the frame.
fn rows_of(value: &ScalarValue) -> Option<u64> {
    match value {
        ScalarValue::UInt64(Some(n)) => Some(*n),
        ScalarValue::Int64(Some(n)) => u64::try_from(*n).ok(),
        ScalarValue::UInt32(Some(n)) => Some(u64::from(*n)),
        ScalarValue::Int32(Some(n)) => u64::try_from(*n).ok(),
        _ => None,
    }
}

/// Whether every expression can be evaluated in two passes, so their partitions can be spilled.
pub(crate) fn can_spill(exprs: &[Rc<dyn WindowExpr>]) -> bool {
    exprs.iter().all(|expr| kind_of(expr).is_some())
}

/// The start of the peer group of each row, by the order of one expression.
#[derive(Debug)]
struct Peers {
    converter: Option<RowConverter>,
    last: Option<OwnedRow>,
    start: u64,
}

impl Peers {
    fn try_new(expr: &Rc<dyn WindowExpr>, schema: &SchemaRef) -> Result<Self> {
        let converter = if expr.order_by().is_empty() {
            None
        } else {
            let fields = expr
                .order_by()
                .iter()
                .map(|sort| {
                    Ok(SortField::new_with_options(sort.expr.data_type(schema)?, sort.options))
                })
                .collect::<Result<Vec<_>>>()?;
            Some(RowConverter::new(fields)?)
        };
        Ok(Self { converter, last: None, start: 0 })
    }

    /// The start of the peer group of each row of `batch`, whose first row is the `at`-th of the partition.
    fn starts(
        &mut self,
        expr: &Rc<dyn WindowExpr>,
        batch: &RecordBatch,
        at: u64,
    ) -> Result<Vec<u64>> {
        let Some(converter) = &self.converter else { return Ok(vec![0; batch.num_rows()]) };
        let columns: Vec<ArrayRef> =
            expr.order_by_columns(batch)?.into_iter().map(|column| column.values).collect();
        let rows = converter.convert_columns(&columns)?;
        let mut out = Vec::with_capacity(batch.num_rows());
        for (i, row) in rows.iter().enumerate() {
            if self.last.as_ref().is_none_or(|last| last.row() != row) {
                self.start = at + i as u64;
                self.last = Some(row.owned());
            }
            out.push(self.start);
        }
        Ok(out)
    }
}

/// The arguments of an aggregate and its `FILTER`, evaluated over a batch.
fn arguments(
    expr: &Rc<dyn WindowExpr>,
    filter_expr: Option<&Rc<dyn PhysicalExpr>>,
    batch: &RecordBatch,
) -> Result<(Vec<ArrayRef>, Option<ArrayRef>)> {
    let args = expr.evaluate_args(batch)?;
    let mask = filter_expr
        .map(|filter| filter.evaluate(batch)?.into_array(batch.num_rows()))
        .transpose()?;
    Ok((args, mask))
}

/// `args` without the rows `mask` rules out.
fn filtered(args: &[ArrayRef], mask: Option<&ArrayRef>) -> Result<Vec<ArrayRef>> {
    let Some(mask) = mask else { return Ok(args.to_vec()) };
    let mask: &BooleanArray = as_boolean_array(mask)?;
    Ok(args.iter().map(|arg| filter(arg.as_ref(), mask)).collect::<std::result::Result<_, _>>()?)
}

/// The rows a sliding aggregate has not taken out yet: their arguments and their `FILTER` mask.
#[derive(Debug, Default)]
struct Held {
    args: Vec<ArrayRef>,
    mask: Option<ArrayRef>,
}

impl Held {
    fn rows(&self) -> usize {
        self.args.first().map_or(0, |arg| arg.len())
    }

    fn append(&mut self, args: Vec<ArrayRef>, mask: Option<ArrayRef>) -> Result<()> {
        if self.args.is_empty() {
            self.args = args;
            self.mask = mask;
            return Ok(());
        }
        self.args = self
            .args
            .iter()
            .zip(&args)
            .map(|(held, new)| concat(&[held.as_ref(), new.as_ref()]))
            .collect::<std::result::Result<_, _>>()?;
        if let (Some(held), Some(new)) = (&self.mask, &mask) {
            self.mask = Some(concat(&[held.as_ref(), new.as_ref()])?);
        }
        Ok(())
    }

    /// Takes out the first `rows` rows.
    fn take(&mut self, rows: usize) -> (Vec<ArrayRef>, Option<ArrayRef>) {
        let left = self.rows() - rows;
        let first = self.args.iter().map(|arg| arg.slice(0, rows)).collect();
        let mask = self.mask.as_ref().map(|mask| mask.slice(0, rows));
        self.args = self.args.iter().map(|arg| arg.slice(rows, left)).collect();
        self.mask = self.mask.as_ref().map(|mask| mask.slice(rows, left));
        (first, mask)
    }
}

/// The state of one expression over a spilled partition.
#[derive(Debug)]
struct Plan {
    expr: Rc<dyn WindowExpr>,
    kind: Kind,
    accumulator: Option<Box<dyn Accumulator>>,
    filter: Option<Rc<dyn PhysicalExpr>>,
    peers: Option<Peers>,
    /// Second pass: the rows not taken out of the accumulator, from the `retracted`-th.
    held: Held,
    retracted: u64,
    /// Second pass: the starts of the peer groups of the rows not answered yet.
    starts: VecDeque<u64>,
    /// The rows answered, and the value of the last start, which the rows of the same start share.
    answered: u64,
    last: Option<(u64, ScalarValue)>,
}

impl Plan {
    fn try_new(expr: &Rc<dyn WindowExpr>, schema: &SchemaRef) -> Result<Self> {
        let kind = kind_of(expr)
            .ok_or_else(|| SqlError::Internal("a window function that cannot spill".into()))?;
        let aggregate: Option<&dyn AggregateWindowExpr> =
            match expr.as_any().downcast_ref::<PlainAggregateWindowExpr>() {
                Some(plain) => Some(plain),
                None => expr
                    .as_any()
                    .downcast_ref::<SlidingAggregateWindowExpr>()
                    .map(|sliding| sliding as &dyn AggregateWindowExpr),
            };
        let (accumulator, filter) = match (kind, aggregate) {
            (Kind::Streamed, _) | (_, None) => (None, None),
            (_, Some(aggregate)) => {
                (Some(aggregate.get_accumulator()?), aggregate.filter_expr().cloned())
            }
        };
        let peers = match kind {
            Kind::PeersOn | Kind::PercentRank => Some(Peers::try_new(expr, schema)?),
            _ => None,
        };
        Ok(Self {
            expr: Rc::clone(expr),
            kind,
            accumulator,
            filter,
            peers,
            held: Held::default(),
            retracted: 0,
            starts: VecDeque::new(),
            answered: 0,
            last: None,
        })
    }

    fn accumulator(&mut self) -> Result<&mut Box<dyn Accumulator>> {
        self.accumulator
            .as_mut()
            .ok_or_else(|| SqlError::Internal("a window aggregate without its accumulator".into()))
    }

    /// First pass: the aggregates take every row of the partition.
    fn first(&mut self, batch: &RecordBatch) -> Result<()> {
        if matches!(self.kind, Kind::Streamed | Kind::Ntile(_) | Kind::PercentRank) {
            return Ok(());
        }
        let (args, mask) = arguments(&self.expr, self.filter.as_ref(), batch)?;
        let args = filtered(&args, mask.as_ref())?;
        self.accumulator()?.update_batch(&args)
    }

    /// Second pass: takes `batch`, whose first row is the `at`-th of the partition.
    fn second(&mut self, batch: &RecordBatch, at: u64) -> Result<()> {
        match self.kind {
            Kind::RowsBack(_) | Kind::RowsAhead(_) | Kind::PeersOn => {
                let (args, mask) = arguments(&self.expr, self.filter.as_ref(), batch)?;
                self.held.append(args, mask)?;
            }
            _ => {}
        }
        if let Some(peers) = &mut self.peers {
            self.starts.extend(peers.starts(&self.expr, batch, at)?);
        }
        Ok(())
    }

    /// Takes out of the accumulator the rows before the `to`-th.
    fn retract_to(&mut self, to: u64) -> Result<()> {
        if to <= self.retracted {
            return Ok(());
        }
        let rows = usize::try_from(to - self.retracted)
            .map_err(|_| SqlError::Internal("a window frame start out of range".into()))?;
        let (args, mask) = self.held.take(rows);
        let args = filtered(&args, mask.as_ref())?;
        self.accumulator()?.retract_batch(&args)?;
        self.retracted = to;
        Ok(())
    }

    /// The value of a frame starting at the `start`-th row, shared by the rows of the same start.
    fn value_from(&mut self, start: u64) -> Result<ScalarValue> {
        if let Some((last, value)) = &self.last
            && *last == start
        {
            return Ok(value.clone());
        }
        self.retract_to(start)?;
        let value = self.accumulator()?.evaluate()?;
        self.last = Some((start, value.clone()));
        Ok(value)
    }

    /// Second pass: the values of the rows it can answer, after `arrived` rows of the `rows` of the partition.
    fn answer(&mut self, arrived: u64, rows: u64) -> Result<Option<ArrayRef>> {
        let from = self.answered;
        let to = match self.kind {
            Kind::Streamed => return Ok(None),
            // A frame from `ahead` rows on needs those rows read, or the end of the partition.
            Kind::RowsAhead(ahead) => {
                if arrived >= rows {
                    arrived
                } else {
                    arrived.saturating_sub(ahead)
                }
            }
            _ => arrived,
        };
        if to <= from {
            return Ok(None);
        }
        let count = usize::try_from(to - from)
            .map_err(|_| SqlError::Internal("too many window rows in a stretch".into()))?;
        let values: ArrayRef = match self.kind {
            Kind::Whole => {
                let value = match &self.last {
                    Some((_, value)) => value.clone(),
                    None => {
                        let value = self.accumulator()?.evaluate()?;
                        self.last = Some((0, value.clone()));
                        value
                    }
                };
                value.to_array_of_size(count)?
            }
            Kind::RowsBack(back) => {
                let mut values = Vec::with_capacity(count);
                for row in from..to {
                    values.push(self.value_from(row.saturating_sub(back))?);
                }
                ScalarValue::iter_to_array(values)?
            }
            Kind::RowsAhead(ahead) => {
                let mut values = Vec::with_capacity(count);
                for row in from..to {
                    values.push(self.value_from(row.saturating_add(ahead).min(rows))?);
                }
                ScalarValue::iter_to_array(values)?
            }
            Kind::PeersOn => {
                let mut values = Vec::with_capacity(count);
                for row in from..to {
                    let start = self.next_start()?;
                    values.push(self.value_from(start)?);
                    // The rows of the group share the value computed at its start: each can leave once answered.
                    self.retract_to(row + 1)?;
                }
                ScalarValue::iter_to_array(values)?
            }
            Kind::Ntile(buckets) => Rc::new(UInt64Array::from_iter_values(
                (from..to).map(|row| ntile_of(row, rows, buckets)),
            )),
            Kind::PercentRank => {
                let mut values = Vec::with_capacity(count);
                for _ in from..to {
                    let start = self.next_start()?;
                    values.push(if rows > 1 { start as f64 / (rows - 1) as f64 } else { 0.0 });
                }
                Rc::new(Float64Array::from(values))
            }
            Kind::Streamed => unreachable!("answered by the stream"),
        };
        self.answered = to;
        Ok(Some(values))
    }

    fn next_start(&mut self) -> Result<u64> {
        self.starts
            .pop_front()
            .ok_or_else(|| SqlError::Internal("a window row without its peer group".into()))
    }
}

/// The bucket of the `row`-th of `rows` rows split into `buckets`, as the original's `ntile`: the first
/// `rows % buckets` buckets hold one row more.
fn ntile_of(row: u64, rows: u64, buckets: u64) -> u64 {
    let base = rows / buckets;
    let remainder = rows % buckets;
    let large = remainder * (base + 1);
    if row < large { row / (base + 1) + 1 } else { remainder + (row - large) / base + 1 }
}

/// Values waiting for the rows they belong to.
#[derive(Debug, Default)]
struct Queue {
    parts: VecDeque<ArrayRef>,
    len: usize,
}

impl Queue {
    fn push(&mut self, values: ArrayRef) {
        self.len += values.len();
        if !values.is_empty() {
            self.parts.push_back(values);
        }
    }

    /// The first `rows` values, taken out.
    fn take(&mut self, rows: usize) -> Result<ArrayRef> {
        let mut pieces = Vec::new();
        let mut left = rows;
        while left > 0 {
            let part = self
                .parts
                .pop_front()
                .ok_or_else(|| SqlError::Internal("window values missing".into()))?;
            if part.len() > left {
                pieces.push(part.slice(0, left));
                self.parts.push_front(part.slice(left, part.len() - left));
                left = 0;
            } else {
                left -= part.len();
                pieces.push(part);
            }
        }
        self.len -= rows;
        if pieces.len() == 1 {
            return Ok(pieces.remove(0));
        }
        let refs: Vec<&dyn Array> = pieces.iter().map(|piece| piece.as_ref()).collect();
        Ok(concat(&refs)?)
    }
}

/// A partition of a window operator spilled to the temporary store, in its first or second pass.
#[derive(Debug)]
pub(crate) struct SpilledPartition {
    plans: Vec<Plan>,
    /// The bounded expressions, evaluated by a stream in the second pass, and their places among all.
    streamed: Vec<Rc<dyn WindowExpr>>,
    streamed_at: Vec<usize>,
    stream: Option<PartitionStream>,
    input_schema: SchemaRef,
    schema: SchemaRef,
    /// The rows of the partition (first pass) and the rows read back (second pass).
    rows: u64,
    bytes: u64,
    arrived: u64,
    /// The rows read back whose values are not all known, and the values known.
    waiting: VecDeque<RecordBatch>,
    waiting_rows: usize,
    values: Vec<Queue>,
}

impl SpilledPartition {
    /// A partition of `exprs` over rows of `input_schema`, giving `schema`, with no rows yet.
    pub(crate) fn try_new(
        exprs: &[Rc<dyn WindowExpr>],
        input_schema: &SchemaRef,
        schema: &SchemaRef,
    ) -> Result<Self> {
        let plans = exprs
            .iter()
            .map(|expr| Plan::try_new(expr, input_schema))
            .collect::<Result<Vec<_>>>()?;
        let streamed_at: Vec<usize> = plans
            .iter()
            .enumerate()
            .filter(|(_, plan)| plan.kind == Kind::Streamed)
            .map(|(i, _)| i)
            .collect();
        let streamed: Vec<Rc<dyn WindowExpr>> =
            streamed_at.iter().map(|&i| Rc::clone(&exprs[i])).collect();
        Ok(Self {
            values: (0..plans.len()).map(|_| Queue::default()).collect(),
            plans,
            streamed,
            streamed_at,
            stream: None,
            input_schema: Rc::clone(input_schema),
            schema: Rc::clone(schema),
            rows: 0,
            bytes: 0,
            arrived: 0,
            waiting: VecDeque::new(),
            waiting_rows: 0,
        })
    }

    /// First pass: the rows of `batch` are the next of the partition.
    pub(crate) fn first(&mut self, batch: &RecordBatch) -> Result<()> {
        for plan in &mut self.plans {
            plan.first(batch)?;
        }
        self.rows += batch.num_rows() as u64;
        self.bytes += batch.get_array_memory_size() as u64;
        Ok(())
    }

    /// The units of the budget one row costs, on average over the first pass.
    pub(crate) fn units_per_row(&self) -> u64 {
        if self.rows == 0 {
            return 1;
        }
        let rows = usize::try_from(self.rows).unwrap_or(usize::MAX);
        let bytes = usize::try_from(self.bytes).unwrap_or(usize::MAX);
        crate::budget::Budget::cost(rows, bytes).div_ceil(self.rows).max(1)
    }

    /// Second pass: `batch` holds the next rows read back; gives the rows whose values are all known, with them.
    pub(crate) fn second(&mut self, batch: RecordBatch) -> Result<Option<RecordBatch>> {
        let at = self.arrived;
        self.arrived += batch.num_rows() as u64;
        if !self.streamed.is_empty() {
            let end = self.arrived >= self.rows;
            let stream = self.stream.get_or_insert_with(|| {
                PartitionStream::new(
                    self.streamed.len(),
                    &self.input_schema,
                    Rc::new(streamed_schema(&self.input_schema, &self.schema, &self.streamed_at)),
                )
            });
            if let Some(out) = stream.push(&self.streamed, &batch, end)? {
                let width = self.input_schema.fields().len();
                for (k, &i) in self.streamed_at.iter().enumerate() {
                    self.values[i].push(Rc::clone(out.column(width + k)));
                }
            }
        }
        for (plan, queue) in self.plans.iter_mut().zip(&mut self.values) {
            plan.second(&batch, at)?;
            if let Some(values) = plan.answer(self.arrived, self.rows)? {
                queue.push(values);
            }
        }
        self.waiting_rows += batch.num_rows();
        self.waiting.push_back(batch);
        self.ready()
    }

    /// The rows whose values every expression gave, with them.
    fn ready(&mut self) -> Result<Option<RecordBatch>> {
        let count = self.values.iter().map(|queue| queue.len).min().unwrap_or(self.waiting_rows);
        if count == 0 {
            return Ok(None);
        }
        let mut pieces = Vec::new();
        let mut left = count;
        while left > 0 {
            let batch = self
                .waiting
                .pop_front()
                .ok_or_else(|| SqlError::Internal("window rows missing".into()))?;
            if batch.num_rows() > left {
                pieces.push(batch.slice(0, left));
                self.waiting.push_front(batch.slice(left, batch.num_rows() - left));
                left = 0;
            } else {
                left -= batch.num_rows();
                pieces.push(batch);
            }
        }
        self.waiting_rows -= count;
        let rows = concat_batches(&self.input_schema, &pieces)?;
        let mut columns = rows.columns().to_vec();
        for queue in &mut self.values {
            columns.push(queue.take(count)?);
        }
        let options = RecordBatchOptions::new().with_row_count(Some(count));
        Ok(Some(RecordBatch::try_new_with_options(Rc::clone(&self.schema), columns, &options)?))
    }

    /// Whether the second pass read every row of the partition.
    pub(crate) fn is_read(&self) -> bool {
        self.arrived >= self.rows
    }

    /// The rows still waiting once every row was read back: none, if the passes agree.
    pub(crate) fn finish(&mut self) -> Result<Option<RecordBatch>> {
        let out = self.ready()?;
        if self.waiting_rows > 0 {
            return Err(SqlError::Internal(
                "rows of a spilled window partition without values".into(),
            ));
        }
        Ok(out)
    }
}

/// The schema of the stream of the second pass: the input's columns and those of the streamed expressions.
fn streamed_schema(
    input: &SchemaRef,
    schema: &SchemaRef,
    streamed_at: &[usize],
) -> teseladb_columns::datatypes::Schema {
    let width = input.fields().len();
    let mut fields: Vec<_> = input.fields().iter().cloned().collect();
    fields.extend(streamed_at.iter().map(|&i| Rc::clone(&schema.fields()[width + i])));
    teseladb_columns::datatypes::Schema::new(fields)
}

#[cfg(test)]
mod tests {
    use super::ntile_of;

    #[test]
    fn ntile_gives_the_first_buckets_one_row_more() {
        let buckets: Vec<u64> = (0..10).map(|row| ntile_of(row, 10, 4)).collect();
        assert_eq!(buckets, vec![1, 1, 1, 2, 2, 2, 3, 3, 4, 4]);
        let more: Vec<u64> = (0..3).map(|row| ntile_of(row, 3, 5)).collect();
        assert_eq!(more, vec![1, 2, 3]);
    }
}
