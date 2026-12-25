//! What the tests of the session run over: a port in memory, and stages for a small language.

pub mod conversation;
pub mod stages;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_core::{FnTable, PgFn, Services, Session, SqlError, SqlResult, SqlState};
use teseladb_rel_testkit::Kit;
use teseladb_sqlwire::rel::frame::Message;

use crate::channel::{Arrived, Channel, Moment, Port};
use crate::links::Links;
use crate::notify::{Bus, Notification};
use crate::txn::SessionTxn;

/// The stack a test says it has left.
const STACK: usize = 1 << 20;

/// The node of a test.
#[derive(Default)]
pub struct TestPort {
    pub now: Cell<i64>,
    pub sent: RefCell<Vec<u8>>,
    pub logged: RefCell<Vec<SqlError>>,
    pub messages: RefCell<VecDeque<Message>>,
    pub started: RefCell<Vec<(String, String)>>,
    pub written: RefCell<Vec<(String, String)>>,
    pub reloaded: RefCell<Vec<(String, String)>>,
    pub version: Cell<u64>,
    pub backend: Cell<i32>,
    pub zone: RefCell<Option<String>>,
    pub most: Cell<Option<usize>>,
    /// Whether the statements are audited, and those that were.
    pub audits: Cell<bool>,
    pub audited: RefCell<Vec<(String, Option<SqlState>)>>,
    /// The statements that went to the log with their error.
    pub statements: RefCell<Vec<String>>,
    /// The stack in use, for a test that says it.
    pub used: Cell<Option<usize>>,
    /// Whether the node stops.
    pub stopping: Cell<bool>,
}

impl TestPort {
    /// Reads the settings again.
    pub fn reload(&self) {
        self.reloaded.replace(self.written.borrow().clone());
        self.version.set(self.version.get() + 1);
    }
}

impl Port for TestPort {
    fn backend(&self) -> i32 {
        self.backend.get()
    }

    fn send(&self, bytes: &mut Vec<u8>) -> SqlResult<()> {
        self.sent.borrow_mut().append(bytes);
        Ok(())
    }

    fn receive(&self) -> SqlResult<Option<Message>> {
        Ok(self.messages.borrow_mut().pop_front())
    }

    fn arrived(&self) -> SqlResult<Arrived> {
        let next = self.messages.borrow_mut().pop_front();
        Ok(next.map_or(Arrived::Nothing, Arrived::Message))
    }

    fn now(&self) -> i64 {
        self.now.get()
    }

    fn random(&self) -> u64 {
        7
    }

    fn sleep(&self, micros: u64) {
        self.now.set(self.now.get() + i64::try_from(micros).unwrap_or(i64::MAX));
    }

    fn turn(&self) {}

    fn is_stopping(&self) -> bool {
        self.stopping.get()
    }

    fn stack_left(&self) -> usize {
        STACK.saturating_sub(self.used.get().unwrap_or(0))
    }

    fn stack_used(&self) -> Option<usize> {
        self.used.get()
    }

    fn log(&self, message: &SqlError) {
        self.logged.borrow_mut().push(message.clone());
    }

    fn log_statement(&self, message: &SqlError, statement: &str) {
        self.log(message);
        self.statements.borrow_mut().push(statement.to_owned());
    }

    fn audits(&self) -> bool {
        self.audits.get()
    }

    fn audit(&self, statement: &str, failed: Option<SqlState>) {
        self.audited.borrow_mut().push((statement.to_owned(), failed));
    }

    fn settings(&self, at: Moment) -> Vec<(String, String)> {
        match at {
            Moment::Started => self.started.borrow().clone(),
            Moment::Reloaded => self.reloaded.borrow().clone(),
            Moment::Written => self.written.borrow().clone(),
        }
    }

    fn zone(&self) -> Option<String> {
        self.zone.borrow().clone()
    }

    fn most_sessions(&self) -> Option<usize> {
        self.most.get()
    }

    fn settings_version(&self) -> u64 {
        self.version.get()
    }

    fn alter_system(&self, name: Option<&str>, value: Option<&str>) -> SqlResult<()> {
        let mut written = self.written.borrow_mut();
        written.retain(|(old, _)| name.is_some_and(|name| old != name));
        if let (Some(name), Some(value)) = (name, value) {
            written.push((name.to_owned(), value.to_owned()));
        }
        Ok(())
    }
}

/// The notifications of a cluster in memory.
#[derive(Default)]
pub struct TestQueue {
    sent: RefCell<Vec<(i32, Notification)>>,
    pub used: Cell<f64>,
}

/// The place of a session in them.
pub struct TestBus {
    pub queue: Rc<TestQueue>,
    pub backend: i32,
    /// Each channel with the first one it is given.
    pub channels: RefCell<Vec<(String, usize)>>,
    at: Cell<usize>,
}

impl TestBus {
    pub fn new(queue: Rc<TestQueue>, backend: i32) -> TestBus {
        TestBus { queue, backend, channels: RefCell::default(), at: Cell::default() }
    }
}

impl Bus for TestBus {
    fn listen(&self, _: &mut Session, channel: &str) -> SqlResult<()> {
        self.channels.borrow_mut().push((channel.to_owned(), self.queue.sent.borrow().len()));
        Ok(())
    }

    fn unlisten(&self, channel: &str) {
        self.channels.borrow_mut().retain(|(c, _)| c != channel);
    }

    fn publish(&self, _: &mut Session, notifications: &[Notification]) -> SqlResult<()> {
        // It is the last thing a transaction does, and in memory it does not fail after.
        let sent = notifications.iter().map(|n| (self.backend, n.clone()));
        self.queue.sent.borrow_mut().extend(sent);
        Ok(())
    }

    fn ended(&self, _: bool) {}

    fn take(&self) -> SqlResult<Vec<(i32, Notification)>> {
        let sent = self.queue.sent.borrow();
        let from = self.at.replace(sent.len());
        let channels = self.channels.borrow();
        let new = sent.iter().enumerate().skip(from);
        let of = |(at, (_, n)): &(usize, &(i32, Notification))| {
            channels.iter().any(|(c, first)| **c == *n.channel && first <= at)
        };
        Ok(new.filter(of).map(|(_, n)| n.clone()).collect())
    }

    fn usage(&self, _: &mut Session) -> SqlResult<f64> {
        Ok(self.queue.used.get())
    }
}

/// The links of a test.
pub fn links() -> Links {
    Links {
        argument: stages::argument,
        reads_backward: |_, _| Ok(true),
        reset_sequences: |_| Ok(()),
        ..Links::default()
    }
}

/// A session with a client in memory.
pub struct Client {
    pub kit: Kit,
    pub port: Rc<TestPort>,
}

/// A session over the services in memory, with some functions.
pub fn client(functions: &[(&'static str, PgFn)]) -> Client {
    let mut table = FnTable::default();
    table.add(functions);
    client_with(table)
}

/// The same, with a table of functions.
pub fn client_with(mut table: FnTable) -> Client {
    let of_catalogs = teseladb_rel_catalog::describe::functions();
    let temporary = of_catalogs.iter().filter(|(name, _)| *name == "pg_my_temp_schema");
    table.add(&temporary.copied().collect::<Vec<_>>());
    let port = Rc::new(TestPort::default());
    let channel = Rc::new(Channel::new(port.clone()));
    let env = channel.clone();
    let mut kit = Kit::with_table_and(table, move |services| Services {
        txn: Rc::new(SessionTxn(services.txn.clone())),
        env,
        ..services
    });
    channel.attach(&mut kit.session);
    *kit.session.slot::<Links>() = links();
    let bus = TestBus::new(Rc::default(), 0);
    crate::notify::attach(&mut kit.session, Rc::new(bus));
    Client { kit, port }
}

/// A client that can run the statements of [`stages`], and was told of the variables when it connected.
pub fn talker() -> Client {
    greeted(client(
        &[stages::FUNCTIONS, crate::views::FUNCTIONS, crate::notify::FUNCTIONS].concat(),
    ))
}

/// The same with the functions of the types.
pub fn talker_with_types() -> Client {
    let mut table = FnTable::default();
    table.add(stages::FUNCTIONS);
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    greeted(client_with(table))
}

fn greeted(mut client: Client) -> Client {
    let s = &mut client.kit.session;
    crate::dispatch::install(s, stages::stages());
    crate::guc::start(s, teseladb_names::rel::PRODUCT_LOWER, &[]).expect("the role of the kit");
    crate::dispatch::ready(s).expect("the port takes everything");
    client.port.sent.take();
    client
}
