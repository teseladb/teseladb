//! The evaluation of a window partition larger than the memory of the operator whose frames reach the end of the
//! partition, in two passes over its rows written to the temporary store (025 FR-027, FR-035, FR-051).
//!
//! The first pass sees the rows as they come and writes them: it counts them, feeds the aggregates whose frames end
//! at the end of the partition, keeps the last value of `last_value` and notes where the large peer groups end. The
//! second pass reads the rows back in their order and gives each its values:
//!
//! - an aggregate over the whole partition has one value, the first pass's;
//! - an aggregate from a start to the end of the partition is the whole partition less the rows before its start:
//!   the second pass takes those rows out of the first pass's accumulator (`retract_batch`) as the start moves, and
//!   computes the value of each start once;
//! - `first_value` and `nth_value` take the value of the row at the start (or `n − 1` rows after it), held from the
//!   start on; `last_value` is the last row of the partition, or NULL when the frame is empty; with `IGNORE NULLS`,
//!   counted from the end of the frame or with `n` = 0 they go through a `Picker` (`pick`);
//! - `ntile` and `percent_rank` need only the number of rows of the partition and the peers of each row; `cume_dist`
//!   needs the end of each peer group: the next group's first row read back, the end of the partition, or, for a
//!   group of more than [`LARGE_PEER_GROUP_ROWS`] rows, the end the first pass noted;
//! - the frame starts: a number of rows before or after the current one (`ROWS`), the first row of its peers, of the
//!   peer group `n` groups before or after its own (`GROUPS`), or the first row whose order value is within an offset
//!   before or after its own (`RANGE`), found by a pointer that only moves forward as the original's search does;
//! - the functions of bounded frames go through the stream of the bounded window operator (`stream`).
//!
//! So no partition is held whole: the second pass holds the rows a frame start has not passed yet, the rows up to the
//! row a frame start ahead of the current one needs (at most `n` peer groups of up to [`LARGE_PEER_GROUP_ROWS`] rows,
//! or the rows within a `RANGE` offset, as the bounded stream holds them, or up to `n` values after a run of NULLs
//! shorter than `pick::LARGE_NULL_RUN_ROWS` with `IGNORE NULLS`) and the rows of a stretch. Every window function of
//! the node spills this way; a partition is held in memory (146 past the limit) only for a function that could not.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, BooleanArray, UInt64Array};
use teseladb_columns::compute::{SortOptions, concat, concat_batches, filter};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_sqlplan::common::cast::as_boolean_array;
use teseladb_sqlplan::common::utils::compare_rows;
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::Accumulator;

use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::window::{
    AggregateWindowExpr, PlainAggregateWindowExpr, SlidingAggregateWindowExpr, WindowExpr,
};
use crate::window::frame::{Kind, LARGE_PEER_GROUP_ROWS, Peers, Pick, Start, Tail, kind_of};
use crate::window::pick::Picker;
use crate::window::stream::PartitionStream;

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
    /// The value of an aggregate over an empty frame (a start past the last row).
    empty: ScalarValue,
    /// The order of the expression's first sort key (`RANGE` offsets).
    options: SortOptions,
    /// The NULL of the expression's type (`first_value`, `last_value`, `nth_value` over an empty frame).
    null: ScalarValue,
    /// First pass: the peers of the rows, the rows seen, the start of the open peer group, and the peer groups of
    /// at least `LARGE_PEER_GROUP_ROWS` rows (start, end), in their order.
    first_peers: Option<Peers>,
    first_rows: u64,
    first_group: u64,
    large: VecDeque<(u64, u64)>,
    /// First pass: the value of the last row of the partition (`last_value`).
    last_row: Option<ScalarValue>,
    /// Second pass: the peers of the rows read back.
    peers: Option<Peers>,
    /// Second pass: the rows not taken out of the accumulator, from the `retracted`-th.
    held: Held,
    retracted: u64,
    /// Second pass: the starts of the peer groups of the rows not answered yet.
    starts: VecDeque<u64>,
    /// Second pass: the starts of the peer groups known from the current row's on (read back, or noted by the first
    /// pass as the end of a large group).
    known: VecDeque<u64>,
    /// Second pass: the starts of the current row's peer group and of the groups before it a `GROUPS n PRECEDING`
    /// start can reach.
    behind: VecDeque<u64>,
    /// Second pass: the order values a `RANGE` start is searched in, and where the search stands.
    order: Option<Tail>,
    lo: u64,
    /// Second pass: the values a `first_value` or `nth_value` gives, from the current frame start on.
    picked: Option<Tail>,
    /// Both passes: what a pick with `IGNORE NULLS`, from the end of the frame or with `n` = 0 keeps (`pick`).
    picker: Option<Picker>,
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
        let (accumulator, filter, empty) = match (&kind, aggregate) {
            (Kind::Whole | Kind::Sliding(_), Some(aggregate)) => {
                // The value of an empty frame, given without reading the partition to its end.
                let empty = aggregate.get_accumulator()?.evaluate()?;
                (Some(aggregate.get_accumulator()?), aggregate.filter_expr().cloned(), empty)
            }
            _ => (None, None, ScalarValue::Null),
        };
        let peers = if kind.needs_peers() { Some(Peers::try_new(expr, schema)?) } else { None };
        let first_peers =
            if kind.waits_for_group_ends() { Some(Peers::try_new(expr, schema)?) } else { None };
        let order = match kind.start() {
            Some(Start::RangeBack(_) | Start::RangeAhead(_)) => Some(Tail::default()),
            _ => None,
        };
        let (picked, null) = match &kind {
            Kind::Pick(_, pick) => (
                matches!(pick, Pick::At(_)).then(Tail::default),
                ScalarValue::try_from(expr.field()?.data_type())?,
            ),
            _ => (None, ScalarValue::Null),
        };
        let picker = match &kind {
            Kind::Pick(_, pick) => Picker::new(*pick, null.clone()),
            _ => None,
        };
        let options = expr.order_by().first().map(|sort| sort.options).unwrap_or_default();
        Ok(Self {
            expr: Rc::clone(expr),
            kind,
            accumulator,
            filter,
            empty,
            options,
            null,
            first_peers,
            first_rows: 0,
            first_group: 0,
            large: VecDeque::new(),
            last_row: None,
            peers,
            held: Held::default(),
            retracted: 0,
            starts: VecDeque::new(),
            known: VecDeque::new(),
            behind: VecDeque::new(),
            order,
            lo: 0,
            picked,
            picker,
            answered: 0,
            last: None,
        })
    }

    /// The value argument of the expression over `batch`.
    fn value_arg(&self, batch: &RecordBatch) -> Result<ArrayRef> {
        self.expr
            .evaluate_args(batch)?
            .into_iter()
            .next()
            .ok_or_else(|| SqlError::Internal("a window function without its value".into()))
    }

    fn accumulator(&mut self) -> Result<&mut Box<dyn Accumulator>> {
        self.accumulator
            .as_mut()
            .ok_or_else(|| SqlError::Internal("a window aggregate without its accumulator".into()))
    }

    /// First pass: the aggregates take every row of the partition, `last_value` its last row, and the ends of the
    /// large peer groups are noted.
    fn first(&mut self, batch: &RecordBatch) -> Result<()> {
        match self.kind {
            Kind::Whole | Kind::Sliding(_) => {
                let (args, mask) = arguments(&self.expr, self.filter.as_ref(), batch)?;
                let args = filtered(&args, mask.as_ref())?;
                self.accumulator()?.update_batch(&args)?;
            }
            Kind::Pick(_, Pick::Last) => {
                let args = self.expr.evaluate_args(batch)?;
                if let Some(arg) = args.first()
                    && !arg.is_empty()
                {
                    self.last_row = Some(ScalarValue::try_from_array(arg.as_ref(), arg.len() - 1)?);
                }
            }
            _ => {}
        }
        if self.picker.is_some() {
            let arg = self.value_arg(batch)?;
            if let Some(picker) = &mut self.picker {
                picker.first(&arg)?;
            }
        }
        let starts = match &mut self.first_peers {
            Some(peers) => Some(peers.starts(&self.expr, batch, self.first_rows)?),
            None => None,
        };
        for start in starts.into_iter().flatten() {
            if start != self.first_group {
                if start - self.first_group >= LARGE_PEER_GROUP_ROWS {
                    self.large.push_back((self.first_group, start));
                }
                self.first_group = start;
            }
        }
        self.first_rows += batch.num_rows() as u64;
        Ok(())
    }

    /// Second pass: takes `batch`, whose first row is the `at`-th of the partition.
    fn second(&mut self, batch: &RecordBatch, at: u64) -> Result<()> {
        if matches!(self.kind, Kind::Sliding(_)) {
            let (args, mask) = arguments(&self.expr, self.filter.as_ref(), batch)?;
            self.held.append(args, mask)?;
        }
        if let Some(order) = &mut self.order {
            let column = self
                .expr
                .order_by_columns(batch)?
                .into_iter()
                .next()
                .ok_or_else(|| SqlError::Internal("a RANGE frame without its order".into()))?;
            order.push(column.values);
        }
        if self.picked.is_some() || self.picker.is_some() {
            let arg = self.value_arg(batch)?;
            if let Some(picker) = &mut self.picker {
                picker.second(&arg, at)?;
            }
            if let Some(picked) = &mut self.picked {
                picked.push(arg);
            }
        }
        let starts = match &mut self.peers {
            Some(peers) => Some(peers.starts(&self.expr, batch, at)?),
            None => None,
        };
        if let Some(starts) = starts {
            for &start in &starts {
                if self.known.back().is_none_or(|&known| known < start) {
                    self.known.push_back(start);
                    self.chain_large_ends(start);
                }
            }
            self.starts.extend(starts);
        }
        Ok(())
    }

    /// A peer group starting at `start` was read: if the first pass noted it large, its end (and the ends of the
    /// large groups right after it) are known starts; if it is the last group of the partition, the end of the
    /// partition is, so a last group of any size is not read to its end first.
    fn chain_large_ends(&mut self, start: u64) {
        let mut start = start;
        loop {
            if self.first_peers.is_some() && start == self.first_group {
                // After the first pass `first_group` is the start of the last group and `first_rows` the rows.
                self.known.push_back(self.first_rows);
                return;
            }
            while self.large.front().is_some_and(|&(large, _)| large < start) {
                self.large.pop_front();
            }
            match self.large.front() {
                Some(&(large, end)) if large == start => {
                    self.large.pop_front();
                    self.known.push_back(end);
                    start = end;
                }
                _ => return,
            }
        }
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

    /// The start of the frame of the `row`-th row, whose peer group starts at `group`; `None` while it depends on
    /// rows not read back yet.
    fn frame_start(
        &mut self,
        start: &Start,
        row: u64,
        group: Option<u64>,
        arrived: u64,
        rows: u64,
    ) -> Result<Option<u64>> {
        let group = || group.ok_or_else(|| SqlError::Internal("a window row without peers".into()));
        Ok(match start {
            Start::First => Some(0),
            Start::Back(back) => Some(row.saturating_sub(*back)),
            Start::Ahead(ahead) => Some(row.saturating_add(*ahead).min(rows)),
            Start::Peers => Some(group()?),
            Start::GroupsBack(back) => {
                let group = group()?;
                if self.behind.back() != Some(&group) {
                    self.behind.push_back(group);
                    let keep = usize::try_from(*back).unwrap_or(usize::MAX).saturating_add(1);
                    while self.behind.len() > keep {
                        self.behind.pop_front();
                    }
                }
                self.behind.front().copied()
            }
            Start::GroupsAhead(ahead) => {
                // `known` starts with the current row's group; it ends with `rows` once the last group is read.
                match self.known.get(usize::try_from(*ahead).unwrap_or(usize::MAX)) {
                    Some(&start) => Some(start),
                    None if arrived >= rows || self.known.back() == Some(&rows) => Some(rows),
                    None => None,
                }
            }
            Start::RangeBack(offset) => self.range_start(offset, true, row, arrived, rows)?,
            Start::RangeAhead(offset) => self.range_start(offset, false, row, arrived, rows)?,
        })
    }

    /// The first row whose order value is not before the `row`-th's moved by `offset` (back when `preceding`), as the
    /// original's search: the pointer only moves forward. `None` while the rows read back are all before it.
    fn range_start(
        &mut self,
        offset: &ScalarValue,
        preceding: bool,
        row: u64,
        arrived: u64,
        rows: u64,
    ) -> Result<Option<u64>> {
        let options = self.options;
        let order = self
            .order
            .as_ref()
            .ok_or_else(|| SqlError::Internal("a RANGE frame without its order".into()))?;
        let value = order.value(row)?;
        let target = if value.is_null() {
            Some(value)
        } else if preceding == options.descending {
            value.add_checked(offset).ok()
        } else if value.is_unsigned() && value < *offset {
            Some(value.sub(&value)?)
        } else {
            value.sub_checked(offset).ok()
        };
        // Past the range of the type the bound is beyond the edge of the partition.
        let Some(target) = target else {
            return Ok(Some(if preceding { self.lo } else { rows }));
        };
        let target = [target];
        while self.lo < arrived
            && compare_rows(&[order.value(self.lo)?], &target, &[options])?.is_lt()
        {
            self.lo += 1;
        }
        Ok((self.lo < arrived || arrived >= rows).then_some(self.lo))
    }

    /// Where the current row's peer group (the first of `known`) ends; `None` while it is not known.
    fn group_end(&self, arrived: u64, rows: u64) -> Option<u64> {
        // `known` starts with the current row's group.
        match self.known.get(1) {
            Some(&end) => Some(end),
            None if arrived >= rows => Some(rows),
            None => None,
        }
    }

    /// The value of the `row`-th row, the next not answered; `None` while it depends on rows not read back yet.
    fn value_of(&mut self, row: u64, arrived: u64, rows: u64) -> Result<Option<ScalarValue>> {
        let group =
            match &self.peers {
                Some(_) => Some(*self.starts.front().ok_or_else(|| {
                    SqlError::Internal("a window row without its peer group".into())
                })?),
                None => None,
            };
        if let Some(group) = group {
            while self.known.front().is_some_and(|&known| known < group) {
                self.known.pop_front();
            }
        }
        let kind = self.kind.clone();
        let start = match kind.start() {
            Some(start) => self.frame_start(start, row, group, arrived, rows)?,
            None => None,
        };
        let value = match &kind {
            Kind::PercentRank => {
                let group = group.unwrap_or(0);
                Some(ScalarValue::Float64(Some(if rows > 1 {
                    group as f64 / (rows - 1) as f64
                } else {
                    0.0
                })))
            }
            Kind::CumeDist => self
                .group_end(arrived, rows)
                .map(|end| ScalarValue::Float64(Some(end as f64 / rows as f64))),
            Kind::Sliding(how) => match start {
                Some(start) if start >= rows => Some(self.empty.clone()),
                Some(start) if start <= arrived => {
                    let value = self.value_from(start)?;
                    if *how == Start::Peers {
                        // The rows of the group share the value computed at its start: each can leave once answered.
                        self.retract_to(row + 1)?;
                    }
                    Some(value)
                }
                _ => None,
            },
            Kind::Pick(_, pick) => match start {
                None => None,
                Some(start) if start >= rows => Some(self.null.clone()),
                Some(start) => match pick {
                    Pick::FromEnd(_) | Pick::ValidAt(_) | Pick::ValidFromEnd(_) | Pick::Never => {
                        let picker = self.picker.as_mut().ok_or_else(|| {
                            SqlError::Internal("a window function without its picker".into())
                        })?;
                        picker.value(start, arrived, rows)?
                    }
                    Pick::Last => Some(self.last_row.clone().unwrap_or_else(|| self.null.clone())),
                    Pick::At(after) => {
                        let at = start.saturating_add(*after);
                        if at >= rows {
                            Some(self.null.clone())
                        } else if at >= arrived {
                            None
                        } else {
                            let picked = self.picked.as_ref().ok_or_else(|| {
                                SqlError::Internal("a window function without its values".into())
                            })?;
                            Some(picked.value(at)?)
                        }
                    }
                },
            },
            Kind::Streamed | Kind::Whole | Kind::Ntile(_) => {
                return Err(SqlError::Internal("a window value answered row by row".into()));
            }
        };
        if value.is_some() {
            if group.is_some() {
                self.starts.pop_front();
            }
            if let Some(order) = &mut self.order {
                order.drop_to(self.lo.min(row + 1));
            }
            if let (Some(picked), Some(start)) = (&mut self.picked, start) {
                picked.drop_to(start);
            }
        }
        Ok(value)
    }

    /// Second pass: the values of the rows it can answer, after `arrived` rows of the `rows` of the partition.
    fn answer(&mut self, arrived: u64, rows: u64) -> Result<Option<ArrayRef>> {
        let from = self.answered;
        match self.kind {
            Kind::Streamed => Ok(None),
            Kind::Whole | Kind::Ntile(_) => {
                if arrived <= from {
                    return Ok(None);
                }
                let count = usize::try_from(arrived - from)
                    .map_err(|_| SqlError::Internal("too many window rows in a stretch".into()))?;
                let values: ArrayRef = if let Kind::Ntile(buckets) = self.kind {
                    Rc::new(UInt64Array::from_iter_values(
                        (from..arrived).map(|row| ntile_of(row, rows, buckets)),
                    ))
                } else {
                    let value = match &self.last {
                        Some((_, value)) => value.clone(),
                        None => {
                            let value = self.accumulator()?.evaluate()?;
                            self.last = Some((0, value.clone()));
                            value
                        }
                    };
                    value.to_array_of_size(count)?
                };
                self.answered = arrived;
                Ok(Some(values))
            }
            _ => {
                let mut values = Vec::new();
                while self.answered < arrived {
                    let Some(value) = self.value_of(self.answered, arrived, rows)? else { break };
                    values.push(value);
                    self.answered += 1;
                }
                if values.is_empty() {
                    return Ok(None);
                }
                Ok(Some(ScalarValue::iter_to_array(values)?))
            }
        }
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
        // The bytes of its rows as the budget weighs them: a slice is not weighed by the buffers of its batch.
        self.bytes += crate::cut::rows_bytes(batch, 0, batch.num_rows()) as u64;
        Ok(())
    }

    /// The bytes its pickers keep outside the buffers of the columns (`Picker::scalar_bytes`), which the operator
    /// charges to the statement.
    pub(crate) fn picked_bytes(&self) -> usize {
        self.plans.iter().filter_map(|plan| plan.picker.as_ref()).map(Picker::scalar_bytes).sum()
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
    use std::rc::Rc;

    use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_columns::record_batch::RecordBatch;

    use super::{SpilledPartition, ntile_of};

    #[test]
    fn the_rows_of_a_first_pass_cost_the_same_whole_or_in_slices() {
        let schema = Rc::new(Schema::new(vec![
            Field::new("n", DataType::Int64, false),
            Field::new("s", DataType::Utf8, false),
        ]));
        let n: ArrayRef = Rc::new(Int64Array::from_iter_values(0..1_000));
        let s: ArrayRef =
            Rc::new(StringArray::from_iter_values((0..1_000).map(|v| format!("value {v}"))));
        let batch = RecordBatch::try_new(Rc::clone(&schema), vec![n, s]).expect("a batch");

        let mut whole = SpilledPartition::try_new(&[], &schema, &schema).expect("a partition");
        whole.first(&batch).expect("first pass");
        let mut sliced = SpilledPartition::try_new(&[], &schema, &schema).expect("a partition");
        for from in (0..1_000).step_by(10) {
            sliced.first(&batch.slice(from, 10)).expect("first pass");
        }

        assert_eq!(whole.bytes, crate::cut::rows_bytes(&batch, 0, 1_000) as u64);
        assert_eq!(sliced.bytes, whole.bytes);
        assert_eq!(sliced.units_per_row(), whole.units_per_row());
    }

    #[test]
    fn ntile_gives_the_first_buckets_one_row_more() {
        let buckets: Vec<u64> = (0..10).map(|row| ntile_of(row, 10, 4)).collect();
        assert_eq!(buckets, vec![1, 1, 1, 2, 2, 2, 3, 3, 4, 4]);
        let more: Vec<u64> = (0..3).map(|row| ntile_of(row, 3, 5)).collect();
        assert_eq!(more, vec![1, 2, 3]);
    }
}
