//! Translated from `pgstat_update_parallel_workers_stats` and its call of executor/execMain.c of the reference (see NOTICE):
//! the workers that the statements of a database asked for, and those they had, counted when each one ends.

use std::rc::Rc;

use teseladb_rel_core::services::RowId;
use teseladb_rel_core::{Oid, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::PlannedStmt;
use teseladb_rel_nodes::instrument::Report;
use teseladb_rel_nodes::pipeline::{Dest, Execution, Launches, Params};

use super::table::database;
use super::{database_key, of};

/// A plan with parts for several sessions, in execution.
struct Counted(Box<dyn Execution>);

impl Execution for Counted {
    fn desc(&self) -> Rc<TupleDesc> {
        self.0.desc()
    }

    fn run(
        &mut self,
        s: &mut Session,
        forward: bool,
        count: u64,
        dest: &mut dyn Dest,
    ) -> SqlResult<u64> {
        self.0.run(s, forward, count, dest)
    }

    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        self.0.finish(s)?;
        let Launches { wanted, launched } = self.0.launches();
        if wanted > 0 && s.database.is_valid() {
            let key = database_key(s.database);
            let counters = of(s).pending.other(key);
            for (at, count) in [(database::TO_LAUNCH, wanted), (database::LAUNCHED, launched)] {
                *counters.at(at) += i64::try_from(count).unwrap_or(i64::MAX);
            }
        }
        Ok(())
    }

    fn report(&self) -> Report {
        self.0.report()
    }

    fn launches(&self) -> Launches {
        self.0.launches()
    }

    fn current_row(
        &self,
        s: &mut Session,
        cursor: &str,
        table: Oid,
        on_row: bool,
    ) -> SqlResult<Option<RowId>> {
        self.0.current_row(s, cursor, table, on_row)
    }
}

/// Starts a plan, and counts its workers if it can have them.
pub(crate) fn execute(
    s: &mut Session,
    plan: Rc<PlannedStmt>,
    params: Params,
) -> SqlResult<Box<dyn Execution>> {
    let has_parts = plan.parallel_mode_needed;
    let execution = teseladb_rel_exec::execute(s, plan, params)?;
    Ok(if has_parts { Box::new(Counted(execution)) } else { execution })
}
