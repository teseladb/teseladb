//! What the statements of a function use of the session: the statements kept with their plans and the portals its cursors
//! are. The session (036) fills [`Portals`] in its slot, and `Spi` (035) calls it.

use std::rc::Rc;

use teseladb_rel_core::services::{FetchDirection, RowId, Snapshot};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc};

use crate::pipeline::{Dest, Params};
use crate::{PlannedStmt, RawStmt};

/// A statement kept with its queries and its plans, which are made again when what they depend on changes.
pub trait KeptStatement {
    /// The tag of its command, such as `SELECT`; empty for a statement without any.
    fn tag(&self) -> &'static str;
    /// The columns it gives, or `None` when it gives no rows.
    fn desc(&self) -> Option<Rc<TupleDesc>>;
    /// The plans to run it with these values. The analysis reads `hooks::ParseContext`, which has to be the one it was kept
    /// with.
    fn plans(&self, s: &mut Session, params: &Params) -> SqlResult<Vec<Rc<PlannedStmt>>>;
}

/// What the cursor of a function is made of.
pub struct CursorDefinition {
    /// Its name; without one it takes one that nobody uses.
    pub name: Option<String>,
    /// The text of the statement.
    pub text: Rc<str>,
    /// The tag of its command.
    pub tag: &'static str,
    /// Its plans.
    pub statements: Vec<Rc<PlannedStmt>>,
    /// The parameters.
    pub params: Params,
    /// `CURSOR_OPT_*`.
    pub options: i32,
    /// What it reads at.
    pub snapshot: Snapshot,
}

/// Reads from a cursor, or only moves it without a place for the rows. Gives how many it went over.
pub type FetchFn =
    fn(&mut Session, &str, FetchDirection, i64, Option<&mut dyn Dest>) -> SqlResult<u64>;

/// The functions.
#[derive(Clone, Copy)]
pub struct Portals {
    /// Analyses a statement of a text, with parameters of these types, and keeps it.
    pub keep: fn(&mut Session, RawStmt, &str, &[Oid]) -> SqlResult<Rc<dyn KeptStatement>>,
    /// Makes the portal of a cursor ready to give its rows. Gives its name.
    pub open: fn(&mut Session, CursorDefinition) -> SqlResult<String>,
    /// Reads from a cursor: `i64::MAX` is every row.
    pub fetch: FetchFn,
    /// The columns of a cursor.
    pub desc: fn(&mut Session, &str) -> SqlResult<Rc<TupleDesc>>,
    /// Closes a cursor.
    pub close: fn(&mut Session, &str) -> SqlResult<()>,
    /// Whether there is a cursor of this name.
    pub is_open: fn(&mut Session, &str) -> bool,
    /// Keeps a cursor from being closed while a loop reads it (`true`), or lets it go.
    pub pin: fn(&mut Session, &str, bool) -> SqlResult<()>,
    /// Before a procedure ends its transaction: keeps the rows of the cursors that loops read, so that they go on, and lets
    /// go of the snapshots of the portals.
    pub hold_pinned: fn(&mut Session) -> SqlResult<()>,
}

/// The row of a table where a cursor is, by its name, for `WHERE CURRENT OF`. The session (036) fills it in its slot: it checks
/// the cursor and asks `Execution::current_row`.
#[derive(Clone, Copy)]
pub struct CursorRow(pub fn(&mut Session, &str, Oid) -> SqlResult<Option<RowId>>);

impl Default for CursorRow {
    fn default() -> CursorRow {
        CursorRow(|_, _, _| absent())
    }
}

/// Makes the portal of a cursor before its statement is planned, so that nobody takes its name or closes it meanwhile. Gives
/// its name, one that nobody uses if it has none, and `Portals::open` goes on with it. The session (036) fills it in its
/// slot; without it, the name is as it was given.
#[derive(Clone, Copy)]
pub struct Reserve(pub fn(&mut Session, Option<&str>) -> SqlResult<Option<String>>);

impl Default for Reserve {
    fn default() -> Reserve {
        Reserve(|_, name| Ok(name.map(str::to_owned)))
    }
}

fn absent<T>() -> SqlResult<T> {
    Err(SqlError::internal("the session has no portals for its functions"))
}

impl Default for Portals {
    fn default() -> Portals {
        Portals {
            keep: |_, _, _, _| absent(),
            open: |_, _| absent(),
            fetch: |_, _, _, _, _| absent(),
            desc: |_, _| absent(),
            close: |_, _| absent(),
            is_open: |_, _| false,
            pin: |_, _, _| absent(),
            hold_pinned: |_| absent(),
        }
    }
}
