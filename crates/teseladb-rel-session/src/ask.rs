//! Statements with parameters for whoever has no connection of the protocol: the REST API and the MCP server
//! (036 FR-013). They go through the same messages as those of a client, and their answers are read from what the session
//! sends.

use core::net::IpAddr;
use std::collections::VecDeque;

use teseladb_rel_catalog::lsyscache::format_type;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_sqlwire::rel::PROTOCOL_3_0;
use teseladb_sqlwire::rel::auth::{CertNames, Given};
use teseladb_sqlwire::rel::cancel::CancelKey;
use teseladb_sqlwire::rel::client::statement::{self, Page};
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::start::{Replication, Startup};

use crate::channel;
use crate::dispatch::{self, Flow};
use crate::guc::check::is_superuser;
use crate::limits::{self, Door};
use crate::start::{self, Client, Login, Proof, Site};

/// The most rows asked of a statement at a time.
const CHUNK: usize = 1_000;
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
    /// The names of its certificate, if it gave a good one.
    pub certificate: Option<CertNames>,
    /// That it proved who it is; without it, only a rule that asks for nothing lets it in.
    pub proof: Option<Proof>,
    /// By which door it comes.
    pub door: Option<Door>,
}

impl Asker {
    /// What it would say and be as a client of a connection.
    fn starts(self) -> (Startup, Client) {
        let (address, port) = self.address.unzip();
        let startup = Startup {
            protocol: PROTOCOL_3_0,
            user: self.user,
            database: self.database,
            options: None,
            settings: self.settings,
            replication: Replication::No,
        };
        let client = Client {
            address,
            port: port.unwrap_or_default(),
            encrypted: self.encrypted,
            certificate: self.certificate,
            ..Client::default()
        };
        (startup, client)
    }
}

/// Makes the session one of who asks, as the start of a connection does, by the rules of the node.
///
/// # Errors
///
/// The rules, the role or the database do not let it in.
pub fn enter(
    s: &mut Session,
    sent: Sent<'_>,
    site: &dyn Site,
    key: CancelKey,
    asker: Asker,
) -> SqlResult<bool> {
    let (proof, door) = (asker.proof.clone(), asker.door);
    let (startup, client) = asker.starts();
    let mut login = Login::new(startup, key);
    login.door = door;
    login.begin_proved(s, site, client, proof.as_ref())?;
    channel::of(s)?.flush(s)?;
    // What a session tells its client at the start, which nobody waits for here.
    drop(sent());
    Ok(login.is_superuser())
}

/// Whether who asks is who it says: its proof, or why not, which nobody but the log learns, nor by the time it takes. It has
/// to give what the rule of the node asks a connection like its own for. One that names no database needs the rule of any of
/// them, of which `first` is tried first.
///
/// # Errors
///
/// The catalogs do not answer.
pub fn proves(
    s: &mut Session,
    site: &dyn Site,
    asker: &Asker,
    given: &Given,
    first: &str,
) -> SqlResult<Result<Proof, SqlError>> {
    let (startup, client) = asker.clone().starts();
    start::proves(s, site, &startup, &client, (given, first), asker.door)
}

/// Fails if the database of a session does not take statements by a door now.
///
/// # Errors
///
/// That one, or the catalogs do not answer.
pub fn goes_on(s: &mut Session, door: Door) -> SqlResult<()> {
    let look = |s: &mut Session| {
        let (role, database) = (s.session_user, s.database);
        if is_superuser(s, role)? { Ok(()) } else { limits::is_open(s, door, database) }
    };
    if dispatch::is_started(s) { look(s) } else { dispatch::in_transaction(s, look) }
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
        // The names of the types were read after the answer.
        dispatch::rests(s);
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

/// How long a statement that goes on may wait for somebody to read its next rows, in microseconds, if its session has a limit
/// for it: that of who is idle in a transaction, or what is left to its transaction.
#[must_use]
pub fn idle_limit(s: &mut Session) -> Option<i64> {
    dispatch::reader_limit(s)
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

fn send(s: &mut Session, sent: Sent<'_>, messages: &[Message], page: &mut Page) -> SqlResult<Flow> {
    let mut flow = Flow::Next;
    for message in messages {
        flow = dispatch::handle(s, message);
        if flow == Flow::End {
            break;
        }
    }
    channel::of(s)?.flush(s)?;
    page.read(&sent())?;
    dispatch::rests(s);
    Ok(flow)
}

/// Sends messages and reads their answer. A statement that is over ends, which commits its transaction.
fn asked(s: &mut Session, sent: Sent<'_>, messages: &[Message]) -> SqlResult<Page> {
    let mut page = Page::default();
    let flow = match send(s, sent, messages, &mut page) {
        Ok(Flow::Next) if page.error.is_some() || !page.is_suspended => {
            send(s, sent, &statement::end(), &mut page)?
        }
        Ok(flow) => flow,
        Err(e) => {
            // What has no answer here leaves the session ready for something else.
            dispatch::undo(s)?;
            send(s, sent, &statement::end(), &mut Page::default())?;
            return Err(e);
        }
    };
    if flow == Flow::End {
        // The end of the messages would commit what the session did until it had to end.
        dispatch::undo(s)?;
        let gone = || SqlError::new(states::CONNECTION_FAILURE, "the session ended");
        return Err(page.error.take().unwrap_or_else(gone));
    }
    match page.error.take() {
        Some(e) => Err(e),
        None => Ok(page),
    }
}
