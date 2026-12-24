//! What a wrapper of the data of another place does while a plan runs: the part of the executor of `FdwRoutine`. The part of
//! the planner is of its crate.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::foreign::{handler_of_server, handler_of_table};
use teseladb_rel_core::remote::SharedRemote;
use teseladb_rel_core::{Datum, HashMap, Oid, Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, CmdType, ForeignScan, Node};

/// The `ctid` of a row that has none.
pub(crate) const NOWHERE: (u32, u16) = (u32::MAX, 0);

/// A row of another place.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForeignRow {
    /// Its columns: those of the table, or those of `fdw_scan_tlist` when the plan has it.
    pub row: Row,
    /// Its `ctid` in that place, when it has one: that of the changed row, when there is one.
    pub ctid: Option<(u32, u16)>,
    /// The row of the table that was changed, when the plan makes the whole change there and gives back something of it.
    pub changed: Option<Row>,
}

/// What a scan has without waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtHand {
    /// Some rows.
    Rows,
    /// It gave them all.
    End,
    /// Nothing until its connection answers.
    Nothing,
}

#[cold]
fn waits<T>() -> SqlResult<T> {
    Err(SqlError::internal("the foreign-data wrapper does not read asynchronously"))
}

/// A scan of another place, or a change made there whole, already open.
///
/// One that is opened to be asynchronous never waits in `next`. The addition above asks it for rows with `ask`, waits for
/// the connection that `wait_for` gives and calls `arrived` when there is something to read. `append` is the number of that
/// addition: a connection can have the request of a scan of another one.
pub trait ForeignRows {
    /// The next row; `None` at the end, and also when an asynchronous scan has nothing at hand.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<ForeignRow>>;
    /// Starts again. `parameters` are the values of `fdw_exprs`, and `changed` says whether they may be others.
    fn restart(
        &mut self,
        s: &mut Session,
        parameters: &[Option<Datum>],
        changed: bool,
    ) -> SqlResult<()>;
    /// What it has without waiting.
    fn at_hand(&self) -> AtHand {
        AtHand::Rows
    }
    /// Sends the request of more rows, when its connection has none.
    fn ask(&mut self, _: &mut Session, _append: usize) -> SqlResult<()> {
        waits()
    }
    /// The connection to wait for, after its request is sent. `None` when it is not to be waited for, because it has rows or
    /// ended, or because the connection serves another scan. `others` says whether the addition has something else to do or
    /// to wait for.
    fn wait_for(
        &mut self,
        _: &mut Session,
        _append: usize,
        _others: bool,
    ) -> SqlResult<Option<SharedRemote>> {
        waits()
    }
    /// Its connection has something to read: takes the rows.
    fn arrived(&mut self, _: &mut Session) -> SqlResult<()> {
        waits()
    }
    /// How many rows a change made there whole changed, for the tag of the statement: none when it does not set it.
    fn changed(&self) -> u64 {
        0
    }
    /// Ends. It is not called when the statement fails.
    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
}

/// The changes of a foreign table made row by row, already open. `plan` is the row of the plan a change comes from, with the
/// columns the wrapper asked for.
pub trait ForeignWrites {
    /// Adds a row. Gives it as it was left there, or `None` when it was left out.
    fn insert(&mut self, s: &mut Session, row: Row, plan: &Row) -> SqlResult<Option<Row>>;
    /// Adds several rows, never more than `batch`. Gives those it added.
    fn insert_all(&mut self, s: &mut Session, rows: Vec<Row>) -> SqlResult<Vec<Row>> {
        let mut added = Vec::with_capacity(rows.len());
        for row in rows {
            added.extend(self.insert(s, row, &Row::default())?);
        }
        Ok(added)
    }
    /// How many rows it takes at once.
    fn batch(&self) -> usize {
        1
    }
    /// Changes a row. Gives it as it was left there, or `None` when it was not there.
    fn update(&mut self, s: &mut Session, row: Row, plan: &Row) -> SqlResult<Option<Row>>;
    /// Takes a row away. Gives what it had, as far as `RETURNING` needs it, or `None` when it was not there.
    fn delete(&mut self, s: &mut Session, plan: &Row) -> SqlResult<Option<Row>>;
    /// The `ctid` there of the last row that `insert`, `update` or `delete` gave, when it is known.
    fn place(&self) -> Option<(u32, u16)> {
        None
    }
    /// Ends the changes.
    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
}

/// What a foreign table lets a statement do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct ForeignChanges {
    pub inserts: bool,
    pub updates: bool,
    pub deletes: bool,
}

/// A foreign table a statement writes to.
#[derive(Clone, Debug)]
pub struct ForeignTable {
    /// The table.
    pub relation: Rc<Relation>,
    /// Its number in the statement; 0 when the statement does not name it.
    pub number: u32,
    /// The columns the statement changes, from the first one of the system.
    pub updated: Bitmapset,
}

/// Rows that a statement sends to a foreign table its plan does not name.
#[derive(Clone, Copy, Debug)]
pub struct RoutedInsert<'a> {
    /// Whether a row whose key is there already is left out.
    pub nothing: bool,
    /// The checks of the views above.
    pub options: &'a [Node],
    /// What `RETURNING` gives.
    pub returning: &'a [Node],
}

/// Where the changes come from.
#[derive(Clone, Copy, Debug)]
pub enum ForeignOrder<'a> {
    /// The plan has them: what the wrapper left in it, and the columns of its rows.
    Planned {
        /// What the wrapper left.
        private: &'a [Node],
        /// The columns of the rows of the plan.
        columns: &'a [Node],
    },
    /// The rows are of a table above it, or of a `COPY`.
    Routed(RoutedInsert<'a>),
}

/// What a wrapper is given to open the changes of a table.
#[derive(Clone, Debug)]
pub struct ForeignChange<'a> {
    /// The table.
    pub table: ForeignTable,
    /// What is done to its rows.
    pub operation: CmdType,
    /// Where they come from.
    pub order: ForeignOrder<'a>,
    /// The role that changes them: the owner of the view when the statement names a view of its table.
    pub user: Oid,
}

/// A scan of another place that is open.
pub(crate) type ScanThere = Rc<RefCell<Box<dyn ForeignRows>>>;

/// What a wrapper is given to open a scan.
pub struct ForeignCall<'a> {
    /// The node of the plan.
    pub plan: &'a ForeignScan,
    /// The table; `None` when the scan is of a join or of the rows of an aggregate.
    pub relation: Option<&'a Rc<Relation>>,
    /// The table that is changed, when the whole change is made there.
    pub changed: Option<&'a Rc<Relation>>,
    /// The role that reads.
    pub user: Oid,
    /// The values of `fdw_exprs`.
    pub parameters: &'a [Option<Datum>],
    /// The tables of the statement: the nodes `RangeTblEntry`.
    pub range: &'a [Node],
    /// Whether it must not wait for its rows, because an addition waits for all its scans at once.
    pub asynchronous: bool,
}

/// What `EXPLAIN` asks a wrapper about.
pub struct ForeignExplain<'a> {
    /// The node of the plan.
    pub plan: &'a ForeignScan,
    /// The table; `None` when the scan is of a join or of the rows of an aggregate.
    pub relation: Option<&'a Rc<Relation>>,
    /// The tables of the statement (`rtable`).
    pub range: &'a [Node],
    /// The names `EXPLAIN` gives them, each in the place of its table; `None` for one that the plan does not name.
    pub names: &'a [Option<Rc<str>>],
    /// `VERBOSE`.
    pub verbose: bool,
    /// `COSTS`.
    pub costs: bool,
}

/// What `EXPLAIN` asks a wrapper about the changes of a table that it makes row by row.
#[derive(Clone, Copy, Debug)]
pub struct ForeignChangeExplain<'a> {
    /// The table.
    pub relation: &'a Rc<Relation>,
    /// What is done to its rows.
    pub operation: CmdType,
    /// What the wrapper left in the plan for the table.
    pub private: &'a [Node],
    /// Whether new rows go one by one, because something is done here with each of them.
    pub one_by_one: bool,
    /// `VERBOSE`.
    pub verbose: bool,
    /// `COSTS`.
    pub costs: bool,
}

/// What `EXPLAIN` shows after a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForeignFact {
    /// A text.
    Text(String),
    /// A number and its unit, which can be empty.
    Integer(i64, &'static str),
}

/// What a wrapper does while a plan runs.
pub trait ForeignAccess {
    /// Opens a scan, or makes a whole change when the operation of the plan is not a `SELECT`.
    fn open(&self, s: &mut Session, call: &ForeignCall<'_>) -> SqlResult<Box<dyn ForeignRows>>;
    /// What can be done to the rows of a table; `None` when the wrapper only reads.
    fn changes(&self, _: &mut Session, _: &Rc<Relation>) -> SqlResult<Option<ForeignChanges>> {
        Ok(None)
    }
    /// Opens the changes of a table.
    fn change(&self, _: &mut Session, _: &ForeignChange<'_>) -> SqlResult<Box<dyn ForeignWrites>> {
        Err(SqlError::internal("the foreign-data wrapper does not write"))
    }
    /// What `EXPLAIN` says of a scan besides what every scan has.
    fn explain(
        &self,
        _: &mut Session,
        _: &ForeignExplain<'_>,
    ) -> SqlResult<Vec<(String, ForeignFact)>> {
        Ok(Vec::new())
    }
    /// The same of the changes of a table. One that the plan below makes whole is told by its scan.
    fn explain_change(
        &self,
        _: &mut Session,
        _: &ForeignChangeExplain<'_>,
    ) -> SqlResult<Vec<(String, ForeignFact)>> {
        Ok(Vec::new())
    }
}

/// The wrappers of a session, by the name in the code of their handler.
#[derive(Clone, Default)]
pub struct ForeignAccesses(HashMap<&'static str, Rc<dyn ForeignAccess>>);

impl ForeignAccesses {
    /// Adds a wrapper.
    pub fn add(&mut self, handler: &'static str, access: Rc<dyn ForeignAccess>) {
        self.0.insert(handler, access);
    }
}

fn of_handler(s: &mut Session, handler: &str) -> SqlResult<Rc<dyn ForeignAccess>> {
    s.slot::<ForeignAccesses>().0.get(handler).cloned().ok_or_else(|| {
        let what = "did not return an FdwRoutine struct";
        SqlError::internal(format!("foreign-data wrapper handler function {handler} {what}"))
    })
}

/// The wrapper of a scan: that of its table, or that of its server when it is over several.
pub fn access_of(
    s: &mut Session,
    table: Option<Oid>,
    server: Oid,
) -> SqlResult<Rc<dyn ForeignAccess>> {
    let handler = match table {
        Some(table) => handler_of_table(s, table)?,
        None => handler_of_server(s, server)?,
    };
    of_handler(s, &handler)
}
