//! The rows of another place. Translated from executor/nodeForeignscan.c of the reference (see NOTICE).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::services::{Direction, RowId};
use teseladb_rel_core::{Datum, Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::explain::Purpose;
use teseladb_rel_nodes::{Bitmapset, CmdType, ForeignScan};

use super::append_async::is_asynchronous;
use super::build::left;
use super::scan::{Rows, ScanNode, place_of};
use super::{ExecNode, Place, PlanNode};
use crate::expr::{Context, Env, Program, passes};
use crate::foreign::{ForeignAccess, ForeignCall, ForeignRow, NOWHERE, ScanThere, access_of};
use crate::state::{EState, Slot, System};
use crate::typing::target_desc;

struct Remote {
    plan: Rc<ForeignScan>,
    relation: Option<Rc<Relation>>,
    /// The table that is changed there whole.
    changed: Option<Rc<Relation>>,
    counted: bool,
    access: Rc<dyn ForeignAccess>,
    parameters: Vec<Program>,
    recheck: Option<Program>,
    /// The plan that joins again the rows of a join made in the other place, for a second look at a changed row.
    outer: Option<PlanNode>,
    rows: Option<ScanThere>,
}

impl Remote {
    fn values(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Vec<Option<Datum>>> {
        let cx = Context::new(es);
        self.parameters.iter_mut().map(|p| p.eval(s, &cx)).collect()
    }

    fn open(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<()> {
        let parameters = self.values(s, es)?;
        let own = self.plan.check_as_user;
        let user = if own.is_valid() { own } else { s.user };
        let relation = self.relation.as_ref();
        let changed = self.changed.as_ref();
        let parameters = &parameters;
        let call = ForeignCall {
            plan: &self.plan,
            relation,
            changed,
            user,
            parameters,
            range: &es.stmt.rtable,
            asynchronous: is_asynchronous(es, &self.plan.scan.plan),
        };
        let rows = Rc::new(RefCell::new(self.access.open(s, &call)?));
        es.open_there.borrow_mut().push(rows.clone());
        self.rows = Some(rows);
        Ok(())
    }

    fn slot(&self, found: ForeignRow) -> Slot {
        let Some(rel) = &self.relation else { return Slot::new(found.row) };
        let system = System {
            id: RowId(Rc::from([])),
            ctid: found.ctid.unwrap_or(NOWHERE),
            xmin: 0,
            xmax: 0,
            table: rel.oid,
            bare: false,
        };
        Slot::with_system(found.row, system)
    }
}

impl Rows for Remote {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        if direction == Direction::Backward {
            return Err(SqlError::internal("a foreign scan does not go backward"));
        }
        // The second look at a row changes nothing.
        if self.changed.is_some() && es.recheck.borrow().is_some() {
            return Ok(None);
        }
        if self.rows.is_none() {
            self.open(s, es)?;
        }
        let rows = self.rows.as_ref().ok_or_else(|| SqlError::internal("the scan is not open"))?;
        let mut rows = rows.borrow_mut();
        let mut found = rows.next(s)?;
        if self.changed.is_some() {
            if found.is_none() && !std::mem::replace(&mut self.counted, true) {
                es.processed.set(es.processed.get() + rows.changed());
            }
            *es.changed_there.borrow_mut() = found
                .as_mut()
                .and_then(|row| Some((row.changed.take()?, row.ctid.unwrap_or(NOWHERE))));
        }
        drop(rows);
        Ok(found.map(|row| self.slot(row)))
    }

    fn recheck(&mut self, s: &mut Session, es: &Rc<EState>, row: &Slot) -> SqlResult<bool> {
        if let Some(outer) = &mut self.outer {
            // The join is made again with the rows of the second look.
            return Ok(outer.next(s, es, Direction::Forward)?.is_some());
        }
        let cx = Context::new(es);
        passes(&mut self.recheck, s, &cx.scan(row))
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        if let Some(outer) = &mut self.outer {
            outer.rescan(s, es, changed)?;
        }
        if self.rows.is_none() {
            return Ok(());
        }
        let parameters = self.values(s, es)?;
        let is_changed = !changed.is_empty();
        match &self.rows {
            Some(rows) => rows.borrow_mut().restart(s, &parameters, is_changed),
            None => Ok(()),
        }
    }

    fn asynchronous(&self) -> Option<ScanThere> {
        self.rows.clone()
    }

    fn place_in(&self, _: &EState, table: Oid, last: &Place) -> Option<Place> {
        self.relation.as_ref().and_then(|rel| place_of(rel.oid, table, last))
    }
}

/// The node of a `ForeignScan` (`ExecInitForeignScan`).
pub(super) fn foreign(
    s: &mut Session,
    es: &Rc<EState>,
    n: &ForeignScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let relation = match n.scan.scanrelid {
        0 => None,
        table => Some(es.scanned(s, table)?),
    };
    let changed = match n.operation {
        CmdType::CmdSelect | CmdType::CmdUnknown => None,
        _ => Some(es.relation(s, n.result_relation)?),
    };
    let access = access_of(s, relation.as_ref().map(|rel| rel.oid), n.fs_server)?;
    let desc = match &relation {
        Some(rel) if n.fdw_scan_tlist.is_empty() => rel.desc.clone(),
        _ => Rc::new(target_desc(s, &n.fdw_scan_tlist, false)?),
    };
    let env = Env { scan: Some(desc.clone()), ..Env::new(es) };
    let recheck = Program::qual(s, &env, &n.fdw_recheck_quals)?;
    let env = Env::new(es);
    let parameters =
        n.fdw_exprs.iter().map(|e| Program::new(s, &env, e)).collect::<SqlResult<_>>()?;
    let mut rows = Remote {
        plan: Rc::new(n.clone()),
        relation,
        changed,
        counted: false,
        access,
        parameters,
        recheck,
        outer: left(s, es, &n.scan.plan)?,
        rows: None,
    };
    // What cannot be opened is told before the first row is asked for. The parameters have no value yet, and a change is made
    // when it is run. Nothing is opened for a plan that is only shown.
    if es.purpose == Purpose::Run && rows.parameters.is_empty() && rows.changed.is_none() {
        rows.open(s, es)?;
    }
    Ok(Box::new(ScanNode::new(s, es, &n.scan, desc, rows)?))
}
