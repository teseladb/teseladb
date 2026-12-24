//! The writes to the tables of another place. Translated from what executor/nodeModifyTable.c, `ExecBatchInsert` and
//! `ExecPendingInserts` among it, and executor/execMain.c do with `FdwRoutine` in the reference (see NOTICE).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::trigger::{TriggerOp, TriggerWhen};
use teseladb_rel_core::{Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Bitmapset, CmdType, ModifyTable, Node, OnConflictAction};

use super::list_at;
use super::route::Template;
use super::target::Target;
use super::write::{Writer, there};
use crate::foreign::{
    ForeignAccess, ForeignChange, ForeignOrder, ForeignTable, ForeignWrites, RoutedInsert,
    access_of,
};
use crate::state::{EState, Slot, SlotData};

/// What a foreign table has besides what every table a statement writes to has.
pub(super) struct Foreign {
    access: Rc<dyn ForeignAccess>,
    /// The changes made row by row.
    writes: Option<Box<dyn ForeignWrites>>,
    /// The new rows.
    adds: Option<Rc<RefCell<Batch>>>,
    /// Whether the plan below makes the whole change there.
    pub direct: bool,
}

/// The new rows of a table, which can wait to go several at once.
pub(crate) struct Batch {
    writes: Box<dyn ForeignWrites>,
    /// How many are sent at once.
    limit: usize,
    waiting: Vec<Row>,
    can_set_tag: bool,
    /// Whether a trigger of the table the statement names wants them.
    captured: bool,
}

/// The tables with rows that wait, in the order of the first of each one.
pub(crate) type Waiting = RefCell<Vec<Rc<RefCell<Batch>>>>;

impl Batch {
    /// Sends the rows that wait (`ExecBatchInsert`).
    fn send(&mut self, s: &mut Session, es: &EState) -> SqlResult<()> {
        let rows = std::mem::take(&mut self.waiting);
        let written = self.writes.insert_all(s, rows)?;
        if self.can_set_tag {
            es.processed.set(es.processed.get() + written.len() as u64);
        }
        if self.captured && !written.is_empty() {
            return Err(not_captured());
        }
        Ok(())
    }
}

/// Sends all the rows that wait, also those of other nodes of the statement (`ExecPendingInserts`).
pub(super) fn send_waiting(s: &mut Session, es: &EState) -> SqlResult<()> {
    let waiting = std::mem::take(&mut *es.waiting_there.borrow_mut());
    for batch in waiting {
        batch.borrow_mut().send(s, es)?;
    }
    Ok(())
}

#[cold]
pub(super) fn not_captured() -> SqlError {
    SqlError::unsupported("cannot collect transition tuples from child foreign tables")
}

/// What a node keeps to open the changes of its foreign tables the first time it runs.
#[derive(Default)]
pub(super) struct Orders {
    /// The columns of the rows of the plan.
    columns: Vec<Node>,
    /// What the plan has for each table, with its place.
    private: Vec<(usize, Vec<Node>)>,
}

impl Orders {
    /// Finds the foreign tables of a node.
    pub fn new(targets: &mut [Target], n: &ModifyTable, columns: &[Node]) -> SqlResult<Orders> {
        let mut private = Vec::new();
        for (at, target) in targets.iter_mut().enumerate().take(n.result_relations.len()) {
            let Some(foreign) = &mut target.foreign else { continue };
            foreign.direct = n.fdw_direct_modify_plans.contains(at);
            if !foreign.direct {
                private.push((at, list_at(&n.fdw_priv_lists, at)?.to_vec()));
            }
        }
        let columns = if private.is_empty() { Vec::new() } else { columns.to_vec() };
        Ok(Orders { columns, private })
    }

    /// Opens them.
    pub fn open(&self, s: &mut Session, es: &EState, writer: &mut Writer) -> SqlResult<()> {
        for (at, private) in &self.private {
            let user = writer.user(s, es, *at)?;
            let limit = writer.batch_limit(*at);
            let target = &mut writer.targets[*at];
            let table = table(target);
            let Some(foreign) = &mut target.foreign else { continue };
            let order = ForeignOrder::Planned { private, columns: &self.columns };
            let change = ForeignChange { table, operation: writer.operation, order, user };
            let writes = foreign.access.change(s, &change)?;
            if writer.operation == CmdType::CmdInsert {
                writer.adds(*at, writes, limit)?;
            } else {
                foreign.writes = Some(writes);
            }
        }
        Ok(())
    }
}

fn table(target: &Target) -> ForeignTable {
    ForeignTable {
        relation: target.rel.clone(),
        number: target.rti,
        updated: target.updated.clone(),
    }
}

/// Leaves out of the plan of a node what it has for the foreign tables that take no part.
pub(super) fn without(n: &mut ModifyTable, kept: &[usize]) {
    let direct = &n.fdw_direct_modify_plans;
    let places = kept.iter().enumerate().filter(|(_, from)| direct.contains(**from));
    n.fdw_direct_modify_plans = places.map(|(to, _)| to).collect::<Bitmapset>();
}

/// Fails for a foreign table whose wrapper does not do what the statement asks for, and finds the wrapper.
pub(super) fn check(s: &mut Session, rel: &Rc<Relation>, operation: CmdType) -> SqlResult<Foreign> {
    let access = access_of(s, Some(rel.oid), Oid::INVALID)?;
    let changes = access.changes(s, rel)?;
    let (what, whats, allowed) = match operation {
        CmdType::CmdInsert => ("insert into", "inserts", changes.map(|c| c.inserts)),
        CmdType::CmdDelete => ("delete from", "deletes", changes.map(|c| c.deletes)),
        CmdType::CmdUpdate => ("update", "updates", changes.map(|c| c.updates)),
        other => return Err(SqlError::internal(format!("unrecognized CmdType: {}", other as i32))),
    };
    let name = &rel.name;
    match allowed {
        None => Err(SqlError::unsupported(format!("cannot {what} foreign table \"{name}\""))),
        Some(false) => {
            let message = format!("foreign table \"{name}\" does not allow {whats}");
            Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message))
        }
        Some(true) => Ok(Foreign { access, writes: None, adds: None, direct: false }),
    }
}

impl Writer {
    /// The role that changes a table (`ExecGetResultRelCheckAsUser`): the statement says it of the one it names.
    fn user(&self, s: &Session, es: &EState, at: usize) -> SqlResult<Oid> {
        let of = if self.targets[at].root.is_some() { self.root } else { at };
        // The rows of a `COPY` come without a statement.
        let info = match self.targets[of].rti {
            0 => None,
            _ if es.stmt.rtable.is_empty() => None,
            number => es.permissions(number)?,
        };
        Ok(info.map(|info| info.check_as_user).filter(|user| user.is_valid()).unwrap_or(s.user))
    }

    /// How many rows can go at once to a table: one when something is done here with each of them.
    fn batch_limit(&self, at: usize) -> usize {
        use TriggerWhen::{After, Before};
        let target = &self.targets[at];
        let one_by_one = target.returning.is_some()
            || !target.options.is_empty()
            || [Before, After].iter().any(|when| target.fires(*when, TriggerOp::Insert));
        if one_by_one { 1 } else { usize::MAX }
    }

    /// Opens the new rows of a foreign table that the plan does not name: a partition, or the table of a `COPY`.
    pub fn open_inserts(
        &mut self,
        s: &mut Session,
        es: &EState,
        at: usize,
        template: Option<&Template>,
    ) -> SqlResult<()> {
        let limit = self.batch_limit(at);
        let user = self.user(s, es, at)?;
        let nothing = self.action == OnConflictAction::OnconflictNothing;
        let target = &mut self.targets[at];
        let table = table(target);
        let Some(foreign) = &mut target.foreign else { return Ok(()) };
        if self.operation == CmdType::CmdUpdate && (foreign.direct || foreign.writes.is_some()) {
            let name = &target.rel.name;
            let message =
                format!("cannot route tuples into foreign table to be updated \"{name}\"");
            return Err(SqlError::unsupported(message));
        }
        let (options, returning) = template.map_or((&[][..], &[][..]), Template::lists);
        let order = ForeignOrder::Routed(RoutedInsert { nothing, options, returning });
        let change = ForeignChange { table, operation: CmdType::CmdInsert, order, user };
        let writes = foreign.access.change(s, &change)?;
        self.adds(at, writes, limit)
    }

    /// Keeps what adds rows to a table.
    fn adds(&mut self, at: usize, writes: Box<dyn ForeignWrites>, limit: usize) -> SqlResult<()> {
        let limit = limit.min(writes.batch());
        let (can_set_tag, captured) = (self.can_set_tag, self.is_captured(TriggerOp::Insert));
        let batch = Batch { writes, limit, waiting: Vec::new(), can_set_tag, captured };
        self.foreign(at)?.adds = Some(Rc::new(RefCell::new(batch)));
        Ok(())
    }

    fn foreign(&mut self, at: usize) -> SqlResult<&mut Foreign> {
        let missing = || SqlError::internal("a foreign table without its wrapper");
        self.targets[at].foreign.as_mut().ok_or_else(missing)
    }

    /// Adds a row there. Gives the row as it was left, or `None` when it was left out or waits for others.
    pub fn insert_there(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        mut row: SlotData,
    ) -> SqlResult<Option<Slot>> {
        self.targets[at].generate(s, es, false, &mut row)?;
        let adds = self.foreign(at)?.adds.clone().ok_or_else(not_open)?;
        let mut batch = adds.borrow_mut();
        if batch.limit > 1 {
            if batch.waiting.len() == batch.limit {
                batch.send(s, es)?;
            } else if batch.waiting.is_empty() {
                es.waiting_there.borrow_mut().push(adds.clone());
            }
            batch.waiting.push(row.row);
            return Ok(None);
        }
        let found = batch.writes.insert(s, row.row, &plan.row)?;
        let place = batch.writes.place();
        let rel = &self.targets[at].rel;
        Ok(found.map(|row| there(rel, row, place)))
    }

    /// Changes a row there; `None` when it is not there any more.
    pub fn update_there(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        at: usize,
        plan: &Slot,
        mut row: SlotData,
    ) -> SqlResult<Option<Slot>> {
        self.targets[at].generate(s, es, true, &mut row)?;
        let writes = self.foreign(at)?.changes()?;
        let found = writes.update(s, row.row, &plan.row)?;
        let place = writes.place();
        let rel = &self.targets[at].rel;
        Ok(found.map(|row| there(rel, row, place)))
    }

    /// Takes a row away there; `None` when it is not there any more.
    pub fn delete_there(
        &mut self,
        s: &mut Session,
        at: usize,
        plan: &Slot,
    ) -> SqlResult<Option<Slot>> {
        let writes = self.foreign(at)?.changes()?;
        let found = writes.delete(s, &plan.row)?;
        let place = writes.place();
        let rel = &self.targets[at].rel;
        Ok(found.map(|row| there(rel, row, place)))
    }

    /// Ends the changes there.
    pub fn close_foreign(&mut self, s: &mut Session) -> SqlResult<()> {
        for target in &mut self.targets {
            let Some(foreign) = &mut target.foreign else { continue };
            if let Some(writes) = &mut foreign.writes {
                writes.finish(s)?;
            }
            if let Some(adds) = &foreign.adds {
                adds.borrow_mut().writes.finish(s)?;
            }
        }
        Ok(())
    }
}

impl Foreign {
    fn changes(&mut self) -> SqlResult<&mut dyn ForeignWrites> {
        Ok(self.writes.as_mut().ok_or_else(not_open)?.as_mut())
    }
}

#[cold]
fn not_open() -> SqlError {
    SqlError::internal("the change of a foreign table is not open")
}
