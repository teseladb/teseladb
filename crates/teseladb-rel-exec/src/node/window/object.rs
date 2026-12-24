//! What a window function sees of its window. Translated from executor/nodeWindowAgg.c of the reference (see NOTICE).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use teseladb_rel_core::window::{ArgOfRow, Seek, Window};
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    FRAMEOPTION_EXCLUDE_CURRENT_ROW, FRAMEOPTION_EXCLUDE_GROUP, IGNORE_NULLS, PARSER_IGNORE_NULLS,
};

use super::partition::{EXCLUSION, InFrame, Partition};
use crate::expr::{Context, Program};
use crate::state::{EState, Slot};

const NO_NULL_TREATMENT: i32 = 0;

/// What is known of an argument for a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Known {
    #[default]
    Nothing,
    Null,
    NotNull,
}

pub(super) struct Object {
    partition: Rc<RefCell<Partition>>,
    es: Weak<EState>,
    args: RefCell<Vec<Program>>,
    /// What the call says to do with nulls: `IGNORE_NULLS` once the function let it.
    nulls: Cell<i32>,
    /// What is known of each argument, for those that always give the same for a row.
    known: RefCell<Vec<Option<Vec<Known>>>>,
    /// No row before this one can be asked for.
    mark: Cell<i64>,
}

impl Object {
    /// `stable` says which arguments always give the same for a row.
    pub fn new(
        partition: Rc<RefCell<Partition>>,
        es: &Rc<EState>,
        args: Vec<Program>,
        nulls: i32,
        stable: Vec<bool>,
    ) -> Object {
        Object {
            partition,
            es: Rc::downgrade(es),
            args: RefCell::new(args),
            nulls: Cell::new(nulls),
            known: RefCell::new(stable.into_iter().map(|s| s.then(Vec::new)).collect()),
            mark: Cell::new(-1),
        }
    }

    /// Gets ready for another partition.
    pub fn restart(&self) {
        self.mark.set(-1);
        for known in self.known.borrow_mut().iter_mut().flatten() {
            known.clear();
        }
    }

    fn state(&self) -> SqlResult<Rc<EState>> {
        self.es.upgrade().ok_or_else(|| SqlError::internal("the plan of a window has ended"))
    }

    fn row(&self, s: &mut Session, at: i64) -> SqlResult<Option<Slot>> {
        let row = self.partition.borrow_mut().row(s, &self.state()?, at)?;
        if row.is_some() && at < self.mark.get() {
            return Err(SqlError::internal("cannot fetch row before WindowObject's mark position"));
        }
        Ok(row)
    }

    fn value(&self, s: &mut Session, n: usize, row: &Slot) -> SqlResult<Option<Datum>> {
        let es = self.state()?;
        let cx = Context::new(&es).joined(Some(row), None);
        let mut args = self.args.borrow_mut();
        let arg = args.get_mut(n).ok_or_else(|| {
            SqlError::internal(format!("a window function has no argument {}", n + 1))
        })?;
        arg.eval(s, &cx)
    }

    fn value_at(&self, s: &mut Session, n: usize, at: i64) -> SqlResult<ArgOfRow> {
        let Some(row) = self.row(s, at)? else { return Ok(None) };
        self.value(s, n, &row).map(Some)
    }

    fn known(&self, n: usize, at: i64) -> Known {
        let known = self.known.borrow();
        let list = known.get(n).and_then(Option::as_ref);
        let place = usize::try_from(at).ok();
        list.zip(place).and_then(|(l, p)| l.get(p)).copied().unwrap_or_default()
    }

    fn learn(&self, n: usize, at: i64, null: bool) {
        let mut known = self.known.borrow_mut();
        if let Some(Some(list)) = known.get_mut(n)
            && let Ok(place) = usize::try_from(at)
        {
            if list.len() <= place {
                list.resize(place + 1, Known::Nothing);
            }
            list[place] = if null { Known::Null } else { Known::NotNull };
        }
    }

    /// The argument for the row of the partition so many rows that are not null away from one.
    fn not_null_in_partition(
        &self,
        s: &mut Session,
        n: usize,
        offset: i32,
        start: i64,
        mark: Option<i64>,
    ) -> SqlResult<ArgOfRow> {
        let step = if offset > 0 { 1 } else { -1 };
        let mut left = offset.unsigned_abs();
        let mut at = start;
        let mut found = None;
        while left > 0 {
            at += step;
            if at < 0 {
                break;
            }
            match self.known(n, at) {
                Known::NotNull => left -= 1,
                Known::Null => {}
                Known::Nothing => {
                    let Some(value) = self.value_at(s, n, at)? else { return Ok(None) };
                    self.learn(n, at, value.is_none());
                    if value.is_some() {
                        left -= 1;
                        if left == 0 {
                            found = Some(value);
                        }
                    }
                }
            }
        }
        if found.is_none() {
            found = self.value_at(s, n, at)?;
        }
        if let (Some(_), Some(mark)) = (&found, mark) {
            self.set_mark(s, mark)?;
        }
        Ok(found)
    }

    /// The argument for the row of the frame so many rows that are not null away from an end.
    fn not_null_in_frame(
        &self,
        s: &mut Session,
        n: usize,
        offset: i32,
        from: Seek,
        mark: bool,
    ) -> SqlResult<ArgOfRow> {
        let es = self.state()?;
        let (mut at, new_mark, step) = {
            let mut p = self.partition.borrow_mut();
            if from == Seek::Head {
                p.update_head(s, &es)?;
                (p.head(), p.head(), 1)
            } else {
                p.update_tail(s, &es)?;
                (p.tail() - 1, 0, -1)
            }
        };
        let mut left = i64::from(offset.unsigned_abs());
        let value = loop {
            if at < 0 || self.partition.borrow_mut().row(s, &es, at)?.is_none() {
                return Ok(None);
            }
            let place = self.partition.borrow_mut().in_frame(s, &es, at, None)?;
            let mut value = None;
            match place {
                InFrame::Past => return Ok(None),
                InFrame::No => {}
                InFrame::Yes => match self.known(n, at) {
                    Known::Null => {}
                    Known::Nothing => {
                        let Some(found) = self.value_at(s, n, at)? else { return Ok(None) };
                        self.learn(n, at, found.is_none());
                        if found.is_some() {
                            left -= 1;
                        }
                        value = found;
                    }
                    Known::NotNull => {
                        left -= 1;
                        if left < 0 {
                            let Some(found) = self.value_at(s, n, at)? else { return Ok(None) };
                            value = found;
                        }
                    }
                },
            }
            at += step;
            if left < 0 {
                break value;
            }
        };
        if mark {
            self.set_mark(s, new_mark)?;
        }
        Ok(Some(value))
    }

    /// The place in the partition of a row counted from the first one of the frame, and the mark that lets it be asked for
    /// again.
    fn after_head(&self, s: &mut Session, offset: i64) -> SqlResult<(i64, i64)> {
        let es = self.state()?;
        let mut p = self.partition.borrow_mut();
        p.update_head(s, &es)?;
        let head = p.head();
        let mut at = head + offset;
        let mark = at;
        if !p.has(EXCLUSION) {
            return Ok((at, mark));
        }
        if p.has(FRAMEOPTION_EXCLUDE_CURRENT_ROW) {
            if at >= p.position && p.position >= head {
                at += 1;
            }
            return Ok((at, mark));
        }
        p.update_group_tail(s, &es)?;
        if at >= p.group_head && p.group_tail > head {
            let start = p.group_head.max(head);
            if p.has(FRAMEOPTION_EXCLUDE_GROUP) {
                at += p.group_tail - start;
            } else if at == start {
                at = p.position;
            } else {
                at += p.group_tail - start - 1;
            }
        }
        Ok((at, mark))
    }

    /// The same counted back from the last one; `None` when it is out of the frame.
    fn before_tail(&self, s: &mut Session, offset: i64) -> SqlResult<Option<(i64, i64)>> {
        let es = self.state()?;
        let mut p = self.partition.borrow_mut();
        p.update_tail(s, &es)?;
        let tail = p.tail();
        let mut at = tail - 1 + offset;
        if !p.has(EXCLUSION) {
            return Ok(Some((at, at)));
        }
        if p.has(FRAMEOPTION_EXCLUDE_CURRENT_ROW) {
            if at <= p.position && p.position < tail {
                at -= 1;
            }
        } else {
            p.update_group_tail(s, &es)?;
            if at < p.group_tail && p.group_head < tail {
                let end = p.group_tail.min(tail);
                if p.has(FRAMEOPTION_EXCLUDE_GROUP) {
                    at -= end - p.group_head;
                } else if at == end - 1 {
                    at = p.position;
                } else {
                    at -= end - 1 - p.group_head;
                }
            }
        }
        p.update_head(s, &es)?;
        let head = p.head();
        Ok((at >= head).then_some((at, head)))
    }
}

impl Window for Object {
    fn check_null_treatment(&self, allowed: bool, name: &str) -> SqlResult<()> {
        if self.nulls.get() != NO_NULL_TREATMENT && !allowed {
            return Err(SqlError::new(
                states::FEATURE_NOT_SUPPORTED,
                format!("function {name} does not allow RESPECT/IGNORE NULLS"),
            ));
        }
        if self.nulls.get() == PARSER_IGNORE_NULLS {
            self.nulls.set(IGNORE_NULLS);
        }
        Ok(())
    }

    fn position(&self) -> i64 {
        self.partition.borrow().position
    }

    fn row_count(&self, s: &mut Session) -> SqlResult<i64> {
        let mut p = self.partition.borrow_mut();
        p.spool(s, &self.state()?, None)?;
        Ok(p.len())
    }

    fn set_mark(&self, _: &mut Session, position: i64) -> SqlResult<()> {
        if position < self.mark.get() {
            return Err(SqlError::internal("cannot move WindowObject's mark position backward"));
        }
        self.mark.set(position);
        Ok(())
    }

    fn are_peers(&self, s: &mut Session, a: i64, b: i64) -> SqlResult<bool> {
        if !self.partition.borrow().is_ordered() {
            return Ok(true);
        }
        let mut row = |at| {
            self.row(s, at)?.ok_or_else(|| {
                SqlError::internal(format!("specified position is out of window: {at}"))
            })
        };
        let (a, b) = (row(a)?, row(b)?);
        self.partition.borrow_mut().are_peers(s, &a, &b)
    }

    fn arg_current(&self, s: &mut Session, n: usize) -> SqlResult<Option<Datum>> {
        let row = self.partition.borrow().current.clone();
        let row = row.ok_or_else(|| SqlError::internal("a window has no current row"))?;
        self.value(s, n, &row)
    }

    fn arg_in_partition(
        &self,
        s: &mut Session,
        n: usize,
        offset: i32,
        from: Seek,
        mark: bool,
    ) -> SqlResult<ArgOfRow> {
        let current = self.position();
        let away = i64::from(offset);
        let skips = self.nulls.get() == IGNORE_NULLS && offset != 0;
        let start = match from {
            Seek::Current => current,
            Seek::Head => 0,
            Seek::Tail if skips => self.row_count(s)? - 1 + away,
            Seek::Tail => self.row_count(s)? - 1,
        };
        if skips {
            let new_mark = if from == Seek::Current && offset > 0 { current } else { 0 };
            return self.not_null_in_partition(s, n, offset, start, mark.then_some(new_mark));
        }
        let at = start + away;
        let value = self.value_at(s, n, at)?;
        if value.is_some() && mark {
            self.set_mark(s, at)?;
        }
        Ok(value)
    }

    fn arg_in_frame(
        &self,
        s: &mut Session,
        n: usize,
        offset: i32,
        from: Seek,
        mark: bool,
    ) -> SqlResult<ArgOfRow> {
        match from {
            Seek::Current => {
                return Err(SqlError::internal(
                    "WINDOW_SEEK_CURRENT is not supported for WinGetFuncArgInFrame",
                ));
            }
            Seek::Head if offset < 0 => return Ok(None),
            Seek::Tail if offset > 0 => return Ok(None),
            _ => {}
        }
        if self.nulls.get() == IGNORE_NULLS {
            return self.not_null_in_frame(s, n, offset, from, mark);
        }
        let away = i64::from(offset);
        let place = if from == Seek::Head {
            Some(self.after_head(s, away)?)
        } else {
            self.before_tail(s, away)?
        };
        let Some((at, new_mark)) = place else { return Ok(None) };
        let Some(row) = self.row(s, at)? else { return Ok(None) };
        let es = self.state()?;
        if self.partition.borrow_mut().in_frame(s, &es, at, Some(&row))? != InFrame::Yes {
            return Ok(None);
        }
        if mark {
            self.set_mark(s, new_mark)?;
        }
        self.value(s, n, &row).map(Some)
    }
}
