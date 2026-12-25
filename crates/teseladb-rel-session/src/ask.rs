//! Statements with parameters for whoever has no connection of the protocol: the REST API and the MCP server
//! (036 FR-013). They go through the same messages as those of a client, and their answers are read from what the session
//! sends.

use core::net::IpAddr;
use std::collections::VecDeque;

use teseladb_rel_catalog::lsyscache::format_type;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_sqlwire::rel::PROTOCOL_3_0;
use teseladb_sqlwire::rel::cancel::CancelKey;
use teseladb_sqlwire::rel::client::statement::{self, Page};
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::hba::{self, Rule};
use teseladb_sqlwire::rel::start::{Replication, Startup};

use crate::channel;
use crate::dispatch::{self, Flow};
use crate::start::{Client, Login, Of, Progress, Site};

/// The most rows asked of a statement at a time.
const CHUNK: usize = 1_000;
/// The rules for who proved who it is before it came here.
const PROVEN: &str = "local all all trust\nhost all all all trust\n";

/// Takes what the session sent since the last time.
pub type Sent<'a> = &'a dyn Fn() -> Vec<u8>;

/// The values of a row, each as a text.
pub type Values = Vec<Option<Vec<u8>>>;

/// Who asks for statements, and where.
#[derive(Clone, Debug, Default)]
pub struct Asker {
    /// Its role.
    pub user: String,
    /// The database.
    pub database: String,
    /// The variables its session starts with.
    pub settings: Vec<(String, String)>,
    /// Its address and its port.
    pub address: Option<(IpAddr, u16)>,
    /// Whether its connection is encrypted.
    pub encrypted: bool,
}

/// The node for who proved who it is before: the role and the database still have to let it in.
struct Proven<'a>(&'a dyn Site, Vec<Rule>);

impl Site for Proven<'_> {
    fn rules(&self) -> Vec<Rule> {
        self.1.clone()
    }
    fn connections(&self, of: Of) -> SqlResult<i64> {
        self.0.connections(of)
    }
    fn count(&self, role: Oid, database: Oid) -> SqlResult<()> {
        self.0.count(role, database)
    }
    fn places(&self) -> i64 {
        self.0.places()
    }
    fn is_at(&self, address: IpAddr, name: &str) -> bool {
        self.0.is_at(address, name)
    }
    fn interfaces(&self) -> Vec<(IpAddr, u8)> {
        self.0.interfaces()
    }
    fn check_directory(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
    fn check_token(&self, _: &Rule, _: &str, _: &str) -> SqlResult<bool> {
        Ok(false)
    }
}

/// Makes the session one of who asks, as the start of a connection does.
///
/// # Errors
///
/// The role or the database is not there or does not let it in.
pub fn enter(
    s: &mut Session,
    sent: Sent<'_>,
    site: &dyn Site,
    key: CancelKey,
    asker: Asker,
) -> SqlResult<()> {
    let (address, port) = asker.address.unzip();
    let startup = Startup {
        protocol: PROTOCOL_3_0,
        user: asker.user,
        database: asker.database,
        options: None,
        settings: asker.settings,
        replication: Replication::No,
    };
    let site = Proven(site, hba::parse(PROVEN, "")?);
    let client = Client {
        address,
        port: port.unwrap_or_default(),
        encrypted: asker.encrypted,
        ..Client::default()
    };
    match Login::new(startup, key).begin(s, &site, client)? {
        Progress::Ready => {}
        Progress::Wait => return Err(SqlError::internal("a client that proved who it is")),
    }
    channel::of(s)?.flush(s)?;
    // What a session tells its client at the start, which nobody waits for here.
    drop(sent());
    Ok(())
}

/// A column of what a statement gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// Its name.
    pub name: String,
    /// Its type.
    pub kind: Oid,
    /// The name of its type, with its modifier.
    pub type_name: String,
}

/// A statement that ran, with what is left to read of it.
#[derive(Debug, Default)]
pub struct Statement {
    /// Its columns; none for one that gives no rows.
    pub columns: Vec<Column>,
    /// What it did, once it is over.
    pub tag: Option<String>,
    waiting: VecDeque<Values>,
    is_suspended: bool,
}

impl Statement {
    /// Runs a statement and reads its first rows, about as many as are wanted. If it is not [over](Statement::is_over), it
    /// goes on until its last row is read or somebody [leaves](leave) it.
    ///
    /// # Errors
    ///
    /// Those of the statement and of its commit.
    pub fn run(
        s: &mut Session,
        sent: Sent<'_>,
        text: &str,
        values: &[Option<&str>],
        wanted: usize,
    ) -> SqlResult<Statement> {
        let mut page = asked(s, sent, &statement::ask(text, values, limit(wanted)))?;
        let mut columns = Vec::new();
        for column in page.columns.take().unwrap_or_default() {
            let name = |s: &mut Session| format_type(s, column.kind, Some(column.typmod), false);
            // The statement that goes on has its transaction.
            let type_name =
                if dispatch::is_started(s) { name(s)? } else { dispatch::in_transaction(s, name)? };
            columns.push(Column { name: column.name, kind: column.kind, type_name });
        }
        let mut made = Statement { columns, ..Statement::default() };
        made.takes(page);
        Ok(made)
    }

    fn takes(&mut self, page: Page) {
        self.waiting.extend(page.rows);
        self.is_suspended = page.is_suspended;
        self.tag = page.tag;
    }

    /// Whether its last row was read.
    #[must_use]
    pub fn is_over(&self) -> bool {
        !self.is_suspended && self.waiting.is_empty()
    }

    /// The next rows, as many as are wanted unless they take more than some bytes; at least one if there is one.
    ///
    /// # Errors
    ///
    /// Those of the statement and of its commit.
    pub fn next(
        &mut self,
        s: &mut Session,
        sent: Sent<'_>,
        wanted: usize,
        bytes: usize,
    ) -> SqlResult<Vec<Values>> {
        let (mut rows, mut taken) = (Vec::new(), 0);
        while rows.len() < wanted {
            let Some(row) = self.waiting.pop_front() else {
                if !self.is_suspended {
                    break;
                }
                let page = asked(s, sent, &statement::more(limit(wanted - rows.len())))?;
                self.takes(page);
                continue;
            };
            taken += row.iter().flatten().map(Vec::len).sum::<usize>();
            if taken > bytes && !rows.is_empty() {
                self.waiting.push_front(row);
                break;
            }
            rows.push(row);
        }
        Ok(rows)
    }
}

/// Leaves the statement that goes on, without its other rows.
///
/// # Errors
///
/// Those of the commit.
pub fn leave(s: &mut Session, sent: Sent<'_>) -> SqlResult<()> {
    asked(s, sent, &[]).map(drop)
}

/// How many rows are asked for at once; the protocol has 0 for all of them.
fn limit(wanted: usize) -> i32 {
    i32::try_from(wanted.clamp(1, CHUNK)).unwrap_or(i32::MAX)
}

fn send(s: &mut Session, sent: Sent<'_>, messages: &[Message], page: &mut Page) -> SqlResult<()> {
    for message in messages {
        if dispatch::handle(s, message) == Flow::End {
            break;
        }
    }
    channel::of(s)?.flush(s)?;
    page.read(&sent())
}

/// Sends messages and reads their answer. A statement that is over ends, which commits its transaction.
fn asked(s: &mut Session, sent: Sent<'_>, messages: &[Message]) -> SqlResult<Page> {
    let mut page = Page::default();
    if let Err(e) = send(s, sent, messages, &mut page) {
        // What has no answer here leaves the session ready for something else.
        dispatch::undo(s)?;
        send(s, sent, &statement::end(), &mut Page::default())?;
        return Err(e);
    }
    if page.error.is_some() || !page.is_suspended {
        send(s, sent, &statement::end(), &mut page)?;
    }
    match page.error.take() {
        Some(e) => Err(e),
        None => Ok(page),
    }
}
