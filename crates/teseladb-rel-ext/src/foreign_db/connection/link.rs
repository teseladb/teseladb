//! An open connection and the orders that go through it.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use teseladb_rel_core::remote::{Answer, Block, Network, Remote, Request, SharedRemote, Tuples};
use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, states};

/// A scan whose rows were asked for and not taken yet.
pub trait Waiting {
    /// Takes the rows: `process_pending_request`.
    fn receive(&mut self, s: &mut Session) -> SqlResult<()>;
}

/// The request that a connection has not answered yet, of an `Append` that waits for several: `pendingAreq`.
#[derive(Clone)]
pub struct Pending {
    /// The number of the `Append`.
    pub append: usize,
    /// The scan the rows are for.
    pub scan: Rc<RefCell<dyn Waiting>>,
}

/// A connection that several scans can share. When it is closed, those that still have it can do nothing with it.
pub struct Link {
    remote: SharedRemote,
    pending: RefCell<Option<Pending>>,
}

/// `pgfdw_report_error`: the error of this side for what an order gave there.
pub fn report(answer: Option<Answer>, sql: Option<&str>) -> SqlError {
    let (code, message, fields) = match answer {
        Some(Answer::Error(e)) => (e.code, e.message, *e.fields),
        _ => (states::CONNECTION_FAILURE, String::new(), Default::default()),
    };
    let message = if message.is_empty() {
        "could not obtain message string for remote error".to_owned()
    } else {
        message
    };
    let mut error = SqlError::new(code, message);
    (error.fields.detail, error.fields.hint) = (fields.detail, fields.hint);
    error.fields.context = fields.context;
    error.fields.context.extend(sql.map(|sql| format!("remote SQL command: {sql}")));
    error
}

/// The same as a warning.
pub fn warning(answer: Option<Answer>, sql: &str) -> SqlError {
    SqlError { severity: Severity::Warning, ..report(answer, Some(sql)) }
}

fn severity(severity: Severity) -> &'static str {
    match severity {
        Severity::Debug(_) => "DEBUG",
        Severity::Log => "LOG",
        Severity::Info => "INFO",
        Severity::Notice => "NOTICE",
        Severity::Warning => "WARNING",
        Severity::Error => "ERROR",
        Severity::Fatal => "FATAL",
    }
}

impl Link {
    /// A connection that was opened now.
    pub fn new(remote: Box<dyn Remote>) -> Rc<Link> {
        Rc::new(Link { remote: Rc::new(RefCell::new(Some(remote))), pending: RefCell::default() })
    }

    /// The connection itself, to wait for it with others.
    pub fn shared(&self) -> SharedRemote {
        self.remote.clone()
    }

    /// The request that is not answered yet.
    pub fn pending(&self) -> Option<Pending> {
        self.pending.borrow().clone()
    }

    /// Keeps the request that was sent now.
    pub fn expect(&self, request: Pending) {
        self.pending.replace(Some(request));
    }

    /// Nobody waits any more for what was asked for: its transaction is undone.
    pub fn abandon(&self) {
        self.pending.replace(None);
    }

    /// Takes the rows that were asked for, for the connection to be used for something else.
    pub fn settle(&self, s: &mut Session) -> SqlResult<()> {
        let pending = self.pending.replace(None);
        pending.map_or(Ok(()), |of| of.scan.borrow_mut().receive(s))
    }

    /// Does something with the connection, and tells the log what came with it.
    pub fn with<T>(
        &self,
        s: &mut Session,
        f: impl FnOnce(&mut Session, &mut dyn Remote) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let mut remote = self.remote.borrow_mut();
        let Some(remote) = remote.as_deref_mut() else {
            return Err(SqlError::new(states::CONNECTION_FAILURE, "no connection to the server"));
        };
        let result = f(s, remote);
        for notice in remote.notices() {
            let (kind, text) = (severity(notice.severity), notice.message);
            let text = format!("received message via remote connection: {kind}:  {text}");
            s.notice(SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, text));
        }
        result
    }

    /// Something of the connection, or `other` when it is closed.
    pub fn ask<T>(&self, other: T, f: impl FnOnce(&dyn Remote) -> T) -> T {
        self.remote.borrow().as_deref().map_or(other, f)
    }

    /// Closes it.
    pub fn close(&self) {
        self.remote.replace(None);
    }

    /// Whether it can still be used.
    pub fn is_open(&self) -> bool {
        self.ask(false, |r| r.is_open())
    }

    /// Whether the other side has cut it.
    pub fn is_cut(&self) -> bool {
        self.remote.borrow_mut().as_deref_mut().is_none_or(|r| r.is_cut())
    }

    /// Where its transaction is.
    pub fn block(&self) -> Block {
        self.ask(Block::Unknown, |r| r.block())
    }

    /// The version of the other server.
    pub fn version(&self) -> i32 {
        self.ask(0, |r| r.version())
    }

    /// Sends an order without waiting for its answer.
    pub fn send(&self, s: &mut Session, what: Request<'_>) -> SqlResult<()> {
        self.with(s, |s, remote| remote.send(s, what))
    }

    /// `pgfdw_get_result`: the last answer of the order that was sent.
    pub fn result(&self, s: &mut Session) -> SqlResult<Option<Answer>> {
        self.with(s, |s, remote| {
            let mut last = None;
            while let Some(answer) = remote.next(s)? {
                let is_copy =
                    matches!(answer, Answer::CopyIn(_) | Answer::CopyOut(_) | Answer::CopyBoth(_));
                last = Some(answer);
                if is_copy || !remote.is_open() {
                    break;
                }
            }
            Ok(last)
        })
    }

    /// `pgfdw_exec_query`
    pub fn run(&self, s: &mut Session, what: Request<'_>) -> SqlResult<Option<Answer>> {
        self.send(s, what)?;
        self.result(s)
    }

    /// Runs an order that gives rows.
    pub fn rows(&self, s: &mut Session, sql: &str) -> SqlResult<Tuples> {
        self.rows_of(s, sql, sql)
    }

    /// The same, when the text that an error shows is another.
    pub fn rows_of(&self, s: &mut Session, sql: &str, shown: &str) -> SqlResult<Tuples> {
        match self.run(s, Request::Query(sql))? {
            Some(Answer::Tuples(tuples)) => Ok(tuples),
            other => Err(report(other, Some(shown))),
        }
    }

    /// The end of an order that gives none, whose text is `sql`.
    pub fn done(&self, s: &mut Session, sql: &str) -> SqlResult<()> {
        match self.result(s)? {
            Some(Answer::Command(_)) => Ok(()),
            other => Err(report(other, Some(sql))),
        }
    }

    /// `do_sql_command`: runs an order that gives no rows.
    pub fn command(&self, s: &mut Session, sql: &str) -> SqlResult<()> {
        self.send(s, Request::Query(sql))?;
        self.done(s, sql)
    }

    /// Waits until it has something to read; false when the time was over before.
    pub fn wait(&self, s: &mut Session, limit: Duration) -> SqlResult<bool> {
        let network = Network::of(s)?;
        self.with(s, |s, remote| Ok(network.wait(s, &mut [remote], Some(limit))?.is_some()))
    }
}
