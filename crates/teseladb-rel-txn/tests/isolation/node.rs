//! Sessions over the cluster of the tests, each on a thread of its own. One runs at a time: the node stands still while a
//! session runs, and a session stands still from what it asks until the node answers.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use teseladb_hlc::Hlc;
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::changed::{ChangedPage, Since};
use teseladb_range::host::{RangeError, Reply, ReqId};
use teseladb_range::push::TxnView;
use teseladb_range::pushdown::{self, Program, Room};
use teseladb_rel_core::error::{SqlError, SqlResult};
use teseladb_rel_core::states;
use teseladb_rel_testkit::isolation::{Answer, Sessions};
use teseladb_rel_txn::client::Pulse;
use teseladb_rel_txn::deadlock::{SessionView, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::locks::node::{Blocked, NodeAsk, Owner};
use teseladb_rel_txn::port::{Ask, Cluster, Held, Page, Pieces, Read, Then};
use teseladb_rel_txn::snapshot::Exported;
use teseladb_rel_txn::xid::snapshot::PgSnapshot;

use super::cluster::TestCluster;
use super::talk::{Made, Talker};

/// How long a session waits without anything happening before it is told that it does.
const CALM_MS: u64 = 120;
/// How long a statement may last.
const LONGEST_MS: u64 = 30_000;

type Answers = Vec<Result<Reply, RangeError>>;

enum Event {
    /// Something to do at once in the node.
    Job(Box<dyn FnOnce(&TestCluster) + Send>),
    /// Requests, with when to stop waiting for them.
    Ask(Vec<Ask>, WriteConcern, u64, Sender<Option<Answers>>),
    /// Until when it sleeps.
    Sleep(u64, Sender<()>),
    /// The statements ended, with the notices.
    Ended(Vec<Answer>, Vec<String>),
}

enum State {
    Idle,
    Asking(Vec<ReqId>, u64, Sender<Option<Answers>>),
    Sleeping(u64, Sender<()>),
}

/// The cluster as a session sees it from its thread.
pub struct Remote {
    events: Sender<Event>,
    session: u64,
    /// When the statement in course has to end.
    pub deadline: Cell<u64>,
}

impl Remote {
    fn job<R: Send + 'static>(&self, run: impl FnOnce(&TestCluster) -> R + Send + 'static) -> R {
        let (out, back) = channel();
        let job = move |c: &TestCluster| out.send(run(c)).expect("the session waits");
        self.events.send(Event::Job(Box::new(job))).unwrap_or_else(closed);
        back.recv().unwrap_or_else(closed)
    }

    fn ask(&self, asks: Vec<Ask>, wc: WriteConcern) -> SqlResult<Answers> {
        let (out, back) = channel();
        self.events.send(Event::Ask(asks, wc, self.deadline.get(), out)).unwrap_or_else(closed);
        back.recv().unwrap_or_else(closed).ok_or_else(over)
    }
}

/// The case is over, and the thread of the session with it.
fn closed<E, T>(_: E) -> T {
    std::panic::resume_unwind(Box::new(()))
}

fn over() -> SqlError {
    SqlError::new(states::QUERY_CANCELED, "canceling statement due to statement timeout")
}

impl Cluster for Remote {
    fn now(&self) -> Hlc {
        self.job(Cluster::now)
    }
    fn keep_alive(&self, _: &Rc<Pulse>) {
        // Its ranges are in memory: no wait for one is long enough for others to undo a transaction.
    }
    fn uncertain_ms(&self) -> u64 {
        self.job(Cluster::uncertain_ms)
    }
    fn reach(&self, at: Hlc) -> SqlResult<()> {
        self.job(move |c| c.reach(at).unwrap());
        Ok(())
    }
    fn range_end(&self, key: &[u8]) -> SqlResult<Vec<u8>> {
        let key = key.to_vec();
        Ok(self.job(move |c| c.range_end(&key).unwrap()))
    }
    fn forget_route(&self, _: &[u8]) {}
    fn send(&self, asks: Vec<Ask>) -> SqlResult<Answers> {
        self.ask(asks, WriteConcern { w: W::Majority, j: true })
    }
    fn send_soon(&self, asks: Vec<Ask>) -> SqlResult<Answers> {
        self.ask(asks, WriteConcern { w: W::Nodes(1), j: false })
    }
    fn post_after(&self, ask: Ask, then: Then) {
        self.job(move |c| c.post_after(ask, then));
    }
    fn post(&self, asks: Vec<Ask>) {
        self.job(move |c| c.post(asks));
    }
    fn get(
        &self,
        keys: &[Vec<u8>],
        read: &Read,
    ) -> SqlResult<Result<Vec<Option<Vec<u8>>>, RangeError>> {
        let (keys, read) = (keys.to_vec(), read.clone());
        Ok(self.job(move |c| c.get(&keys, &read).unwrap()))
    }
    fn scan(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
        backward: bool,
    ) -> SqlResult<Result<Page, RangeError>> {
        let (start, end, read) = (start.to_vec(), end.to_vec(), read.clone());
        Ok(self.job(move |c| c.scan((&start, &end), &read, limit, backward).unwrap()))
    }
    fn scan_rows_columns(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
    ) -> SqlResult<Option<Result<Pieces, RangeError>>> {
        let (start, end, read) = (start.to_vec(), end.to_vec(), read.clone());
        Ok(self.job(move |c| c.scan_rows_columns((&start, &end), &read, limit).unwrap()))
    }
    fn pushdown(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        program: &Program,
        room: Room,
    ) -> SqlResult<Option<Result<pushdown::Page, RangeError>>> {
        let (start, end, read) = (start.to_vec(), end.to_vec(), read.clone());
        let program = program.clone();
        Ok(self.job(move |c| c.pushdown((&start, &end), &read, &program, room).unwrap()))
    }
    fn changed_rows(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        since: Since,
        limit: usize,
    ) -> SqlResult<Result<Option<ChangedPage>, RangeError>> {
        let (start, end, read) = (start.to_vec(), end.to_vec(), read.clone());
        Ok(self.job(move |c| c.changed_rows((&start, &end), &read, since, limit).unwrap()))
    }

    fn clear(&self, (start, end): (&[u8], &[u8])) -> SqlResult<()> {
        let (start, end) = (start.to_vec(), end.to_vec());
        self.job(move |c| c.clear((&start, &end)).unwrap());
        Ok(())
    }
    fn held(&self, (start, end): (&[u8], &[u8]), view: &TxnView) -> SqlResult<Held> {
        let (start, end, view) = (start.to_vec(), end.to_vec(), view.clone());
        Ok(self.job(move |c| c.held((&start, &end), &view).unwrap()))
    }
    fn assign_xid(&self) -> SqlResult<u64> {
        Ok(self.job(|c| c.assign_xid().unwrap()))
    }
    fn end_xid(&self, xid: u64, at: Hlc) {
        self.job(move |c| c.end_xid(xid, at));
    }
    fn leave_xid(&self, xid: u64) {
        self.job(move |c| c.leave_xid(xid));
    }
    fn running_at(&self, at: Hlc) -> SqlResult<PgSnapshot> {
        Ok(self.job(move |c| c.running_at(at).unwrap()))
    }
    fn next_xid(&self) -> SqlResult<u64> {
        Ok(self.job(|c| c.next_xid().unwrap()))
    }
    fn export(&self, snapshot: Exported) -> SqlResult<String> {
        Ok(self.job(move |c| c.export(snapshot).unwrap()))
    }
    fn forget_export(&self, name: &str) {
        let name = name.to_owned();
        self.job(move |c| c.forget_export(&name));
    }
    fn exported(&self, name: &str) -> SqlResult<Option<Exported>> {
        let name = name.to_owned();
        Ok(self.job(move |c| c.exported(&name).unwrap()))
    }
    fn session(&self) -> u64 {
        self.session
    }
    fn lock(&self, ask: NodeAsk, everywhere: bool) -> SqlResult<Vec<Blocked>> {
        Ok(self.job(move |c| c.lock(ask, everywhere).unwrap()))
    }
    fn lock_alive(
        &self,
        ask: NodeAsk,
        everywhere: bool,
        _: &mut dyn FnMut() -> SqlResult<()>,
    ) -> SqlResult<Vec<Blocked>> {
        // The only node is this one, which always answers.
        self.lock(ask, everywhere)
    }
    fn unlock(&self, ask: NodeAsk, everywhere: bool) {
        self.job(move |c| c.unlock(ask, everywhere));
    }
    fn locks(&self) -> SqlResult<Vec<(Object, Owner, u8)>> {
        Ok(self.job(|c| c.locks().unwrap()))
    }
    fn waiting(&self, wait: Option<Wait>) {
        self.job(move |c| c.waiting(wait));
    }
    fn sessions(&self) -> SqlResult<Vec<SessionView>> {
        Ok(self.job(|c| c.sessions().unwrap()))
    }
    fn sleep_ms(&self, ms: u64) -> SqlResult<()> {
        let until = self.job(TestCluster::wall) + ms;
        let deadline = self.deadline.get();
        let (out, back) = channel();
        self.events.send(Event::Sleep(until.min(deadline), out)).unwrap_or_else(closed);
        back.recv().unwrap_or_else(closed);
        if until >= deadline { Err(over()) } else { Ok(()) }
    }
}

struct Seat {
    cluster: Rc<TestCluster>,
    statements: Sender<String>,
    events: Receiver<Event>,
    state: State,
    ended: Option<Vec<Answer>>,
    notices: Vec<String>,
}

/// The node, with a session for each of the case and another one before them.
pub struct Node {
    seats: Vec<Seat>,
    /// When something happened last.
    last_ms: u64,
}

impl Node {
    pub fn new(sessions: usize) -> Node {
        let cluster = TestCluster::new();
        // The tables that were made, which every session puts in its catalogs.
        let made = Arc::new(Mutex::new(Made::default()));
        let seat = |_| {
            let (statements, statements_in) = channel::<String>();
            let (events, events_in) = channel();
            let (cluster, made) = (cluster.seat(), made.clone());
            let session = cluster.session();
            std::thread::spawn(move || {
                let deadline = Cell::new(u64::MAX);
                let remote = Rc::new(Remote { events: events.clone(), session, deadline });
                let mut talker = Talker::new(remote, made);
                for text in statements_in {
                    let (answers, notices) = talker.query(&text);
                    events.send(Event::Ended(answers, notices)).unwrap_or_else(closed);
                }
            });
            Seat {
                cluster,
                statements,
                events: events_in,
                state: State::Idle,
                ended: None,
                notices: Vec::new(),
            }
        };
        Node { seats: (0..=sessions).map(seat).collect(), last_ms: 0 }
    }

    /// Lets a session go on until it waits for something or ends.
    fn drive(&mut self, at: usize) {
        let seat = &mut self.seats[at];
        seat.state = loop {
            match seat.events.recv().expect("the session goes on") {
                Event::Job(run) => run(&seat.cluster),
                Event::Ask(asks, wc, until, out) => {
                    break State::Asking(seat.cluster.submit(asks, wc), until, out);
                }
                Event::Sleep(until, out) => break State::Sleeping(until, out),
                Event::Ended(answers, mut notices) => {
                    seat.ended = Some(answers);
                    seat.notices.append(&mut notices);
                    self.last_ms = seat.cluster.wall();
                    break State::Idle;
                }
            }
        };
    }

    /// A millisecond goes by.
    fn tick(&mut self) {
        self.seats[0].cluster.pass(1);
        let wall = self.seats[0].cluster.wall();
        for at in 0..self.seats.len() {
            let seat = &mut self.seats[at];
            match std::mem::replace(&mut seat.state, State::Idle) {
                State::Idle => {}
                State::Sleeping(until, out) if until <= wall => {
                    out.send(()).expect("the session waits");
                    self.drive(at);
                }
                State::Asking(ids, until, out) => match seat.cluster.answered(&ids) {
                    None if wall < until => seat.state = State::Asking(ids, until, out),
                    answers => {
                        out.send(answers).expect("the session waits");
                        self.drive(at);
                    }
                },
                state => seat.state = state,
            }
        }
    }

    fn start(&mut self, at: usize, sql: &str) {
        self.last_ms = self.seats[at].cluster.wall();
        self.seats[at].statements.send(sql.to_owned()).expect("the session goes on");
        self.drive(at);
    }

    fn finish(&mut self, at: usize, may_wait: bool) -> Option<Vec<Answer>> {
        for _ in 0..LONGEST_MS {
            let seat = &mut self.seats[at];
            if let Some(answers) = seat.ended.take() {
                return Some(answers);
            }
            let calm = seat.cluster.wall() >= self.last_ms + CALM_MS;
            if may_wait && calm && seat.cluster.is_waiting() {
                return None;
            }
            self.tick();
        }
        None
    }
}

impl Sessions for Node {
    fn run(&mut self, session: Option<usize>, sql: &str) -> Vec<Answer> {
        let at = session.map_or(0, |s| s + 1);
        self.start(at, sql);
        self.finish(at, false).expect("it ends")
    }

    fn send(&mut self, session: usize, sql: &str) {
        self.start(session + 1, sql);
    }

    fn answers(&mut self, session: usize, may_wait: bool) -> Option<Vec<Answer>> {
        self.finish(session + 1, may_wait)
    }

    fn notices(&mut self, session: usize) -> Vec<String> {
        std::mem::take(&mut self.seats[session + 1].notices)
    }
}
