//! A plan from its start to its end. Translated from executor/execMain.c of the reference (see NOTICE).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::commands::Commands;
use teseladb_rel_core::services::{Direction, RowId, Snapshot};
use teseladb_rel_core::table_use::TablesInUse;
use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::instrument::{Measure, Report, TriggerReport};
use teseladb_rel_nodes::pipeline::{Dest, Execution, Launches, Params};
use teseladb_rel_nodes::{CmdType, Node, PlannedStmt};

use crate::current;
use crate::exchange::{Flow, Mesh, Workers};
use crate::expr::{tids_of, without_places};
use crate::instrument::{self, Firings};
use crate::modify::check_marks;
use crate::node::{PlanNode, build};
use crate::permissions::check_statement;
use crate::prune::Pruner;
use crate::sites::{Telling, keeps_rows, site_of};
use crate::state::{EState, ParamExec, Slot};
use crate::trigger;
use crate::typing::{target, target_desc};

/// That the plan about to be made ready is of a query of a foreign key, with the snapshot that has to see what it changes too.
/// The stage of the session has no place for it.
#[derive(Default)]
pub(crate) struct Checking(pub Option<Option<Snapshot>>);

/// A plan ready to run. The triggers of a query of a foreign key are left for the statement whose trigger runs it
/// (`EXEC_FLAG_SKIP_TRIGGERS`).
pub fn execute(
    s: &mut Session,
    stmt: Rc<PlannedStmt>,
    params: Params,
) -> SqlResult<Box<dyn Execution>> {
    let how = match s.slot::<Checking>().0.take() {
        Some(crosscheck) => How { crosscheck, leaves_triggers: true, ..How::default() },
        None => How::default(),
    };
    Ok(Box::new(Running::new(s, stmt, params, how)?))
}

/// How a plan runs when it is not a statement by itself.
#[derive(Default)]
pub(crate) struct How {
    /// The snapshot that has to see what it changes too, for the query of a foreign key.
    pub crosscheck: Option<Snapshot>,
    /// Whether another statement runs its triggers.
    pub leaves_triggers: bool,
    /// The part of the rows of a worker.
    pub flow: Option<Rc<Flow>>,
    /// The others, for a worker that has them.
    pub mesh: Option<Rc<Mesh>>,
}

/// A plan in execution.
pub(crate) struct Running {
    es: Rc<EState>,
    plan: PlanNode,
    desc: Rc<TupleDesc>,
    /// The columns that go out, when some are for the executor alone.
    clean: Option<Vec<usize>>,
    /// Those that can hold a `ctid` with the place of its row.
    tids: Vec<usize>,
    started: bool,
    /// Whether another statement runs its triggers.
    leaves_triggers: bool,
    /// Whether it ran before.
    ran: bool,
    /// What it uses from the first time it runs to its end.
    held: Option<Held>,
    /// What its triggers did, when it is measured.
    firings: Vec<TriggerReport>,
}

/// The tables a plan in execution uses, and the depth of its triggers when it changes rows.
struct Held {
    tables: Vec<Oid>,
    query: Option<usize>,
}

/// Whether the end of the transaction in course forgets the tables in use.
#[derive(Default)]
struct Forgets(bool);

fn use_tables(s: &mut Session, tables: &[Oid]) {
    // A plan that is dropped halfway does not say that it ended.
    if !std::mem::replace(&mut s.slot::<Forgets>().0, true) {
        let forget = |s: &mut Session, _: bool| {
            s.slot::<Forgets>().0 = false;
            s.slot::<TablesInUse>().clear();
            Ok(())
        };
        s.txn().at_end(s, Box::new(forget));
    }
    for table in tables {
        s.slot::<TablesInUse>().open(*table);
    }
}

impl Running {
    pub fn new(
        s: &mut Session,
        stmt: Rc<PlannedStmt>,
        params: Params,
        how: How,
    ) -> SqlResult<Running> {
        let measure = std::mem::take(s.slot::<Measure>());
        let purpose = std::mem::take(s.slot::<Purpose>());
        check_statement(s, &stmt)?;
        let mut es = EState::new(stmt.clone(), params);
        (es.measure, es.purpose) = (measure, purpose);
        es.crosscheck = how.crosscheck;
        es.mesh = RefCell::new(how.mesh);
        let es = Rc::new(es);
        Pruner::start(s, &es)?;
        check_marks(s, &es)?;
        // Each subquery sees the ones before it.
        for plan in &stmt.subplans {
            let node = match plan {
                Node::Null => None,
                plan => Some(Rc::new(RefCell::new(build(s, &es, plan)?))),
            };
            es.subplans.borrow_mut().push(node);
        }
        let tree = stmt
            .plan_tree
            .as_ref()
            .ok_or_else(|| SqlError::internal("a statement to execute has no plan"))?;
        let plan = es.within(how.flow, || build(s, &es, tree))?;
        let list = tree.plan().map_or(&[][..], |p| &p.targetlist);
        let mut kept = Vec::with_capacity(list.len());
        if stmt.command_type == CmdType::CmdSelect {
            for (i, entry) in list.iter().enumerate() {
                if !target(entry)?.resjunk {
                    kept.push(i);
                }
            }
        }
        let tids = tids_of(&es, list)?;
        let clean = stmt.command_type == CmdType::CmdSelect && kept.len() < list.len();
        let desc = if clean { Rc::new(target_desc(s, list, true)?) } else { plan.desc.clone() };
        let clean = clean.then_some(kept);
        Ok(Running {
            es,
            plan,
            desc,
            clean,
            tids,
            started: false,
            leaves_triggers: how.leaves_triggers,
            ran: false,
            held: None,
            firings: Vec::new(),
        })
    }

    /// Gives a value to a parameter that another part of the plan gives.
    pub fn set_param(&self, id: i32, value: ParamExec) -> SqlResult<()> {
        self.es.set_param(id, value)
    }

    /// Runs the plan to its end, with all the columns of its rows, until `see` wants no more. `bound` is how many will be
    /// asked for at most. Gives whether it got to the end.
    pub fn each(
        &mut self,
        s: &mut Session,
        bound: Option<u64>,
        see: &mut dyn FnMut(&mut Session, &Slot) -> SqlResult<bool>,
    ) -> SqlResult<bool> {
        self.hold(s)?;
        self.plan.bound(bound);
        // The others wait for the rows this worker reads for them, also when it has enough of its own.
        let feeds = self.es.exchanges.get();
        let mut left = bound.unwrap_or(u64::MAX);
        while left > 0 || feeds {
            let Some(row) = self.plan.next(s, &self.es, Direction::Forward)? else { break };
            if left == 0 {
                continue;
            }
            if !see(s, &row)? {
                return Ok(false);
            }
            left -= 1;
        }
        Ok(true)
    }

    /// Does something with the workers of each part of the plan that has them.
    fn with_workers(&self, mut work: impl FnMut(&mut Workers) -> SqlResult<()>) -> SqlResult<()> {
        let all = self.es.workers.borrow().clone();
        all.iter().try_for_each(|workers| work(&mut workers.borrow_mut()))
    }

    fn changes_rows(&self) -> bool {
        let stmt = &self.es.stmt;
        stmt.command_type != CmdType::CmdSelect || stmt.has_modifying_cte
    }

    /// Notes what the plan uses, the first time it runs.
    fn hold(&mut self, s: &mut Session) -> SqlResult<()> {
        if self.held.is_some() {
            return Ok(());
        }
        let fires = self.changes_rows() && !self.leaves_triggers;
        let query = if fires { Some(trigger::begin(s)?) } else { None };
        if self.changes_rows() || !self.es.stmt.row_marks.is_empty() {
            s.slot::<Commands>().uses();
        }
        let tables = self.es.tables();
        use_tables(s, &tables);
        self.held = Some(Held { tables, query });
        Ok(())
    }

    /// Lets go of the tables. Gives the depth of the triggers.
    fn release(&mut self, s: &mut Session) -> Option<usize> {
        let held = self.held.take()?;
        for table in held.tables {
            s.slot::<TablesInUse>().close(table);
        }
        held.query
    }

    /// Ends the scans of other places that are open.
    fn close_there(&self, s: &mut Session) -> SqlResult<()> {
        let open = self.es.open_there.take();
        open.iter().try_for_each(|scan| scan.borrow_mut().finish(s))
    }

    /// Runs to their end the parts of a `WITH` that change rows (`ExecPostprocessPlan`).
    fn complete(&self, s: &mut Session) -> SqlResult<()> {
        let nodes = self.es.subplans.borrow().clone();
        // The last ones read the ones before them.
        for (plan, node) in self.es.stmt.subplans.iter().zip(nodes).rev() {
            let (Node::ModifyTable(n), Some(node)) = (plan, node) else { continue };
            if n.can_set_tag {
                continue;
            }
            while node.borrow_mut().next(s, &self.es, Direction::Forward)?.is_some() {}
        }
        Ok(())
    }

    /// Does a part of its work with its triggers measured, if that was asked for.
    fn measured<T>(
        &mut self,
        s: &mut Session,
        work: impl FnOnce(&mut Self, &mut Session) -> T,
    ) -> T {
        let firings = self.es.measure.on.then(|| std::mem::take(&mut self.firings));
        let outer = std::mem::replace(s.slot::<Firings>(), Firings(firings));
        let done = work(self, s);
        self.firings = std::mem::replace(s.slot::<Firings>(), outer).0.unwrap_or_default();
        done
    }

    fn rows(
        &mut self,
        s: &mut Session,
        forward: bool,
        count: u64,
        dest: &mut dyn Dest,
    ) -> SqlResult<u64> {
        let stmt = self.es.stmt.clone();
        let selects = stmt.command_type == CmdType::CmdSelect;
        if (selects || stmt.has_returning) && !std::mem::replace(&mut self.started, true) {
            dest.start(s, &self.desc)?;
        }
        let asked = std::mem::take(&mut s.slot::<Telling>().asked);
        let tells =
            asked && self.clean.is_none() && stmt.plan_tree.as_ref().is_some_and(keeps_rows);
        let direction = if forward { Direction::Forward } else { Direction::Backward };
        let mut given = 0;
        while let Some(slot) = self.plan.next(s, &self.es, direction)? {
            let slot = without_places(slot, &self.tids);
            given += u64::from(selects);
            if tells {
                s.slot::<Telling>().row = site_of(&slot);
            }
            let more = match &self.clean {
                Some(kept) => {
                    let row = Row(kept.iter().map(|i| slot.row.0[*i].clone()).collect());
                    dest.row(s, &row)?
                }
                None => dest.row(s, &slot.row)?,
            };
            if !more || (count != 0 && given == count) {
                break;
            }
        }
        Ok(if selects { given } else { self.es.processed.get() })
    }
}

impl Execution for Running {
    fn desc(&self) -> Rc<TupleDesc> {
        self.desc.clone()
    }

    fn run(
        &mut self,
        s: &mut Session,
        forward: bool,
        count: u64,
        dest: &mut dyn Dest,
    ) -> SqlResult<u64> {
        self.hold(s)?;
        // One that may stop halfway cannot leave the workers waiting.
        let first = !std::mem::replace(&mut self.ran, true);
        self.es.parallel.set(self.es.stmt.parallel_mode_needed && first && count == 0);
        let mut done = self.measured(s, |this, s| this.rows(s, forward, count, dest));
        if self.es.parallel.replace(false) && done.is_ok() {
            done = self.with_workers(|w| w.stop(s)).and(done);
        }
        if done.is_err() {
            self.with_workers(|w| {
                w.cancel();
                Ok(())
            })?;
            self.release(s);
        }
        done
    }

    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        let changes = self.held.is_some() && self.changes_rows();
        let done = if changes { self.measured(s, |this, s| this.complete(s)) } else { Ok(()) };
        if done.is_err() {
            self.release(s);
            return done;
        }
        // The tables are still in use while the triggers of the statement run.
        let query = self.held.as_ref().and_then(|h| h.query);
        let done = self.measured(s, |_, s| query.map_or(Ok(()), |query| trigger::end(s, query)));
        let done = done.and_then(|()| self.close_there(s));
        self.release(s);
        done
    }

    fn current_row(
        &self,
        s: &mut Session,
        cursor: &str,
        table: Oid,
        on_row: bool,
    ) -> SqlResult<Option<RowId>> {
        current::current_row(s, &self.es, &self.plan, (cursor, on_row), table)
    }

    fn launches(&self) -> Launches {
        self.es.launches.get()
    }

    fn report(&self) -> Report {
        instrument::report(&self.es, &self.plan, self.firings.clone())
    }
}
