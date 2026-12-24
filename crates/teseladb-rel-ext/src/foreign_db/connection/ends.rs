//! The end of the transactions that are open in other servers: `pgfdw_xact_callback` and `pgfdw_subxact_callback`.

use std::rc::Rc;
use std::time::Duration;

use teseladb_names::rel::foreign_db as names;
use teseladb_rel_core::remote::{Answer, Block, Request};
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};

use super::link::warning;
use super::{Connections, Link, check_whole, entry, link, refresh};

/// How long an order that cleans is waited for, in microseconds. After it the connection is taken for lost.
const CLEANUP_LIMIT: i64 = 30_000_000;
/// How long passes before what is asked to stop is asked again.
const AGAIN: i64 = 1_000_000;
const FORGET_STATEMENTS: &str = "DEALLOCATE ALL";

/// Waits for the end of the transaction and for those of the ones inside it down to this depth.
pub(super) fn wait(s: &mut Session, depth: usize) -> SqlResult<()> {
    let connections = s.slot::<Connections>();
    if !std::mem::replace(&mut connections.used, true) {
        let first: teseladb_rel_core::services::EndHook = Box::new(|s, commits| {
            if !commits {
                return end(s, false);
            }
            // What the others left for the commit can still use a connection: this goes after them.
            s.txn().at_end(s, Box::new(end));
            Ok(())
        });
        s.txn().at_end(s, first);
    }
    if depth > 1 && !s.slot::<Connections>().levels.contains(&depth) {
        s.slot::<Connections>().levels.push(depth);
        s.txn().at_sub_end(s, Box::new(move |s, joined| end_level(s, depth, joined)))?;
    }
    Ok(())
}

/// The places of the connections that are open and as deep as this.
fn deep(s: &mut Session, depth: usize) -> Vec<usize> {
    let all = s.slot::<Connections>().all.iter().enumerate();
    all.filter(|(_, e)| e.link.is_some() && e.depth >= depth).map(|(at, _)| at).collect()
}

fn finished(s: &mut Session, at: usize, whole: bool) {
    let level = s.slot::<Connections>().read_only_level;
    entry(s, at).ended(whole, level);
}

/// The transaction ends.
fn end(s: &mut Session, commits: bool) -> SqlResult<()> {
    let mut result = Ok(());
    if commits {
        result = commit(s);
    }
    if !commits || result.is_err() {
        abort(s, 1);
    }
    for at in deep(s, 0) {
        // Those that were not used in it can have changed too.
        finished(s, at, true);
    }
    let connections = s.slot::<Connections>();
    (connections.used, connections.cursors, connections.read_only_level) = (false, 0, 0);
    connections.levels.clear();
    result
}

fn commit(s: &mut Session) -> SqlResult<()> {
    refresh(s)?;
    let used = deep(s, 1);
    if s.txn().preparing(s) && !used.is_empty() {
        return Err(SqlError::unsupported(names::CANNOT_PREPARE));
    }
    let read_only = s.txn().read_only(s);
    let connections = s.slot::<Connections>();
    connections.read_only_level = if read_only { connections.read_only_level.max(1) } else { 0 };
    let mut sent = Vec::new();
    for at in used {
        check_whole(s, at)?;
        // What waits there for the commit runs with the mode the transaction ended with.
        let becomes = read_only && !entry(s, at).read_only;
        let sql = if becomes {
            "SET TRANSACTION READ ONLY; COMMIT TRANSACTION"
        } else {
            "COMMIT TRANSACTION"
        };
        let link = link(s, at)?;
        entry(s, at).changing = true;
        link.send(s, Request::Query(sql))?;
        if entry(s, at).commits_at_once {
            sent.push((at, sql));
        } else {
            link.done(s, sql)?;
            committed(s, at)?;
        }
    }
    for (at, sql) in sent {
        link(s, at)?.done(s, sql)?;
        committed(s, at)?;
    }
    Ok(())
}

/// Leaves a connection after its commit as it was before its transaction.
fn committed(s: &mut Session, at: usize) -> SqlResult<()> {
    let entry = entry(s, at);
    entry.changing = false;
    let forgets = std::mem::take(&mut entry.prepared) & std::mem::take(&mut entry.failed);
    if forgets {
        // It does not matter if it fails.
        link(s, at)?.run(s, Request::Query(FORGET_STATEMENTS))?;
    }
    finished(s, at, true);
    Ok(())
}

/// A transaction inside another ended.
fn end_level(s: &mut Session, depth: usize, joined: bool) -> SqlResult<()> {
    s.slot::<Connections>().levels.retain(|level| *level != depth);
    let mut result = Ok(());
    if joined {
        result = release(s, depth);
    }
    if !joined || result.is_err() {
        abort(s, depth);
    }
    let connections = s.slot::<Connections>();
    if connections.read_only_level == depth {
        connections.read_only_level = 0;
    }
    // The one that holds it is open there too.
    let holder = depth - 1;
    if holder > 1 && !deep(s, holder).is_empty() {
        result = result.and(wait(s, holder));
    }
    result
}

fn release(s: &mut Session, depth: usize) -> SqlResult<()> {
    let sql = format!("RELEASE SAVEPOINT s{depth}");
    let mut sent = Vec::new();
    for at in deep(s, depth) {
        check_whole(s, at)?;
        let link = link(s, at)?;
        entry(s, at).changing = true;
        link.send(s, Request::Query(&sql))?;
        if entry(s, at).commits_at_once {
            sent.push(at);
            continue;
        }
        link.done(s, &sql)?;
        entry(s, at).changing = false;
        finished(s, at, false);
    }
    for at in sent {
        link(s, at)?.done(s, &sql)?;
        entry(s, at).changing = false;
        finished(s, at, false);
    }
    Ok(())
}

/// What is done at once in several connections to undo their transactions: `pgfdw_abort_cleanup_begin`.
enum Begun {
    /// It was asked to stop what it was doing.
    Stopping,
    /// It was told to undo the transaction.
    Undoing,
}

/// Undoes the transactions of this depth. Nothing of it fails: a connection that is not left well is closed at the end.
fn abort(s: &mut Session, depth: usize) {
    let whole = depth == 1;
    let sql = if whole {
        "ABORT TRANSACTION".to_owned()
    } else {
        format!("ROLLBACK TO SAVEPOINT s{depth}; RELEASE SAVEPOINT s{depth}")
    };
    let mut begun = Vec::new();
    for at in deep(s, depth) {
        // One that is not known how it is cannot be used any more.
        let Some(link) = entry(s, at).link.clone().filter(|_| !entry(s, at).changing) else {
            finished(s, at, whole);
            continue;
        };
        link.abandon();
        let at_once = entry(s, at).aborts_at_once;
        entry(s, at).changing = true;
        entry(s, at).failed = true;
        let first = begin_undoing(s, &link, &sql);
        match first {
            Some(first) if at_once => begun.push((at, link, first)),
            Some(first) => undone(s, at, &link, first, &sql, whole),
            None => finished(s, at, whole),
        }
    }
    for (at, link, first) in begun {
        undone(s, at, &link, first, &sql, whole);
    }
}

fn begin_undoing(s: &mut Session, link: &Rc<Link>, sql: &str) -> Option<Begun> {
    if link.block() == Block::Active {
        let end = s.env().now() + CLEANUP_LIMIT;
        return stop(s, link, end).then_some(Begun::Stopping);
    }
    link.send(s, Request::Query(sql)).is_ok().then_some(Begun::Undoing)
}

/// The rest of `pgfdw_abort_cleanup`.
fn undone(s: &mut Session, at: usize, link: &Rc<Link>, first: Begun, sql: &str, whole: bool) {
    let mut is_well = match first {
        Begun::Undoing => cleaned(s, link, sql, false),
        Begun::Stopping => {
            stopped(s, link)
                && link.send(s, Request::Query(sql)).is_ok()
                && cleaned(s, link, sql, false)
        }
    };
    if is_well && whole {
        if entry(s, at).prepared {
            is_well = link.send(s, Request::Query(FORGET_STATEMENTS)).is_ok()
                && cleaned(s, link, FORGET_STATEMENTS, true);
        }
        if is_well {
            (entry(s, at).prepared, entry(s, at).failed) = (false, false);
        }
    }
    entry(s, at).changing = !is_well;
    finished(s, at, whole);
}

/// `pgfdw_cancel_query_begin`: asks the other server to stop what it does.
fn stop(s: &mut Session, link: &Link, end: i64) -> bool {
    let limit = until(s, end);
    match link.with(s, |s, remote| remote.cancel(s, Some(limit))) {
        Ok(Ok(())) => true,
        Ok(Err(why)) => {
            let text = format!("could not send cancel request: {why}");
            s.notice(SqlError::message(Severity::Warning, states::CONNECTION_FAILURE, text));
            false
        }
        Err(_) => false,
    }
}

/// `pgfdw_cancel_query_end`: what it was doing ended.
fn stopped(s: &mut Session, link: &Link) -> bool {
    let now = s.env().now();
    let (code, why) = match last_answer(s, link, now + CLEANUP_LIMIT, now + AGAIN) {
        Waited::Answered(_) => return true,
        Waited::TooLong => (states::WARNING, " due to timeout".to_owned()),
        Waited::Lost(answer) => {
            (states::CONNECTION_FAILURE, format!(": {}", warning(answer, "").message))
        }
    };
    let text = format!("could not get result of cancel request{why}");
    s.notice(SqlError::message(Severity::Warning, code, text));
    false
}

/// `pgfdw_exec_cleanup_query_end`: whether an order that cleans was done.
fn cleaned(s: &mut Session, link: &Link, sql: &str, ignores_errors: bool) -> bool {
    let end = s.env().now() + CLEANUP_LIMIT;
    let (notice, is_well) = match last_answer(s, link, end, end) {
        Waited::Answered(Some(Answer::Command(_))) => return true,
        Waited::Answered(other) => (warning(other, sql), ignores_errors),
        Waited::Lost(answer) => (warning(answer, sql), false),
        Waited::TooLong => {
            let text = "could not get query result due to timeout";
            let mut late = SqlError::message(Severity::Warning, states::WARNING, text);
            late.fields.context.push(format!("remote SQL command: {sql}"));
            (late, false)
        }
    };
    s.notice(notice);
    is_well
}

/// What waiting for an order gave.
enum Waited {
    /// Its last answer.
    Answered(Option<Answer>),
    /// The time was over.
    TooLong,
    /// The connection was lost.
    Lost(Option<Answer>),
}

fn until(s: &Session, end: i64) -> Duration {
    Duration::from_micros(u64::try_from(end - s.env().now()).unwrap_or(0))
}

/// `pgfdw_get_cleanup_result`: waits for the last answer until `end`. From `again` on it asks once and again for the other
/// server to stop.
fn last_answer(s: &mut Session, link: &Link, end: i64, mut again: i64) -> Waited {
    let mut step = AGAIN * 2;
    let mut last = None;
    loop {
        loop {
            match link.with(s, |s, remote| remote.busy(s)) {
                Ok(false) => break,
                Ok(true) => {}
                Err(_) => return Waited::Lost(last),
            }
            if s.env().now() >= end {
                return Waited::TooLong;
            }
            if s.env().now() >= again {
                // It does not matter if this one does not arrive.
                let limit = until(s, end);
                let _ = link.with(s, |s, remote| remote.cancel(s, Some(limit)));
                again = s.env().now() + step;
                step *= 2;
            }
            let limit = until(s, end.min(again));
            if limit.is_zero() {
                return Waited::TooLong;
            }
            if link.wait(s, limit).is_err() {
                return Waited::Lost(last);
            }
        }
        match link.with(s, |s, remote| remote.next(s)) {
            Ok(Some(answer)) => last = Some(answer),
            Ok(None) if link.is_open() => return Waited::Answered(last),
            _ => return Waited::Lost(last),
        }
        if !link.is_open() {
            return Waited::Lost(last);
        }
    }
}
