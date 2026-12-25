//! Translated from commands/portalcmds.c of the reference (see NOTICE): `DECLARE`, `FETCH`, `MOVE` and `CLOSE`, and the
//! rows of a cursor that outlives its transaction.

use std::rc::Rc;

use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::services::RowId;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::pipeline::{Dest, Params, Pipeline};
use teseladb_rel_nodes::{
    CURSOR_OPT_HOLD, CURSOR_OPT_NO_SCROLL, CURSOR_OPT_SCROLL, CmdType, DeclareCursorStmt,
    FetchStmt, Node, PlannedStmt,
};

use teseladb_rel_parse::jumble::identify;
use teseladb_rel_txn::xact::block;

use super::run::{read_all, rewind};
use super::{Completion, Definition, Kept, Portal, Same, Status, Strategy};
use crate::links;

fn named(name: Option<&String>) -> SqlResult<&str> {
    name.map(String::as_str).filter(|n| !n.is_empty()).ok_or_else(|| {
        SqlError::new(states::INVALID_CURSOR_NAME, "invalid cursor name: must not be empty")
    })
}

pub(crate) fn undefined(name: &str) -> SqlError {
    SqlError::new(states::UNDEFINED_CURSOR, format!("cursor \"{name}\" does not exist"))
}

/// The options of a cursor, with how it moves: unless it says it, as its plan allows.
pub(super) fn moves(
    s: &mut Session,
    options: i32,
    statements: &[Rc<PlannedStmt>],
) -> SqlResult<i32> {
    if options & (CURSOR_OPT_SCROLL | CURSOR_OPT_NO_SCROLL) != 0 {
        return Ok(options);
    }
    let backward = links::of(s).reads_backward;
    let tree = match statements {
        [plan] if plan.command_type != CmdType::CmdUtility && plan.row_marks.is_empty() => {
            plan.plan_tree.as_ref()
        }
        _ => None,
    };
    let scrolls = match tree {
        Some(tree) => backward(s, tree)?,
        None => false,
    };
    Ok(options | if scrolls { CURSOR_OPT_SCROLL } else { CURSOR_OPT_NO_SCROLL })
}

/// `DECLARE`.
pub fn open(
    s: &mut Session,
    command: &DeclareCursorStmt,
    text: &str,
    params: Params,
    top_level: bool,
) -> SqlResult<()> {
    let name = named(command.portalname.as_ref())?;
    if command.options & CURSOR_OPT_HOLD == 0 {
        block::require_transaction_block(s, top_level, "DECLARE CURSOR")?;
    } else if s.slot::<SecurityContext>().restricted {
        let message = "cannot create a cursor WITH HOLD within security-restricted operation";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    let wrong = || SqlError::internal("non-SELECT statement in DECLARE CURSOR");
    let Some(Node::Query(query)) = &command.query else { return Err(wrong()) };
    let stages = *s.slot::<Pipeline>();
    let mut query = (**query).clone();
    identify(s, &mut query, text)?;
    let mut queries = (stages.rewrite)(s, query)?;
    let query = match (queries.pop(), queries.is_empty()) {
        (Some(query), true) if query.command_type == CmdType::CmdSelect => query,
        _ => return Err(wrong()),
    };
    let plan = (stages.plan)(s, query, command.options, Some(params.clone()))?;
    let statements = vec![Rc::new(plan)];
    let options = moves(s, command.options, &statements)?;
    let definition = Definition {
        text: Rc::from(text),
        tag: "SELECT",
        statements,
        params,
        options,
        visible: true,
        ..Definition::default()
    };
    let portal = super::create(s, name, Same::Fail, definition)?;
    super::start(s, &portal)
}

/// `FETCH` and `MOVE`.
pub fn fetch(s: &mut Session, command: &FetchStmt, dest: &mut dyn Dest) -> SqlResult<Completion> {
    let name = named(command.portalname.as_ref())?;
    let portal = super::get(s, name).ok_or_else(|| undefined(name))?;
    let (tag, dest) = if command.ismove { ("MOVE", None) } else { ("FETCH", Some(dest)) };
    let rows = super::run_fetch(s, &portal, command.direction, command.how_many, dest)?;
    Ok(Completion::new(tag, rows))
}

/// `CLOSE`, of one or of all.
pub fn close(s: &mut Session, name: Option<&String>) -> SqlResult<()> {
    if name.is_none() {
        return super::drop_all(s);
    }
    let name = named(name)?;
    let portal = super::get(s, name).ok_or_else(|| undefined(name))?;
    super::drop_portal(s, &portal)
}

/// The row of a table where a cursor is, for `WHERE CURRENT OF` (`execCurrentOf`); `None` when its row comes from another
/// table.
pub fn current_row(s: &mut Session, name: &str, table: Oid) -> SqlResult<Option<RowId>> {
    let portal = super::get(s, name).ok_or_else(|| undefined(name))?;
    let wrong = |what: &str| {
        SqlError::new(states::INVALID_CURSOR_STATE, format!("cursor \"{name}\" is {what}"))
    };
    if portal.strategy.get() != Strategy::OneSelect {
        return Err(wrong("not a SELECT query"));
    }
    let Some(execution) = portal.execution.take() else {
        return Err(wrong("held from a previous transaction"));
    };
    let on_row = !portal.at_start.get() && !portal.at_end.get();
    let row = execution.current_row(s, name, table, on_row);
    portal.execution.replace(Some(execution));
    row
}

/// Keeps the rows of a cursor, which stays where it was.
pub(super) fn persist(s: &mut Session, portal: &Portal) -> SqlResult<()> {
    if portal.kept.borrow().is_some() {
        return Ok(());
    }
    portal.activate(s)?;
    let result = persist_active(s, portal);
    match &result {
        Ok(()) => portal.status.set(Status::Ready),
        Err(_) => portal.fail(),
    }
    result
}

fn persist_active(s: &mut Session, portal: &Portal) -> SqlResult<()> {
    let (start, end, position) =
        (portal.at_start.get(), portal.at_end.get(), portal.position.get());
    let scrolls = portal.options & CURSOR_OPT_SCROLL != 0;
    let mut kept = Kept::new(s);
    // One that goes only forward keeps the rows that are left.
    if scrolls {
        rewind(s, portal)?;
    }
    if scrolls || !end {
        read_all(s, portal, &mut kept)?;
    }
    portal.cleanup(s)?;
    match end {
        true => kept.end(s)?,
        false if scrolls => kept.skip(s, position)?,
        false => {}
    }
    portal.kept.replace(Some(kept));
    portal.at_start.set(start);
    portal.at_end.set(end);
    portal.position.set(position);
    Ok(())
}
