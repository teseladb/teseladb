//! The rows of a partition and where the frame of the current one starts and ends. Translated from
//! executor/nodeWindowAgg.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::Space;
use teseladb_rel_nodes::{
    FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_OFFSET, FRAMEOPTION_END_OFFSET_PRECEDING,
    FRAMEOPTION_END_UNBOUNDED_FOLLOWING, FRAMEOPTION_EXCLUDE_CURRENT_ROW,
    FRAMEOPTION_EXCLUDE_GROUP, FRAMEOPTION_EXCLUDE_TIES, FRAMEOPTION_GROUPS, FRAMEOPTION_RANGE,
    FRAMEOPTION_ROWS, FRAMEOPTION_START_CURRENT_ROW, FRAMEOPTION_START_OFFSET,
    FRAMEOPTION_START_OFFSET_PRECEDING, FRAMEOPTION_START_UNBOUNDED_PRECEDING, WindowAgg,
};

use super::super::PlanNode;
use crate::hash::SameGroup;
use crate::lookup::Site;
use crate::rows::RowStore;
use crate::state::{EState, Slot};

/// Some rows around the current one are left out of the frame.
pub(super) const EXCLUSION: i32 =
    FRAMEOPTION_EXCLUDE_CURRENT_ROW | FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES;

/// What is done with the rows that are left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    /// The functions are called.
    Run,
    /// They are not, but the rows are given: a window above needs them.
    PassThrough,
    /// The rows of the partition are not needed, and those of the next one are.
    PassThroughStrict,
    Done,
}

/// Where a row is with respect to the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InFrame {
    Yes,
    No,
    /// Neither this row nor those after it are in the frame.
    Past,
}

/// An end of the frame: the first row in it, or the first one after it.
#[derive(Default)]
struct Edge {
    position: i64,
    /// The number of its group of equal rows.
    group: i64,
    valid: bool,
    /// The row there, when the way the frame is given needs it.
    row: Option<Slot>,
    /// How far it is from the current row.
    offset: Option<Datum>,
    /// The function that says whether a row is within a distance of the current one.
    in_range: Option<Site>,
}

impl Edge {
    fn new(s: &mut Session, n: &WindowAgg, function: teseladb_rel_core::Oid) -> SqlResult<Edge> {
        let in_range =
            if function.is_valid() { Some(Site::new(s, function, n.in_range_coll)?) } else { None };
        Ok(Edge { in_range, ..Edge::default() })
    }

    fn restart(&mut self) {
        (self.position, self.group, self.valid, self.row) = (0, 0, false, None);
    }

    fn count(&self) -> SqlResult<i64> {
        self.offset.as_ref().map_or_else(|| Err(no_offset()), Datum::as_i64)
    }
}

#[cold]
fn no_offset() -> SqlError {
    SqlError::internal("the frame of a window has no offset")
}

pub(super) struct Partition {
    pub child: PlanNode,
    pub options: i32,
    pub status: Status,
    rows: RowStore,
    /// The first row of the partition, or of the next one when this one is whole in `rows`.
    first: Option<Slot>,
    same_partition: Option<SameGroup>,
    same_order: Option<SameGroup>,
    /// The first column of the order, for the distances.
    order_column: i16,
    ascending: bool,
    nulls_first: bool,
    /// Whether all its rows were read, and whether there is another one after it.
    pub whole: bool,
    pub more: bool,
    /// Whether the next row starts a partition.
    pub next_partition: bool,
    pub position: i64,
    pub current: Option<Slot>,
    /// The number of the group of the current row and the places of its first row and of the one after it.
    group: i64,
    pub group_head: i64,
    pub group_tail: i64,
    group_tail_valid: bool,
    head: Edge,
    tail: Edge,
}

/// Which end of the frame.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    Head,
    Tail,
}

impl Partition {
    /// The most the rows of a partition took.
    pub fn space(&self) -> Space {
        self.rows.space()
    }

    pub fn new(s: &mut Session, child: PlanNode, n: &WindowAgg) -> SqlResult<Partition> {
        let same_partition = if n.part_col_idx.is_empty() {
            None
        } else {
            Some(SameGroup::new(s, &n.part_col_idx, &n.part_operators, &n.part_collations)?)
        };
        let same_order = if n.ord_col_idx.is_empty() {
            None
        } else {
            Some(SameGroup::new(s, &n.ord_col_idx, &n.ord_operators, &n.ord_collations)?)
        };
        Ok(Partition {
            child,
            options: n.frame_options,
            status: Status::Run,
            rows: RowStore::default(),
            first: None,
            same_partition,
            same_order,
            order_column: n.ord_col_idx.first().copied().unwrap_or(0),
            ascending: n.in_range_asc,
            nulls_first: n.in_range_nulls_first,
            whole: false,
            more: false,
            next_partition: true,
            position: 0,
            current: None,
            group: 0,
            group_head: 0,
            group_tail: -1,
            group_tail_valid: false,
            head: Edge::new(s, n, n.start_in_range_func)?,
            tail: Edge::new(s, n, n.end_in_range_func)?,
        })
    }

    pub fn has(&self, options: i32) -> bool {
        self.options & options != 0
    }

    pub fn is_ordered(&self) -> bool {
        self.same_order.is_some()
    }

    pub fn len(&self) -> i64 {
        self.rows.len() as i64
    }

    pub fn head(&self) -> i64 {
        self.head.position
    }

    pub fn tail(&self) -> i64 {
        self.tail.position
    }

    pub fn set_offset(&mut self, end: End, offset: Datum) {
        self.edge(end).offset = Some(offset);
    }

    fn edge(&mut self, end: End) -> &mut Edge {
        match end {
            End::Head => &mut self.head,
            End::Tail => &mut self.tail,
        }
    }

    /// Starts the next partition.
    pub fn begin(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        self.whole = false;
        (self.position, self.group, self.group_head) = (0, 0, 0);
        (self.group_tail, self.group_tail_valid) = (-1, false);
        self.head.restart();
        self.tail.restart();
        if self.first.is_none() {
            self.first = self.child.next(s, es, Direction::Forward)?;
        }
        let Some(first) = self.first.clone() else {
            (self.whole, self.more) = (true, false);
            return Ok(());
        };
        self.next_partition = false;
        self.rows.push(s, first)
    }

    /// Forgets the rows of the partition.
    pub fn release(&mut self) {
        self.rows.clear();
        (self.whole, self.next_partition) = (false, true);
    }

    pub fn restart(&mut self) {
        self.release();
        (self.status, self.first, self.current) = (Status::Run, None, None);
    }

    /// Goes to the row after the current one.
    pub fn step(&mut self) {
        self.position += 1;
        (self.head.valid, self.tail.valid) = (false, false);
    }

    /// Reads the rows of the partition up to one, or all of them.
    pub fn spool(&mut self, s: &mut Session, es: &Rc<EState>, to: Option<i64>) -> SqlResult<()> {
        // Without the functions there is no reason to stop.
        let to = to.filter(|_| self.status == Status::Run);
        while !self.whole && to.is_none_or(|to| self.len() <= to) {
            let Some(row) = self.child.next(s, es, Direction::Forward)? else {
                (self.whole, self.more) = (true, false);
                break;
            };
            if let (Some(same), Some(first)) = (&mut self.same_partition, &self.first)
                && !same.test(s, &first.row, &row.row)?
            {
                self.first = Some(row);
                (self.whole, self.more) = (true, true);
                break;
            }
            if self.status != Status::PassThroughStrict {
                self.rows.push(s, row)?;
            }
        }
        Ok(())
    }

    pub fn row(&mut self, s: &mut Session, es: &Rc<EState>, at: i64) -> SqlResult<Option<Slot>> {
        s.check()?;
        let Ok(place) = usize::try_from(at) else { return Ok(None) };
        self.spool(s, es, Some(at))?;
        self.rows.get(s, place)
    }

    /// Whether two rows are equal by the order.
    pub fn are_peers(&mut self, s: &mut Session, a: &Slot, b: &Slot) -> SqlResult<bool> {
        self.same_order.as_mut().map_or(Ok(true), |same| same.test(s, &a.row, &b.row))
    }

    fn is_peer_of_current(&mut self, s: &mut Session, row: &Slot) -> SqlResult<bool> {
        let current = self.now()?;
        self.are_peers(s, row, &current)
    }

    fn now(&self) -> SqlResult<Slot> {
        self.current.clone().ok_or_else(|| SqlError::internal("unexpected end of tuplestore"))
    }

    /// Reads the current row.
    pub fn load(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let row = self.row(s, es, self.position)?;
        let row = row.ok_or_else(|| SqlError::internal("unexpected end of tuplestore"))?;
        let grouped =
            self.has(FRAMEOPTION_GROUPS | FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES);
        if grouped && self.position > 0 && !self.is_peer_of_current(s, &row)? {
            self.group += 1;
            self.group_head = self.position;
            self.group_tail_valid = false;
        }
        self.current = Some(row);
        Ok(())
    }

    /// Whether the row at a position, which is `row` when it was read already, is in the frame.
    pub fn in_frame(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: i64,
        row: Option<&Slot>,
    ) -> SqlResult<InFrame> {
        self.update_head(s, es)?;
        if at < self.head.position {
            return Ok(InFrame::No);
        }
        if self.has(FRAMEOPTION_END_CURRENT_ROW) {
            if at > self.position {
                if self.has(FRAMEOPTION_ROWS) {
                    return Ok(InFrame::Past);
                }
                let row = match row {
                    Some(row) => Some(row.clone()),
                    None => self.row(s, es, at)?,
                };
                let Some(row) = row else { return Ok(InFrame::Past) };
                if !self.is_peer_of_current(s, &row)? {
                    return Ok(InFrame::Past);
                }
            }
        } else if self.has(FRAMEOPTION_END_OFFSET) {
            if self.has(FRAMEOPTION_ROWS) {
                let last = self.position.checked_add(self.rows_to(End::Tail)?);
                if last.is_some_and(|last| at > last) {
                    return Ok(InFrame::Past);
                }
            } else {
                self.update_tail(s, es)?;
                if at >= self.tail.position {
                    return Ok(InFrame::Past);
                }
            }
        }
        if !self.has(EXCLUSION) {
            return Ok(InFrame::Yes);
        }
        if self.has(FRAMEOPTION_EXCLUDE_CURRENT_ROW) {
            return Ok(if at == self.position { InFrame::No } else { InFrame::Yes });
        }
        if self.has(FRAMEOPTION_EXCLUDE_GROUP) || at != self.position {
            if !self.is_ordered() {
                return Ok(InFrame::No);
            }
            if at >= self.group_head {
                self.update_group_tail(s, es)?;
                if at < self.group_tail {
                    return Ok(InFrame::No);
                }
            }
        }
        Ok(InFrame::Yes)
    }

    /// The offset of an end in rows or in groups, negative when it is before the current row.
    fn rows_to(&self, end: End) -> SqlResult<i64> {
        let (edge, preceding) = match end {
            End::Head => (&self.head, FRAMEOPTION_START_OFFSET_PRECEDING),
            End::Tail => (&self.tail, FRAMEOPTION_END_OFFSET_PRECEDING),
        };
        let count = edge.count()?;
        Ok(if self.has(preceding) { -count } else { count })
    }

    /// Reads the first row of the partition when an end is there and was not read.
    fn enter(&mut self, s: &mut Session, es: &Rc<EState>, end: End) -> SqlResult<()> {
        let edge = self.edge(end);
        if edge.position == 0 && edge.row.is_none() {
            let row = self.row(s, es, 0)?;
            self.edge(end).row = row;
        }
        Ok(())
    }

    /// Moves an end to the next row.
    fn advance(&mut self, s: &mut Session, es: &Rc<EState>, end: End) -> SqlResult<()> {
        let edge = self.edge(end);
        edge.position += 1;
        let at = edge.position;
        let row = self.row(s, es, at)?;
        self.edge(end).row = row;
        Ok(())
    }

    /// Moves an end to the next row, and counts the group it starts.
    fn advance_group(&mut self, s: &mut Session, es: &Rc<EState>, end: End) -> SqlResult<()> {
        let before = self.edge(end).row.clone();
        self.advance(s, es, end)?;
        let after = self.edge(end).row.clone();
        if let (Some(before), Some(after)) = (before, after)
            && !self.are_peers(s, &before, &after)?
        {
            self.edge(end).group += 1;
        }
        Ok(())
    }

    /// The furthest group an end can be of.
    fn group_limit(&self, end: End) -> SqlResult<i64> {
        Ok(self.group.saturating_add(self.rows_to(end)?))
    }

    /// Where an end so many rows from the current one is: `past` more, within the partition.
    fn clamp(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        offset: i64,
        past: i64,
    ) -> SqlResult<i64> {
        let sum = self.position.checked_add(offset).and_then(|p| p.checked_add(past));
        let mut at = sum.unwrap_or(i64::MAX).max(0);
        if at > self.position + 1 {
            self.spool(s, es, Some(at - 1))?;
            at = at.min(self.len());
        }
        Ok(at)
    }

    pub fn update_head(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        if self.head.valid {
            return Ok(());
        }
        if self.has(FRAMEOPTION_START_UNBOUNDED_PRECEDING) {
            self.head.position = 0;
        } else if self.has(FRAMEOPTION_START_CURRENT_ROW) {
            if self.has(FRAMEOPTION_ROWS) {
                self.head.position = self.position;
            } else if self.is_ordered() {
                self.enter(s, es, End::Head)?;
                while let Some(row) = self.head.row.clone() {
                    if self.is_peer_of_current(s, &row)? {
                        break;
                    }
                    self.advance(s, es, End::Head)?;
                }
            } else {
                self.head.position = 0;
            }
        } else if self.has(FRAMEOPTION_START_OFFSET) {
            if self.has(FRAMEOPTION_ROWS) {
                let offset = self.rows_to(End::Head)?;
                self.head.position = self.clamp(s, es, offset, 0)?;
            } else if self.has(FRAMEOPTION_RANGE) {
                self.enter(s, es, End::Head)?;
                while let Some(row) = self.head.row.clone() {
                    if self.head_is_reached(s, &row)? {
                        break;
                    }
                    self.advance(s, es, End::Head)?;
                }
            } else {
                let first = self.group_limit(End::Head)?;
                self.enter(s, es, End::Head)?;
                while self.head.row.is_some() && self.head.group < first {
                    self.advance_group(s, es, End::Head)?;
                }
            }
        }
        self.head.valid = true;
        Ok(())
    }

    pub fn update_tail(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        if self.tail.valid {
            return Ok(());
        }
        let to_the_end = self.has(FRAMEOPTION_END_UNBOUNDED_FOLLOWING)
            || (self.has(FRAMEOPTION_END_CURRENT_ROW)
                && !self.has(FRAMEOPTION_ROWS)
                && !self.is_ordered());
        if to_the_end {
            self.spool(s, es, None)?;
            self.tail.position = self.len();
        } else if self.has(FRAMEOPTION_END_CURRENT_ROW) {
            if self.has(FRAMEOPTION_ROWS) {
                self.tail.position = self.position + 1;
            } else {
                self.enter(s, es, End::Tail)?;
                while let Some(row) = self.tail.row.clone() {
                    if self.tail.position > self.position && !self.is_peer_of_current(s, &row)? {
                        break;
                    }
                    self.advance(s, es, End::Tail)?;
                }
            }
        } else if self.has(FRAMEOPTION_END_OFFSET) {
            if self.has(FRAMEOPTION_ROWS) {
                let offset = self.rows_to(End::Tail)?;
                self.tail.position = self.clamp(s, es, offset, 1)?;
            } else if self.has(FRAMEOPTION_RANGE) {
                self.enter(s, es, End::Tail)?;
                while let Some(row) = self.tail.row.clone() {
                    if self.tail_is_reached(s, &row)? {
                        break;
                    }
                    self.advance(s, es, End::Tail)?;
                }
            } else {
                let last = self.group_limit(End::Tail)?;
                self.enter(s, es, End::Tail)?;
                while self.tail.row.is_some() && self.tail.group <= last {
                    self.advance_group(s, es, End::Tail)?;
                }
            }
        }
        self.tail.valid = true;
        Ok(())
    }

    /// Whether a row is at the distance of an end from the current one. `None` when one of the two is null; then whether
    /// they are.
    fn within(
        &mut self,
        s: &mut Session,
        row: &Slot,
        end: End,
        preceding: i32,
        less: bool,
    ) -> SqlResult<Result<bool, (bool, bool)>> {
        let current = self.now()?;
        let (value, now) = (row.get(self.order_column), current.get(self.order_column));
        let (Some(value), Some(now)) = (value, now) else {
            return Ok(Err((value.is_none(), now.is_none())));
        };
        let subtract = self.has(preceding) == self.ascending;
        let less = less == self.ascending;
        let edge = self.edge(end);
        let offset = edge.offset.clone().ok_or_else(no_offset)?;
        let function = edge.in_range.as_mut().ok_or_else(no_offset)?;
        let args = [
            Some(value.clone()),
            Some(now.clone()),
            Some(offset),
            Some(subtract.into()),
            Some(less.into()),
        ];
        let Some(result) = function.call(s, &args)? else {
            let oid = function.info.oid;
            return Err(SqlError::internal(format!("function {oid} returned NULL")));
        };
        result.as_bool().map(Ok)
    }

    fn head_is_reached(&mut self, s: &mut Session, row: &Slot) -> SqlResult<bool> {
        let preceding = FRAMEOPTION_START_OFFSET_PRECEDING;
        Ok(match self.within(s, row, End::Head, preceding, false)? {
            Ok(within) => within,
            Err((null, now_null)) if self.nulls_first => !null || now_null,
            Err((null, now_null)) => null || !now_null,
        })
    }

    fn tail_is_reached(&mut self, s: &mut Session, row: &Slot) -> SqlResult<bool> {
        let preceding = FRAMEOPTION_END_OFFSET_PRECEDING;
        Ok(match self.within(s, row, End::Tail, preceding, true)? {
            Ok(within) => !within,
            Err((null, _)) if self.nulls_first => !null,
            Err((_, now_null)) => !now_null,
        })
    }

    pub fn update_group_tail(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        if self.group_tail_valid {
            return Ok(());
        }
        if self.is_ordered() {
            loop {
                self.group_tail += 1;
                let Some(row) = self.row(s, es, self.group_tail)? else { break };
                if self.group_tail > self.position && !self.is_peer_of_current(s, &row)? {
                    break;
                }
            }
        } else {
            self.spool(s, es, None)?;
            self.group_tail = self.len();
        }
        self.group_tail_valid = true;
        Ok(())
    }

    /// Works out for the current row the ends that are found by comparing rows, also when no function asked for them: the
    /// next row goes on from there, and a comparison can fail.
    pub fn follow(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        if self.has(FRAMEOPTION_RANGE | FRAMEOPTION_GROUPS) {
            let ordered = self.is_ordered();
            let walks = |current: i32, offset: i32, p: &Partition| {
                (p.has(current) && ordered) || p.has(offset)
            };
            if walks(FRAMEOPTION_START_CURRENT_ROW, FRAMEOPTION_START_OFFSET, self) {
                self.update_head(s, es)?;
            }
            if walks(FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_OFFSET, self) {
                self.update_tail(s, es)?;
            }
        }
        if self.has(FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES) && self.is_ordered() {
            self.update_group_tail(s, es)?;
        }
        Ok(())
    }
}
