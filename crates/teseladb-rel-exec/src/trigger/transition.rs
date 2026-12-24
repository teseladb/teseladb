//! The rows a statement takes away and leaves, for the triggers that name them. Translated from the transition tables of
//! commands/trigger.c of the reference (see NOTICE).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::trigger::TriggerOp;
use teseladb_rel_core::{Oid, Row, Session, SqlResult};
use teseladb_rel_nodes::CmdType;

use super::{Triggers, queue};

/// What the statements of a query share for a table and an event (`AfterTriggersTableData`).
#[derive(Debug)]
pub(super) struct TableData {
    pub relation: Oid,
    pub op: TriggerOp,
    /// Whether the triggers before the statement ran.
    pub before_done: Cell<bool>,
    /// Where the events of the triggers after the statement start in the list of the query, once they are there.
    pub after: Cell<Option<usize>>,
    /// Whether a trigger has read its rows: no more are added.
    pub closed: Cell<bool>,
    old: RefCell<Rc<Vec<Row>>>,
    new: RefCell<Rc<Vec<Row>>>,
}

impl TableData {
    pub fn new(relation: Oid, op: TriggerOp) -> TableData {
        TableData {
            relation,
            op,
            before_done: Cell::default(),
            after: Cell::default(),
            closed: Cell::default(),
            old: RefCell::default(),
            new: RefCell::default(),
        }
    }

    /// The rows taken away, for a trigger that names them.
    pub fn old_rows(&self) -> Rc<Vec<Row>> {
        self.closed.set(true);
        self.old.borrow().clone()
    }

    /// The rows left.
    pub fn new_rows(&self) -> Rc<Vec<Row>> {
        self.closed.set(true);
        self.new.borrow().clone()
    }
}

/// Where a statement leaves the rows of one kind of event.
struct Kept {
    table: Rc<TableData>,
    old: bool,
    new: bool,
}

/// Where a statement leaves its rows (`TransitionCaptureState`).
pub(crate) struct Capture(Vec<Kept>);

impl Capture {
    /// `None` when no trigger of the table names the rows of the statement (`MakeTransitionCaptureState`).
    pub fn new(
        s: &mut Session,
        triggers: &Triggers,
        relation: Oid,
        command: CmdType,
    ) -> SqlResult<Option<Capture>> {
        let mut kept = Vec::new();
        for (op, of) in [
            (TriggerOp::Insert, CmdType::CmdInsert),
            (TriggerOp::Update, CmdType::CmdUpdate),
            (TriggerOp::Delete, CmdType::CmdDelete),
        ] {
            if command != of && command != CmdType::CmdMerge {
                continue;
            }
            let (old, new) = triggers.names_rows(op);
            if old || new {
                kept.push(Kept { table: queue::table_of(s, relation, op)?, old, new });
            }
        }
        Ok(if kept.is_empty() { None } else { Some(Capture(kept)) })
    }

    fn of(&self, op: TriggerOp) -> Option<&Kept> {
        self.0.iter().find(|k| k.table.op == op)
    }

    pub(super) fn table(&self, op: TriggerOp) -> Option<Rc<TableData>> {
        self.of(op).map(|k| k.table.clone())
    }

    /// Whether some rows of an event are kept.
    pub fn keeps(&self, op: TriggerOp) -> bool {
        self.of(op).is_some()
    }

    /// Whether the rows an event takes away are kept.
    pub fn keeps_old(&self, op: TriggerOp) -> bool {
        self.of(op).is_some_and(|k| k.old)
    }

    /// Keeps a row taken away. It is one of the table the statement names.
    pub fn add_old(&self, op: TriggerOp, row: impl FnOnce() -> Row) {
        if let Some(kept) = self.of(op).filter(|k| k.old) {
            Rc::make_mut(&mut kept.table.old.borrow_mut()).push(row());
        }
    }

    /// Keeps a row left.
    pub fn add_new(&self, op: TriggerOp, row: impl FnOnce() -> Row) {
        if let Some(kept) = self.of(op).filter(|k| k.new) {
            Rc::make_mut(&mut kept.table.new.borrow_mut()).push(row());
        }
    }
}
