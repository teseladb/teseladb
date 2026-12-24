//! The connections of a session to other servers, and the transactions it has open in them: translated from connection.c.
//! Each one is of a mapping of a user, and is kept when the transaction ends.

mod ends;
pub(super) mod functions;
mod link;
mod open;

use std::rc::Rc;

use teseladb_rel_catalog::foreign::{Mapping, server};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{CacheId, Oid, Row, Session, SqlError, SqlResult, states};

pub use link::{Link, Pending, Waiting, report, warning};

/// A connection that is kept: `ConnCacheEntry`.
#[derive(Default)]
struct Entry {
    /// The mapping of a user it is of.
    mapping: Oid,
    /// The connection, if it is open. The rest is only of an open one.
    link: Option<Rc<Link>>,
    server: Oid,
    /// How many transactions it has open there one inside another.
    depth: usize,
    /// Whether the innermost of them writes nothing.
    read_only: bool,
    /// Whether some statement was prepared in this transaction.
    prepared: bool,
    /// Whether some transaction inside this one was undone.
    failed: bool,
    /// Whether its transaction is changing: when this stays after an error, nobody knows how it is.
    changing: bool,
    commits_at_once: bool,
    aborts_at_once: bool,
    /// Whether it has to be closed as soon as its transaction ends.
    stale: bool,
    keeps: bool,
    /// The rows of the catalogs it was opened with.
    from: (Option<Rc<Row>>, Option<Rc<Row>>),
}

/// The connections of a session.
#[derive(Default)]
struct Connections {
    all: Vec<Entry>,
    /// The version of the catalogs they were looked at with.
    version: u64,
    /// Whether some was used in this transaction, whose end is then waited for.
    used: bool,
    /// The transactions inside it whose end is waited for.
    levels: Vec<usize>,
    /// The outermost of the transactions that write nothing; 0 when there is none.
    read_only_level: usize,
    cursors: u32,
    statements: u32,
}

/// The two rows that say how to open a connection.
fn origin(
    s: &mut Session,
    mapping: Oid,
    server: Oid,
) -> SqlResult<(Option<Rc<Row>>, Option<Rc<Row>>)> {
    let server = s.lookup(CacheId::Foreignserveroid, &[server.into()])?;
    Ok((server, s.lookup(CacheId::Usermappingoid, &[mapping.into()])?))
}

/// `pgfdw_inval_callback`: closes the connections whose server or whose user changed, or marks them to be closed at the end
/// of the transaction that uses them.
fn refresh(s: &mut Session) -> SqlResult<()> {
    let version = s.catalog().version(s);
    let connections = s.slot::<Connections>();
    if std::mem::replace(&mut connections.version, version) == version {
        return Ok(());
    }
    for at in 0..s.slot::<Connections>().all.len() {
        let known = entry(s, at);
        if known.link.is_none() || known.stale {
            continue;
        }
        let (mapping, server) = (known.mapping, known.server);
        let now = origin(s, mapping, server)?;
        let entry = entry(s, at);
        if now != entry.from {
            entry.stale = true;
            if entry.depth == 0 {
                entry.close();
            }
        }
    }
    Ok(())
}

impl Entry {
    fn close(&mut self) {
        if let Some(link) = self.link.take() {
            link.close();
        }
    }

    /// `pgfdw_reset_xact_state`: a transaction of it ended. One that is not as it should be is closed.
    fn ended(&mut self, whole: bool, read_only_level: usize) {
        if !whole {
            self.depth -= 1;
            if self.depth + 1 == read_only_level {
                self.read_only = false;
            }
            return;
        }
        (self.depth, self.read_only) = (0, false);
        let is_idle = self.link.as_ref().is_some_and(|link| {
            link.is_open() && link.block() == teseladb_rel_core::remote::Block::Idle
        });
        if !is_idle || self.changing || self.stale || !self.keeps {
            self.close();
        }
    }
}

/// The entry in a place, which its caller knows that is there.
fn entry(s: &mut Session, at: usize) -> &mut Entry {
    &mut s.slot::<Connections>().all[at]
}

/// The connection of an entry.
fn link(s: &mut Session, at: usize) -> SqlResult<Rc<Link>> {
    let link = entry(s, at).link.clone();
    link.ok_or_else(|| SqlError::internal("a connection that is not open"))
}

/// `pgfdw_reject_incomplete_xact_state_change`
fn check_whole(s: &mut Session, at: usize) -> SqlResult<()> {
    let entry = entry(s, at);
    if entry.link.is_none() || !entry.changing {
        return Ok(());
    }
    let of = entry.server;
    let name = server(s, of)?.name;
    let message =
        format!("connection to server \"{name}\" cannot be used due to abort cleanup failure");
    Err(SqlError::new(states::CONNECTION_EXCEPTION, message))
}

/// `make_new_connection`
fn renew(s: &mut Session, at: usize, user: &Mapping) -> SqlResult<()> {
    let server = server(s, user.server)?;
    let made = Entry {
        mapping: user.oid,
        link: None,
        server: server.oid,
        commits_at_once: open::is_on(&server, "parallel_commit", false)?,
        aborts_at_once: open::is_on(&server, "parallel_abort", false)?,
        keeps: open::is_on(&server, "keep_connections", true)?,
        from: origin(s, user.oid, server.oid)?,
        ..Entry::default()
    };
    *entry(s, at) = made;
    let link = open::open(s, &server, user)?;
    entry(s, at).link = Some(link);
    Ok(())
}

/// Runs an order that changes the transaction of an entry. If it fails nobody knows how it is until it is undone.
fn change(s: &mut Session, at: usize, sql: &str) -> SqlResult<()> {
    let link = link(s, at)?;
    entry(s, at).changing = true;
    link.command(s, sql)
}

/// `begin_remote_xact`: opens there as many transactions as this side has open, with the same modes. It is always at least
/// `REPEATABLE READ`, for the scans of a statement to see the same.
fn begin(s: &mut Session, at: usize) -> SqlResult<()> {
    const WITH_DEFERRABLE: i32 = 90_100;
    let txn = s.txn();
    if !txn.read_only(s) {
        s.slot::<Connections>().read_only_level = 0;
    } else if s.slot::<Connections>().read_only_level == 0 {
        s.slot::<Connections>().read_only_level = txn.read_only_depth(s);
    }
    let level = s.slot::<Connections>().read_only_level;
    let here = txn.depth(s).max(1);
    if entry(s, at).depth == 0 {
        let is_serializable = txn.isolation(s) == Isolation::Serializable;
        let isolation = if is_serializable { "SERIALIZABLE" } else { "REPEATABLE READ" };
        let mut sql = format!("START TRANSACTION ISOLATION LEVEL {isolation}");
        if level == 1 {
            sql.push_str(" READ ONLY");
        }
        if txn.deferrable(s) && link(s, at)?.version() >= WITH_DEFERRABLE {
            sql.push_str(" DEFERRABLE");
        }
        change(s, at, &sql)?;
        let entry = entry(s, at);
        (entry.depth, entry.read_only, entry.changing) = (1, level == 1, false);
    } else if !entry(s, at).read_only && entry(s, at).depth == level {
        // It became one that writes nothing after it was opened there.
        change(s, at, "SET TRANSACTION READ ONLY")?;
        let entry = entry(s, at);
        (entry.read_only, entry.changing) = (true, false);
    }
    while entry(s, at).depth < here {
        let next = entry(s, at).depth + 1;
        let mut sql = format!("SAVEPOINT s{next}");
        if next == level {
            sql.push_str("; SET TRANSACTION READ ONLY");
        }
        change(s, at, &sql)?;
        let entry = entry(s, at);
        (entry.depth, entry.changing) = (next, false);
        entry.read_only |= next == level;
    }
    ends::wait(s, here)
}

/// `GetConnection`: the connection of a user to a server, with a transaction as deep as that of this session. `prepares`
/// says that a statement is going to be prepared, which has to be forgotten if the transaction is undone.
pub fn connection(s: &mut Session, user: &Mapping, prepares: bool) -> SqlResult<Rc<Link>> {
    refresh(s)?;
    let connections = s.slot::<Connections>();
    let at = match connections.all.iter().position(|e| e.mapping == user.oid) {
        Some(at) => at,
        None => {
            connections.all.push(Entry { mapping: user.oid, ..Entry::default() });
            connections.all.len() - 1
        }
    };
    ends::wait(s, 1)?;
    check_whole(s, at)?;
    if entry(s, at).link.is_none() {
        renew(s, at, user)?;
    }
    link(s, at)?.settle(s)?;
    if let Err(e) = begin(s, at) {
        let is_lost = e.code == states::CONNECTION_FAILURE && !link(s, at)?.is_open();
        if !is_lost || entry(s, at).depth > 0 {
            return Err(e);
        }
        // It was closed from there while it was not used.
        entry(s, at).close();
        renew(s, at, user)?;
        begin(s, at)?;
    }
    entry(s, at).prepared |= prepares;
    link(s, at)
}

/// `GetCursorNumber`: a number for a cursor, that no other of the transaction has.
pub fn cursor_number(s: &mut Session) -> u32 {
    let connections = s.slot::<Connections>();
    connections.cursors = connections.cursors.wrapping_add(1);
    connections.cursors
}

/// `GetPrepStmtNumber`: a number for a prepared statement, that no other of the session has.
pub fn statement_number(s: &mut Session) -> u32 {
    let connections = s.slot::<Connections>();
    connections.statements = connections.statements.wrapping_add(1);
    connections.statements
}
