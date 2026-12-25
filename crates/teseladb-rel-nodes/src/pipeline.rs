//! The stages a statement goes through, so that the crate of one does not depend on the crate of another. The node and the
//! tests fill `Pipeline` in the slot of the session: `*s.slot::<Pipeline>() = …`; a caller copies the function it needs and
//! calls it with the session.

use std::rc::Rc;

use teseladb_rel_core::services::RowId;
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, TupleDesc};

use crate::instrument::Report;
use crate::{Node, PlannedStmt, Query, RawStmt, TypeName};

/// The types of the parameters of a statement. When it is not `fixed`, the analysis finds the ones that are 0.
#[derive(Clone, Debug, Default)]
pub struct ParamTypes {
    /// The type of each one.
    pub types: Vec<Oid>,
    /// Whether they are all known.
    pub fixed: bool,
}

/// The values of the parameters, with their types.
pub type Params = Rc<[(Oid, Option<Datum>)]>;

/// Where the rows of a statement go.
pub trait Dest {
    /// The columns, before the first row.
    fn start(&mut self, s: &mut Session, desc: &Rc<TupleDesc>) -> SqlResult<()>;
    /// A row; `false` when no more are wanted.
    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool>;
}

/// The rows, kept.
#[derive(Debug, Default)]
pub struct Collect {
    /// The columns.
    pub desc: Rc<TupleDesc>,
    /// The rows.
    pub rows: Vec<Row>,
}

impl Dest for Collect {
    fn start(&mut self, _: &mut Session, desc: &Rc<TupleDesc>) -> SqlResult<()> {
        self.desc = desc.clone();
        Ok(())
    }

    fn row(&mut self, _: &mut Session, row: &Row) -> SqlResult<bool> {
        self.rows.push(row.clone());
        Ok(true)
    }
}

/// A plan in execution.
pub trait Execution {
    /// The columns of its rows.
    fn desc(&self) -> Rc<TupleDesc>;
    /// Runs until `count` rows are given, 0 for all, forward or backward. Gives how many rows it gave or changed.
    fn run(
        &mut self,
        s: &mut Session,
        forward: bool,
        count: u64,
        dest: &mut dyn Dest,
    ) -> SqlResult<u64>;
    /// Fires what waits for the end of the statement and frees what it holds.
    fn finish(&mut self, s: &mut Session) -> SqlResult<()>;
    /// What it did, once it finished. The nodes have their numbers when `instrument::Measure` asked for them.
    fn report(&self) -> Report {
        Report::default()
    }
    /// The workers of all its `Gather` nodes so far.
    fn launches(&self) -> Launches {
        Launches::default()
    }
    /// The row of a table the last row it gave comes from, for `WHERE CURRENT OF`; `None` when it comes from another table
    /// of the same inheritance. The name of the cursor is for the errors, and `on_row` says whether it is on a row.
    fn current_row(
        &self,
        _: &mut Session,
        _cursor: &str,
        _table: Oid,
        _on_row: bool,
    ) -> SqlResult<Option<RowId>> {
        Err(SqlError::internal("this execution does not say where its rows come from"))
    }
}

/// How many workers an execution asked for, counting again each time a node starts again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Launches {
    /// Those it wanted (`es_parallel_workers_to_launch`).
    pub wanted: u64,
    /// Those there were for it (`es_parallel_workers_launched`).
    pub launched: u64,
}

/// The most new rows that wait to be written together (`MAX_BUFFERED_TUPLES`).
pub const MOST_WAITING: usize = 1000;

/// Rows that come from outside a statement, as those of `COPY`, on their way to a table: with its triggers, its constraints,
/// its generated columns, its partitions and its indexes.
pub trait RowSink {
    /// Takes a row over all the columns of the table. `false` when a trigger left it out.
    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool>;
    /// Asks for each row to be written before the next one is taken: something that is worked out for them looks at the table.
    fn write_each(&mut self) {}
    /// After an error, how many rows came after the one it is of, when that one waited to be written with others.
    fn behind(&self) -> Option<u64> {
        None
    }
    /// Writes the rows that wait: [`MOST_WAITING`] at most.
    fn write_waiting(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }
    /// Fires what waits for the end of the statement, once no row waits.
    fn finish(&mut self, s: &mut Session) -> SqlResult<()>;
}

/// Whether the command about to run came from the client by itself, and not from a function. Whoever runs a command sets it,
/// and [`Pipeline::utility`] takes it (`std::mem::take`) before doing anything else, so that what it runs does not see it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TopLevel(pub bool);

/// What a command that is not a query did.
#[derive(Clone, Debug, Default)]
pub struct UtilityResult {
    /// Its tag, such as `CREATE TABLE`.
    pub tag: String,
}

/// The stages.
#[derive(Clone, Copy)]
pub struct Pipeline {
    /// 028: the statements of a text.
    pub parse: fn(&mut Session, &str) -> SqlResult<Vec<RawStmt>>,
    /// 028: the name of a type written on its own, such as the argument of `regtype`.
    pub parse_type: fn(&mut Session, &str) -> SqlResult<TypeName>,
    /// 028: the type a name stands for and its modifier, also one that is only declared; `None` when there is no such type.
    pub find_type: fn(&mut Session, &TypeName) -> SqlResult<Option<(Oid, i32)>>,
    /// 028: the name of a type as the messages write it.
    pub type_text: fn(&TypeName) -> String,
    /// 028: a statement with its names resolved. The text gives the errors their position.
    pub analyze: fn(&mut Session, &RawStmt, &str, &mut ParamTypes) -> SqlResult<Query>,
    /// 028: the queries its rules and its row security make of it.
    pub rewrite: fn(&mut Session, Query) -> SqlResult<Vec<Query>>,
    /// 028: the text of an expression over the columns of a relation (0 for none).
    pub deparse: fn(&mut Session, &Node, Oid, bool) -> SqlResult<String>,
    /// 034: the plan of a query, with `CURSOR_OPT_*` and the parameters if they are known.
    pub plan: fn(&mut Session, Query, i32, Option<Params>) -> SqlResult<PlannedStmt>,
    /// 034: an expression kept in a catalog, ready to be compiled: with the arguments its calls leave out, those given by name
    /// in their place and the constants worked out (`expression_planner`). By default it stays as it is.
    pub prepare: fn(&mut Session, Node) -> SqlResult<Node>,
    /// 035: a plan ready to run.
    pub execute: fn(&mut Session, Rc<PlannedStmt>, Params) -> SqlResult<Box<dyn Execution>>,
    /// 035: the value of an expression whose columns are those of a row (`varno` 1).
    pub evaluate: fn(&mut Session, &Node, &Row) -> SqlResult<Option<Datum>>,
    /// 035: a table ready to take rows from outside. Whoever calls it checked the privileges.
    pub insert: fn(&mut Session, &Rc<Relation>) -> SqlResult<Box<dyn RowSink>>,
    /// 031: a command that is not a query. The text is that of the statement.
    pub utility:
        fn(&mut Session, &PlannedStmt, &str, Params, &mut dyn Dest) -> SqlResult<UtilityResult>,
}

macro_rules! absent {
    ($stage:literal) => {
        Err(SqlError::internal(concat!("the stage ", $stage, " of the session is not set")))
    };
}

impl Default for Pipeline {
    fn default() -> Pipeline {
        Pipeline {
            parse: |_, _| absent!("parse"),
            parse_type: |_, _| absent!("parse_type"),
            find_type: |_, _| absent!("find_type"),
            type_text: |name| {
                name.names.iter().filter_map(Node::as_string).collect::<Vec<_>>().join(".")
            },
            analyze: |_, _, _, _| absent!("analyze"),
            rewrite: |_, _| absent!("rewrite"),
            deparse: |_, _, _, _| absent!("deparse"),
            plan: |_, _, _, _| absent!("plan"),
            prepare: |_, node| Ok(node),
            execute: |_, _, _| absent!("execute"),
            evaluate: |_, _, _| absent!("evaluate"),
            insert: |_, _| absent!("insert"),
            utility: |_, _, _, _, _| absent!("utility"),
        }
    }
}
