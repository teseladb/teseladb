//! A cluster of one node with two ranges, over the leaders of `teseladb-range` as they are: only the network and the
//! threads are not there. A request runs the node until it is answered.
#![allow(dead_code)]

pub mod conn;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use teseladb_hlc::Hlc;
use teseladb_keys::rel::TableSpace;
use teseladb_keys::rel::row;
use teseladb_lsm::columns::typed::RowKinds;
use teseladb_lsm::{ColumnPieces, KnownRows, Lsm, LsmConfig};
use teseladb_multiraft::{CoreConfig, GroupDesc, MultiRaftCore, NodeClock};
use teseladb_raftlog::{CoreStore, Disk, MemDisk, StorageConfig};
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::changed::{ChangedPage, Since};
use teseladb_range::host::{
    ChangesReq, DeleteReq, RangeError, RangeHost, ReadSpec, Reply, ReqId, RowsScan, TxnOp, TxnReq,
    next_key, values_of,
};
use teseladb_range::push::TxnView;
use teseladb_range::pushdown::{self, Program, Room};
use teseladb_range::read::ReadConcern;
use teseladb_range::rows::record::RecordChange;
use teseladb_range::rows::{RowEnd, RowOp};
use teseladb_range::sm::RangeSm;
use teseladb_range::written::Written;
use teseladb_rel_core::error::SqlResult;
use teseladb_rel_txn::deadlock::{SessionView, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::locks::node::{Blocked, NodeAsk, NodeLocks, Owner};
use teseladb_rel_txn::port::{Ask, Cluster, Held, History, Page, Part, Pieces, Read, Then};
use teseladb_rel_txn::size::{self, Sizes, Writes};
use teseladb_rel_txn::snapshot::Exported;
use teseladb_rel_txn::xid::FIRST_GIVEN;
use teseladb_rel_txn::xid::snapshot::PgSnapshot;
use teseladb_rel_txn::xid::table::{BLOCK, XidTable, join};
use teseladb_types::{GroupId, Nanos, NodeId};

/// A table whose rows the range keeps by columns too, and the kinds of these.
pub const TABLE: TableSpace = TableSpace { database: 5, table: 16_384 };
pub const KINDS: [row::Kind; 3] = [row::Kind::InKey, row::Kind::Int4, row::Kind::Var];

#[derive(Debug)]
struct Catalog;

impl RowKinds for Catalog {
    fn kinds(&self, table: TableSpace, part: u32) -> Option<Vec<row::Kind>> {
        (table == TABLE && part == 0).then(|| KINDS.to_vec())
    }
}

const WALL: u64 = 1_800_000_000_000;
const ROUNDS: usize = 100_000;
/// Where the first range ends.
pub const BORDER: &[u8] = b"\x01m";
const START: &[u8] = b"\x01";
const END: &[u8] = b"\xff";
const GROUPS: [(GroupId, &[u8], &[u8]); 2] =
    [(GroupId(7), START, BORDER), (GroupId(8), BORDER, END)];

struct Node {
    disk: MemDisk,
    core: MultiRaftCore<RangeSm>,
    host: RangeHost,
    now: Nanos,
    replies: Vec<(ReqId, Result<Reply, RangeError>)>,
    xids: XidTable,
    next_block: u64,
    uncertain_ms: u64,
    /// How many rows of an interval are read to know its size.
    looked: u64,
    /// Whether every node answers when it is asked for its clock.
    all_answer: bool,
    last_commit: Option<(u64, Hlc)>,
    exported: Vec<Option<Exported>>,
    locks: NodeLocks,
    sessions: Vec<SessionView>,
    /// What another session does meanwhile, and when.
    later: Vec<(u64, Box<dyn FnOnce()>)>,
    /// What happens in each turn while a node does not answer.
    late: VecDeque<Box<dyn FnOnce()>>,
    /// What nobody waits for, while it is kept from getting there.
    kept: Option<Vec<Ask>>,
    /// How many requests the ranges have been sent.
    asked: usize,
    /// The first key of each read the ranges have been sent.
    reads: Vec<Vec<u8>>,
    /// The first key of each request they have been sent, but for the writes of others, since the last time it was looked at.
    requests: Vec<Vec<u8>>,
    /// What its replicas write.
    written: Arc<Written>,
    /// What each request was, with its key.
    heard: Vec<(&'static str, Vec<u8>)>,
    /// What happens before what a transaction undid is taken away from its keys, once.
    at_undo: Option<Box<dyn FnOnce()>>,
    /// Where the rows of each node start, as if each piece was a range that it leads.
    leaders: Vec<(Vec<u8>, u64)>,
    /// The node of each session that is not in the first one.
    seats: Vec<(u64, u64)>,
    /// The scans, with the session that asked for them, while they are noted.
    scans: Option<Vec<(u64, Interval)>>,
    /// Whether the files take one operation in each turn, and not all there are.
    by_steps: bool,
}

/// The keys from one to another.
pub type Interval = (Vec<u8>, Vec<u8>);

/// The cluster from the seat of a session.
pub struct TestCluster(Rc<RefCell<Node>>, u64, Memory);

/// What the sessions of a node know of the sizes, and whether it has the replicas.
#[derive(Clone, Default)]
struct Memory {
    sizes: Rc<Sizes>,
    is_far: bool,
}

fn place(name: &str) -> Option<usize> {
    name.strip_prefix("00000003-0000001B-")?.parse::<usize>().ok()?.checked_sub(1)
}

fn group(key: &[u8]) -> GroupId {
    if key < BORDER { GROUPS[0].0 } else { GROUPS[1].0 }
}

impl Node {
    fn wall(&self) -> u64 {
        WALL + self.now.0 / 1_000_000
    }

    fn turn(&mut self) {
        self.now = self.now + Nanos::from_millis(1);
        let (now, wall) = (self.now, self.wall());
        self.core.on_tick(now, wall);
        while let Some(op) = self.core.poll_io(now) {
            let done = Disk::execute(&mut self.disk, op);
            self.core.on_io_done(done, now);
        }
        let lsm = self.host.lsm().clone();
        if self.by_steps {
            let op = lsm.borrow_mut().poll_io(now);
            if let Some(done) = op.map(|op| Disk::execute(&mut self.disk, op)) {
                lsm.borrow_mut().on_io_done(done, now);
            }
        } else {
            lsm.borrow_mut().run_io(&mut self.disk, now);
        }
        for (op, r) in self.core.drain_actions().done {
            self.host.on_done(&mut self.core, op, r);
        }
        self.host.poll(&mut self.core, now, wall);
        let replies = self.host.take_replies();
        self.replies.extend(replies);
    }

    fn answer(&mut self, id: ReqId) -> Result<Reply, RangeError> {
        for _ in 0..ROUNDS {
            if let Some(at) = self.replies.iter().position(|(r, _)| *r == id) {
                return self.replies.remove(at).1;
            }
            self.turn();
        }
        panic!("request {id} was never answered")
    }
}

/// What a request does.
fn kind_of(op: &TxnOp) -> &'static str {
    let TxnOp::Rows(op) = op else {
        return match op {
            TxnOp::PushByRead { .. } | TxnOp::PushTxn { .. } => "push",
            TxnOp::ReadRecord { .. } => "look",
            _ => "other",
        };
    };
    match &**op {
        RowOp::Write { .. } => "write",
        RowOp::Lock { .. } => "lock",
        RowOp::Release { .. } => "release",
        RowOp::Record { op: RecordChange::Begin { .. }, .. } => "begin",
        RowOp::Record { op: RecordChange::Heartbeat { .. }, .. } => "beat",
        RowOp::Record { op: RecordChange::Commit { .. }, .. } => "commit",
        RowOp::Record { .. } => "record",
        RowOp::Refresh { .. } => "refresh",
        RowOp::Peek { .. } => "peek",
        RowOp::Wait { .. } => "wait",
        _ => "number",
    }
}

impl TestCluster {
    /// The size of an interval is worked out from so many of its rows.
    pub fn look_at(&self, rows: u64) {
        self.0.borrow_mut().looked = rows;
    }

    pub fn new() -> Rc<TestCluster> {
        let mut disk = MemDisk::new();
        let clock = NodeClock::for_node(NodeId(1));
        let store = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap().0;
        let cfg = CoreConfig { clock: clock.clone(), ..CoreConfig::new(NodeId(1), 0) };
        let mut core = MultiRaftCore::new(cfg, store, 1);
        let lcfg = LsmConfig {
            dir: "core-00/lsm".into(),
            block_bytes: 4096,
            column_pieces: ColumnPieces { rows: true, ..ColumnPieces::NONE },
            row_kinds: Some(KnownRows(Arc::new(Catalog))),
            ..LsmConfig::default()
        };
        let lsm = Rc::new(RefCell::new(Lsm::recover(&lcfg, &mut disk).unwrap().0));
        let mut host = RangeHost::new(lsm.clone(), clock);
        let written = Arc::new(Written::new(1));
        for (g, start, end) in GROUPS {
            let (start, end) = (start.to_vec(), end.to_vec());
            let mut sm =
                RangeSm::open(g, start.clone(), end.clone(), lsm.clone(), &mut disk).unwrap();
            sm.set_core(0);
            sm.count_in(written.clone());
            let desc = GroupDesc { group: g, voters: vec![NodeId(1)], learners: vec![] };
            core.create_group(desc, sm).unwrap();
            host.add_range(g, start, end);
        }
        let mut xids = XidTable::default();
        xids.add_block(FIRST_GIVEN..FIRST_GIVEN + BLOCK);
        let mut n = Node {
            disk,
            core,
            host,
            now: Nanos::ZERO,
            replies: vec![],
            xids,
            next_block: FIRST_GIVEN + BLOCK,
            uncertain_ms: 0,
            looked: size::LOOKED,
            all_answer: true,
            last_commit: None,
            exported: vec![],
            locks: NodeLocks::default(),
            sessions: vec![],
            later: vec![],
            late: VecDeque::new(),
            kept: None,
            asked: 0,
            reads: vec![],
            requests: vec![],
            written,
            heard: vec![],
            at_undo: None,
            leaders: GROUPS.iter().map(|(_, from, _)| (from.to_vec(), 1)).collect(),
            seats: vec![],
            scans: None,
            by_steps: false,
        };
        (0..1_000).for_each(|_| n.turn());
        TestCluster(Rc::new(RefCell::new(n)), 0, Memory::default()).seat()
    }

    /// The same cluster for another session.
    pub fn seat(&self) -> Rc<TestCluster> {
        let mut n = self.0.borrow_mut();
        let session = n.sessions.len() as u64 + 1;
        n.sessions.push(SessionView {
            session,
            pid: 1_000 + session as i32,
            xid: None,
            virtual_xid: (session as i32, 1),
            in_transaction: true,
            wait: None,
            schema: Vec::new(),
        });
        Rc::new(TestCluster(self.0.clone(), session, self.2.clone()))
    }

    /// The same cluster from another node, which has no replica of its ranges.
    pub fn afar(&self) -> Rc<TestCluster> {
        let memory = Memory { is_far: true, ..Memory::default() };
        Rc::new(TestCluster(self.0.clone(), self.1, memory))
    }

    /// The keys from each of these on, in order, are of a range that a node leads.
    pub fn lead(&self, leaders: Vec<(Vec<u8>, u64)>) {
        self.0.borrow_mut().leaders = leaders;
    }

    /// The node of this session.
    pub fn sit(&self, node: u64) {
        self.0.borrow_mut().seats.push((self.1, node));
    }

    fn node(&self) -> u64 {
        self.node_of(self.1)
    }

    /// The node of a session.
    pub fn node_of(&self, session: u64) -> u64 {
        let n = self.0.borrow();
        n.seats.iter().find(|(s, _)| *s == session).map_or(1, |(_, node)| *node)
    }

    /// Notes the scans from now on, and gives those noted before.
    pub fn scans(&self) -> Vec<(u64, Interval)> {
        self.0.borrow_mut().scans.replace(Vec::new()).unwrap_or_default()
    }

    /// The keys of an interval that a node leads, piece by piece.
    pub fn led(&self, (start, end): (&[u8], &[u8])) -> Vec<(Interval, u64)> {
        let leaders = self.0.borrow().leaders.clone();
        let ends = leaders.iter().skip(1).map(|(from, _)| from.clone()).chain([END.to_vec()]);
        let piece = |((from, leader), to): ((Vec<u8>, u64), Vec<u8>)| {
            let (from, to) = (from.max(start.to_vec()), to.min(end.to_vec()));
            (from < to).then_some(((from, to), leader))
        };
        leaders.clone().into_iter().zip(ends).filter_map(piece).collect()
    }

    /// The keys there are in an interval.
    pub fn keys(&self, (start, end): (&[u8], &[u8])) -> Vec<Vec<u8>> {
        let noted = self.0.borrow_mut().scans.take();
        let read = Read { ts: self.now(), uncertain_to: None, view: TxnView::default() };
        let (rows, _) = self.scan((start, end), &read, 100_000, false).unwrap().unwrap();
        self.0.borrow_mut().scans = noted;
        rows.into_iter().map(|(key, _)| key).collect()
    }

    /// What the others see of a session.
    pub fn view(&self, session: u64, change: impl FnOnce(&mut SessionView)) {
        let mut n = self.0.borrow_mut();
        change(n.sessions.iter_mut().find(|v| v.session == session).unwrap());
    }

    /// As if other nodes had given marks too.
    pub fn many_clocks(&self) {
        self.0.borrow_mut().uncertain_ms = 250;
    }

    /// A node no longer answers.
    pub fn lose_a_node(&self) {
        self.0.borrow_mut().all_answer = false;
    }

    /// The ranges keep the history of so many milliseconds from now on.
    pub fn keep_history(&self, ms: u64) {
        self.0.borrow_mut().host.set_gc_ttl_ms(ms);
    }

    /// Sends to the files what is in memory.
    pub fn flush(&self) {
        let lsm = self.0.borrow().host.lsm().clone();
        lsm.borrow_mut().flush();
        self.pass(100);
    }

    /// Starts to send to the files what is in memory: each turn of the node does an operation of it.
    pub fn start_flush(&self) {
        let mut n = self.0.borrow_mut();
        n.by_steps = true;
        n.host.lsm().borrow_mut().flush();
    }

    /// Whether something of the memory is still on its way to a file.
    pub fn is_flushing(&self) -> bool {
        self.0.borrow().host.lsm().borrow().has_frozen()
    }

    /// Leaves something for when some time has gone by, while a session waits.
    pub fn later(&self, ms: u64, run: impl FnOnce() + 'static) {
        let mut n = self.0.borrow_mut();
        let at = n.wall() + ms;
        n.later.push((at, Box::new(run)));
    }

    /// Leaves something for when the record of a transaction says that it undid something, which is still in its keys.
    pub fn at_undo(&self, run: impl FnOnce() + 'static) {
        self.0.borrow_mut().at_undo = Some(Box::new(run));
    }

    /// Every node starts again: the memory of the locks is gone.
    pub fn restart(&self) {
        self.0.borrow_mut().locks = NodeLocks::default();
    }

    /// What nobody waits for does not get to the ranges until it is let go.
    pub fn keep_posts(&self) {
        self.0.borrow_mut().kept.get_or_insert_default();
    }

    /// What was kept gets there.
    pub fn let_go(&self) {
        let kept = self.0.borrow_mut().kept.take();
        self.post(kept.unwrap_or_default());
    }

    fn others(&self) {
        let due = {
            let mut n = self.0.borrow_mut();
            let wall = n.wall();
            let at = n.later.iter().position(|(at, _)| *at <= wall);
            at.map(|at| n.later.remove(at).1)
        };
        if let Some(run) = due {
            run();
        }
    }

    /// Lets time go by.
    pub fn pass(&self, ms: u64) {
        (0..ms).for_each(|_| self.0.borrow_mut().turn());
    }

    /// A node does not answer the next question about a lock until some turns go by, with what happens in each one.
    pub fn answers_late(&self, turns: Vec<Box<dyn FnOnce()>>) {
        self.0.borrow_mut().late = turns.into();
    }

    fn next_turn(&self) -> Option<Box<dyn FnOnce()>> {
        self.0.borrow_mut().late.pop_front()
    }

    /// A long time goes by at once, in which nobody does anything.
    pub fn leap(&self, ms: u64) {
        let now = self.0.borrow().now;
        self.0.borrow_mut().now = now + Nanos::from_millis(ms);
        self.pass(1_000);
    }

    fn ask(&self, asks: Vec<Ask>, wc: WriteConcern) -> Vec<Result<Reply, RangeError>> {
        let ids = self.submit(asks, wc);
        let mut n = self.0.borrow_mut();
        ids.into_iter().map(|id| n.answer(id)).collect()
    }

    /// Sends requests whose answers [`TestCluster::answered`] gives later.
    pub fn submit(&self, asks: Vec<Ask>, wc: WriteConcern) -> Vec<ReqId> {
        let mut n = self.0.borrow_mut();
        n.asked += asks.len();
        n.requests.extend(asks.iter().map(|a| a.at.clone()));
        n.heard.extend(asks.iter().map(|a| (kind_of(&a.op), a.at.clone())));
        let submit = |a: Ask| {
            let (now, wall) = (n.now, n.wall());
            let Node { host, core, .. } = &mut *n;
            host.txn(core, TxnReq { g: group(&a.at), op: a.op, wc }, now, wall)
        };
        asks.into_iter().map(submit).collect()
    }

    /// The answers of some requests, once every one is there.
    pub fn answered(&self, ids: &[ReqId]) -> Option<Vec<Result<Reply, RangeError>>> {
        let mut n = self.0.borrow_mut();
        let there = |id: &ReqId| n.replies.iter().any(|(r, _)| r == id);
        if !ids.iter().all(there) {
            return None;
        }
        let mut take = |id: &ReqId| {
            let at = n.replies.iter().position(|(r, _)| r == id)?;
            Some(n.replies.remove(at).1)
        };
        ids.iter().map(&mut take).collect()
    }

    /// How many requests the ranges have been sent.
    pub fn asked(&self) -> usize {
        self.0.borrow().asked
    }

    /// The first key of each read the ranges have been sent since the last time.
    pub fn reads(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.0.borrow_mut().reads)
    }

    /// The first key of each request the ranges have been sent since this was asked, reads and sizes too.
    pub fn take_requests(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.0.borrow_mut().requests)
    }

    /// The requests the ranges were sent since the last time, reads too: what each one is and its key.
    pub fn heard(&self) -> Vec<(&'static str, Vec<u8>)> {
        std::mem::take(&mut self.0.borrow_mut().heard)
    }

    /// The wall clock.
    pub fn wall(&self) -> u64 {
        self.0.borrow().wall()
    }

    /// Whether the session waits for others.
    pub fn is_waiting(&self) -> bool {
        self.0.borrow().sessions.iter().any(|v| v.session == self.1 && v.wait.is_some())
    }

    fn read(
        &self,
        key: &[u8],
        scan: Option<(Vec<u8>, usize)>,
        backward: bool,
        read: &Read,
    ) -> Result<Reply, RangeError> {
        self.read_rows(key, scan, backward, read, None)
    }

    fn read_rows(
        &self,
        key: &[u8],
        scan: Option<(Vec<u8>, usize)>,
        backward: bool,
        read: &Read,
        how: Option<RowsScan>,
    ) -> Result<Reply, RangeError> {
        let mut n = self.0.borrow_mut();
        n.reads.push(key.to_vec());
        if let (Some(scans), Some((end, _))) = (&mut n.scans, &scan) {
            scans.push((self.1, (key.to_vec(), end.clone())));
        }
        n.requests.push(key.to_vec());
        let kind = match (&how, &scan) {
            (None, None) => "get",
            (None, Some(_)) => "scan",
            (Some(_), _) => "rows",
        };
        n.heard.push((kind, key.to_vec()));
        let spec = ReadSpec {
            g: group(key),
            key: key.to_vec(),
            scan,
            backward,
            at: Some(read.ts),
            concern: ReadConcern::Majority,
            view: read.view.clone(),
            uncertain_to: read.uncertain_to,
        };
        let (now, wall) = (n.now, n.wall());
        let Node { host, core, .. } = &mut *n;
        let id = match how {
            Some(how) => host.scan_rows(core, (spec, how), now, wall),
            None => host.read_with(core, spec, now, wall),
        };
        n.answer(id)
    }
}

impl Cluster for TestCluster {
    fn now(&self) -> Hlc {
        self.others();
        let mut n = self.0.borrow_mut();
        n.turn();
        // Above every mark given before: they are of this same millisecond at most.
        Hlc { physical: n.wall(), logical: 0 }
    }

    fn uncertain_ms(&self) -> u64 {
        self.0.borrow().uncertain_ms
    }

    fn highest_clock(&self) -> SqlResult<Option<Hlc>> {
        let all = self.0.borrow().all_answer;
        Ok(all.then(|| self.now()))
    }

    fn reach(&self, at: Hlc) -> SqlResult<()> {
        let mut n = self.0.borrow_mut();
        while n.wall() <= at.physical {
            n.turn();
        }
        Ok(())
    }

    fn post(&self, asks: Vec<Ask>) {
        if let Some(kept) = &mut self.0.borrow_mut().kept {
            kept.extend(asks);
            return;
        }
        self.send(asks).unwrap();
    }

    fn range_end(&self, key: &[u8]) -> SqlResult<Vec<u8>> {
        Ok(if key < BORDER { BORDER.to_vec() } else { Vec::new() })
    }

    fn forget_route(&self, _: &[u8]) {}

    fn send(&self, asks: Vec<Ask>) -> SqlResult<Vec<Result<Reply, RangeError>>> {
        let undone = |a: &Ask| match &a.op {
            TxnOp::Rows(op) => {
                matches!(&**op, RowOp::Release { end: RowEnd::Undone(gone), .. } if !gone.is_empty())
            }
            _ => false,
        };
        let run = asks.iter().any(undone).then(|| self.0.borrow_mut().at_undo.take()).flatten();
        if let Some(run) = run {
            run();
        }
        Ok(self.ask(asks, WriteConcern { w: W::Majority, j: true }))
    }

    fn send_soon(&self, ask: Ask) -> SqlResult<Result<Reply, RangeError>> {
        Ok(self.ask(vec![ask], WriteConcern { w: W::Nodes(1), j: false }).remove(0))
    }

    fn post_after(&self, ask: Ask, then: Then) {
        let cluster = TestCluster(self.0.clone(), self.1, self.2.clone());
        self.later(100, move || {
            let answer = cluster.send(vec![ask]).unwrap().remove(0);
            cluster.post(then(answer));
        });
    }

    fn get(
        &self,
        keys: &[Vec<u8>],
        read: &Read,
    ) -> SqlResult<Result<Vec<Option<Vec<u8>>>, RangeError>> {
        let Some(last) = keys.last() else { return Ok(Ok(Vec::new())) };
        let scan = Some(([last.as_slice(), &[0]].concat(), keys.len()));
        let how = Some(RowsScan::Keys(keys.into()));
        Ok(self.read_rows(&keys[0], scan, false, read, how).map(|r| match r {
            Reply::Pieces(pieces) => values_of(keys, pieces),
            other => panic!("{other:?}"),
        }))
    }

    fn scan(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
        backward: bool,
    ) -> SqlResult<Result<Page, RangeError>> {
        Ok(self.read(start, Some((end.to_vec(), limit)), backward, read).map(|r| match r {
            Reply::Batch(rows) => {
                let rows: Vec<_> = rows.into_iter().map(|(k, (_, v))| (k, v)).collect();
                let last = rows.last().filter(|_| rows.len() >= limit).map(|(k, _)| k.clone());
                let next = last.map(|k| if backward { k } else { [k.as_slice(), &[0]].concat() });
                (rows, next)
            }
            other => panic!("{other:?}"),
        }))
    }

    fn scan_rows_columns(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
    ) -> SqlResult<Option<Result<Pieces, RangeError>>> {
        let scan = Some((end.to_vec(), limit));
        let reply = self.read_rows(start, scan, false, read, Some(RowsScan::Columns));
        Ok(Some(reply.map(|r| match r {
            Reply::Pieces(pieces) => {
                let next = next_key(&pieces, limit);
                (pieces, next)
            }
            other => panic!("{other:?}"),
        })))
    }

    fn pushdown(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        program: &Program,
        room: Room,
    ) -> SqlResult<Option<Result<pushdown::Page, RangeError>>> {
        let how = RowsScan::program(Arc::new(program.clone()), room.bytes);
        let reply =
            self.read_rows(start, Some((end.to_vec(), room.looked)), false, read, Some(how));
        Ok(Some(reply.map(|r| match r {
            Reply::Pushed(page) => page,
            other => panic!("{other:?}"),
        })))
    }

    fn changed_rows(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        since: Since,
        limit: usize,
    ) -> SqlResult<Result<Option<ChangedPage>, RangeError>> {
        let how = Some(RowsScan::Changed { since });
        let reply = self.read_rows(start, Some((end.to_vec(), limit)), false, read, how);
        Ok(reply.map(|r| match r {
            Reply::Changed(page) => page,
            other => panic!("{other:?}"),
        }))
    }

    fn clear(&self, (start, end): (&[u8], &[u8])) -> SqlResult<()> {
        let read = Read { ts: self.now(), uncertain_to: None, view: TxnView::default() };
        for (from, to) in [(start, end.min(BORDER)), (start.max(BORDER), end)] {
            if from >= to {
                continue;
            }
            let mut rows = Vec::new();
            let mut next = Some(from.to_vec());
            while let Some(at) = next.take() {
                let (page, more) = self.scan((&at, to), &read, 10_000, false)?.unwrap();
                rows.extend(page);
                next = more;
            }
            for (key, _) in rows {
                let mut n = self.0.borrow_mut();
                let (now, wall) = (n.now, n.wall());
                let Node { host, core, .. } = &mut *n;
                let wc = WriteConcern { w: W::Majority, j: true };
                let d = DeleteReq { g: group(&key), key, dedup: None, wc };
                let id = host.delete(core, d, now, wall);
                n.answer(id).unwrap();
            }
        }
        Ok(())
    }

    fn history(&self, (start, end): (&[u8], &[u8]), from: Hlc, to: Hlc) -> SqlResult<History> {
        let mut history = History::new(to);
        for (g, first, last) in GROUPS {
            let (start, end) = (start.max(first).to_vec(), end.min(last).to_vec());
            if start >= end {
                continue;
            }
            let mut n = self.0.borrow_mut();
            let now = n.now;
            let Node { host, core, .. } = &mut *n;
            let id = host.changes(core, ChangesReq { g, start, end, from, at: Some(to) }, now);
            match n.answer(id).unwrap() {
                Reply::Changes { rows, to, oldest_intent } => history.add(rows, to, oldest_intent),
                other => panic!("{other:?}"),
            }
        }
        Ok(history.whole(from))
    }

    fn sizes(&self) -> Option<Rc<Sizes>> {
        Some(self.2.sizes.clone())
    }

    fn writes(&self, (start, end): (&[u8], &[u8])) -> SqlResult<Option<Writes>> {
        let mut n = self.0.borrow_mut();
        if !self.2.is_far {
            return Ok(n.written.of(start).map(Writes::Here));
        }
        n.requests.push(start.to_vec());
        let lsm = n.host.lsm().clone();
        Ok(Some(Writes::There(lsm.borrow().interval_about(start, end))))
    }

    fn leaders(&self, span: (&[u8], &[u8])) -> SqlResult<(Vec<u64>, u64)> {
        Ok((self.led(span).into_iter().map(|(_, leader)| leader).collect(), self.node()))
    }

    fn held(&self, (start, end): (&[u8], &[u8]), view: &TxnView) -> SqlResult<Held> {
        let (looked, lsm) = (self.0.borrow().looked, self.0.borrow().host.lsm().clone());
        let taken = |from: &[u8], to: &[u8]| {
            self.0.borrow_mut().requests.push(from.to_vec());
            Ok(lsm.borrow().interval_about(from, to))
        };
        let mut held = Held::default();
        // The rows it looks at are for the planner: no session reads them as those of its part.
        let noted = self.0.borrow_mut().scans.take();
        for (_, first, last) in GROUPS {
            let (from, to) = (start.max(first), end.min(last));
            if from < to {
                held.add(None, &size::measure(self, (from, to), view, looked, taken)?);
            }
        }
        self.0.borrow_mut().scans = noted;
        held.leaders = self.led((start, end)).into_iter().map(|(_, leader)| leader).collect();
        held.here = self.node();
        Ok(held)
    }

    fn pieces(&self, (start, end): (&[u8], &[u8])) -> SqlResult<Vec<Part>> {
        let lsm = self.0.borrow().host.lsm().clone();
        let part = |((start, end), leader): (Interval, u64)| {
            let pieces = lsm.borrow().block_cuts(&start, &end).len() as u64 + 1;
            Part { start, end, leader: Some(leader), here: leader == self.node(), pieces }
        };
        Ok(self.led((start, end)).into_iter().map(part).collect())
    }

    fn piece_spans(&self, part: &Part, places: &[u64]) -> SqlResult<Vec<(Vec<u8>, Vec<u8>)>> {
        let lsm = self.0.borrow().host.lsm().clone();
        let mut ends = lsm.borrow().block_cuts(&part.start, &part.end);
        ends.insert(0, part.start.clone());
        ends.push(part.end.clone());
        let span = |at: &u64| ends.get(*at as usize..*at as usize + 2);
        Ok(places.iter().filter_map(span).map(|k| (k[0].clone(), k[1].clone())).collect())
    }

    fn assign_xid(&self) -> SqlResult<u64> {
        let mut n = self.0.borrow_mut();
        let xid = n.xids.assign().unwrap_or_else(|| {
            let from = n.next_block;
            n.next_block += BLOCK;
            n.xids.add_block(from..from + BLOCK);
            n.xids.assign().expect("a block has numbers")
        });
        drop(n);
        self.view(self.1, |v| v.xid = v.xid.or(Some(xid)));
        Ok(xid)
    }

    fn end_xid(&self, xid: u64, at: Hlc) {
        self.0.borrow_mut().xids.end(xid, at);
        self.view(self.1, |v| v.xid = v.xid.filter(|own| *own != xid));
    }

    fn committed(&self, xid: u64, at: Hlc) {
        let last = &mut self.0.borrow_mut().last_commit;
        if last.is_none_or(|(_, before)| before < at) {
            *last = Some((xid, at));
        }
    }

    fn last_commit(&self) -> SqlResult<Option<(u64, Hlc)>> {
        Ok(self.0.borrow().last_commit)
    }

    fn leave_xid(&self, _: u64) {
        self.view(self.1, |v| v.xid = None);
    }

    fn running_at(&self, at: Hlc) -> SqlResult<PgSnapshot> {
        Ok(join(&[self.0.borrow().xids.report(at)]))
    }

    fn next_xid(&self) -> SqlResult<u64> {
        Ok(self.0.borrow().next_block)
    }

    fn export(&self, snapshot: Exported) -> SqlResult<String> {
        let mut n = self.0.borrow_mut();
        n.exported.push(Some(snapshot));
        Ok(format!("00000003-0000001B-{}", n.exported.len()))
    }

    fn forget_export(&self, name: &str) {
        if let Some(at) = place(name) {
            self.0.borrow_mut().exported[at] = None;
        }
    }

    fn exported(&self, name: &str) -> SqlResult<Option<Exported>> {
        let n = self.0.borrow();
        Ok(place(name).and_then(|at| n.exported.get(at)?.clone()))
    }

    fn session(&self) -> u64 {
        self.1
    }

    fn lock(&self, ask: NodeAsk, _: bool) -> SqlResult<Vec<Blocked>> {
        let mut n = self.0.borrow_mut();
        let now_ms = n.wall();
        Ok(n.locks.apply(ask, now_ms))
    }

    fn lock_alive(
        &self,
        ask: NodeAsk,
        everywhere: bool,
        goes_on: &mut dyn FnMut() -> SqlResult<()>,
    ) -> SqlResult<Vec<Blocked>> {
        while let Some(turn) = self.next_turn() {
            turn();
            goes_on()?;
        }
        self.lock(ask, everywhere)
    }

    fn unlock(&self, ask: NodeAsk, _: bool) {
        self.lock(ask, true).unwrap();
    }

    fn locks(&self) -> SqlResult<Vec<(Object, Owner, u8)>> {
        Ok(self.0.borrow().locks.held().collect())
    }

    fn waiting(&self, wait: Option<Wait>) {
        self.view(self.1, |v| v.wait = wait);
    }

    fn sessions(&self) -> SqlResult<Vec<SessionView>> {
        Ok(self.0.borrow().sessions.clone())
    }

    fn running(&self, pids: &[i32]) -> Vec<(i32, String)> {
        pids.iter().map(|pid| (*pid, format!("the statement of {pid}"))).collect()
    }

    fn sleep_ms(&self, ms: u64) -> SqlResult<()> {
        self.pass(ms);
        Ok(())
    }
}
