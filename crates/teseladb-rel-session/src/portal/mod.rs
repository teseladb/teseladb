//! Translated from utils/mmgr/portalmem.c of the reference (see NOTICE): the portals of a session, which are statements in
//! execution that a client or a cursor reads by parts.

mod cursor;
mod kept;
mod run;
mod store;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::services::Snapshot;
use teseladb_rel_core::{HashMap, Session, Severity, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::pipeline::{Execution, Params};
use teseladb_rel_nodes::{CURSOR_OPT_HOLD, CURSOR_OPT_NO_SCROLL, PlannedStmt};

pub(crate) use cursor::undefined;
pub use cursor::{close, current_row, fetch, open};
pub use kept::{portals, reserve};
pub use run::{ALL, Completion, run, run_fetch, set_formats, start};
pub(crate) use run::{Nowhere, Shape, at_some_snapshot, strategy, targets, with_snapshot};
use store::Kept;

use crate::node::activity;

/// What a portal is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// It is being made.
    #[default]
    New,
    /// It can be run.
    Ready,
    /// It is running.
    Active,
    /// It ended.
    Done,
    /// It failed and can only be closed.
    Failed,
}

/// How a portal gives its rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Strategy {
    /// One query, which gives its rows as they are asked for.
    OneSelect,
    /// One that changes rows and gives some: it runs whole the first time and its rows are kept.
    OneReturning,
    /// A query with a change inside, the same.
    OneModWith,
    /// A command that gives rows, the same.
    UtilitySelect,
    /// Anything else, which runs whole.
    #[default]
    Multi,
}

/// A portal.
pub struct Portal {
    /// Its name; that of a client may be empty.
    pub name: Rc<str>,
    /// The prepared statement it comes from.
    pub prepared: Option<String>,
    /// The text.
    pub text: Rc<str>,
    /// The tag of its command; empty for a text without any.
    pub tag: &'static str,
    /// Its plans.
    pub statements: Vec<Rc<PlannedStmt>>,
    /// The parameters.
    pub params: Params,
    /// `CURSOR_OPT_*`.
    pub options: i32,
    /// Whether `pg_cursors` shows it.
    pub visible: bool,
    /// When it was made.
    pub created: i64,
    strategy: Cell<Strategy>,
    status: Cell<Status>,
    /// How deep the transaction that made it is; 0 once it outlived it.
    depth: Cell<usize>,
    /// How deep the last transaction it ran in is.
    active_depth: Cell<usize>,
    desc: RefCell<Option<Rc<TupleDesc>>>,
    formats: RefCell<Rc<[i16]>>,
    execution: RefCell<Option<Box<dyn Execution>>>,
    snapshot: RefCell<Option<Snapshot>>,
    kept: RefCell<Option<Kept>>,
    completion: RefCell<Option<Completion>>,
    at_start: Cell<bool>,
    at_end: Cell<bool>,
    position: Cell<u64>,
    pinned: Cell<bool>,
    /// Whether it only keeps the name of a cursor whose statement is being planned.
    is_reserved: Cell<bool>,
    /// Whether its rows are kept because its procedure ended the transaction.
    auto_held: Cell<bool>,
}

/// What a portal is made of.
#[derive(Default)]
#[allow(missing_docs)]
pub struct Definition {
    pub prepared: Option<String>,
    pub text: Rc<str>,
    pub tag: &'static str,
    pub statements: Vec<Rc<PlannedStmt>>,
    pub params: Params,
    pub options: i32,
    pub visible: bool,
}

#[derive(Default)]
struct Portals {
    named: HashMap<Rc<str>, Rc<Portal>>,
    unnamed: u32,
}

impl Portal {
    /// The columns it gives, or `None` when it gives no rows.
    pub fn desc(&self) -> Option<Rc<TupleDesc>> {
        self.desc.borrow().clone()
    }

    /// 0 text, 1 binary, for each column.
    pub fn formats(&self) -> Rc<[i16]> {
        self.formats.borrow().clone()
    }

    /// Whether it has given nothing yet.
    pub(crate) fn is_at_start(&self) -> bool {
        self.at_start.get()
    }

    /// What it is doing.
    pub fn status(&self) -> Status {
        self.status.get()
    }

    /// Whether nothing was read from it.
    pub fn at_start(&self) -> bool {
        self.at_start.get()
    }

    /// The statement that gives its rows.
    pub fn primary(&self) -> Option<&Rc<PlannedStmt>> {
        self.statements.iter().find(|p| p.can_set_tag)
    }

    /// Frees what it runs. If it did not fail, what waits for the end of the statement is done first.
    fn cleanup(&self, s: &mut Session) -> SqlResult<()> {
        self.snapshot.take();
        match self.execution.take() {
            Some(mut execution) if self.status.get() != Status::Failed => {
                activity::with_text(s, &self.text, |s| execution.finish(s))
            }
            _ => Ok(()),
        }
    }

    fn fail(&self) {
        self.status.set(Status::Failed);
        self.execution.take();
        self.snapshot.take();
    }

    /// Fails if it cannot run, and marks it as running.
    fn activate(&self, s: &mut Session) -> SqlResult<()> {
        if self.status.get() != Status::Ready {
            let message = format!("portal \"{}\" cannot be run", self.name);
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
        }
        self.status.set(Status::Active);
        self.active_depth.set(s.txn().depth(s));
        Ok(())
    }
}

/// The portal of a name.
pub fn get(s: &mut Session, name: &str) -> Option<Rc<Portal>> {
    s.slot::<Portals>().named.get(name).cloned()
}

/// The portals, by name.
pub fn all(s: &mut Session) -> Vec<Rc<Portal>> {
    let mut all: Vec<_> = s.slot::<Portals>().named.values().cloned().collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// What to do with a portal of the same name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Same {
    /// Fail.
    Fail,
    /// Close it.
    Replace,
}

/// Makes a portal.
pub fn create(
    s: &mut Session,
    name: &str,
    same: Same,
    definition: Definition,
) -> SqlResult<Rc<Portal>> {
    if let Some(old) = get(s, name) {
        if same == Same::Fail {
            let message = format!("cursor \"{name}\" already exists");
            return Err(SqlError::new(states::DUPLICATE_CURSOR, message));
        }
        drop_portal(s, &old)?;
    }
    let depth = s.txn().depth(s);
    let Definition { prepared, text, tag, statements, params, options, visible } = definition;
    let portal = Rc::new(Portal {
        name: Rc::from(name),
        prepared,
        text,
        tag,
        statements,
        params,
        options: if options == 0 { CURSOR_OPT_NO_SCROLL } else { options },
        visible,
        created: s.env().statement_start(),
        strategy: Cell::default(),
        status: Cell::default(),
        depth: Cell::new(depth),
        active_depth: Cell::new(depth),
        desc: RefCell::default(),
        formats: RefCell::new(Rc::from([])),
        execution: RefCell::default(),
        snapshot: RefCell::default(),
        kept: RefCell::default(),
        completion: RefCell::default(),
        at_start: Cell::new(true),
        at_end: Cell::new(true),
        position: Cell::default(),
        pinned: Cell::default(),
        is_reserved: Cell::default(),
        auto_held: Cell::default(),
    });
    s.slot::<Portals>().named.insert(portal.name.clone(), portal.clone());
    Ok(portal)
}

/// Makes a portal with a name nobody uses.
pub fn create_unnamed(s: &mut Session, definition: Definition) -> SqlResult<Rc<Portal>> {
    loop {
        let portals = s.slot::<Portals>();
        portals.unnamed = portals.unnamed.wrapping_add(1);
        let name = format!("<unnamed portal {}>", portals.unnamed);
        if get(s, &name).is_none() {
            return create(s, &name, Same::Fail, definition);
        }
    }
}

/// Closes a portal.
pub fn drop_portal(s: &mut Session, portal: &Rc<Portal>) -> SqlResult<()> {
    let refused = |message| Err(SqlError::new(states::INVALID_CURSOR_STATE, message));
    let name = &portal.name;
    if portal.pinned.get() {
        return refused(format!("cannot drop pinned portal \"{name}\""));
    }
    match portal.status.get() {
        Status::New => {
            return refused(format!("cannot drop portal \"{name}\" while it is being set up"));
        }
        Status::Active => return refused(format!("cannot drop active portal \"{name}\"")),
        _ => {}
    }
    // If its end fails, the undoing of the transaction closes it.
    portal.cleanup(s)?;
    forget(s, portal);
    Ok(())
}

/// Closes every portal that is not in use.
pub fn drop_all(s: &mut Session) -> SqlResult<()> {
    for portal in all(s) {
        if !matches!(portal.status.get(), Status::Active | Status::New) {
            drop_portal(s, &portal)?;
        }
    }
    Ok(())
}

fn forget(s: &mut Session, portal: &Rc<Portal>) {
    let named = &mut s.slot::<Portals>().named;
    if named.get(&portal.name).is_some_and(|p| Rc::ptr_eq(p, portal)) {
        named.remove(&portal.name);
    }
}

/// Keeps a portal from being closed while a loop of a function reads it.
pub fn pin(portal: &Portal, pinned: bool) -> SqlResult<()> {
    if portal.pinned.replace(pinned) == pinned {
        let state = if pinned { "already" } else { "not" };
        return Err(SqlError::internal(format!("portal {state} pinned")));
    }
    Ok(())
}

/// Before a transaction commits: keeps the rows of the cursors `WITH HOLD` and closes the others.
pub(crate) fn before_commit(s: &mut Session, prepares: bool) -> SqlResult<()> {
    for portal in all(s) {
        if portal.pinned.get() && !portal.auto_held.get() {
            return Err(SqlError::internal("cannot commit while a portal is pinned"));
        }
        match portal.status.get() {
            // The one of the `COMMIT` itself.
            Status::Active => {
                portal.snapshot.take();
            }
            _ if portal.depth.get() == 0 => {}
            Status::Ready if portal.options & CURSOR_OPT_HOLD != 0 => {
                if prepares {
                    return Err(SqlError::unsupported(
                        "cannot PREPARE a transaction that has created a cursor WITH HOLD",
                    ));
                }
                hold(s, &portal)?;
            }
            _ => drop_portal(s, &portal)?,
        }
    }
    Ok(())
}

/// Keeps the rows of a portal, which is no longer of any transaction.
fn hold(s: &mut Session, portal: &Portal) -> SqlResult<()> {
    cursor::persist(s, portal)?;
    portal.depth.set(0);
    portal.active_depth.set(0);
    Ok(())
}

/// Before a procedure ends its transaction: keeps the rows of the cursors that its loops read.
pub(crate) fn hold_pinned(s: &mut Session) -> SqlResult<()> {
    for portal in all(s) {
        if !portal.pinned.get() || portal.auto_held.get() {
            continue;
        }
        if portal.strategy.get() != Strategy::OneSelect {
            let message =
                "cannot perform transaction commands inside a cursor loop that is not read-only";
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
        }
        if portal.status.get() != Status::Ready {
            return Err(SqlError::internal("pinned portal is not ready to be auto-held"));
        }
        hold(s, &portal)?;
        portal.auto_held.set(true);
    }
    Ok(())
}

/// After the error of a statement: closes the cursors that the loops of its procedures read.
pub(crate) fn after_error(s: &mut Session) -> SqlResult<()> {
    for portal in all(s) {
        if portal.auto_held.get() {
            portal.pinned.set(false);
            drop_portal(s, &portal)?;
        }
    }
    Ok(())
}

/// After a transaction was undone: closes what it made.
pub(crate) fn after_rollback(s: &mut Session) {
    for portal in all(s) {
        if portal.depth.get() == 0 {
            continue;
        }
        if portal.status.get() == Status::Active {
            portal.execution.take();
            portal.snapshot.take();
            continue;
        }
        portal.fail();
        portal.pinned.set(false);
        forget(s, &portal);
    }
}

/// After a transaction inside another joined it.
pub(crate) fn after_sub_commit(s: &mut Session, depth: usize) {
    for portal in all(s) {
        for of in [&portal.depth, &portal.active_depth] {
            if of.get() == depth {
                of.set(depth - 1);
            }
        }
    }
}

/// After a transaction inside another was undone.
pub(crate) fn after_sub_abort(s: &mut Session, depth: usize) {
    for portal in all(s) {
        if portal.depth.get() == depth {
            portal.fail();
            portal.pinned.set(false);
            forget(s, &portal);
        } else if portal.active_depth.get() == depth {
            portal.active_depth.set(depth - 1);
            // What it read may be of the transaction undone.
            if portal.status.get() == Status::Active {
                portal.fail();
            }
        }
    }
}

/// The warning of a cursor that is closed because another takes its name.
pub fn closing(name: &str) -> SqlError {
    let message = format!("closing existing cursor \"{name}\"");
    SqlError::message(Severity::Warning, states::DUPLICATE_CURSOR, message)
}
