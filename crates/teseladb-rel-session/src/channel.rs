//! The client of a session: what it is sent, what it says while a statement runs, and what stops a statement. It is also
//! the service [`Env`] of the session, so that a notice goes out in its place among the results.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::services::SchemaInUse;
use teseladb_rel_core::{Env, Session, Severity, SqlError, SqlResult, SqlState, states};
use teseladb_rel_txn::client::Client;
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::out;

use crate::encoding::{self, Encoding};

/// The bytes that wait before they are sent, as in the reference.
const BUFFER: usize = 8192;
/// How often a transaction says that it goes on while its statement runs, in microseconds.
const BEAT: i64 = 1_000_000;

/// The node, as a session sees it: the socket, the clock and the turn of the core.
pub trait Port {
    /// The number of the backend, which tells it from every other of the cluster.
    fn backend(&self) -> i32;
    /// Sends bytes and leaves the buffer empty.
    fn send(&self, bytes: &mut Vec<u8>) -> SqlResult<()>;
    /// The next message, waiting for it; `None` when the client is gone.
    fn receive(&self) -> SqlResult<Option<Message>>;
    /// The next message if it already came. A port that cannot tell says that nothing did.
    fn arrived(&self) -> SqlResult<Arrived> {
        Ok(Arrived::Nothing)
    }
    /// Microseconds since 2000-01-01 UTC.
    fn now(&self) -> i64;
    /// Random bits good for keys.
    fn random(&self) -> u64;
    /// Waits, or less if the session is asked to stop.
    fn sleep(&self, micros: u64);
    /// Gives the core to others if the turn is over.
    fn turn(&self);
    /// Whether what the session does has to end because its node stops. Whoever serves a client asks it with
    /// [`Channel::stop`].
    fn is_stopping(&self) -> bool {
        false
    }
    /// The bytes of stack left.
    fn stack_left(&self) -> usize;
    /// The bytes of stack the message has used, or `None` when it is not known.
    fn stack_used(&self) -> Option<usize> {
        None
    }
    /// Writes to the log of the node.
    fn log(&self, message: &SqlError);
    /// Writes to the log of the node an error with the text of its statement.
    fn log_statement(&self, message: &SqlError, _statement: &str) {
        self.log(message);
    }
    /// Whether the node keeps an audit of the statements of the session.
    fn audits(&self) -> bool {
        false
    }
    /// Leaves in the audit a statement that ended, with its error if it failed.
    fn audit(&self, _statement: &str, _failed: Option<SqlState>) {}
    /// The settings of the cluster, by the name of their variables and in the order they were written, as they were at some
    /// moment.
    fn settings(&self, at: Moment) -> Vec<(String, String)>;
    /// The time zone the cluster was created with, which is that of the node that created it.
    fn zone(&self) -> Option<String> {
        None
    }
    /// The most sessions the node takes at a time, when it was told.
    fn most_sessions(&self) -> Option<usize> {
        None
    }
    /// Changes when the settings are read again.
    fn settings_version(&self) -> u64;
    /// `ALTER SYSTEM`: writes a setting, or takes it out when it has no value; every one of them without a name.
    fn alter_system(&self, name: Option<&str>, value: Option<&str>) -> SqlResult<()>;
}

/// What there is of a client, without waiting for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrived {
    /// It said nothing yet.
    Nothing,
    /// A message.
    Message(Message),
    /// It is gone.
    Gone,
}

/// When the settings of the cluster were read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// When the node started.
    Started,
    /// The last time they were asked to be read again.
    Reloaded,
    /// Now, whether they are in use or not.
    Written,
}

/// Why a session has to stop what it does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stop {
    /// It does not.
    #[default]
    No,
    /// Another connection asked to cancel the statement.
    Cancel,
    /// The client is gone.
    ClientGone,
    /// An administrator closed the connection, or the node stops.
    Terminate,
}

/// The limits of time in course: when each one ends, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Deadlines {
    statement: Option<i64>,
    transaction: Option<i64>,
}

/// What a session has in the ranges, which others undo once it says nothing for too long.
trait GoesOn {
    /// Says that it goes on, if it is time to.
    fn beat(&mut self) -> SqlResult<()>;
}

impl GoesOn for Client {
    fn beat(&mut self) -> SqlResult<()> {
        Client::beat(self)
    }
}

/// The client of a session.
pub struct Channel {
    port: Rc<dyn Port>,
    /// Whether the session is ending.
    ends: Cell<bool>,
    out: RefCell<Vec<u8>>,
    /// The notices that wait for the session, which has the functions of its encoding: only those that are not in ASCII, of
    /// a client whose encoding is not that of the server.
    pending: RefCell<Vec<SqlError>>,
    encoding: RefCell<Encoding>,
    client_level: Cell<Severity>,
    log_level: Cell<Severity>,
    statement_start: Cell<i64>,
    transaction_start: Cell<i64>,
    deadlines: Cell<Deadlines>,
    stop: Cell<Stop>,
    client: RefCell<Option<Rc<RefCell<dyn GoesOn>>>>,
    /// When the transaction last said that it goes on.
    beat: Cell<i64>,
    /// When the transaction of the session this one works for began.
    lent_start: Cell<Option<i64>>,
    /// Who takes the notices of a session that works for another one.
    redirect: RefCell<Option<Redirect>>,
    /// The versions of the schemas the statement works at, which it leaves before it waits.
    schema: RefCell<SchemaInUse>,
}

/// What takes a notice.
type Redirect = Rc<dyn Fn(&SqlError)>;

/// The channel of a session, in its slot.
#[derive(Default)]
struct Slot(Option<Rc<Channel>>);

/// The channel of a session. A session without a client has none.
pub fn of(s: &mut Session) -> SqlResult<Rc<Channel>> {
    let channel = s.slot::<Slot>().0.clone();
    channel.ok_or_else(|| SqlError::internal("the session has no client"))
}

/// Tells the client what it has not been told yet, before the session waits.
pub(crate) fn tell(s: &mut Session) {
    if let Ok(channel) = of(s) {
        channel.tell(s);
    }
}

fn canceled(why: &str) -> SqlError {
    SqlError::new(states::QUERY_CANCELED, format!("canceling statement due to {why}"))
}

/// The error of a transaction with no time left.
fn overlong() -> SqlError {
    terminated(states::TRANSACTION_TIMEOUT, "transaction timeout")
}

fn terminated(code: SqlState, why: &str) -> SqlError {
    let message = format!("terminating connection due to {why}");
    SqlError::message(Severity::Fatal, code, message)
}

impl Channel {
    /// The channel over a port. Once the session is made with it as its [`Env`], it has to be [attached](Self::attach).
    pub fn new(port: Rc<dyn Port>) -> Channel {
        let now = port.now();
        Channel {
            port,
            ends: Cell::new(false),
            out: RefCell::default(),
            pending: RefCell::default(),
            encoding: RefCell::default(),
            client_level: Cell::new(Severity::Notice),
            log_level: Cell::new(Severity::Warning),
            statement_start: Cell::new(now),
            transaction_start: Cell::new(now),
            deadlines: Cell::default(),
            stop: Cell::default(),
            client: RefCell::default(),
            beat: Cell::new(now),
            lent_start: Cell::default(),
            redirect: RefCell::default(),
            schema: RefCell::default(),
        }
    }

    /// Gives the channel to its session.
    pub fn attach(self: &Rc<Self>, s: &mut Session) {
        s.slot::<Slot>().0 = Some(self.clone());
    }

    /// The statements of the session work at these versions of the schemas.
    pub(crate) fn works_at(&self, schema: SchemaInUse) {
        self.schema.replace(schema);
    }

    /// The node.
    pub fn port(&self) -> &Rc<dyn Port> {
        &self.port
    }

    /// Writes messages, and sends them when they are enough.
    pub fn write(&self, s: &mut Session, f: impl FnOnce(&mut Vec<u8>)) -> SqlResult<()> {
        self.write_pending(s)?;
        f(&mut self.out.borrow_mut());
        if self.out.borrow().len() >= BUFFER { self.push() } else { Ok(()) }
    }

    /// Sends everything.
    pub fn flush(&self, s: &mut Session) -> SqlResult<()> {
        self.write_pending(s)?;
        self.push()
    }

    /// Sends the notices that waited for the session, which is going to wait itself.
    fn tell(&self, s: &mut Session) {
        // If the client is gone, the next message says so.
        let _ = self.write_pending(s);
    }

    fn push(&self) -> SqlResult<()> {
        // The buffer is not borrowed while the port waits: a notice of another module can come meanwhile.
        let mut bytes = self.out.take();
        if bytes.is_empty() {
            return Ok(());
        }
        // The client may read nothing until others go on.
        self.schema.borrow().let_go();
        let sent = self.port.send(&mut bytes);
        bytes.clear();
        let mut out = self.out.borrow_mut();
        if out.is_empty() {
            *out = bytes;
        }
        sent
    }

    fn write_pending(&self, s: &mut Session) -> SqlResult<()> {
        let pending = self.pending.take();
        if pending.is_empty() {
            return Ok(());
        }
        for notice in pending {
            self.write_error(s, &notice);
        }
        self.push()
    }

    /// Writes an error or a notice. What cannot be written in the encoding of the client goes without its text, as an
    /// error inside an error would never end.
    fn write_error(&self, s: &mut Session, e: &SqlError) {
        let encoding = self.encoding();
        let texts = RefCell::new(s);
        out::error(&mut self.out.borrow_mut(), e, &|text| {
            encoding::to_client(&mut texts.borrow_mut(), &encoding, text)
                .map_or_else(|_| b"?".to_vec(), |t| t.into_owned())
        });
    }

    /// Tells the client and the log of the error of a statement.
    pub fn error(&self, s: &mut Session, e: &SqlError) -> SqlResult<()> {
        self.failed(s, e, None)
    }

    /// The same with the text of the statement, for the log.
    pub fn failed(&self, s: &mut Session, e: &SqlError, statement: Option<&str>) -> SqlResult<()> {
        if e.severity >= self.log_level.get() {
            match statement {
                Some(statement) => self.port.log_statement(e, statement),
                None => self.port.log(e),
            }
        }
        crate::stat::failed(s, e);
        self.write_pending(s)?;
        self.write_error(s, e);
        Ok(())
    }

    /// The next message, after sending what waits.
    pub fn receive(&self, s: &mut Session) -> SqlResult<Option<Message>> {
        self.flush(s)?;
        self.schema.borrow().let_go();
        self.port.receive()
    }

    /// The encoding of the client.
    pub fn encoding(&self) -> Encoding {
        *self.encoding.borrow()
    }

    /// Changes it.
    pub fn set_encoding(&self, encoding: Encoding) {
        *self.encoding.borrow_mut() = encoding;
    }

    /// Changes the levels of `client_min_messages` and `log_min_messages`.
    pub fn set_levels(&self, client: Severity, log: Severity) {
        self.client_level.set(client);
        self.log_level.set(log);
    }

    /// A message came: its statement starts now.
    pub fn statement_started(&self) {
        self.statement_start.set(self.port.now());
    }

    /// The session works for the statement of another one: its statement and its transaction began when those did.
    pub(crate) fn works_for(&self, statement: i64, transaction: i64) {
        self.statement_start.set(statement);
        self.lent_start.set(Some(transaction));
    }

    /// From here on another session tells the client and the log of the notices of this one.
    pub(crate) fn redirect(&self, to: Redirect) {
        self.redirect.replace(Some(to));
    }

    /// A transaction starts and ends before some microseconds, 0 for no limit. It has the time of the statement in course,
    /// or the present one when it is not the first of its statement: a procedure ended the one before.
    pub fn transaction_started(&self, timeout: i64, within: bool) {
        if let Some(start) = self.lent_start.get() {
            // The session it works for watches its time.
            self.transaction_start.set(start);
            return;
        }
        let start = if within { self.port.now() } else { self.statement_start.get() };
        self.transaction_start.set(start);
        let transaction = (timeout > 0).then(|| self.port.now() + timeout);
        self.deadlines.set(Deadlines { transaction, ..self.deadlines.get() });
    }

    /// What of the session in the ranges has to say that it goes on while its statement runs.
    pub(crate) fn keep_alive(&self, client: Option<Rc<RefCell<Client>>>) {
        self.client.replace(client.map(|c| c as Rc<RefCell<dyn GoesOn>>));
        self.beat.set(self.port.now());
    }

    /// Says that the transaction goes on, when it is time: whoever waits for one that says nothing undoes it.
    fn beat(&self) -> SqlResult<()> {
        let now = self.port.now();
        if now < self.beat.get().saturating_add(BEAT) {
            return Ok(());
        }
        let client = self.client.borrow().clone();
        if let Some(client) = client {
            // One that is borrowed is waiting for a range. It says it once it has its answer, and if it does not, the
            // next look does.
            let Ok(mut client) = client.try_borrow_mut() else { return Ok(()) };
            client.beat()?;
        }
        self.beat.set(now);
        Ok(())
    }

    /// The transaction ended.
    pub fn transaction_ended(&self) {
        self.client.replace(None);
        self.deadlines.set(Deadlines { transaction: None, ..self.deadlines.get() });
    }

    /// The time of a statement counts from now, if it does not already, up to some microseconds, 0 for no limit.
    pub fn limit_statement(&self, timeout: i64) {
        let old = self.deadlines.get();
        let statement = match old.statement {
            _ if timeout <= 0 => None,
            Some(end) => Some(end),
            None => Some(self.port.now() + timeout),
        };
        self.deadlines.set(Deadlines { statement, ..old });
    }

    /// How long is left to what has a limit of time, in microseconds, and the error then: the transaction, and the
    /// statement if `with_statement`.
    pub(crate) fn time_left(&self, with_statement: bool) -> Option<(i64, SqlError)> {
        let limits = self.deadlines.get();
        let statement = limits.statement.filter(|_| with_statement);
        let left = |end: i64| end.saturating_sub(self.port.now()).max(0);
        match (limits.transaction, statement) {
            (Some(end), other) if other.is_none_or(|other| end <= other) => {
                Some((left(end), overlong()))
            }
            (_, end) => end.map(|end| (left(end), canceled("statement timeout"))),
        }
    }

    /// Whether the time of a statement counts.
    pub fn is_limited(&self) -> bool {
        self.deadlines.get().statement.is_some()
    }

    /// The statement ended.
    pub fn unlimit_statement(&self) {
        self.deadlines.set(Deadlines { statement: None, ..self.deadlines.get() });
    }

    /// Asks the session to stop: the next [`Env::check`] fails. A reason does not replace a stronger one.
    pub fn stop(&self, why: Stop) {
        self.stop.set(self.stop.get().max(why));
    }

    /// The session ends: nothing stops what it does from now on, which nobody else would do.
    pub fn ends(&self) {
        self.ends.set(true);
    }

    /// Forgets a cancellation that came when no statement was running.
    pub fn forget_cancel(&self) {
        if self.stop.get() == Stop::Cancel {
            self.stop.set(Stop::No);
        }
    }
}

impl Env for Channel {
    fn now(&self) -> i64 {
        self.port.now()
    }

    fn transaction_start(&self) -> i64 {
        self.transaction_start.get()
    }

    fn statement_start(&self) -> i64 {
        self.statement_start.get()
    }

    fn random(&self) -> u64 {
        self.port.random()
    }

    fn backend(&self) -> i32 {
        self.port.backend()
    }

    fn sleep(&self, micros: u64) -> SqlResult<()> {
        let end = self.now().saturating_add(i64::try_from(micros).unwrap_or(i64::MAX));
        loop {
            self.check()?;
            let now = self.now();
            if now >= end {
                return Ok(());
            }
            let limits = self.deadlines.get();
            let next =
                [limits.statement, limits.transaction].into_iter().flatten().fold(end, i64::min);
            self.schema.borrow().let_go();
            self.port.sleep(next.saturating_sub(now).max(1) as u64);
        }
    }

    fn check(&self) -> SqlResult<()> {
        self.port.turn();
        if self.ends.get() {
            // What it undoes can take long too.
            return self.beat();
        }
        if self.port.is_stopping() {
            self.stop(Stop::Terminate);
        }
        match self.stop.get() {
            Stop::No => {}
            Stop::Terminate => {
                return Err(terminated(states::ADMIN_SHUTDOWN, "administrator command"));
            }
            Stop::ClientGone => {
                let message = "connection to client lost";
                return Err(SqlError::message(
                    Severity::Fatal,
                    states::CONNECTION_FAILURE,
                    message,
                ));
            }
            Stop::Cancel => {
                self.stop.set(Stop::No);
                return Err(canceled("user request"));
            }
        }
        self.beat()?;
        let limits = self.deadlines.get();
        if limits == Deadlines::default() {
            return Ok(());
        }
        let now = self.port.now();
        if limits.transaction.is_some_and(|end| now >= end) {
            return Err(overlong());
        }
        if limits.statement.is_some_and(|end| now >= end) {
            self.unlimit_statement();
            return Err(canceled("statement timeout"));
        }
        Ok(())
    }

    fn stack_left(&self) -> usize {
        self.port.stack_left()
    }

    fn stack_used(&self) -> Option<usize> {
        self.port.stack_used()
    }

    fn notice(&self, notice: SqlError) {
        let level = notice.severity;
        let is_logged = level >= self.log_level.get() || level == Severity::Log;
        let is_told = level >= self.client_level.get() || level == Severity::Info;
        let redirect = self.redirect.borrow().clone();
        if let Some(redirect) = redirect {
            if is_logged || is_told {
                redirect(&notice);
            }
            return;
        }
        if is_logged {
            self.port.log(&notice);
        }
        if !is_told {
            return;
        }
        if !self.pending.borrow().is_empty() {
            self.pending.borrow_mut().push(notice);
            return;
        }
        let is_known = Cell::new(true);
        let mut message = Vec::new();
        out::error(&mut message, &notice, &|text| {
            is_known.set(is_known.get() && (self.encoding().is_server() || text.is_ascii()));
            text.as_bytes().to_vec()
        });
        if !is_known.get() {
            self.pending.borrow_mut().push(notice);
            return;
        }
        self.out.borrow_mut().append(&mut message);
        // It is sent now, whatever the statement does next. If the client is gone, the next message says so.
        let _ = self.push();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestPort;

    #[test]
    fn the_work_of_a_node_ends_when_the_node_stops() {
        let port = Rc::new(TestPort::default());
        let c = Channel::new(port.clone());
        assert!(c.check().is_ok());
        port.stopping.set(true);
        let e = c.check().unwrap_err();
        assert_eq!(e.message, "terminating connection due to administrator command");
        // What it undoes goes on.
        c.ends();
        assert!(c.check().is_ok());
    }

    #[test]
    fn a_statement_stops_when_it_is_asked_to_or_its_time_is_over() {
        let port = Rc::new(TestPort::default());
        let c = Channel::new(port.clone());
        assert!(c.check().is_ok());
        c.stop(Stop::Cancel);
        assert_eq!(c.check().unwrap_err().message, "canceling statement due to user request");
        assert!(c.check().is_ok());
        c.limit_statement(1000);
        // A second message of the same statement does not start its time again.
        port.now.set(port.now.get() + 600);
        c.limit_statement(1000);
        let e = c.sleep(10_000).unwrap_err();
        assert_eq!(e.message, "canceling statement due to statement timeout");
        c.transaction_started(500, false);
        port.now.set(port.now.get() + 500);
        let e = c.check().unwrap_err();
        assert_eq!(e.message, "terminating connection due to transaction timeout");
        assert_eq!(e.severity, Severity::Fatal);
        c.stop(Stop::Terminate);
        c.stop(Stop::Cancel);
        let e = c.check().unwrap_err();
        assert_eq!(e.message, "terminating connection due to administrator command");
        c.ends();
        port.now.set(port.now.get() + BEAT);
        assert!(c.check().is_ok());
        assert_eq!(c.beat.get(), port.now.get(), "it says that it goes on");
    }

    /// It is lent while it waits for a range, and then nothing said that it goes on.
    #[test]
    fn what_could_not_be_said_is_said_at_the_next_look() {
        struct Said(u32);
        impl GoesOn for Said {
            fn beat(&mut self) -> SqlResult<()> {
                self.0 += 1;
                Ok(())
            }
        }
        let port = Rc::new(TestPort::default());
        let c = Channel::new(port.clone());
        let said = Rc::new(RefCell::new(Said(0)));
        c.client.replace(Some(said.clone()));
        port.now.set(port.now.get() + BEAT);
        let lent = said.borrow_mut();
        assert!(c.check().is_ok());
        drop(lent);
        assert!(c.check().is_ok());
        assert_eq!(said.borrow().0, 1, "with no more time gone by");
        assert!(c.check().is_ok());
        assert_eq!(said.borrow().0, 1, "once each time");
    }

    #[test]
    fn a_transaction_that_starts_within_a_statement_has_its_own_time() {
        let port = Rc::new(TestPort::default());
        let c = Channel::new(port.clone());
        c.statement_started();
        let statement = c.statement_start();
        port.now.set(port.now.get() + 10);
        c.transaction_started(0, false);
        assert_eq!(c.transaction_start(), statement);
        c.transaction_started(0, true);
        assert_eq!((c.statement_start(), c.transaction_start()), (statement, statement + 10));
    }

    #[test]
    fn a_notice_under_the_level_of_the_client_is_not_sent() {
        let port = Rc::new(TestPort::default());
        let c = Channel::new(port.clone());
        c.set_levels(Severity::Warning, Severity::Error);
        c.notice(SqlError::notice("a"));
        assert!(c.out.borrow().is_empty());
        c.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, "b"));
        assert!(!port.sent.borrow().is_empty() && port.logged.borrow().is_empty());
    }

    #[test]
    fn a_notice_goes_at_once_if_its_text_is_the_same_for_the_client() {
        let port = Rc::new(TestPort::default());
        let c = Channel::new(port.clone());
        c.set_encoding(Encoding::named("latin1").unwrap());
        c.notice(SqlError::notice("a"));
        let sent = port.sent.take();
        assert!(!sent.is_empty());
        c.notice(SqlError::notice("\u{e9}"));
        // This one goes after the one that waits for the session.
        c.notice(SqlError::notice("b"));
        assert!(port.sent.borrow().is_empty() && c.pending.borrow().len() == 2);
    }
}
