//! How a window expression whose frame reaches the end of its partition is evaluated when the partition is spilled
//! (`spilled`): the kind of each expression, where its frames start, the peer groups of the rows and the values held
//! from a row of the partition on (025 FR-027, FR-051).

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_columns::row::{OwnedRow, RowConverter, SortField};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{WindowFrameBound, WindowFrameUnits};

use crate::physical_expr::PhysicalExpr;
use crate::physical_expr::window::{
    PlainAggregateWindowExpr, SlidingAggregateWindowExpr, StandardWindowExpr, WindowExpr,
};
use crate::window::expr::WindowUDFExpr;

/// The rows from which the first pass notes the end of a peer group, so the second pass need not read the group to
/// its end before it gives the values that depend on that end (`cume_dist`, `GROUPS n FOLLOWING`). A smaller group is
/// read to its end, which holds at most this many rows (times `n` for `GROUPS n FOLLOWING`); the first pass keeps two
/// numbers for each larger group, at most one per this many rows.
pub(super) const LARGE_PEER_GROUP_ROWS: u64 = 1024;

/// Where the frame of a row that reaches the end of the partition starts.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Start {
    /// The first row of the partition.
    First,
    /// A number of rows before the current one (`0`: the current row).
    Back(u64),
    /// A number of rows after the current one.
    Ahead(u64),
    /// The first of the current row's peers.
    Peers,
    /// The first row of the peer group a number of groups before the current row's.
    GroupsBack(u64),
    /// The first row of the peer group a number of groups after the current row's.
    GroupsAhead(u64),
    /// The first row whose order value is at most the offset before the current row's (`RANGE offset PRECEDING`).
    RangeBack(ScalarValue),
    /// The first row whose order value is at least the offset after the current row's (`RANGE offset FOLLOWING`).
    RangeAhead(ScalarValue),
}

/// The row of its frame whose value a `first_value`, `last_value` or `nth_value` gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pick {
    /// The row this many rows after the start of the frame (`0` for `first_value`).
    At(u64),
    /// The last row of the partition, which is the last of the frame.
    Last,
    /// The row this many rows from the end of the partition, `1` the last (`nth_value` with a negative `n`, or
    /// reversed): the frame's, when it is not before the frame's start.
    FromEnd(u64),
    /// With `IGNORE NULLS`, the value that is this many values after the first one that is not NULL from the start
    /// of the frame (`0` for `first_value`).
    ValidAt(u64),
    /// With `IGNORE NULLS`, the value that is this many values from the last one that is not NULL in the partition,
    /// `1` the last (`last_value`, `nth_value` from the end): the frame's, when it is not before the frame's start.
    ValidFromEnd(u64),
    /// No row: `nth_value` with `n` = 0 gives NULL.
    Never,
}

impl Pick {
    /// Whether the plan of the partition holds the values from the frame start on (`spilled`), and not a `Picker` of
    /// its own (`pick`).
    pub(super) fn is_plain(self) -> bool {
        matches!(self, Pick::At(_) | Pick::Last)
    }
}

/// How an expression gets its values when its partition is spilled.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Kind {
    /// A bounded frame: the stream of the second pass.
    Streamed,
    /// An aggregate over the whole partition.
    Whole,
    /// An aggregate from a start to the end of the partition.
    Sliding(Start),
    /// `first_value`, `last_value` or `nth_value` over a frame from a start to the end of the partition.
    Pick(Start, Pick),
    /// `cume_dist`.
    CumeDist,
    /// `ntile` with its number of buckets.
    Ntile(u64),
    /// `percent_rank`.
    PercentRank,
}

impl Kind {
    /// Where the frames start, for the kinds whose frames start somewhere.
    pub(super) fn start(&self) -> Option<&Start> {
        match self {
            Kind::Sliding(start) | Kind::Pick(start, _) => Some(start),
            _ => None,
        }
    }

    /// Whether the second pass needs the start of each row's peer group.
    pub(super) fn needs_peers(&self) -> bool {
        matches!(self, Kind::CumeDist | Kind::PercentRank)
            || matches!(
                self.start(),
                Some(Start::Peers | Start::GroupsBack(_) | Start::GroupsAhead(_))
            )
    }

    /// Whether the second pass waits for the end of a peer group, which the first pass notes for large groups.
    pub(super) fn waits_for_group_ends(&self) -> bool {
        matches!(self, Kind::CumeDist) || matches!(self.start(), Some(Start::GroupsAhead(_)))
    }
}

/// Where the frame of `expr` starts; `None` when its start is not one of those the second pass follows.
///
/// Its frame ends at the end of the partition: `kind_of` asks only for an aggregate or a pick that does not use
/// bounded memory, and those use it exactly when their frame ends `UNBOUNDED FOLLOWING`. It never starts
/// `UNBOUNDED FOLLOWING`: the SQL planner refuses that start, and the reverse of a frame it takes is another.
fn start_of(expr: &Rc<dyn WindowExpr>) -> Option<Start> {
    let frame = expr.get_window_frame();
    let single_order = expr.order_by().len() == 1;
    match (&frame.units, &frame.start_bound) {
        (_, WindowFrameBound::Preceding(rows)) if rows.is_null() => Some(Start::First),
        (WindowFrameUnits::Rows, WindowFrameBound::Preceding(rows)) => {
            rows_of(rows).map(Start::Back)
        }
        (WindowFrameUnits::Rows, WindowFrameBound::CurrentRow) => Some(Start::Back(0)),
        (WindowFrameUnits::Rows, WindowFrameBound::Following(rows)) => {
            rows_of(rows).map(Start::Ahead)
        }
        (WindowFrameUnits::Range | WindowFrameUnits::Groups, WindowFrameBound::CurrentRow) => {
            Some(Start::Peers)
        }
        (WindowFrameUnits::Groups, WindowFrameBound::Preceding(groups)) => {
            rows_of(groups).map(Start::GroupsBack)
        }
        (WindowFrameUnits::Groups, WindowFrameBound::Following(groups)) => {
            rows_of(groups).map(Start::GroupsAhead)
        }
        (WindowFrameUnits::Range, WindowFrameBound::Preceding(offset)) if single_order => {
            Some(Start::RangeBack(offset.clone()))
        }
        (WindowFrameUnits::Range, WindowFrameBound::Following(offset)) if single_order => {
            Some(Start::RangeAhead(offset.clone()))
        }
        (WindowFrameUnits::Range, _) => None,
    }
}

/// The value of a constant argument.
fn literal(expr: &Rc<dyn PhysicalExpr>) -> Option<ScalarValue> {
    let batch = RecordBatch::try_new_with_options(
        Rc::new(teseladb_columns::datatypes::Schema::empty()),
        vec![],
        &RecordBatchOptions::new().with_row_count(Some(1)),
    )
    .ok()?;
    match expr.evaluate(&batch).ok()? {
        teseladb_sqlplan::expr::ColumnarValue::Scalar(value) => Some(value),
        teseladb_sqlplan::expr::ColumnarValue::Array(_) => None,
    }
}

/// The kind of `expr` when its partition is spilled; `None` when it must keep its partition in memory.
pub(super) fn kind_of(expr: &Rc<dyn WindowExpr>) -> Option<Kind> {
    if expr.uses_bounded_memory() {
        return Some(Kind::Streamed);
    }
    let any = expr.as_any();
    if any.downcast_ref::<PlainAggregateWindowExpr>().is_some() {
        // A plain aggregate starts at the first row: ending at the last, its frame is the whole partition.
        return Some(Kind::Whole);
    }
    if any.downcast_ref::<SlidingAggregateWindowExpr>().is_some() {
        return start_of(expr).map(Kind::Sliding);
    }
    let standard = any.downcast_ref::<StandardWindowExpr>()?;
    let function = standard.get_standard_func_expr();
    let udf = function.as_any().downcast_ref::<WindowUDFExpr>()?;
    match udf.fun().name() {
        "percent_rank" => Some(Kind::PercentRank),
        "cume_dist" => Some(Kind::CumeDist),
        "ntile" => rows_of(&literal(udf.args().first()?)?).filter(|&n| n > 0).map(Kind::Ntile),
        "first_value" | "last_value" | "nth_value" => {
            let pick = pick_of(udf)?;
            start_of(expr).map(|start| Kind::Pick(start, pick))
        }
        _ => None,
    }
}

/// The row of its frame that `first_value`, `last_value` or `nth_value` gives, with or without `IGNORE NULLS`, as the
/// original's evaluator: a reversed `nth_value` counts from the end of the frame, as a negative `n` does, and `n` = 0
/// gives NULL.
fn pick_of(udf: &WindowUDFExpr) -> Option<Pick> {
    let ignore = udf.ignore_nulls();
    Some(match udf.fun().name() {
        "first_value" if ignore => Pick::ValidAt(0),
        "first_value" => Pick::At(0),
        "last_value" if ignore => Pick::ValidFromEnd(1),
        "last_value" => Pick::Last,
        _ => {
            let n = signed_of(&literal(udf.args().get(1)?)?)?;
            let n = if udf.is_reversed() { n.checked_neg()? } else { n };
            match n.cmp(&0) {
                std::cmp::Ordering::Greater => {
                    let at = n.unsigned_abs() - 1;
                    if ignore { Pick::ValidAt(at) } else { Pick::At(at) }
                }
                std::cmp::Ordering::Less => {
                    let back = n.unsigned_abs();
                    if ignore { Pick::ValidFromEnd(back) } else { Pick::FromEnd(back) }
                }
                std::cmp::Ordering::Equal => Pick::Never,
            }
        }
    })
}

/// A signed integer written as a constant (`nth_value`'s `n`).
fn signed_of(value: &ScalarValue) -> Option<i64> {
    match value {
        ScalarValue::Int64(Some(n)) => Some(*n),
        ScalarValue::Int32(Some(n)) => Some(i64::from(*n)),
        ScalarValue::Int16(Some(n)) => Some(i64::from(*n)),
        ScalarValue::Int8(Some(n)) => Some(i64::from(*n)),
        ScalarValue::UInt64(Some(n)) => i64::try_from(*n).ok(),
        ScalarValue::UInt32(Some(n)) => Some(i64::from(*n)),
        ScalarValue::UInt16(Some(n)) => Some(i64::from(*n)),
        ScalarValue::UInt8(Some(n)) => Some(i64::from(*n)),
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

/// A row number of the partition as an index.
pub(super) fn index(n: u64) -> Result<usize> {
    usize::try_from(n).map_err(|_| SqlError::Internal("a window row out of range".into()))
}

/// The start of the peer group of each row, by the order of one expression.
#[derive(Debug)]
pub(super) struct Peers {
    converter: Option<RowConverter>,
    last: Option<OwnedRow>,
    start: u64,
}

impl Peers {
    /// The peers by the order of `expr`, over rows of `schema`.
    pub(super) fn try_new(expr: &Rc<dyn WindowExpr>, schema: &SchemaRef) -> Result<Self> {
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
    pub(super) fn starts(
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

/// The values of one column from a row of the partition on, in the pieces they came in: the order values a `RANGE`
/// start is searched in, or the values a `first_value` or `nth_value` gives.
#[derive(Debug, Default)]
pub(super) struct Tail {
    pieces: VecDeque<ArrayRef>,
    /// The row of the partition of the first value held.
    base: u64,
    /// The rows before this one are not needed any more, also those not arrived yet.
    floor: u64,
}

impl Tail {
    /// The values of the next rows of the partition: a batch of a pass, which has rows, or the values of a batch that
    /// are not NULL, when there are some.
    pub(super) fn push(&mut self, values: ArrayRef) {
        self.pieces.push_back(values);
        self.trim();
    }

    /// Lets go of the values of the rows before the `to`-th.
    pub(super) fn drop_to(&mut self, to: u64) {
        self.floor = self.floor.max(to);
        self.trim();
    }

    fn trim(&mut self) {
        while self.base < self.floor {
            let Some(front) = self.pieces.front() else { return };
            let len = front.len() as u64;
            let cut = self.floor - self.base;
            if cut >= len {
                self.pieces.pop_front();
                self.base += len;
            } else {
                // `cut < len`, a length of an array: it fits in usize.
                let cut_at = cut as usize;
                let rest = front.slice(cut_at, front.len() - cut_at);
                self.pieces[0] = rest;
                self.base += cut;
            }
        }
    }

    /// The value of the `at`-th row of the partition.
    pub(super) fn value(&self, at: u64) -> Result<ScalarValue> {
        let mut offset = at
            .checked_sub(self.base)
            .ok_or_else(|| SqlError::Internal("a window value let go too early".into()))?;
        for piece in &self.pieces {
            let len = piece.len() as u64;
            if offset < len {
                return ScalarValue::try_from_array(piece.as_ref(), index(offset)?);
            }
            offset -= len;
        }
        Err(SqlError::Internal("a window value not read yet".into()))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{ArrayRef, Int64Array};
    use teseladb_sqlplan::common::ScalarValue;

    use super::Tail;

    fn piece(values: std::ops::Range<i64>) -> ArrayRef {
        Rc::new(Int64Array::from_iter_values(values))
    }

    #[test]
    fn a_tail_gives_the_value_of_a_row_of_the_partition_across_its_pieces() {
        let mut tail = Tail::default();
        tail.push(piece(0..3));
        tail.push(piece(3..10));
        assert_eq!(tail.value(0).expect("held"), ScalarValue::Int64(Some(0)));
        assert_eq!(tail.value(7).expect("held"), ScalarValue::Int64(Some(7)));
        assert!(tail.value(10).is_err(), "not read yet");
    }

    #[test]
    fn a_tail_lets_go_of_the_rows_before_a_start_even_before_they_arrive() {
        let mut tail = Tail::default();
        tail.push(piece(0..4));
        tail.drop_to(2);
        assert!(tail.value(1).is_err(), "let go");
        assert_eq!(tail.value(2).expect("held"), ScalarValue::Int64(Some(2)));
        // A start past the rows read: the rows up to it are let go as they come.
        tail.drop_to(6);
        tail.push(piece(4..8));
        assert!(tail.value(5).is_err(), "let go on arrival");
        assert_eq!(tail.value(6).expect("held"), ScalarValue::Int64(Some(6)));
        assert_eq!(tail.base, 6);
    }
}
