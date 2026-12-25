//! Translated from commands/event_trigger.c of the reference (see NOTICE) and the frame of `ProcessUtilitySlow` of
//! tcop/utility.c: the calls of the functions of the triggers.

use std::rc::Rc;

use teseladb_rel_catalog::forms::{Form, PgDatabase};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_core::fmgr::FnState;
use teseladb_rel_core::ids::pg_database;
use teseladb_rel_core::services::{Isolation, WaitPolicy};
use teseladb_rel_core::trigger::EventTriggerData;
use teseladb_rel_core::{FnCall, Oid, Session, SqlResult};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::hooks::CommandTag;

use super::define::database;
use super::{Event, has, state, supports_kind, tags, waiting};

/// Whether the triggers fire in this session.
fn enabled(s: &Session) -> bool {
    s.guc.on("event_triggers", true)
}

/// Whether a command, with its tag, has event triggers.
fn has_events(command: &Node, tag: &str) -> bool {
    let kind = match command {
        Node::GrantStmt(n) => n.objtype,
        Node::CommentStmt(n) => n.objtype,
        Node::SecLabelStmt(n) => n.objtype,
        _ => return tags::fires(tag),
    };
    supports_kind(kind)
}

/// Runs a command of the client or of a function with its triggers. The steps of a command run without this. The dispatch
/// of the session calls it for every command: those without triggers only run.
pub fn around<T>(
    s: &mut Session,
    command: &Node,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let tag = (s.slot::<CommandTag>().0)(command);
    if !has_events(command, tag) {
        return run(s);
    }
    let kept = has(s, Event::Drop)? || has(s, Event::Rewrite)? || has(s, Event::CommandEnd)?;
    if kept {
        state::begin(s);
    }
    let result = framed(s, tag, run);
    if kept {
        state::end(s);
    }
    result
}

fn framed<T>(
    s: &mut Session,
    tag: &str,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    if enabled(s) {
        let functions = waiting(s, Event::CommandStart, tag)?;
        if !functions.is_empty() {
            invoke(s, &functions, Event::CommandStart, tag)?;
            increment(s)?;
        }
    }
    let result = run(s)?;
    if enabled(s) && state::current(s).is_some_and(|q| !q.gone.is_empty()) {
        let functions = waiting(s, Event::Drop, tag)?;
        if !functions.is_empty() {
            // The functions see what the command did.
            increment(s)?;
            let in_drop = |s: &mut Session, on| {
                state::current(s).into_iter().for_each(|q| q.in_drop = on);
            };
            in_drop(s, true);
            let done = invoke(s, &functions, Event::Drop, tag);
            in_drop(s, false);
            done?;
        }
    }
    if enabled(s) && state::current(s).is_some() {
        let functions = waiting(s, Event::CommandEnd, tag)?;
        if !functions.is_empty() {
            increment(s)?;
            invoke(s, &functions, Event::CommandEnd, tag)?;
        }
    }
    Ok(result)
}

/// Tells that a command is about to write all of a table again. `reason` has the bits of `pg_event_trigger_table_rewrite_reason`.
pub fn rewrite(s: &mut Session, command: &Node, table: Oid, reason: i32) -> SqlResult<()> {
    if !enabled(s) || state::current(s).is_none() {
        return Ok(());
    }
    let tag = (s.slot::<CommandTag>().0)(command);
    let functions = waiting(s, Event::Rewrite, tag)?;
    if functions.is_empty() {
        return Ok(());
    }
    let rewriting = |s: &mut Session, what| {
        state::current(s).into_iter().for_each(|q| q.rewriting = what);
    };
    rewriting(s, Some((table, reason)));
    let done = invoke(s, &functions, Event::Rewrite, tag);
    rewriting(s, None);
    done?;
    increment(s)
}

const LOGIN: &str = "LOGIN";

/// Runs the triggers of the start of a session, in a transaction of its own. The session calls it before the first command
/// of the client. An error ends the session.
pub fn login(s: &mut Session) -> SqlResult<()> {
    if !enabled(s) || !s.database.is_valid() {
        return Ok(());
    }
    s.txn().begin(s, Isolation::ReadCommitted, false, false)?;
    match run_login(s) {
        Ok(()) => s.txn().commit(s),
        Err(error) => {
            s.txn().rollback(s)?;
            Err(error)
        }
    }
}

fn run_login(s: &mut Session) -> SqlResult<()> {
    if !database(s)?.dathasloginevt {
        return Ok(());
    }
    let functions = waiting(s, Event::Login, LOGIN)?;
    let snapshot = s.txn().statement_snapshot(s)?;
    s.txn().push_snapshot(s, snapshot);
    let done = if functions.is_empty() {
        forget_login(s)
    } else {
        invoke(s, &functions, Event::Login, LOGIN)
    };
    s.txn().pop_snapshot(s);
    done
}

/// Notes that the database has no trigger for the sessions that start.
fn forget_login(s: &mut Session) -> SqlResult<()> {
    // The last of them is gone: the next sessions do not look for them. If somebody is making one, it is left as it is.
    let id = s.database;
    if s.txn().lock_table(s, id, ACCESS_EXCLUSIVE, WaitPolicy::Skip)? && !has(s, Event::Login)? {
        let filter = [(pg_database::OID, id.into())];
        s.catalog().update_in_place(s, PgDatabase::CATALOG, &filter, &|row| {
            let row = PgDatabase::of(row)?;
            let without = |row| PgDatabase { dathasloginevt: false, ..row }.row();
            Ok(row.dathasloginevt.then(|| without(row)))
        })?;
    }
    Ok(())
}

fn invoke(s: &mut Session, functions: &[Oid], event: Event, tag: &str) -> SqlResult<()> {
    s.check_stack()?;
    let data = Rc::new(EventTriggerData { event: event.name().to_owned(), tag: tag.to_owned() });
    for (at, function) in functions.iter().enumerate() {
        if at > 0 {
            increment(s)?;
        }
        let info = s.function(*function)?;
        let state = &mut FnState { context: Some(data.clone()), ..FnState::default() };
        s.invoke(&mut FnCall { args: &[], collation: Oid::INVALID, info: &info, state })?;
    }
    Ok(())
}
