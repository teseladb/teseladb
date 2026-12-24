//! What the functions of windows and of ordered sets see of where they are called from. The executor leaves it in
//! `FnState::context` and the functions ask for it with `FnCall::window` and `FnCall::ordered_set`.
//!
//! What a window function keeps for a partition goes in `FnState::extra`, which is empty in the first call of each
//! partition.

use std::rc::Rc;

use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::fmgr::FnCall;
use crate::row::Row;
use crate::session::Session;

/// Where the offset of a row is counted from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seek {
    /// The current row.
    Current,
    /// The first row.
    Head,
    /// The last one.
    Tail,
}

/// The value of an argument for a row: `None` when there is no such row, `Some(None)` when it is null.
pub type ArgOfRow = Option<Option<Datum>>;

/// The window of a call. Positions count from 0 in the partition.
pub trait Window {
    /// Fails when the call says what to do with nulls and the function `name` does not let it.
    fn check_null_treatment(&self, allowed: bool, name: &str) -> SqlResult<()>;
    /// The position of the current row.
    fn position(&self) -> i64;
    /// How many rows the partition has.
    fn row_count(&self, s: &mut Session) -> SqlResult<i64>;
    /// Says that no row before this one will be asked for again.
    fn set_mark(&self, s: &mut Session, position: i64) -> SqlResult<()>;
    /// Whether two rows are equal by the order of the window.
    fn are_peers(&self, s: &mut Session, a: i64, b: i64) -> SqlResult<bool>;
    /// The argument `n`, from 0, for the current row.
    fn arg_current(&self, s: &mut Session, n: usize) -> SqlResult<Option<Datum>>;
    /// The argument for a row of the partition. With `mark`, the row is also the new mark.
    fn arg_in_partition(
        &self,
        s: &mut Session,
        n: usize,
        offset: i32,
        from: Seek,
        mark: bool,
    ) -> SqlResult<ArgOfRow>;
    /// The argument for a row of the frame.
    fn arg_in_frame(
        &self,
        s: &mut Session,
        n: usize,
        offset: i32,
        from: Seek,
        mark: bool,
    ) -> SqlResult<ArgOfRow>;
}

/// The window, as `FnState::context` holds it.
pub struct WindowCall(pub Rc<dyn Window>);

/// A column to sort by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortColumn {
    /// Its number in the row, from 1.
    pub column: i16,
    /// Its type.
    pub type_oid: Oid,
    /// The operator of the order and the one of its equality.
    pub operator: Oid,
    /// The operator that says whether two values are the same.
    pub equality: Oid,
    /// The collation.
    pub collation: Oid,
    /// Whether nulls are first.
    pub nulls_first: bool,
}

/// Rows to be sorted, which go to a temporary file when they do not fit in memory.
pub trait RowSort {
    /// Adds a row.
    fn push(&mut self, s: &mut Session, row: Row) -> SqlResult<()>;
    /// Sorts them.
    fn finish(&mut self, s: &mut Session) -> SqlResult<()>;
    /// The next row in order.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Row>>;
    /// Starts again from the first one.
    fn rewind(&mut self, s: &mut Session) -> SqlResult<()>;
}

/// The aggregate over an ordered set a call is of, as `FnState::context` holds it.
pub struct OrderedSet {
    /// `pg_aggregate.aggkind`.
    pub kind: u8,
    /// Whether another aggregate uses the same state.
    pub shared: bool,
    /// The types of the arguments that are sorted.
    pub types: Vec<Oid>,
    /// `WITHIN GROUP (ORDER BY …)`.
    pub order: Vec<SortColumn>,
    /// Makes a sort by some columns.
    pub sort: fn(&mut Session, &[SortColumn]) -> SqlResult<Box<dyn RowSort>>,
}

impl FnCall<'_> {
    /// The window the call is of.
    pub fn window(&self) -> SqlResult<Rc<dyn Window>> {
        let context = self.state.context.as_ref();
        let window = context.and_then(|c| c.downcast_ref::<WindowCall>()).map(|w| w.0.clone());
        window.ok_or_else(|| SqlError::internal("window function called in non-window context"))
    }

    /// The ordered set the call is of.
    pub fn ordered_set(&self) -> SqlResult<Rc<OrderedSet>> {
        let context = self.state.context.clone();
        context.and_then(|c| c.downcast::<OrderedSet>().ok()).ok_or_else(|| {
            SqlError::internal("ordered-set aggregate called in non-aggregate context")
        })
    }
}
