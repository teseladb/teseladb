//! Translated from the main loop of tcop of the reference (see NOTICE): what a session does with each message of its
//! client. The node reads the messages, and calls [`handle`] with each one on the thread of a statement.

mod checkpoint;
mod extended;
mod fastpath;
mod logged;
pub(crate) mod output;
mod params;
mod simple;
pub(crate) mod simple_rows;
pub(crate) mod tag;
#[cfg(test)]
mod tests;
mod trees;
pub mod utility;
mod wait;

use teseladb_rel_core::services::SchemaInUse;
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, PlannedStmt, TransactionStmtKind};
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::message::Body;
use teseladb_sqlwire::rel::out::{self, Status};
use teseladb_sqlwire::rel::tag as message;

use teseladb_rel_txn::xact::block;

use crate::logical::sender::{self, Sender};
use crate::node::{self, activity, leases};
use crate::{channel, logical, temporary};

pub use tag::of as command_tag;
pub use utility::install;

/// What the node does after a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow {
    /// Wait for the next one.
    Next,
    /// Close the connection.
    End,
}

/// What the loop keeps between messages.
#[derive(Debug, Default)]
pub(crate) struct State {
    /// Whether the statement in course has its transaction.
    started: bool,
    /// Whether a statement of the extended protocol ran since the last `Sync`.
    pipelining: bool,
    /// Whether what ran has to be committed at once.
    commit_at_once: bool,
    /// Whether the messages are skipped, after an error, until the next `Sync`.
    ignores: bool,
    /// Whether the message is of the extended protocol, whose errors skip what follows.
    extended: bool,
}

/// Before a statement: starts its transaction and the count of its time.
fn start_command(s: &mut Session) -> SqlResult<()> {
    leases::start(s);
    if !s.slot::<State>().started {
        if !block::is_transaction_block(s) {
            logged::begin(s);
        }
        block::start_transaction_command(s)?;
        s.slot::<State>().started = true;
    } else if s.slot::<State>().pipelining {
        // The statements up to a `Sync` are one transaction.
        block::begin_implicit_transaction_block(s);
    }
    let timeout = s.guc.int("statement_timeout", 0);
    channel::of(s)?.limit_statement(timeout * 1000);
    Ok(())
}

/// Starts the transaction of a session that has no client, unless it has one: what it does has no limit of time.
pub(crate) fn begin(s: &mut Session) -> SqlResult<()> {
    start_command(s)?;
    channel::of(s)?.unlimit_statement();
    Ok(())
}

/// Commits that transaction, if there is one.
pub(crate) fn finish(s: &mut Session) -> SqlResult<()> {
    finish_command(s)
}

/// Whether that transaction is in course.
pub(crate) fn is_started(s: &mut Session) -> bool {
    s.slot::<State>().started
}

/// Undoes what is in course.
pub(crate) fn undo(s: &mut Session) -> SqlResult<()> {
    let undone = block::abort_current_transaction(s)
        .and_then(|()| crate::portal::after_error(s))
        .and_then(|()| logical::after_error(s))
        .and_then(|()| leases::end(s));
    let state = s.slot::<State>();
    (state.started, state.pipelining, state.commit_at_once) = (false, false, false);
    undone
}

/// Runs something in a transaction of its own, or in the one there is.
pub(crate) fn in_transaction<T>(
    s: &mut Session,
    f: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    start_command(s)?;
    let value = f(s)?;
    finish_command(s)?;
    Ok(value)
}

/// After a statement, or after the last one of several.
fn finish_command(s: &mut Session) -> SqlResult<()> {
    channel::of(s)?.unlimit_statement();
    if s.slot::<State>().started {
        leases::check(s)?;
        block::commit_transaction_command(s)?;
        leases::end(s)?;
        let state = s.slot::<State>();
        (state.started, state.pipelining, state.commit_at_once) = (false, false, false);
    }
    Ok(())
}

/// Whether a statement can run in a block that failed.
fn ends_block(command: Option<&Node>) -> bool {
    matches!(command, Some(Node::TransactionStmt(n)) if matches!(
        n.kind,
        TransactionStmtKind::TransStmtCommit
            | TransactionStmtKind::TransStmtPrepare
            | TransactionStmtKind::TransStmtRollback
            | TransactionStmtKind::TransStmtRollbackTo
    ))
}

/// The command of some plans, when they are one command.
fn only_command(plans: &[std::rc::Rc<PlannedStmt>]) -> Option<&Node> {
    match plans {
        [plan] => plan.utility_stmt.as_ref(),
        _ => None,
    }
}

/// Fails in a block that failed, but for what ends it.
fn check_block(s: &mut Session, ends: bool) -> SqlResult<()> {
    if !ends && block::is_aborted_transaction_block_state(s) {
        return Err(crate::prepare::failed_block());
    }
    Ok(())
}

/// The connection is one of replication: from now on it takes its commands too.
pub fn replicate(s: &mut Session) {
    sender::become_one(s);
}

/// Tells the client that the session is ready for another statement.
pub fn ready(s: &mut Session) -> SqlResult<()> {
    crate::notify::deliver(s)?;
    crate::guc::report_changes(s)?;
    let (status, state) = match block::transaction_block_status_code(s) {
        'I' => (Status::Idle, node::State::Idle),
        'T' => (Status::Transaction, node::State::IdleInTransaction),
        _ => (Status::Failed, node::State::IdleInTransactionAborted),
    };
    activity::report(s, state, None);
    if state == node::State::Idle {
        crate::stat::flush(s);
    }
    let channel = channel::of(s)?;
    channel.write(s, |out| out::ready(out, status))?;
    channel.flush(s)
}

/// Does what a message asks, and tells the client of its errors.
pub fn handle(s: &mut Session, m: &Message) -> Flow {
    let state = s.slot::<State>();
    match m.tag {
        message::QUERY | message::FUNCTION_CALL | message::TERMINATE => state.extended = false,
        message::SYNC => (state.extended, state.ignores) = (false, false),
        message::COPY_DATA | message::COPY_DONE | message::COPY_FAIL => {}
        _ => state.extended = true,
    }
    if state.ignores && m.tag != message::TERMINATE {
        return Flow::Next;
    }
    let audited = logged::audited(s, m);
    let ran = crate::guc::reload(s).and_then(|()| run(s, m));
    if let (Some(text), Ok(channel)) = (audited, channel::of(s)) {
        match &ran {
            Ok(_) if logged::runs(m.tag) => channel.port().audit(&text, None),
            Ok(_) => {}
            Err(e) => channel.port().audit(&text, Some(e.code)),
        }
    }
    match ran {
        Ok(flow) => flow,
        Err(mut e) => {
            if s.guc.on("exit_on_error", false) {
                e.severity = e.severity.max(Severity::Fatal);
            }
            let statement = logged::failed(s, m, &e);
            recover(s, &e, statement.as_deref()).unwrap_or(Flow::End)
        }
    }
}

fn run(s: &mut Session, m: &Message) -> SqlResult<Flow> {
    let mut body = Body::new(&m.body);
    channel::of(s)?.statement_started();
    sender::check_message(s, m.tag)?;
    match m.tag {
        message::QUERY => {
            let text = body.string()?;
            body.end()?;
            let is_sender = s.slot::<Sender>().is_one;
            match if is_sender { sender::run(s, text)? } else { None } {
                Some(Flow::End) => return Ok(Flow::End),
                Some(Flow::Next) => {}
                None => simple::query(s, text)?,
            }
            ready(s)?;
        }
        message::PARSE => extended::parse(s, body)?,
        message::BIND => extended::bind(s, body)?,
        message::EXECUTE => extended::execute(s, body)?,
        message::DESCRIBE => extended::describe(s, body)?,
        message::CLOSE => extended::close(s, body)?,
        message::FUNCTION_CALL => {
            activity::report(s, node::State::FastPath, None);
            start_command(s)?;
            fastpath::call(s, body)?;
            finish_command(s)?;
            ready(s)?;
        }
        message::FLUSH => {
            body.end()?;
            channel::of(s)?.flush(s)?;
        }
        message::SYNC => {
            body.end()?;
            block::end_implicit_transaction_block(s);
            finish_command(s)?;
            ready(s)?;
        }
        message::TERMINATE => return Ok(Flow::End),
        // What is left of a copy that failed.
        message::COPY_DATA | message::COPY_DONE | message::COPY_FAIL => {}
        other => {
            let message = format!("invalid frontend message type {other}");
            let code = states::PROTOCOL_VIOLATION;
            return Err(SqlError::message(Severity::Fatal, code, message));
        }
    }
    Ok(Flow::Next)
}

/// After an error: tells the client, undoes the transaction and says whether the connection goes on.
fn recover(s: &mut Session, e: &SqlError, statement: Option<&str>) -> SqlResult<Flow> {
    let channel = channel::of(s)?;
    channel.unlimit_statement();
    channel.failed(s, e, statement)?;
    crate::stat::meter::failed(s, e);
    if e.code == states::T_R_DEADLOCK_DETECTED {
        crate::stat::deadlock(s);
    }
    if e.severity >= Severity::Fatal {
        // The client may be gone; the end of the session undoes its transactions.
        channel.flush(s)?;
        return Ok(Flow::End);
    }
    let undone = undo(s);
    let state = s.slot::<State>();
    state.ignores = state.extended;
    let ignores = state.ignores;
    if let Err(e) = undone {
        let fatal = SqlError { severity: Severity::Fatal, ..e };
        channel.error(s, &fatal)?;
        channel.flush(s)?;
        return Ok(Flow::End);
    }
    if ignores {
        // The client can wait for the error before it sends the end of its messages.
        channel.flush(s)?;
    } else {
        ready(s)?;
    }
    Ok(Flow::Next)
}

/// The connection ends: undoes what it left open and drops its temporary tables.
pub fn end(s: &mut Session) -> SqlResult<()> {
    crate::start::ended(s);
    if let Ok(channel) = channel::of(s) {
        channel.ends();
    }
    block::abort_out_of_any_transaction(s)?;
    logical::end_session(s)?;
    if s.database.is_valid() { temporary::end(s) } else { Ok(()) }
}

/// Its client has the word: a statement whose rows it reads little by little has the locks of its tables, and the rest of the
/// schema can change meanwhile.
pub(crate) fn rests(s: &mut Session) {
    s.slot::<SchemaInUse>().let_go();
}

/// How long the session may wait for its client, which it does from here on, in microseconds, and the error when it waits
/// longer, which is for [`waited`].
pub fn idle_limit(s: &mut Session) -> Option<(i64, SqlError)> {
    rests(s);
    let within = s.slot::<State>().extended;
    let ends = channel::of(s).ok().and_then(|channel| channel.time_left(within));
    // Until its `Sync` the client is not idle.
    let idle = if within { None } else { idle_time(s) };
    [ends, idle].into_iter().flatten().min_by_key(|(left, _)| *left)
}

/// The client sent nothing for as long as [`idle_limit`] said: tells it why its statement or its connection ends.
pub fn waited(s: &mut Session, e: &SqlError) -> Flow {
    if e.severity < Severity::Fatal {
        return recover(s, e, None).unwrap_or(Flow::End);
    }
    if let Ok(channel) = channel::of(s) {
        // The client may be gone.
        let _ = channel.error(s, e).and_then(|()| channel.flush(s));
    }
    Flow::End
}

/// The same for who reads the rows of a statement little by little and has the answer to all that it asked for: it is idle
/// without a `Sync`, which would end the statement.
pub(crate) fn reader_limit(s: &mut Session) -> Option<i64> {
    let ends = channel::of(s).ok().and_then(|channel| channel.time_left(true));
    [ends, idle_time(s)].into_iter().flatten().map(|(left, _)| left).min()
}

fn idle_time(s: &mut Session) -> Option<(i64, SqlError)> {
    let started = s.slot::<State>().started || block::is_transaction_block(s);
    let (name, code, message) = if started {
        (
            "idle_in_transaction_session_timeout",
            states::IDLE_IN_TRANSACTION_SESSION_TIMEOUT,
            "terminating connection due to idle-in-transaction timeout",
        )
    } else {
        (
            "idle_session_timeout",
            states::IDLE_SESSION_TIMEOUT,
            "terminating connection due to idle-session timeout",
        )
    };
    let limit = s.guc.int(name, 0);
    (limit > 0).then(|| (limit * 1000, SqlError::message(Severity::Fatal, code, message)))
}
