//! The simulator's side of the sessions of the relational layer: the leaders of the two ranges, the memory each node has of the locks and the
//! sessions, and which session goes on.

use std::cell::OnceCell;
use std::collections::{BTreeMap, VecDeque};

use teseladb_hlc::{Hlc, MAX_CLOCK_OFFSET_MS, Next};
use teseladb_multiraft::{Done, GroupDesc, NodeClock, OpError, OpId};
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::host::{
    DeleteReq, RangeError, RangeHost, ReadSpec, Reply, ReqId, RowsScan, TxnReq,
};
use teseladb_range::read::ReadConcern;
use teseladb_rel_core::Oid;
use teseladb_rel_session::channel::Stop;
use teseladb_rel_session::node::{Answer as PeerAnswer, Ask as PeerAsk, Reach, Sessions};
use teseladb_rel_txn::deadlock::SessionView;
use teseladb_rel_txn::locks::node::NodeAsk;
use teseladb_rel_txn::port::{Ask, Page, Read, Then};
use teseladb_rel_txn::xid::table::{BLOCK, XidTable, join};
use teseladb_sqlwire::rel::PROTOCOL_3_0;
use teseladb_txn::uncertainty::UNCERTAINTY_MS;
use teseladb_types::{GroupId, Nanos, NodeId};

use super::remote::{Answered, Question, Remote, Who, aside};
use crate::node::{NodeOutput, SmKind};
use crate::sql_session::{SimSession, Step};
use crate::workloads::data_ship::Shipper;
use crate::world::{Event, SimNode, World};

/// Where the first range begins, and where the second one ends.
const START: &[u8] = b"\x01";
const END: &[u8] = b"\xff";
const MAJORITY: WriteConcern = WriteConcern { w: W::Majority, j: true };
const LEADER: WriteConcern = WriteConcern { w: W::Nodes(1), j: false };
/// The turns: that of a round, and that of someone who sleeps.
const ROUND: u32 = 0;
const ALARM: u32 = 1;
/// How long goes by between two rounds, in milliseconds.
const ROUNDS_MS: (u64, u64) = (100, 600);

type Answer = Result<Reply, RangeError>;

/// What the answers of some requests are for.
enum Kind {
    Send,
    Get,
    Scan { limit: usize, backward: bool },
    Changed,
}

/// What the sessions of a workload do, and what comes of it.
pub trait Script<P, R> {
    /// What a session with nothing to do begins in a round.
    fn plan(&mut self, w: &mut World, seat: usize) -> P;
    /// What it does between two rounds, if there is something: its node was told so many times that the schema of its
    /// database is about to change.
    fn aside(&mut self, _w: &mut World, _seat: usize, _changes: &dyn Fn(Oid) -> u64) -> Option<P> {
        None
    }
    fn told(&mut self, w: &mut World, seat: usize, report: R);
    /// From here on the transaction of a session may commit.
    fn ending(&mut self, seat: usize);
    /// The node of a session crashed.
    fn lost(&mut self, seat: usize);
}

/// How the cluster of a workload is.
pub struct Setup<P, R> {
    /// Where the second range begins.
    pub cut: &'static [u8],
    /// The sizes of the memtable and of the cache of each core.
    pub memory: (u64, u64),
    /// The stack of a session.
    pub stack: usize,
    /// What a session does, until the simulator closes it.
    pub body: fn(Remote<P, R>),
}

/// A session that nobody can stop.
struct Deaf;

impl Reach for Deaf {
    fn stop(&self, _: Stop) {}
}

enum State {
    /// It has nothing to do until its next turn.
    Idle,
    Asking(Kind, Vec<Option<Answer>>),
    Sleeping(Nanos),
    Reaching(Hlc),
    /// The clock of its node may not give marks.
    Marking,
}

struct Seat<P, R> {
    number: u64,
    backend: i32,
    node: u32,
    session: SimSession<Question<R>, Answered<P>, ()>,
    state: State,
}

/// Who waits for a request.
enum Asker {
    Session(usize, u64, usize),
    /// What goes after it.
    Then(Then),
    Nobody,
}

/// The nodes and the sessions.
pub struct Driver<P, R> {
    setup: Setup<P, R>,
    nodes: u32,
    core: u16,
    ranges: (GroupId, GroupId),
    hosts: BTreeMap<u32, RangeHost>,
    pending: BTreeMap<(u32, ReqId), Asker>,
    /// Answers that came without asking anyone.
    ready: VecDeque<(Asker, Answer)>,
    seats: Vec<Option<Seat<P, R>>>,
    sessions: u64,
    views: Vec<SessionView>,
    /// What each node knows of its sessions and of the locks.
    known: BTreeMap<u32, Sessions<Deaf>>,
    /// When each node that is not there crashed, by its clock, in microseconds.
    gone: BTreeMap<u32, i64>,
    xids: XidTable,
    next_xid: u64,
    shipper: Shipper,
    /// A session that panicked.
    pub failed: Option<String>,
    /// The first mark that a session took from a clock far from the true time while most of them had been good.
    pub strayed: OnceCell<String>,
    /// Most clocks were wrong at once at some moment: they vouch for each other, and the rule of the clocks counts on most of
    /// them being good (005 FR-006).
    most_wrong: bool,
}

/// The invariant of the clocks that sessions trust: see [`Driver::strayed`].
pub const SESSION_CLOCK: &str = "session-clock";
/// How far from the true time a clock that gives marks may be: twice what separates two clocks in margin, 125 ms each from the middle.
const MAX_STRAY_MS: u64 = 500;

/// The true time, by the clock of nobody.
fn real_ms(w: &World, node: u32) -> u64 {
    w.nodes[node as usize].clock.epoch_ms + w.now().0 / 1_000_000
}

/// Whether half of the clocks or more are out of margin.
fn most_are_wrong(w: &World) -> bool {
    let limit = MAX_CLOCK_OFFSET_MS.unsigned_abs();
    let off = |n: &&SimNode| n.clock.wall_ms(w.now()).abs_diff(real_ms(w, n.id)) > limit;
    2 * w.nodes.iter().filter(off).count() >= w.nodes.len()
}

impl<P: Send + 'static, R: Send + 'static> Driver<P, R> {
    pub fn new(nodes: u32, cores: u16, seats: usize, setup: Setup<P, R>) -> Driver<P, R> {
        let (first, second) = (GroupId(1), GroupId(1 + u64::from(cores)));
        let core = (first.0 % u64::from(cores)) as u16;
        Driver {
            setup,
            nodes,
            core,
            ranges: (first, second),
            hosts: BTreeMap::new(),
            pending: BTreeMap::new(),
            ready: VecDeque::new(),
            seats: (0..seats).map(|_| None).collect(),
            sessions: 0,
            views: Vec::new(),
            known: BTreeMap::new(),
            gone: BTreeMap::new(),
            xids: XidTable::default(),
            next_xid: 3,
            shipper: Shipper::new(core),
            failed: None,
            strayed: OnceCell::new(),
            most_wrong: false,
        }
    }

    pub fn start(&mut self, w: &mut World) {
        w.range_lsm = Some(teseladb_lsm::LsmConfig {
            dir: "range-lsm".into(),
            memtable_bytes: self.setup.memory.0,
            block_bytes: 4096,
            target_file_bytes: 64 << 10,
            l1_bytes: 256 << 10,
            cache_bytes: self.setup.memory.1,
            ..teseladb_lsm::LsmConfig::default()
        });
        let voters: Vec<NodeId> = (1..=u64::from(self.nodes)).map(NodeId).collect();
        for (group, start, end) in
            [(self.ranges.0, START, self.setup.cut), (self.ranges.1, self.setup.cut, END)]
        {
            let desc = GroupDesc { group, voters: voters.clone(), learners: vec![] };
            w.add_group(desc, SmKind::Range(start, end));
        }
        for node in 0..self.nodes {
            if w.nodes[node as usize].alive {
                self.open_host(w, node);
            }
        }
        next_round(w);
    }

    fn open_host(&mut self, w: &World, node: u32) {
        let n = &w.nodes[node as usize];
        let lsm =
            n.cores[self.core as usize].lsm.clone().expect("a core with a range opens its LSM");
        let mut host = RangeHost::new(lsm, n.hlc.clone());
        host.add_range(self.ranges.0, START.to_vec(), self.setup.cut.to_vec());
        host.add_range(self.ranges.1, self.setup.cut.to_vec(), END.to_vec());
        self.hosts.insert(node, host);
        // It gives no lock until it has the strong ones of another.
        let mut own = Sessions::new(u64::from(node) + 1, self.sessions);
        for ask in self.known.values().next().map(|k| k.locks.strong()).unwrap_or_default() {
            own.locks.apply(ask, 0);
        }
        // Nor does it know which changes of the schemas it missed.
        own.misses();
        self.known.insert(node, own);
        self.gone.remove(&node);
        self.learn_changes(w);
    }

    /// The nodes that may have missed the notice of a change of a schema ask the others, which find them already.
    fn learn_changes(&mut self, w: &World) {
        let unsure: Vec<u32> =
            self.known.iter().filter(|(_, k)| !k.hears()).map(|(n, _)| *n).collect();
        for node in unsure {
            let ask = PeerAsk::Told(u64::from(node) + 1);
            let others = self.known.iter_mut().filter(|(n, _)| **n != node);
            let answers = others.map(|(_, k)| k.answer(&ask, 0)).collect();
            let gone = self.gone.values().max().copied();
            if let Some(own) = self.known.get_mut(&node) {
                own.learn(answers, gone, micros(w, node));
            }
        }
    }

    fn times(w: &World, node: u32) -> (Nanos, u64) {
        (w.local(node), w.wall_ms(node))
    }

    /// The clock of a node as its sessions have it, with what they read of the monotonic one and of that of the wall.
    fn clock(w: &World, node: u32, core: u16) -> Option<(&NodeClock, Nanos, u64)> {
        let core = w.nodes[node as usize].cores[core as usize].cluster.as_deref()?;
        let (now, wall) = Self::times(w, node);
        Some((core.node_clock(), now, wall))
    }

    /// The time a session measures with.
    fn time(&self, w: &World, node: u32) -> Hlc {
        let wall = Hlc { physical: w.wall_ms(node), logical: 0 };
        Self::clock(w, node, self.core).map_or(wall, |(clock, now, wall)| {
            clock.0.peek().max(Hlc { physical: clock.0.time_ms(now, wall), logical: 0 })
        })
    }

    /// A mark for a session of a node, if its clock may give them.
    fn mark(&self, w: &World, node: u32) -> Option<Hlc> {
        let (clock, now, wall) = Self::clock(w, node, self.core)?;
        match clock.0.mark(now, wall)? {
            Next::Mark(mark) => {
                let real = real_ms(w, node);
                if !self.most_wrong && wall.abs_diff(real) > MAX_STRAY_MS {
                    let _ = self.strayed.set(format!(
                        "n{node} gave {mark:?} with its clock at {wall}: it is {real}"
                    ));
                }
                Some(mark)
            }
            Next::WaitUntil(_) | Next::AboveBound => None,
        }
    }

    /// Whether the clock of a node is past a mark, and may say so.
    fn reached(&self, w: &World, node: u32, mark: Hlc) -> bool {
        let clock = Self::clock(w, node, self.core);
        clock.is_some_and(|(clock, now, wall)| clock.0.is_good(now, wall) && wall > mark.physical)
    }

    fn group(&self, key: &[u8]) -> GroupId {
        if key < self.setup.cut { self.ranges.0 } else { self.ranges.1 }
    }

    /// The node that leads a range, if one is alive.
    fn leader(&self, w: &mut World, g: GroupId) -> Option<u32> {
        (0..self.nodes).find(|&n| {
            w.nodes[n as usize].alive
                && self.hosts.contains_key(&n)
                && w.cluster_core(n, self.core)
                    .and_then(|c| c.status(g))
                    .is_some_and(|s| s.role == teseladb_raft::Role::Leader)
        })
    }

    /// Sends something to the leader of a range.
    fn submit(
        &mut self,
        w: &mut World,
        g: GroupId,
        asker: Asker,
        send: impl FnOnce(
            &mut RangeHost,
            &mut teseladb_multiraft::MultiRaftCore<crate::node::NodeSm>,
            Nanos,
            u64,
        ) -> ReqId,
    ) {
        let Some(node) = self.leader(w, g) else {
            self.ready.push_back((asker, Err(RangeError::NotLeader { hint: NodeId(0) })));
            return;
        };
        let (now, wall) = Self::times(w, node);
        let host = self.hosts.get_mut(&node).expect("a leader has its host");
        let core = w.cluster_core(node, self.core).expect("a leader is alive");
        let id = send(host, core, now, wall);
        self.pending.insert((node, id), asker);
    }

    fn send(&mut self, w: &mut World, ask: Ask, wc: WriteConcern, asker: Asker) {
        let g = self.group(&ask.at);
        self.submit(w, g, asker, |host, core, now, wall| {
            host.txn(core, TxnReq { g, op: ask.op, wc }, now, wall)
        });
    }

    fn read(
        &mut self,
        w: &mut World,
        key: Vec<u8>,
        scan: Option<(Vec<u8>, usize)>,
        (read, backward, how): (Read, bool, Option<RowsScan>),
        asker: Asker,
    ) {
        let g = self.group(&key);
        let spec = ReadSpec {
            g,
            key,
            scan,
            backward,
            at: Some(read.ts),
            concern: ReadConcern::Majority,
            view: read.view,
            uncertain_to: read.uncertain_to,
        };
        self.submit(w, g, asker, |host, core, now, wall| match how {
            Some(how) => host.scan_rows(core, (spec, how), now, wall),
            None => host.read_with(core, spec, now, wall),
        });
    }

    fn post(&mut self, w: &mut World, asks: Vec<Ask>) {
        asks.into_iter().for_each(|ask| self.send(w, ask, MAJORITY, Asker::Nobody));
    }

    fn view(&mut self, number: u64, change: impl FnOnce(&mut SessionView)) {
        if let Some(view) = self.views.iter_mut().find(|v| v.session == number) {
            change(view);
        }
    }

    /// A round: every session that has nothing to do begins at once, so that they get in the way of each other, and an
    /// empty seat gets a new session. Any other turn is the alarm of someone who sleeps.
    pub fn on_turn(&mut self, w: &mut World, turn: usize, script: &mut dyn Script<P, R>) {
        self.most_wrong |= most_are_wrong(w);
        if turn == ROUND as usize {
            next_round(w);
            self.learn_changes(w);
            for at in 0..self.seats.len() {
                match self.seats[at].as_ref().map(|s| matches!(s.state, State::Idle)) {
                    None => self.sit(w, at, script),
                    Some(true) => {
                        let plan = script.plan(w, at);
                        self.answer(w, at, Answered::Plan(plan), script);
                    }
                    Some(false) => {}
                }
            }
        }
        self.pump(w, script);
    }

    /// A new session on some node that is alive.
    fn sit(&mut self, w: &mut World, at: usize, script: &mut dyn Script<P, R>) {
        if self.failed.is_some() {
            return;
        }
        let node = w.rng.range(0, u64::from(self.nodes)) as u32;
        if !w.nodes[node as usize].alive || !self.hosts.contains_key(&node) {
            return;
        }
        self.sessions += 1;
        let number = self.sessions;
        let ends = vec![self.setup.cut.to_vec()];
        let known = self.known.get_mut(&node).expect("a node with its host");
        let backend = known.enter(PROTOCOL_3_0, [7; 32], Deaf).backend.0;
        let who = Who { session: number, backend, seat: at };
        let body = self.setup.body;
        let started = SimSession::start(self.setup.stack, move |link| {
            body(Remote::new(link, who, ends, UNCERTAINTY_MS));
        });
        let (session, step) = match started {
            Ok(started) => started,
            Err(e) => return self.failed = Some(format!("a session without a thread: {e}")),
        };
        self.views.push(SessionView {
            session: number,
            pid: backend,
            xid: None,
            virtual_xid: (backend, 1),
            in_transaction: true,
            wait: None,
            schema: Vec::new(),
        });
        self.seats[at] = Some(Seat { number, backend, node, session, state: State::Idle });
        self.go_on(w, at, step, script);
    }

    /// Answers a session and lets it go on until it waits for something.
    fn answer(
        &mut self,
        w: &mut World,
        at: usize,
        answer: Answered<P>,
        script: &mut dyn Script<P, R>,
    ) {
        let Some(seat) = self.seats[at].as_mut() else { return };
        seat.state = State::Idle;
        let step = seat.session.answer(answer);
        self.go_on(w, at, step, script);
    }

    fn go_on(
        &mut self,
        w: &mut World,
        at: usize,
        mut step: Step<Question<R>, ()>,
        script: &mut dyn Script<P, R>,
    ) {
        loop {
            let question = match step {
                Step::Ask(question) => question,
                Step::Done(()) => return self.failed = Some("a session ended".to_owned()),
                Step::Panicked(message) => {
                    return self.failed = Some(format!("a session panicked: {message}"));
                }
            };
            let Some(answer) = self.asked(w, at, question, script) else { return };
            let Some(seat) = self.seats[at].as_mut() else { return };
            step = seat.session.answer(answer);
        }
    }

    /// What a session asks: the answer, or none when it has to wait for it.
    fn asked(
        &mut self,
        w: &mut World,
        at: usize,
        question: Question<R>,
        script: &mut dyn Script<P, R>,
    ) -> Option<Answered<P>> {
        let (number, backend, node) =
            self.seats[at].as_ref().map(|s| (s.number, s.backend, s.node))?;
        let wall = w.wall_ms(node);
        Some(match question {
            Question::Next(report) => {
                script.told(w, at, report);
                return None;
            }
            Question::Ending => {
                script.ending(at);
                Answered::Done
            }
            Question::Now => Answered::Now(self.time(w, node)),
            Question::Mark => match self.mark(w, node) {
                Some(mark) => Answered::Now(mark),
                None => return self.wait(w, at, State::Marking, 1),
            },
            Question::Reach(mark) => {
                if self.reached(w, node, mark) {
                    return Some(Answered::Done);
                }
                let left = (mark.physical + 1).saturating_sub(wall).max(1);
                return self.wait(w, at, State::Reaching(mark), left);
            }
            Question::Sleep(ms) => {
                let until = w.now() + Nanos::from_millis(ms);
                return self.wait(w, at, State::Sleeping(until), ms);
            }
            Question::Send(asks) => return self.ask(w, at, asks, MAJORITY),
            Question::Soon(ask) => return self.ask(w, at, vec![ask], LEADER),
            Question::PostAfter(ask, then) => {
                self.send(w, ask, MAJORITY, Asker::Then(then));
                Answered::Done
            }
            Question::Post(asks) => {
                self.post(w, asks);
                Answered::Done
            }
            Question::Get(keys, read) => {
                if keys.is_empty() {
                    return Some(Answered::Values(Ok(Vec::new())));
                }
                self.seats[at].as_mut()?.state =
                    State::Asking(Kind::Get, keys.iter().map(|_| None).collect());
                for (slot, key) in keys.into_iter().enumerate() {
                    let asker = Asker::Session(at, number, slot);
                    self.read(w, key, None, (read.clone(), false, None), asker);
                }
                return None;
            }
            Question::Scan(start, end, read, limit, backward) => {
                self.seats[at].as_mut()?.state =
                    State::Asking(Kind::Scan { limit, backward }, vec![None]);
                let asker = Asker::Session(at, number, 0);
                self.read(w, start, Some((end, limit)), (read, backward, None), asker);
                return None;
            }
            Question::Changed(start, end, read, since, limit) => {
                self.seats[at].as_mut()?.state = State::Asking(Kind::Changed, vec![None]);
                let asker = Asker::Session(at, number, 0);
                let how = Some(RowsScan::Changed { since });
                self.read(w, start, Some((end, limit)), (read, false, how), asker);
                return None;
            }
            Question::AssignXid { shown } => {
                let xid = self.assign();
                if shown {
                    // One that it runs in the middle of another does not hide it.
                    self.view(number, |v| v.xid = v.xid.or(Some(xid)));
                }
                Answered::Xid(xid)
            }
            Question::EndXid(xid, mark) => {
                self.xids.end(xid, mark);
                self.view(number, |v| v.xid = v.xid.filter(|own| *own != xid));
                Answered::Done
            }
            Question::LeaveXid => {
                self.view(number, |v| v.xid = None);
                Answered::Done
            }
            Question::RunningAt(mark) => Answered::Snapshot(join(&[self.xids.report(mark)])),
            Question::NextXid => Answered::Xid(self.next_xid),
            Question::Lock(ask, everywhere) => {
                Answered::Blocked(self.lock(ask, node, everywhere, wall))
            }
            Question::Unlock(ask, everywhere) => {
                self.lock(ask, node, everywhere, wall);
                Answered::Done
            }
            Question::Locks => {
                let mut all: Vec<_> = self.known.values().flat_map(|k| k.locks.held()).collect();
                all.sort_unstable();
                all.dedup();
                Answered::Locks(all)
            }
            Question::Erase(keys) => {
                if keys.is_empty() {
                    return Some(Answered::Sent(Vec::new()));
                }
                self.seats[at].as_mut()?.state =
                    State::Asking(Kind::Send, keys.iter().map(|_| None).collect());
                for (slot, key) in keys.into_iter().enumerate() {
                    let g = self.group(&key);
                    let asker = Asker::Session(at, number, slot);
                    self.submit(w, g, asker, |host, core, now, wall| {
                        host.delete(
                            core,
                            DeleteReq { g, key, dedup: None, wc: MAJORITY },
                            now,
                            wall,
                        )
                    });
                }
                return None;
            }
            Question::Peers(ask) => Answered::Peers(self.peers(&ask, wall)),
            Question::Changes(database) => {
                Answered::Changes(self.known.get(&node)?.changes(database))
            }
            Question::Note(activity) => {
                // A session with statements says which transaction it is in; another is in its only one.
                self.view(number, |v| {
                    v.virtual_xid = (backend, activity.transactions);
                    v.in_transaction = activity.transaction != 0;
                });
                if let Some(known) = self.known.get_mut(&node) {
                    known.note(backend, |a| *a = *activity);
                }
                Answered::Done
            }
            Question::Waiting(wait) => {
                self.view(number, |v| v.wait = wait);
                Answered::Done
            }
            Question::Sessions => Answered::Sessions(self.views.clone()),
        })
    }

    fn assign(&mut self) -> u64 {
        loop {
            if let Some(xid) = self.xids.assign() {
                return xid;
            }
            self.xids.add_block(self.next_xid..self.next_xid + BLOCK);
            self.next_xid += BLOCK;
        }
    }

    fn lock(
        &mut self,
        ask: NodeAsk,
        node: u32,
        everywhere: bool,
        wall: u64,
    ) -> Vec<teseladb_rel_txn::locks::node::Blocked> {
        let there = self.known.iter_mut().filter(|(n, _)| everywhere || **n == node);
        let mut blocked: Vec<_> = there.flat_map(|(_, k)| k.locks.apply(ask, wall)).collect();
        blocked.sort_unstable();
        blocked.dedup();
        blocked
    }

    /// What the nodes that are alive answer.
    fn peers(&mut self, ask: &PeerAsk, wall: u64) -> Vec<PeerAnswer> {
        match ask {
            PeerAsk::Running(mark) => vec![PeerAnswer::Running(self.xids.report(*mark))],
            PeerAsk::Waits => vec![PeerAnswer::Waits(self.views.clone())],
            _ => self.known.values_mut().map(|k| k.answer(ask, wall)).collect(),
        }
    }

    fn wait(&mut self, w: &mut World, at: usize, state: State, ms: u64) -> Option<Answered<P>> {
        self.seats[at].as_mut()?.state = state;
        let wake = w.now() + Nanos::from_millis(ms);
        w.schedule(wake, Event::Client { client: ALARM });
        None
    }

    fn ask(
        &mut self,
        w: &mut World,
        at: usize,
        asks: Vec<Ask>,
        wc: WriteConcern,
    ) -> Option<Answered<P>> {
        if asks.is_empty() {
            return Some(Answered::Sent(Vec::new()));
        }
        let seat = self.seats[at].as_mut()?;
        seat.state = State::Asking(Kind::Send, asks.iter().map(|_| None).collect());
        let number = seat.number;
        for (slot, ask) in asks.into_iter().enumerate() {
            self.send(w, ask, wc, Asker::Session(at, number, slot));
        }
        None
    }

    /// The answer to a request: the session goes on once it has all of them.
    fn replied(
        &mut self,
        w: &mut World,
        asker: Asker,
        answer: Answer,
        script: &mut dyn Script<P, R>,
    ) {
        let (at, number, slot) = match asker {
            Asker::Nobody => return,
            Asker::Then(then) => return self.post(w, then(answer)),
            Asker::Session(at, number, slot) => (at, number, slot),
        };
        let Some(seat) = self.seats[at].as_mut().filter(|s| s.number == number) else { return };
        let State::Asking(_, answers) = &mut seat.state else { return };
        answers[slot] = Some(answer);
        if answers.iter().any(Option::is_none) {
            return;
        }
        let State::Asking(kind, answers) = std::mem::replace(&mut seat.state, State::Idle) else {
            return;
        };
        let answer = collect(&kind, answers.into_iter().flatten().collect());
        self.answer(w, at, answer, script);
    }

    /// Delivers the answers of the ranges and wakes those whose time has come.
    pub fn pump(&mut self, w: &mut World, script: &mut dyn Script<P, R>) {
        self.most_wrong |= most_are_wrong(w);
        self.shipper.step(w);
        for node in 0..self.nodes {
            if !w.nodes[node as usize].alive {
                continue;
            }
            let (now, wall) = Self::times(w, node);
            let Some(host) = self.hosts.get_mut(&node) else { continue };
            let Some(core) = w.cluster_core(node, self.core) else { continue };
            host.poll(core, now, wall);
            host.follow_state(core);
            let _ = host.take_checksum_reports();
            for (req, r) in host.take_replies() {
                if let Some(asker) = self.pending.remove(&(node, req)) {
                    self.ready.push_back((asker, r));
                }
            }
        }
        for at in 0..self.seats.len() {
            let due = self.seats[at].as_ref().and_then(|s| match &s.state {
                State::Sleeping(until) => (*until <= w.now()).then_some(Answered::Done),
                State::Reaching(mark) => self.reached(w, s.node, *mark).then_some(Answered::Done),
                State::Marking => self.mark(w, s.node).map(Answered::Now),
                _ => None,
            });
            if let Some(answer) = due {
                self.answer(w, at, answer, script);
            }
            self.aside(w, at, script);
        }
        while self.failed.is_none()
            && let Some((asker, r)) = self.ready.pop_front()
        {
            self.replied(w, asker, r, script);
        }
    }

    /// What a session with nothing to do has to do before its next round.
    fn aside(&mut self, w: &mut World, at: usize, script: &mut dyn Script<P, R>) {
        let idle = self.seats[at].as_ref().filter(|s| matches!(s.state, State::Idle));
        let Some(known) = idle.and_then(|s| self.known.get(&s.node)) else { return };
        if let Some(plan) = script.aside(w, at, &|database| known.changes(database).count) {
            self.answer(w, at, Answered::Plan(plan), script);
        }
    }

    pub fn on_done(
        &mut self,
        w: &mut World,
        (node, core): (u32, u16),
        op: OpId,
        r: Result<Done<NodeOutput>, OpError>,
    ) {
        if core != self.core {
            return;
        }
        let Some(host) = self.hosts.get_mut(&node) else { return };
        // The core answered before it froze, if it is frozen now: the answer is not lost.
        let Some(c) = w.paused_core(node, core) else { return };
        host.on_done(c, op, r);
    }

    /// A node crashes with its sessions; what others had in flight there gets an uncertain answer.
    pub fn on_crash(&mut self, w: &mut World, node: u32, script: &mut dyn Script<P, R>) {
        self.hosts.remove(&node);
        self.known.remove(&node);
        self.gone.insert(node, micros(w, node));
        self.shipper.on_crash(node);
        for at in 0..self.seats.len() {
            let Some(seat) = self.seats[at].take_if(|s| s.node == node) else { continue };
            let doing = match &seat.state {
                State::Idle => "had nothing to do",
                State::Asking(..) => "waited for a range",
                State::Sleeping(_) => "slept",
                State::Reaching(_) | State::Marking => "waited for its clock",
            };
            let wait =
                self.views.iter().find(|v| v.session == seat.number).map(|v| (v.xid, &v.wait));
            w.trace.note(w.now(), &format!("session {at} is lost: it {doing}, {wait:?}"));
            script.lost(at);
            self.views.retain(|v| v.session != seat.number);
            for session in [seat.number, aside(seat.number)] {
                let gone = NodeAsk::LeaveAll { session };
                self.known.values_mut().for_each(|k| drop(k.locks.apply(gone, 0)));
            }
        }
        let of = |(n, _): &(u32, ReqId)| *n == node;
        let lost: Vec<_> = self.pending.keys().filter(|k| of(k)).copied().collect();
        for key in lost {
            if let Some(asker) = self.pending.remove(&key) {
                self.ready.push_back((asker, Err(RangeError::Unavailable)));
            }
        }
        while self.failed.is_none()
            && let Some((asker, r)) = self.ready.pop_front()
        {
            self.replied(w, asker, r, script);
        }
    }

    pub fn on_restart(&mut self, w: &mut World, node: u32) {
        for core in 0..w.nodes[node as usize].cores.len() as u16 {
            w.settle(node, core);
        }
        self.open_host(w, node);
    }
}

/// The answers of the ranges, as the session asked for them.
fn collect<P>(kind: &Kind, answers: Vec<Answer>) -> Answered<P> {
    let value = |r: Answer| match r? {
        Reply::Value { value, .. } => Ok(value.map(|(_, v)| v)),
        _ => Err(RangeError::Unavailable),
    };
    match kind {
        Kind::Send => Answered::Sent(answers),
        Kind::Get => Answered::Values(answers.into_iter().map(value).collect()),
        Kind::Scan { limit, backward } => {
            let page = |r: Reply| -> Result<Page, RangeError> {
                let Reply::Batch(rows) = r else { return Err(RangeError::Unavailable) };
                let rows: Vec<_> = rows.into_iter().map(|(k, (_, v))| (k, v)).collect();
                let last = rows.last().filter(|_| rows.len() >= *limit).map(|(k, _)| k.clone());
                let next = last.map(|k| if *backward { k } else { [k.as_slice(), &[0]].concat() });
                Ok((rows, next))
            };
            let first = answers.into_iter().next().unwrap_or(Err(RangeError::Unavailable));
            Answered::Page(first.and_then(page))
        }
        Kind::Changed => {
            let first = answers.into_iter().next().unwrap_or(Err(RangeError::Unavailable));
            Answered::Changed(first.and_then(|r| match r {
                Reply::Changed(page) => Ok(page),
                _ => Err(RangeError::Unavailable),
            }))
        }
    }
}

/// The clock of a node.
fn micros(w: &World, node: u32) -> i64 {
    w.wall_ms(node).cast_signed() * 1_000
}

fn next_round(w: &mut World) {
    let at = w.now() + Nanos::from_millis(w.rng.range(ROUNDS_MS.0, ROUNDS_MS.1));
    w.schedule(at, Event::Client { client: ROUND });
}
