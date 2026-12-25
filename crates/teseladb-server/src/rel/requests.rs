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
use teseladb_io::engine::wait;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_rel_core::{Session, SqlError, states};
use teseladb_rel_session::ask::{self, Asker, Statement};
use teseladb_rel_session::limits::Door;
use teseladb_rel_session::node::Encryption;
use teseladb_rel_session::start::Proof;
use teseladb_rest::cursors::cursor_id;
use teseladb_rest::error::{AUTHENTICATION_FAILED, CommandError, INTERNAL_ERROR};
use teseladb_rest::statement::{Ask, Batch, Column, Row, Wrong, no_cursor};
use teseladb_sqlwire::rel::auth::CertNames;
use teseladb_sqlwire::rel::cancel::CancelKey;

use super::audit::Trail;
use super::cluster::NodeCluster;
use super::conn::{Conn, Place};
use super::listener::Counted;
use super::side::{PROTOCOL, Side, here};
use super::site::NodeSite;
use super::{now, outside, random};
use crate::log::{Level, defer_failure};
use crate::sql_thread;

/// The longest a cursor waits for somebody to read it.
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
    /// The names of its certificate, if it gave a good one.
    pub certificate: Option<CertNames>,
    /// That it is that role.
    pub proof: Option<Proof>,
    /// By which door it comes.
    pub door: Door,
}

/// A statement that has rows left, with its session.
struct Open {
    conn: Rc<Conn>,
    number: u64,
    rows: Statement,
    columns: Vec<Column>,
    who: Option<String>,
    database: String,
    used: Instant,
    /// How long it waits for somebody to read it.
    idle: Duration,
    _counted: Counted,
}

/// A cursor that somebody reads.
struct Read {
    who: Option<String>,
    database: String,
    conn: Rc<Conn>,
}

/// How long a cursor waits for somebody to read it: no longer than its session waits for a client in a transaction.
fn idle(s: &mut Session) -> Duration {
    let limit = ask::idle_limit(s).and_then(|micros| u64::try_from(micros).ok());
    limit.map_or(IDLE, |micros| IDLE.min(Duration::from_micros(micros)))
}

/// The cursors of a shard.
#[derive(Default)]
pub(super) struct Cursors {
    idle: RefCell<BTreeMap<i64, Open>>,
    /// Those that somebody reads now.
    read: RefCell<BTreeMap<i64, Read>>,
}

impl Cursors {
    /// Ends those that nobody read for some time, or all of them.
    pub(super) fn end(&self, all: bool) {
        let mut cursors = self.idle.borrow_mut();
        let ended: Vec<i64> = cursors
            .iter()
            .filter(|(_, of)| all || of.used.elapsed() > of.idle)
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

pub(super) fn error(e: &SqlError) -> CommandError {
    let state = String::from_utf8_lossy(&e.code.0);
    CommandError::from(Wrong {
        state: &state,
        message: &e.message,
        detail: e.fields.detail.as_deref(),
        hint: e.fields.hint.as_deref(),
        position: e.fields.position,
    })
}

/// The answer to somebody whom its database does not let in once it proved who it is. Without a proof only the log says why. Only the log says why.
fn refused(e: &SqlError, is_proved: bool) -> CommandError {
    outside::log(e);
    if is_proved || !e.code.matches(states::INVALID_AUTHORIZATION_SPECIFICATION) {
        return error(e);
    }
    CommandError::new(AUTHENTICATION_FAILED, "Authentication failed.")
}

fn broken(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(INTERNAL_ERROR, format!("the session of the statement ended: {e}"))
}

/// Runs something in a shard of the node and waits for its answer.
pub(super) fn at<T: Send + 'static>(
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

/// Runs a statement in a session of its own. It stops when `given_up` turns true.
///
/// # Errors
///
/// The one of the statement, or the node takes no session now.
pub fn run(
    who: &Who,
    database: &str,
    ask: Ask,
    given_up: &Arc<AtomicBool>,
) -> Result<Batch, CommandError> {
    let shard = wait::this_shard().unwrap_or_default();
    let (who, database, given_up) = (who.clone(), database.to_owned(), given_up.clone());
    at(shard, move |side| make_coroutine(begin(side, who, database, ask, given_up)))
}

/// The next rows of a cursor of this node, `rows` at most. Its statement stops when `given_up` turns true.
///
/// # Errors
///
/// The one of the statement, or this role has no such cursor.
pub fn next(
    who: &Who,
    id: i64,
    rows: usize,
    given_up: &Arc<AtomicBool>,
) -> Result<Batch, CommandError> {
    let shard = shard_of(id).ok_or_else(|| no_cursor(id))?;
    let (whose, given_up) = ((who.role.clone(), who.door), given_up.clone());
    at(shard, move |side| make_coroutine(more(side, whose, id, rows, given_up)))
}

/// Ends a cursor of this node.
///
/// # Errors
///
/// This role has no such cursor.
pub fn kill(who: &Who, id: i64) -> Result<(), CommandError> {
    let shard = shard_of(id).ok_or_else(|| no_cursor(id))?;
    let role = who.role.clone();
    let was_there = at(shard, move |side| make_coroutine(end(side, role, id)))?;
    was_there.then_some(()).ok_or_else(|| no_cursor(id))
}

/// The database where a cursor of this node was opened.
pub(super) fn database_of(id: i64) -> Option<String> {
    let look = move |side: Rc<Side>| {
        let idle = side.cursors.idle.borrow().get(&id).map(|of| of.database.clone());
        let found =
            idle.or_else(|| side.cursors.read.borrow().get(&id).map(|of| of.database.clone()));
        make_coroutine(async move { Ok(Ok(found)) })
    };
    at(shard_of(id)?, look).ok().flatten()
}

/// Who asks for a statement, as a role in a database.
pub(super) fn asker(who: &Who, role: &str, database: String) -> Asker {
    Asker {
        user: role.to_owned(),
        database,
        settings: Vec::new(),
        address: who.peer.map(|p| (p.ip(), p.port())),
        encrypted: who.encrypted,
        certificate: who.certificate.clone(),
        proof: who.proof.clone(),
        door: Some(who.door),
    }
}

type Done<T> = Result<Result<T, CommandError>, ExceptionPtr>;

/// Starts a session and runs a statement in it.
async fn begin(
    side: Rc<Side>,
    who: Who,
    database: String,
    ask: Ask,
    given_up: Arc<AtomicBool>,
) -> Done<Batch> {
    if let Some(e) = side.node.refusal() {
        return Ok(Err(error(&e)));
    }
    side.node.open.fetch_add(1, Ordering::AcqRel);
    let counted = Counted(side.node.open.clone());
    let conn = Conn::asker(&side);
    conn.answers(given_up);
    let key = side.enter(&conn, PROTOCOL);
    let named = database.clone();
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
            sql_thread::run(crate::sql_group::known(), run).await
        }
        Err(e) => Err(e),
    };
    match started {
        Ok(Ok((batch, rows, columns, idle))) => {
            // Nobody would read the cursor of a request that was given up.
            let id = if rows.is_over() || conn.is_gone() { 0 } else { new_cursor(&side) };
            let batch = Batch { columns: columns.clone(), rows: batch, cursor: id };
            if id == 0 {
                conn.close(number).await?;
            } else {
                conn.answered();
                let used = Instant::now();
                let open = Open {
                    conn,
                    number,
                    rows,
                    columns,
                    who: role,
                    database: named,
                    used,
                    idle,
                    _counted: counted,
                };
                side.cursors.idle.borrow_mut().insert(id, open);
            }
            Ok(Ok(batch))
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

type Started = Result<(Vec<Row>, Statement, Vec<Column>, Duration), CommandError>;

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
    let role = who.role.as_deref().unwrap_or(PRODUCT_LOWER);
    let asker = Asker { settings, ..asker(&who, role, database) };
    let site = NodeSite { side: conn.side.clone(), conn: conn.clone(), resource: None };
    let (user, name) = (asker.user.clone(), asker.database.clone());
    let log = conn.side.node.handle.audit.as_ref();
    let trail = Trail::new(log, (&user, &name), (None, who.peer), random());
    let trail = trail.map(|trail| Rc::new(trail.known()));
    let sent = || conn.kept();
    let went = conn.hold(|s| {
        let is_proved = asker.proof.is_some();
        let entered = ask::enter(s, &sent, &site, key, asker);
        let superuser = entered.map_err(|e| refused(&e, is_proved))?;
        conn.entered(s, superuser, trail);
        let values: Vec<Option<&str>> = ask.values.iter().map(Option::as_deref).collect();
        let ran = Statement::run(s, &sent, &ask.text, &values, ask.batch);
        let read = ran.and_then(|mut rows| Ok((rows.next(s, &sent, ask.batch, BYTES)?, rows)));
        read.map(|(batch, rows)| (batch, rows, idle(s))).map_err(|e| error(&e))
    });
    let (batch, rows, idle) = went.ok_or_else(|| broken("it is not there"))??;
    let column = |c: &ask::Column| Column {
        name: c.name.clone(),
        kind: c.kind.0,
        type_name: c.type_name.clone(),
    };
    let columns = rows.columns.iter().map(column).collect();
    Ok((batch, rows, columns, idle))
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
    (role, door): (Option<String>, Door),
    id: i64,
    batch: usize,
    given_up: Arc<AtomicBool>,
) -> Done<Batch> {
    let Some(mut open) = take(&side, &role, id) else { return Ok(Err(no_cursor(id))) };
    let (conn, number) = (open.conn.clone(), open.number);
    conn.answers(given_up);
    let read = Read { who: role, database: open.database.clone(), conn: conn.clone() };
    side.cursors.read.borrow_mut().insert(id, read);
    // Its transaction is in course: others may wait for it.
    let place = match Place::take(&side, true).await {
        Ok(place) => place,
        Err(e) => {
            side.cursors.read.borrow_mut().remove(&id);
            conn.close(number).await?;
            return Err(e);
        }
    };
    let ran = sql_thread::run(crate::sql_group::known(), move || {
        let conn = open.conn.clone();
        let sent = || conn.kept();
        let rows = &mut open.rows;
        let read = conn.hold(|s| {
            ask::goes_on(s, door)?;
            let read = rows.next(s, &sent, batch, BYTES)?;
            Ok((read, idle(s)))
        });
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
        Some(Ok((rows, idle))) => {
            open.idle = idle;
            Ok(rows)
        }
        Some(Err(e)) => Err(error(&e)),
        None => Err(no_cursor(id)),
    };
    let goes_on = rows.is_ok() && !open.rows.is_over() && !open.conn.is_gone();
    let next = if goes_on { id } else { 0 };
    let answer = rows.map(|rows| Batch { columns: open.columns.clone(), rows, cursor: next });
    if next == 0 {
        open.conn.close(open.number).await?;
    } else {
        open.conn.answered();
        open.used = Instant::now();
        side.cursors.idle.borrow_mut().insert(id, open);
    }
    Ok(answer)
}

async fn end(side: Rc<Side>, role: Option<String>, id: i64) -> Done<bool> {
    if let Some(read) = side.cursors.read.borrow().get(&id) {
        // Whoever reads it finds its statement stopped, and ends it.
        if read.who == role {
            read.conn.leave();
        }
        return Ok(Ok(read.who == role));
    }
    let Some(open) = take(&side, &role, id) else { return Ok(Ok(false)) };
    open.conn.close(open.number).await?;
    Ok(Ok(true))
}
