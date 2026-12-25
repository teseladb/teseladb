//! The statements of the HTTP port, `POST /v1/sql` and the `sql` tool (036 FR-013): each one has a session of its own,
//! which starts with the role of whoever sent the request and lives until its last row is read. A session that has rows
//! left is a cursor of its shard, whose number is in the number of the cursor.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::{ExceptionPtr, Future};
use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb::engine::core::smp::Smp;
use teseladb_bson::Document;
use teseladb_io::engine::wait;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_core::{Severity, SqlError, states};
use teseladb_rel_session::ask::{self, Asker, Statement};
use teseladb_rel_session::node::Encryption;
use teseladb_rest::statement::{Ask, Column, Order, Shape, Wrong, killed, no_cursor};
use teseladb_session::cursor::cursor_id;
use teseladb_sqlwire::rel::cancel::CancelKey;
use teseladb_wire::error::{AUTHENTICATION_FAILED, CommandError, INTERNAL_ERROR};

use super::cluster::NodeCluster;
use super::conn::{Conn, Place};
use super::listener::Counted;
use super::side::{PROTOCOL, Side, here};
use super::site::NodeSite;
use super::{now, outside, random};
use crate::log::{Level, defer_failure};
use crate::sql_thread;

/// How long a cursor waits for somebody to read it.
const IDLE: Duration = Duration::from_secs(600);
/// The most bytes of values a batch has, unless one row has more.
const BYTES: usize = 8 << 20;
/// The bits of the number of a cursor that say in which shard it is.
const SHARD_BITS: u32 = 10;

/// Who sent a request, once it proved who it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// Its role; without one, that of a node that asks nobody who it is.
    pub role: Option<String>,
    /// Its address.
    pub peer: Option<SocketAddr>,
    /// Whether its connection is encrypted.
    pub encrypted: bool,
}

/// A statement that has rows left, with its session.
struct Open {
    conn: Rc<Conn>,
    number: u64,
    rows: Statement,
    shape: Shape,
    who: Option<String>,
    used: Instant,
    _counted: Counted,
}

/// The cursors of a shard.
#[derive(Default)]
pub(super) struct Cursors {
    idle: RefCell<BTreeMap<i64, Open>>,
    /// Those that somebody reads now, with whose they are.
    read: RefCell<BTreeMap<i64, (Option<String>, Rc<Conn>)>>,
}

impl Cursors {
    /// Ends those that nobody read for some time, or all of them.
    pub(super) fn end(&self, all: bool) {
        let mut cursors = self.idle.borrow_mut();
        let ended: Vec<i64> = cursors
            .iter()
            .filter(|(_, of)| all || of.used.elapsed() > IDLE)
            .map(|(id, _)| *id)
            .collect();
        for of in ended.iter().filter_map(|id| cursors.remove(id)) {
            run_in_background(make_coroutine(async move {
                if let Err(e) = of.conn.close(of.number).await {
                    defer_failure(Level::Warn, "A cursor of the HTTP port did not end well", &e);
                }
                Ok(())
            }));
        }
    }
}

fn error(e: &SqlError) -> CommandError {
    let state = String::from_utf8_lossy(&e.code.0);
    CommandError::from(Wrong {
        state: &state,
        message: &e.message,
        detail: e.fields.detail.as_deref(),
        hint: e.fields.hint.as_deref(),
        position: e.fields.position,
    })
}

/// The answer to somebody who proved who it is and whose role or database does not let it in. Only the log says why.
fn refused(e: &SqlError) -> CommandError {
    if !e.code.matches(states::INVALID_AUTHORIZATION_SPECIFICATION) {
        return error(e);
    }
    outside::log(e);
    CommandError::new(AUTHENTICATION_FAILED, "Authentication failed.")
}

fn broken(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(INTERNAL_ERROR, format!("the session of the statement ended: {e}"))
}

type Answered = Result<Document, CommandError>;

/// Runs something in a shard of the node and waits for its answer.
fn at<T: Send + 'static>(
    shard: u32,
    act: impl FnOnce(Rc<Side>) -> Future<Result<T, CommandError>> + Send + 'static,
) -> Result<T, CommandError> {
    let run = move || match here() {
        Some(side) => act(side),
        None => make_coroutine(async { Ok(Err(broken("the node has no port of SQL"))) }),
    };
    let answer = if wait::this_shard() == Some(shard) { run() } else { Smp::submit_to(shard, run) };
    wait::get(answer).map_err(broken)?
}

fn shard_of(id: i64) -> Option<u32> {
    let shard = u32::try_from(id & ((1 << SHARD_BITS) - 1)).ok()?;
    (id != 0 && shard < Smp::count()).then_some(shard)
}

/// Whether a password is that of a role that can start a session. It is of nobody in a node without a port of SQL.
///
/// # Errors
///
/// The node takes no session now.
pub fn proves(role: &str, password: &str) -> Result<bool, CommandError> {
    if here().is_none() {
        return Ok(false);
    }
    let shard = wait::this_shard().unwrap_or_default();
    let (role, password) = (role.to_owned(), password.to_owned());
    at(shard, move |side| {
        make_coroutine(async move {
            if let Some(e) = side.node.refusal() {
                return Ok(Err(error(&e)));
            }
            let run = move || {
                let (_, mut s) = side.session()?;
                let good = ask::proves(&mut s, &role, &password)?;
                if !good {
                    let text = format!("password authentication failed for user \"{role}\"");
                    outside::log(&SqlError::message(Severity::Log, states::INVALID_PASSWORD, text));
                }
                Ok(good)
            };
            let proved = sql_thread::run(crate::sql::group::known(), run).await?;
            Ok(proved.map_err(|e: SqlError| {
                outside::log(&e);
                error(&e)
            }))
        })
    })
}

/// Answers a command about a statement; `None` for any other. It runs in an engine thread. The statement stops when
/// `given_up` turns true.
pub fn answer(
    who: &Who,
    database: &str,
    command: &Document,
    given_up: &Arc<AtomicBool>,
) -> Option<Document> {
    let done = match Order::read(command) {
        Ok(None) => return None,
        Ok(Some(order)) => obey(who, database, order, given_up),
        Err(e) => Err(e),
    };
    Some(done.unwrap_or_else(|e| e.to_document()))
}

fn obey(who: &Who, database: &str, order: Order, given_up: &Arc<AtomicBool>) -> Answered {
    match order {
        Order::Run(ask) => {
            let shard = wait::this_shard().unwrap_or_default();
            let (who, database, given_up) = (who.clone(), database.to_owned(), given_up.clone());
            at(shard, move |side| make_coroutine(begin(side, who, database, ask, given_up)))
        }
        Order::More(id, batch) => {
            let shard = shard_of(id).ok_or_else(|| no_cursor(id))?;
            let (role, given_up) = (who.role.clone(), given_up.clone());
            at(shard, move |side| make_coroutine(more(side, role, id, batch, given_up)))
        }
        Order::Kill(ids) => {
            let (mut gone, mut missing) = (Vec::new(), Vec::new());
            for id in ids {
                let role = who.role.clone();
                let was_there = match shard_of(id) {
                    Some(shard) => at(shard, move |side| make_coroutine(kill(side, role, id)))?,
                    None => false,
                };
                if was_there { &mut gone } else { &mut missing }.push(id);
            }
            Ok(killed(&gone, &missing))
        }
    }
}

/// Whether a cursor is there.
pub fn has_cursor(id: i64) -> bool {
    let look = move |side: Rc<Side>| {
        let is_there = side.cursors.idle.borrow().contains_key(&id)
            || side.cursors.read.borrow().contains_key(&id);
        make_coroutine(async move { Ok(Ok(is_there)) })
    };
    shard_of(id).is_some_and(|shard| at(shard, look).unwrap_or(false))
}

type Done<T> = Result<Result<T, CommandError>, ExceptionPtr>;

/// Starts a session and runs a statement in it.
async fn begin(
    side: Rc<Side>,
    who: Who,
    database: String,
    ask: Ask,
    given_up: Arc<AtomicBool>,
) -> Done<Document> {
    if let Some(e) = side.node.refusal() {
        return Ok(Err(error(&e)));
    }
    side.node.open.fetch_add(1, Ordering::AcqRel);
    let counted = Counted(side.node.open.clone());
    let conn = Conn::asker(&side);
    conn.answers(given_up);
    let key = side.enter(&conn, PROTOCOL);
    let (number, role) = {
        let mut sessions = side.node.sessions();
        let encryption = who.encrypted.then(Encryption::default);
        sessions.note(conn.backend(), |a| {
            (a.address, a.encryption, a.started) = (who.peer, encryption, now());
        });
        (sessions.number(conn.backend()).unwrap_or_default(), who.role.clone())
    };
    let started = match Place::take(&side, false).await {
        Ok(_place) => {
            let conn = conn.clone();
            let run = move || start(&conn, (key, number), who, database, ask);
            sql_thread::run(crate::sql::group::known(), run).await
        }
        Err(e) => Err(e),
    };
    match started {
        Ok(Ok((batch, rows, mut shape))) => {
            // Nobody would read the cursor of a request that was given up.
            let id = if rows.is_over() || conn.is_gone() { 0 } else { new_cursor(&side) };
            let answer = shape.first(&batch, id);
            if id == 0 || answer.is_err() {
                conn.close(number).await?;
            } else {
                conn.answered();
                let used = Instant::now();
                let open = Open { conn, number, rows, shape, who: role, used, _counted: counted };
                side.cursors.idle.borrow_mut().insert(id, open);
            }
            Ok(answer)
        }
        Ok(Err(e)) => {
            conn.close(number).await?;
            Ok(Err(e))
        }
        Err(e) => {
            conn.close(number).await?;
            Err(e)
        }
    }
}

/// A number for a cursor that nobody can guess, which says in which node it is, as those of any cursor, and in which
/// shard of it.
fn new_cursor(side: &Side) -> i64 {
    let node = side.node.handle.node.0;
    loop {
        let random = u64::from_le_bytes(random()) >> SHARD_BITS << SHARD_BITS;
        let id = cursor_id(node, random | u64::from(side.shard));
        if !side.cursors.idle.borrow().contains_key(&id) {
            return id;
        }
    }
}

type Started = Result<(Vec<ask::Values>, Statement, Shape), CommandError>;

fn start(
    conn: &Rc<Conn>,
    (key, number): (CancelKey, u64),
    who: Who,
    database: String,
    ask: Ask,
) -> Started {
    let cluster = Rc::new(NodeCluster::of_session(&conn.side, conn, number));
    let opened = conn.side.core().and_then(|core| conn.open(&core, cluster));
    opened.map_err(|e| error(&e))?;
    let mut settings = vec![("application_name".to_owned(), "http".to_owned())];
    if let Some(limit) = ask.limit {
        settings.push(("statement_timeout".to_owned(), limit.to_string()));
    }
    if ask.read_only {
        settings.push(("default_transaction_read_only".to_owned(), "on".to_owned()));
    }
    let asker = Asker {
        user: who.role.unwrap_or_else(|| PRODUCT_LOWER.to_owned()),
        database,
        settings,
        address: who.peer.map(|p| (p.ip(), p.port())),
        encrypted: who.encrypted,
    };
    let site = NodeSite { side: conn.side.clone(), conn: conn.clone() };
    let sent = || conn.kept();
    let went = conn.hold(|s| {
        ask::enter(s, &sent, &site, key, asker).map_err(|e| refused(&e))?;
        let values: Vec<Option<&str>> = ask.values.iter().map(Option::as_deref).collect();
        let ran = Statement::run(s, &sent, &ask.text, &values, ask.batch);
        let read = ran.and_then(|mut rows| Ok((rows.next(s, &sent, ask.batch, BYTES)?, rows)));
        read.map_err(|e| error(&e))
    });
    let (batch, rows) = went.ok_or_else(|| broken("it is not there"))??;
    let column = |c: &ask::Column| Column {
        name: c.name.clone(),
        kind: c.kind.0,
        type_name: c.type_name.clone(),
    };
    let shape = Shape::new(rows.columns.iter().map(column).collect(), ask.arrow);
    Ok((batch, rows, shape))
}

/// Takes a cursor from its shard if it is of who asks: nobody else reads it meanwhile.
fn take(side: &Side, role: &Option<String>, id: i64) -> Option<Open> {
    let mut cursors = side.cursors.idle.borrow_mut();
    if cursors.get(&id)?.who != *role {
        return None;
    }
    cursors.remove(&id)
}

async fn more(
    side: Rc<Side>,
    role: Option<String>,
    id: i64,
    batch: usize,
    given_up: Arc<AtomicBool>,
) -> Done<Document> {
    let Some(mut open) = take(&side, &role, id) else { return Ok(Err(no_cursor(id))) };
    let (conn, number) = (open.conn.clone(), open.number);
    conn.answers(given_up);
    side.cursors.read.borrow_mut().insert(id, (role, conn.clone()));
    // Its transaction is in course: others may wait for it.
    let place = match Place::take(&side, true).await {
        Ok(place) => place,
        Err(e) => {
            side.cursors.read.borrow_mut().remove(&id);
            conn.close(number).await?;
            return Err(e);
        }
    };
    let ran = sql_thread::run(crate::sql::group::known(), move || {
        let conn = open.conn.clone();
        let sent = || conn.kept();
        let rows = &mut open.rows;
        let read = conn.hold(|s| rows.next(s, &sent, batch, BYTES));
        (open, read)
    });
    let ran = ran.await;
    drop(place);
    side.cursors.read.borrow_mut().remove(&id);
    let (mut open, read) = match ran {
        Ok(ran) => ran,
        Err(e) => {
            conn.close(number).await?;
            return Err(e);
        }
    };
    let rows = match read {
        Some(Ok(rows)) => Ok(rows),
        Some(Err(e)) => Err(error(&e)),
        None => Err(no_cursor(id)),
    };
    let goes_on = rows.is_ok() && !open.rows.is_over() && !open.conn.is_gone();
    let next = if goes_on { id } else { 0 };
    let answer = rows.and_then(|rows| open.shape.next(&rows, next));
    if next == 0 || answer.is_err() {
        open.conn.close(open.number).await?;
    } else {
        open.conn.answered();
        open.used = Instant::now();
        side.cursors.idle.borrow_mut().insert(id, open);
    }
    Ok(answer)
}

async fn kill(side: Rc<Side>, role: Option<String>, id: i64) -> Done<bool> {
    if let Some((whose, conn)) = side.cursors.read.borrow().get(&id) {
        // Whoever reads it finds its statement stopped, and ends it.
        if *whose == role {
            conn.leave();
        }
        return Ok(Ok(*whose == role));
    }
    let Some(open) = take(&side, &role, id) else { return Ok(Ok(false)) };
    open.conn.close(open.number).await?;
    Ok(Ok(true))
}
