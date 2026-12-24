//! The relations made from a query: `CREATE TABLE AS`, `SELECT INTO`, the materialized views and their refresh.

mod create;
mod merge;
mod refresh;
#[cfg(test)]
mod tests;

pub use create::{Made, create_table_as};
pub(crate) use create::{new_table, table_exists};
pub use refresh::{Refresh, refresh, refresh_by_oid};

use std::rc::Rc;

use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::pipeline::{Dest, Params, Pipeline};
use teseladb_rel_nodes::{CURSOR_OPT_PARALLEL_OK, PlannedStmt, Query};

/// Puts the rows it is given in a table that was just made: it has no indexes, no triggers and nobody else knows it.
struct Fill {
    table: Oid,
}

impl Dest for Fill {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        let table = s.relation(self.table)?;
        s.store().insert(s, &table, row, None)?;
        Ok(true)
    }
}

/// The plan of the only query the rules make of one. `command` names it in the error there is when they make more.
fn plan_one(
    s: &mut Session,
    query: Query,
    params: Option<Params>,
    command: &str,
) -> SqlResult<Rc<PlannedStmt>> {
    let rewrite = s.slot::<Pipeline>().rewrite;
    let Ok([query]) = <[Query; 1]>::try_from(rewrite(s, query)?) else {
        return Err(SqlError::internal(format!("unexpected rewrite result for {command}")));
    };
    let plan = s.slot::<Pipeline>().plan;
    plan(s, query, CURSOR_OPT_PARALLEL_OK, params).map(Rc::new)
}

/// Runs a plan until its end at the snapshot of the command. Gives how many rows it gave.
fn run(
    s: &mut Session,
    plan: Rc<PlannedStmt>,
    params: Params,
    dest: &mut dyn Dest,
) -> SqlResult<u64> {
    let txn = s.txn();
    let snapshot = txn.active_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    let done = run_active(s, plan, params, dest);
    txn.pop_snapshot(s);
    done
}

fn run_active(
    s: &mut Session,
    plan: Rc<PlannedStmt>,
    params: Params,
    dest: &mut dyn Dest,
) -> SqlResult<u64> {
    let execute = s.slot::<Pipeline>().execute;
    let mut execution = execute(s, plan, params)?;
    let rows = execution.run(s, true, 0, dest)?;
    execution.finish(s)?;
    Ok(rows)
}
