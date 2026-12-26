//! The cluster as a session sees it from its thread. The ranges are of the thread of the node ([`run`]), which does what
//! the sessions ask while they wait.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use teseladb_hlc::Hlc;
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::changed::{ChangedPage, Since};
use teseladb_range::host::{RangeError, Reply, ReqId};
use teseladb_range::push::TxnView;
use teseladb_range::pushdown::{self, Program, Room};
use teseladb_rel_core::SqlResult;
use teseladb_rel_txn::client::Pulse;
use teseladb_rel_txn::deadlock::{SessionView, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::locks::node::{Blocked, NodeAsk, Owner};
use teseladb_rel_txn::port::{Ask, Cluster, Held, History, Page, Part, Pieces, Read, Then};
use teseladb_rel_txn::snapshot::Exported;
use teseladb_rel_txn::xid::snapshot::PgSnapshot;

use super::cluster::TestCluster;

/// A millisecond of the node, at least while nobody asks for anything.
const TICK: Duration = Duration::from_millis(1);
/// How many turns of the ranges a request gets one after another. One that takes longer waits for something else, as for a
/// lock: the clock goes by itself then, or the other sessions would seem to have said nothing for a long time.
const TURNS: u32 = 30;
/// How often a session that waits for an answer looks whether it has to stop.
const LOOK: Duration = Duration::from_millis(20);

type Answers = Vec<Result<Reply, RangeError>>;
type Job = Box<dyn FnOnce(&TestCluster) + Send>;

/// What a session asks of the thread of the node.
pub enum Event {
    /// Another session comes in: its number is the answer.
    Enter(Sender<u64>),
    /// It goes, with its locks.
    Leave(u64),
    /// Something to do at once from the seat of a session.
    Job(u64, Job),
    /// Requests of a session, whose answers come later.
    Ask(u64, Vec<Ask>, WriteConcern, Sender<Answers>),
}

/// How a thread reaches that of the node.
#[derive(Clone)]
pub struct Line {
    pub events: Sender<Event>,
    /// The wall clock of the node, in milliseconds.
    pub wall: Arc<AtomicU64>,
    /// How many times a transaction ended or a lock was released.
    pub ended: Arc<AtomicU64>,
}

impl Line {
    pub fn wall(&self) -> u64 {
        self.wall.load(Ordering::Acquire)
    }

    /// The cluster for a new session, which `watch` tells when to stop.
    pub fn seat(&self, watch: Rc<dyn Watch>) -> Remote {
        let (out, back) = channel();
        self.events.send(Event::Enter(out)).expect("the node goes on");
        Remote {
            line: self.clone(),
            session: back.recv().expect("the node goes on"),
            watch,
            seen: Cell::new(0),
        }
    }
}

/// What a session does while it waits.
pub trait Watch {
    /// Fails if it has to stop.
    fn check(&self) -> SqlResult<()>;
    /// What the sessions with a client told of themselves.
    fn told(&self) -> Vec<SessionView> {
        Vec::new()
    }
    /// What some sessions run.
    fn running(&self, _: &[i32]) -> Vec<(i32, String)> {
        Vec::new()
    }
    /// It waits for something, or no longer does.
    fn waiting(&self, _: Option<Wait>) {}
}

/// Nothing stops it.
pub struct Still;

impl Watch for Still {
    fn check(&self) -> SqlResult<()> {
        Ok(())
    }
}

/// The cluster from the seat of a session.
pub struct Remote {
    line: Line,
    session: u64,
    watch: Rc<dyn Watch>,
    /// How many had ended when it looked last.
    seen: Cell<u64>,
}

impl Remote {
    pub fn job<R: Send + 'static>(
        &self,
        run: impl FnOnce(&TestCluster) -> R + Send + 'static,
    ) -> R {
        let (out, back) = channel();
        let job = move |c: &TestCluster| out.send(run(c)).expect("the session waits");
        let event = Event::Job(self.session, Box::new(job));
        self.line.events.send(event).expect("the node goes on");
        back.recv().expect("the node goes on")
    }

    fn ask(&self, asks: Vec<Ask>, wc: WriteConcern) -> SqlResult<Answers> {
        let (out, back) = channel();
        self.line.events.send(Event::Ask(self.session, asks, wc, out)).expect("the node goes on");
        loop {
            match back.recv_timeout(LOOK) {
                Ok(answers) => return Ok(answers),
                Err(RecvTimeoutError::Timeout) => self.watch.check()?,
                Err(RecvTimeoutError::Disconnected) => panic!("the node goes on"),
            }
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        // The node may be gone.
        let _ = self.line.events.send(Event::Leave(self.session));
    }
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
    fn history(&self, (start, end): (&[u8], &[u8]), from: Hlc, to: Hlc) -> SqlResult<History> {
        let (start, end) = (start.to_vec(), end.to_vec());
        self.job(move |c| c.history((&start, &end), from, to))
    }
    fn highest_clock(&self) -> SqlResult<Option<Hlc>> {
        self.job(Cluster::highest_clock)
    }
    fn reach(&self, at: Hlc) -> SqlResult<()> {
        self.job(move |c| c.reach(at))
    }
    fn range_end(&self, key: &[u8]) -> SqlResult<Vec<u8>> {
        let key = key.to_vec();
        self.job(move |c| c.range_end(&key))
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
        self.job(move |c| c.get(&keys, &read))
    }
    fn scan(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
        backward: bool,
    ) -> SqlResult<Result<Page, RangeError>> {
        let (start, end, read) = (start.to_vec(), end.to_vec(), read.clone());
        self.job(move |c| c.scan((&start, &end), &read, limit, backward))
    }
    fn scan_rows_columns(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
    ) -> SqlResult<Option<Result<Pieces, RangeError>>> {
        let (start, end, read) = (start.to_vec(), end.to_vec(), read.clone());
        self.job(move |c| c.scan_rows_columns((&start, &end), &read, limit))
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
        self.job(move |c| c.pushdown((&start, &end), &read, &program, room))
    }
    fn changed_rows(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        since: Since,
        limit: usize,
    ) -> SqlResult<Result<Option<ChangedPage>, RangeError>> {
        let (start, end, read) = (start.to_vec(), end.to_vec(), read.clone());
        self.job(move |c| c.changed_rows((&start, &end), &read, since, limit))
    }
    fn clear(&self, (start, end): (&[u8], &[u8])) -> SqlResult<()> {
        let (start, end) = (start.to_vec(), end.to_vec());
        self.job(move |c| c.clear((&start, &end)))
    }
    fn held(&self, (start, end): (&[u8], &[u8]), view: &TxnView) -> SqlResult<Held> {
        let (start, end, view) = (start.to_vec(), end.to_vec(), view.clone());
        self.job(move |c| c.held((&start, &end), &view))
    }
    fn pieces(&self, (start, end): (&[u8], &[u8])) -> SqlResult<Vec<Part>> {
        let (start, end) = (start.to_vec(), end.to_vec());
        self.job(move |c| c.pieces((&start, &end)))
    }
    fn piece_spans(&self, part: &Part, places: &[u64]) -> SqlResult<Vec<(Vec<u8>, Vec<u8>)>> {
        let (part, places) = (part.clone(), places.to_vec());
        self.job(move |c| c.piece_spans(&part, &places))
    }
    fn assign_xid(&self) -> SqlResult<u64> {
        self.job(Cluster::assign_xid)
    }
    fn end_xid(&self, xid: u64, at: Hlc) {
        self.job(move |c| c.end_xid(xid, at));
        self.line.ended.fetch_add(1, Ordering::AcqRel);
    }
    fn committed(&self, xid: u64, at: Hlc) {
        self.job(move |c| c.committed(xid, at));
    }
    fn last_commit(&self) -> SqlResult<Option<(u64, Hlc)>> {
        self.job(Cluster::last_commit)
    }
    fn leave_xid(&self, xid: u64) {
        self.job(move |c| c.leave_xid(xid));
    }
    fn running_at(&self, at: Hlc) -> SqlResult<PgSnapshot> {
        self.job(move |c| c.running_at(at))
    }
    fn next_xid(&self) -> SqlResult<u64> {
        self.job(Cluster::next_xid)
    }
    fn export(&self, snapshot: Exported) -> SqlResult<String> {
        self.job(move |c| c.export(snapshot))
    }
    fn forget_export(&self, name: &str) {
        let name = name.to_owned();
        self.job(move |c| c.forget_export(&name));
    }
    fn exported(&self, name: &str) -> SqlResult<Option<Exported>> {
        let name = name.to_owned();
        self.job(move |c| c.exported(&name))
    }
    fn session(&self) -> u64 {
        self.session
    }
    fn lock(&self, ask: NodeAsk, everywhere: bool) -> SqlResult<Vec<Blocked>> {
        self.job(move |c| c.lock(ask, everywhere))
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
        self.line.ended.fetch_add(1, Ordering::AcqRel);
    }
    fn locks(&self) -> SqlResult<Vec<(Object, Owner, u8)>> {
        self.job(Cluster::locks)
    }
    fn waiting(&self, wait: Option<Wait>) {
        self.watch.waiting(wait.clone());
        self.job(move |c| c.waiting(wait));
    }
    fn sessions(&self) -> SqlResult<Vec<SessionView>> {
        let mut views = self.job(Cluster::sessions)?;
        // The cluster does not know when a transaction starts and ends: the sessions tell it.
        let told = self.watch.told();
        for view in &mut views {
            if let Some(own) = told.iter().find(|own| own.pid == view.pid) {
                view.in_transaction = own.in_transaction;
                view.virtual_xid = own.virtual_xid;
                view.schema.clone_from(&own.schema);
            }
        }
        Ok(views)
    }
    fn running(&self, pids: &[i32]) -> Vec<(i32, String)> {
        self.watch.running(pids)
    }
    fn sleep_ms(&self, ms: u64) -> SqlResult<()> {
        let until = self.line.wall() + ms;
        loop {
            self.watch.check()?;
            if self.line.wall() >= until {
                return Ok(());
            }
            std::thread::sleep(TICK);
        }
    }
    fn rest_ms(&self, ms: u64) -> SqlResult<()> {
        let until = self.line.wall() + ms;
        loop {
            self.watch.check()?;
            let ended = self.line.ended.load(Ordering::Acquire);
            if self.seen.replace(ended) != ended || self.line.wall() >= until {
                return Ok(());
            }
            std::thread::sleep(TICK);
        }
    }
}

/// The requests of a session that are not answered.
struct Asked {
    seat: u64,
    ids: Vec<ReqId>,
    out: Sender<Answers>,
    turns: u32,
}

/// The thread of the node: the ranges and what the sessions wait for of them. `meanwhile` runs at every turn.
pub fn run(events: &Receiver<Event>, wall: &AtomicU64, mut meanwhile: impl FnMut()) {
    let cluster = TestCluster::new();
    let mut seats: BTreeMap<u64, Rc<TestCluster>> = BTreeMap::new();
    let mut asked: Vec<Asked> = Vec::new();
    let mut last = Instant::now();
    loop {
        let hurry = asked.iter().any(|a| a.turns < TURNS);
        let wait = if hurry { Duration::ZERO } else { TICK };
        match events.recv_timeout(wait) {
            Ok(Event::Enter(out)) => {
                let seat = cluster.seat();
                let session = seat.session();
                seats.insert(session, seat);
                out.send(session).expect("the session waits");
            }
            Ok(Event::Leave(session)) => {
                if let Some(seat) = seats.remove(&session) {
                    seat.unlock(NodeAsk::LeaveAll { session }, true);
                    seat.view(session, |v| {
                        (v.pid, v.xid, v.in_transaction, v.wait) = (0, None, false, None);
                    });
                }
            }
            Ok(Event::Job(session, run)) => run(&seats[&session]),
            Ok(Event::Ask(session, asks, wc, out)) => {
                let ids = seats[&session].submit(asks, wc);
                asked.push(Asked { seat: session, ids, out, turns: 0 });
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if asked.iter().any(|a| a.turns < TURNS) || last.elapsed() >= TICK {
            // It also does what was left for later.
            Cluster::now(&*cluster);
            last = Instant::now();
            asked.iter_mut().for_each(|a| a.turns = a.turns.saturating_add(1));
        }
        asked.retain(|a| match seats.get(&a.seat).map_or(Some(vec![]), |c| c.answered(&a.ids)) {
            Some(answers) => {
                // Whoever was told to stop no longer waits.
                let _ = a.out.send(answers);
                false
            }
            None => true,
        });
        wall.store(cluster.wall(), Ordering::Release);
        meanwhile();
    }
}
