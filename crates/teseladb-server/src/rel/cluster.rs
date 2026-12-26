//! The cluster as a session of the relational layer sees it (033 FR-016), over the ranges and the other nodes.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use teseladb_hlc::{Hlc, Next};
use teseladb_range::changed::{ChangedPage, Since};
use teseladb_range::host::{RangeError, Reply, RowsScan, TxnOp, next_key, values_of};
use teseladb_range::push::TxnView;
use teseladb_range::pushdown::{self, Program, Room};
use teseladb_range::read::ReadConcern;
use teseladb_range::rows::RowOp;
use teseladb_rel_core::{Severity, SqlError, SqlResult, states};
use teseladb_rel_session::node::{Answer, Ask as NodeQuestion, Peers, leases};
use teseladb_rel_store::index::derived::Derived;
use teseladb_rel_txn::clear::clear;
use teseladb_rel_txn::client::Pulse;
use teseladb_rel_txn::deadlock::{SessionView, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::locks::node::{Blocked, NodeAsk, Owner};
use teseladb_rel_txn::port::{
    Ask, Cluster, CommitWay, Held, History, JointAsk, Page, Part, Pieces, Read, Then, Together,
};
use teseladb_rel_txn::size::{self, Sizes, Writes};
use teseladb_rel_txn::snapshot::Exported;
use teseladb_rel_txn::xid::snapshot::PgSnapshot;
use teseladb_rel_txn::xid::table::{BLOCK, join};
use teseladb_router::table::RouteEntry;
use teseladb_txn::uncertainty::UNCERTAINTY_MS;

use super::conn::Conn;
use super::joins;
use super::peers::NodePeers;
use super::ranges::{DEADLINE, PAUSE};
use super::side::Side;
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::node_client::reply_of;
use crate::rows_wire::ScanRows;
use std::time::{Duration, Instant};
use teseladb_io::engine::{CoreSenders, wait};
use teseladb_meta::group0::Group0Error;

/// How long a mark is waited for while the bound of the clock moves.
const CLOCK_WAIT: Duration = Duration::from_secs(1);

/// The cluster for a session, or for a core itself.
pub(super) struct NodeCluster {
    side: Rc<Side>,
    conn: Option<Rc<Conn>>,
    peers: NodePeers,
    /// The number of the session, and the one of its backend.
    number: u64,
    backend: i32,
}

/// The node that leads a range, or one that may.
pub(super) fn leader_of(range: &RouteEntry) -> Option<u64> {
    range.leader_hint.or(range.voters.first().copied()).map(|node| node.0)
}

fn failed(what: &str, e: &impl std::fmt::Debug) -> SqlError {
    SqlError::internal(format!("{what}: {e:?}"))
}

impl NodeCluster {
    /// That of a session.
    pub(super) fn of_session(side: &Rc<Side>, conn: &Rc<Conn>, number: u64) -> NodeCluster {
        NodeCluster {
            side: side.clone(),
            conn: Some(conn.clone()),
            peers: NodePeers::of(conn),
            number,
            backend: conn.backend(),
        }
    }

    /// That of a core, whose number no session has.
    pub(super) fn of_core(side: &Rc<Side>) -> NodeCluster {
        NodeCluster {
            side: side.clone(),
            conn: None,
            peers: NodePeers::of_core(side),
            number: (side.node.handle.node.0 << 48) | (1 << 47) | u64::from(side.shard),
            backend: 0,
        }
    }

    /// Asks the range of an interval for its rows, not one by one.
    fn scan_rows(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
        how: RowsScan,
    ) -> SqlResult<Result<RemoteReply, RangeError>> {
        let scan = ScanRows {
            start: start.to_vec(),
            end: end.to_vec(),
            limit: u32::try_from(limit).unwrap_or(u32::MAX),
            at: read.ts,
            view: read.view.clone(),
            uncertain_to: read.uncertain_to,
            how,
        };
        let answer = self.ask(&[(start.to_vec(), RemoteReq::ScanRows(Box::new(scan)))])?.pop();
        Ok(answer.unwrap_or(Err(RangeError::Unavailable)))
    }

    /// Whether what it is asked for goes on. What the node does on its own has nobody who gives it up: it goes on until the
    /// node stops and its time passes.
    fn check(&self) -> SqlResult<()> {
        self.conn.as_ref().map_or(Ok(()), |c| c.check())?;
        self.side.ranges.stays()
    }

    fn ask(
        &self,
        requests: &[(Vec<u8>, RemoteReq)],
    ) -> SqlResult<Vec<Result<RemoteReply, RangeError>>> {
        requests.iter().for_each(|(_, request)| super::asked::count(request));
        self.side.ranges.ask(requests, &|| self.check())
    }

    fn ask_txn(&self, asks: Vec<Ask>, soon: bool) -> SqlResult<Vec<Result<Reply, RangeError>>> {
        // What nothing is in the way of, it does by itself (033 FR-021).
        let held: Vec<_> = asks.iter().map(|ask| self.side.ranges.hold_here(ask)).collect();
        let rest = asks.into_iter().zip(&held).filter(|(_, held)| held.is_none());
        let rest: Vec<Ask> = rest.map(|(ask, _)| ask).collect();
        let mut answers = match rest.is_empty() {
            true => Vec::new(),
            false => self.ask_ranges(rest, soon)?,
        }
        .into_iter();
        let answer = |held: Option<Reply>| match held {
            Some(reply) => Ok(reply),
            None => answers.next().unwrap_or(Err(RangeError::Unavailable)),
        };
        Ok(held.into_iter().map(answer).collect())
    }

    fn ask_ranges(&self, asks: Vec<Ask>, soon: bool) -> SqlResult<Vec<Result<Reply, RangeError>>> {
        self.note_far(&asks);
        let deadline = Some(self.side.ranges.deadline(Instant::now() + DEADLINE));
        let request = |op: TxnOp| {
            if soon { RemoteReq::TxnSoon { op, deadline } } else { RemoteReq::Txn { op, deadline } }
        };
        let requests: Vec<_> = asks.into_iter().map(|a| (a.at, request(a.op))).collect();
        Ok(self.ask(&requests)?.into_iter().map(|r| r.and_then(reply_of)).collect())
    }

    /// The transaction of the session has a number now. One that it runs in the middle of another does not hide it: those who
    /// look for a deadlock find by it who is in the way.
    fn took_xid(&self, xid: u64) {
        self.side.node.sessions().note(self.backend, |a| {
            if a.xid == 0 {
                a.xid = xid;
            }
        });
    }

    /// A transaction with a number is no longer of the session.
    fn left_xid(&self, xid: u64) {
        self.side.node.sessions().note(self.backend, |a| {
            if a.xid == xid {
                a.xid = 0;
            }
        });
    }

    /// The keys that cut a part of a range in pieces of about a block.
    fn cuts(&self, start: &[u8], end: &[u8]) -> SqlResult<Vec<Vec<u8>>> {
        let request = RemoteReq::Cuts { start: start.to_vec(), end: end.to_vec() };
        match self.ask(&[(start.to_vec(), request)])?.pop() {
            Some(Ok(RemoteReply::Rows(rows))) => Ok(rows.into_iter().map(|(key, _)| key).collect()),
            other => Err(failed("the blocks of a range could not be told", &other)),
        }
    }

    /// The parts of an interval that are each of one range.
    fn parts(&self, (start, end): (&[u8], &[u8])) -> SqlResult<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut pieces = Vec::new();
        let mut from = start.to_vec();
        loop {
            let last = self.range_end(&from)?;
            if last.is_empty() || (!end.is_empty() && last.as_slice() >= end) {
                pieces.push((from, end.to_vec()));
                return Ok(pieces);
            }
            pieces.push((from, last.clone()));
            from = last;
        }
    }

    fn remove(&self, keys: Vec<Vec<u8>>) -> SqlResult<Result<(), RangeError>> {
        let at = keys[0].clone();
        let deadline = Some(self.side.ranges.deadline(Instant::now() + DEADLINE));
        let request = RemoteReq::Erase { keys, deadline };
        let answer = self.ask(&[(at, request)])?.pop();
        Ok(answer.unwrap_or(Err(RangeError::Unavailable)).map(drop))
    }

    /// The same cluster, for who keeps it.
    fn same(&self) -> Rc<dyn Cluster> {
        Rc::new(NodeCluster {
            peers: self.peers.clone(),
            side: self.side.clone(),
            conn: self.conn.clone(),
            number: self.number,
            backend: self.backend,
        })
    }

    /// Asks every node, or this one, to do something with its locks, and gives who is in the way.
    fn with_locks(
        &self,
        ask: NodeAsk,
        everywhere: bool,
        goes_on: &mut dyn FnMut() -> SqlResult<()>,
    ) -> SqlResult<Vec<Blocked>> {
        let goes_on = RefCell::new(goes_on);
        let check = || {
            self.check()?;
            (goes_on.borrow_mut())()
        };
        // Those of the others come first: a node that starts gives none without them.
        while !self.side.node.knows_locks() {
            check()?;
            wait::sleep(PAUSE);
        }
        if !everywhere {
            let blocked = self.side.node.sessions().lock(ask, self.side.node.handle.time_ms());
            self.side.tell_over();
            return Ok(blocked);
        }
        let mut blocked = Vec::new();
        for answer in self.peers.ask_while(&NodeQuestion::Lock(ask), &check)? {
            if let Answer::Blocked(more) = answer {
                blocked.extend(more);
            }
        }
        blocked.sort_unstable();
        blocked.dedup();
        Ok(blocked)
    }
}

impl Cluster for NodeCluster {
    fn derived(&self) -> Option<Rc<Derived>> {
        Some(self.side.derived.clone())
    }

    fn now(&self) -> Hlc {
        let handle = &self.side.node.handle;
        match handle.next_mark() {
            Some(Next::Mark(mark)) => mark,
            _ => handle.clock.0.peek().max(Hlc { physical: handle.time_ms(), logical: 0 }),
        }
    }

    fn keep_alive(&self, pulse: &Rc<Pulse>) {
        self.side.pulses.keep(pulse);
    }

    fn mark(&self) -> SqlResult<Hlc> {
        let handle = &self.side.node.handle;
        let mut full = None;
        loop {
            match handle.next_mark() {
                Some(Next::Mark(mark)) => return Ok(mark),
                // The bound on disk is late, and the clock is good.
                Some(_)
                    if *full.get_or_insert_with(|| Instant::now() + CLOCK_WAIT)
                        <= Instant::now() =>
                {
                    return Ok(handle.clock.0.peek());
                }
                _ => {}
            }
            self.check()?;
            // A task of the node has no session to end, and one that undoes what it did is not stopped again: neither
            // keeps a node whose clock is out from stopping.
            if self.side.node.is_stopping() {
                let message = "terminating connection due to administrator command";
                return Err(SqlError::message(Severity::Fatal, states::ADMIN_SHUTDOWN, message));
            }
            wait::sleep(Duration::from_millis(1));
        }
    }

    fn uncertain_ms(&self) -> u64 {
        if self.side.node.handle.routes.is_alone() { 0 } else { UNCERTAINTY_MS }
    }

    fn highest_clock(&self) -> SqlResult<Option<Hlc>> {
        let Ok(answers) = self.peers.ask(&NodeQuestion::Clock) else {
            self.check()?;
            return Ok(None);
        };
        let marks = answers.into_iter().filter_map(|a| match a {
            Answer::Clock(mark) => Some(mark),
            _ => None,
        });
        Ok(marks.max())
    }

    fn reach(&self, at: Hlc) -> SqlResult<()> {
        // Every mark of a cluster of one node is of its clock, which gives them in order.
        if self.uncertain_ms() == 0 {
            self.side.node.handle.clock.0.update(at);
            return Ok(());
        }
        while let Some(left) = self.side.node.handle.left_to(at) {
            self.check()?;
            wait::sleep(Duration::from_millis(left.min(50)));
        }
        Ok(())
    }

    fn range_end(&self, key: &[u8]) -> SqlResult<Vec<u8>> {
        let until = Instant::now() + DEADLINE;
        loop {
            if let Some(entry) = self.side.node.handle.routes.lookup(key) {
                return Ok(entry.end);
            }
            if Instant::now() >= until {
                return Err(SqlError::internal("no range is known for a key"));
            }
            self.forget_route(key);
            self.check()?;
        }
    }

    // The table of the routes is that of core 0, which has the new ones as soon as the cluster records them.
    fn forget_route(&self, _: &[u8]) {
        wait::sleep(PAUSE);
    }

    fn send(&self, asks: Vec<Ask>) -> SqlResult<Vec<Result<Reply, RangeError>>> {
        self.ask_txn(asks, false)
    }

    fn send_soon(&self, asks: Vec<Ask>) -> SqlResult<Vec<Result<Reply, RangeError>>> {
        self.ask_txn(asks, true)
    }

    fn commit_together(&self, parts: Vec<JointAsk>, soon: bool) -> SqlResult<Together> {
        self.side.ranges.commit_together(parts, soon, &|| self.check())
    }

    fn count_commit(&self, way: CommitWay) {
        super::commits::count(way);
    }

    fn post_after(&self, ask: Ask, then: Then) {
        let side = self.side.clone();
        crate::engine_jobs::spawn(move || {
            let cluster = NodeCluster::of_core(&side);
            if let Ok(Some(answer)) = cluster.send(vec![ask]).map(|mut all| all.pop()) {
                cluster.post(then(answer));
            }
        });
    }

    fn post(&self, asks: Vec<Ask>) {
        self.side.ranges.post(asks.into_iter().map(|a| (a.at, a.op)).collect());
    }

    fn get(
        &self,
        keys: &[Vec<u8>],
        read: &Read,
    ) -> SqlResult<Result<Vec<Option<Vec<u8>>>, RangeError>> {
        let request = |keys: &[Vec<u8>]| match keys {
            [key] => (key.clone(), read_of(key, None, false, read)),
            _ => (keys[0].clone(), read_of_keys(keys, read)),
        };
        let requests: Vec<_> = keys.chunks(KEYS_AT_ONCE).map(request).collect();
        let mut values = Vec::with_capacity(keys.len());
        for (keys, answer) in keys.chunks(KEYS_AT_ONCE).zip(self.ask(&requests)?) {
            match answer {
                Ok(RemoteReply::Value { value, .. }) => values.push(value.map(|(_, v)| v)),
                Ok(RemoteReply::Pieces(pieces)) => values.extend(values_of(keys, pieces)),
                Ok(_) => return Ok(Err(RangeError::Unavailable)),
                Err(e) => return Ok(Err(e)),
            }
        }
        Ok(Ok(values))
    }

    fn scan(
        &self,
        (start, end): (&[u8], &[u8]),
        read: &Read,
        limit: usize,
        backward: bool,
    ) -> SqlResult<Result<Page, RangeError>> {
        if let Some(part) = self.side.ranges.read_here((start, end), read, (limit, backward)) {
            return Ok(Ok(part));
        }
        let most = u32::try_from(limit).unwrap_or(u32::MAX);
        let request = read_of(start, Some((end.to_vec(), most)), backward, read);
        let rows = match self.ask(&[(start.to_vec(), request)])?.pop() {
            Some(Ok(RemoteReply::Rows(rows))) => rows,
            Some(Err(e)) => return Ok(Err(e)),
            _ => return Ok(Err(RangeError::Unavailable)),
        };
        let last = rows.last().filter(|_| rows.len() >= limit).map(|(key, _)| key);
        let next =
            last.map(|key| if backward { key.clone() } else { [key.as_slice(), &[0]].concat() });
        Ok(Ok((rows, next)))
    }

    fn scan_rows_columns(
        &self,
        span: (&[u8], &[u8]),
        read: &Read,
        limit: usize,
    ) -> SqlResult<Option<Result<Pieces, RangeError>>> {
        Ok(Some(match self.scan_rows(span, read, limit, RowsScan::Columns)? {
            Ok(RemoteReply::Pieces(pieces)) => {
                let next = next_key(&pieces, limit);
                Ok((pieces, next))
            }
            Ok(_) => Err(RangeError::Unavailable),
            Err(e) => Err(e),
        }))
    }

    fn pushdown(
        &self,
        span: (&[u8], &[u8]),
        read: &Read,
        program: &Program,
        room: Room,
    ) -> SqlResult<Option<Result<pushdown::Page, RangeError>>> {
        let how = RowsScan::program(Arc::new(program.clone()), room.bytes);
        Ok(Some(match self.scan_rows(span, read, room.looked, how)? {
            Ok(RemoteReply::RowsWorked(page)) => Ok(page),
            Ok(_) => Err(RangeError::Unavailable),
            Err(e) => Err(e),
        }))
    }

    fn changed_rows(
        &self,
        span: (&[u8], &[u8]),
        read: &Read,
        since: Since,
        limit: usize,
    ) -> SqlResult<Result<Option<ChangedPage>, RangeError>> {
        Ok(match self.scan_rows(span, read, limit, RowsScan::Changed { since })? {
            Ok(RemoteReply::RowsChanged(page)) => Ok(page),
            Ok(_) => Err(RangeError::Unavailable),
            Err(e) => Err(e),
        })
    }

    fn clear(&self, span: (&[u8], &[u8])) -> SqlResult<()> {
        clear(&self.same(), span, &|keys| self.remove(keys))
    }

    fn join_ranges(&self, span: (&[u8], &[u8])) -> SqlResult<usize> {
        let handle = &self.side.node.handle;
        let settings = handle.routes.settings();
        let off = settings.is_some_and(|s| !teseladb_meta::config_settings::automerge(&s));
        let Some(core0) = handle.senders.first().map(CoreSenders::sender).filter(|_| !off) else {
            return Ok(0);
        };
        let (asks, mut left) = joins::plan(&joins::pieces(&handle.routes, span), span);
        for ask in asks {
            let verdict = crate::node::group0_verdict(&core0, ask).map_err(SqlError::internal)?;
            // Not two ranges that live in the same place after all: the rule of the small and cold ones has them. Another
            // refusal is of one that is taken or busy, or the routes of this node are behind: the next time says.
            if verdict == Err(Group0Error::BadReplicas) {
                left = left.saturating_sub(1);
            }
        }
        Ok(left)
    }

    fn history(&self, span: (&[u8], &[u8]), from: Hlc, to: Hlc) -> SqlResult<History> {
        let until = Instant::now() + DEADLINE;
        'again: loop {
            let mut history = History::new(to);
            for (start, end) in self.parts(span)? {
                let at = start.clone();
                let request = RemoteReq::Changes { start, end, from, at: Some(to) };
                match self.ask(&[(at, request)])?.pop() {
                    Some(Ok(RemoteReply::Changes { rows, to, oldest_intent })) => {
                        history.add(rows, to, oldest_intent);
                    }
                    Some(Err(RangeError::OutOfRange)) if Instant::now() < until => {
                        self.check()?;
                        wait::sleep(PAUSE);
                        continue 'again;
                    }
                    other => {
                        return Err(failed("the changes of a range could not be read", &other));
                    }
                }
            }
            return Ok(history.whole(from));
        }
    }

    fn sizes(&self) -> Option<Rc<Sizes>> {
        Some(self.side.sizes.clone())
    }

    fn writes(&self, (start, end): (&[u8], &[u8])) -> SqlResult<Option<Writes>> {
        let handle = &self.side.node.handle;
        let parts = self.parts((start, end))?;
        let follows = |(from, _): &(Vec<u8>, Vec<u8>)| {
            handle.routes.lookup(from).is_some_and(|e| handle.routes.follows(handle.node, e.group))
        };
        if parts.iter().all(follows) {
            return Ok(handle.routes.written().of(start).map(Writes::Here));
        }
        let taken = parts.iter().map(|(from, to)| self.taken(from, to));
        Ok(Some(Writes::There(taken.sum::<SqlResult<u64>>()?)))
    }

    fn leaders(&self, span: (&[u8], &[u8])) -> SqlResult<(Vec<u64>, u64)> {
        let handle = &self.side.node.handle;
        let leader = |(from, _): &(Vec<u8>, Vec<u8>)| leader_of(&handle.routes.lookup(from)?);
        let leaders = self.parts(span)?.iter().filter_map(leader).collect();
        Ok((leaders, handle.node.0))
    }

    fn held(&self, span: (&[u8], &[u8]), view: &TxnView) -> SqlResult<Held> {
        let mut held = Held { here: self.side.node.handle.node.0, ..Held::default() };
        for (from, to) in self.parts(span)? {
            let entry = self.side.node.handle.routes.lookup(&from);
            let taken = |from: &[u8], to: &[u8]| self.taken(from, to);
            let part = size::measure(self, (&from, &to), view, size::LOOKED, taken)?;
            held.add(entry.as_ref().and_then(leader_of), &part);
        }
        Ok(held)
    }

    fn pieces(&self, span: (&[u8], &[u8])) -> SqlResult<Vec<Part>> {
        let mut parts = Vec::new();
        for (start, end) in self.parts(span)? {
            let pieces = self.cuts(&start, &end)?.len() as u64 + 1;
            let entry = self.side.node.handle.routes.lookup(&start);
            let leader = entry.as_ref().and_then(leader_of);
            let here = leader == Some(self.side.node.handle.node.0);
            parts.push(Part { start, end, leader, here, pieces });
        }
        Ok(parts)
    }

    fn piece_spans(&self, part: &Part, places: &[u64]) -> SqlResult<Vec<(Vec<u8>, Vec<u8>)>> {
        // A compaction may have joined some since they were counted.
        let mut ends = self.cuts(&part.start, &part.end)?;
        ends.insert(0, part.start.clone());
        ends.push(part.end.clone());
        let span = |at: &u64| usize::try_from(*at).ok().and_then(|at| ends.get(at..at + 2));
        Ok(places.iter().filter_map(span).map(|k| (k[0].clone(), k[1].clone())).collect())
    }

    fn committed(&self, xid: u64, at: Hlc) {
        self.side.node.sessions().committed(xid, at);
    }

    fn last_commit(&self) -> SqlResult<Option<(u64, Hlc)>> {
        let answers = self.peers.ask(&NodeQuestion::LastCommit)?;
        let each = answers.into_iter().filter_map(|a| match a {
            Answer::LastCommit(last) => last,
            _ => None,
        });
        Ok(each.max_by_key(|(_, at)| *at))
    }

    fn assign_xid(&self) -> SqlResult<u64> {
        loop {
            let given = self.side.node.sessions().xids.assign();
            if let Some(xid) = given {
                self.took_xid(xid);
                return Ok(xid);
            }
            self.side.reserve_numbers()?;
        }
    }

    fn end_xid(&self, xid: u64, at: Hlc) {
        self.left_xid(xid);
        if self.side.node.sessions().end_xid(xid, at) {
            self.side.tell_over();
            return;
        }
        self.peers.tell(&NodeQuestion::Ended(xid, at));
    }

    fn leave_xid(&self, xid: u64) {
        self.left_xid(xid);
    }

    fn running_at(&self, at: Hlc) -> SqlResult<PgSnapshot> {
        let answers = self.peers.ask(&NodeQuestion::Running(at))?;
        let reports: Vec<_> = answers
            .into_iter()
            .filter_map(|a| if let Answer::Running(report) = a { Some(report) } else { None })
            .collect();
        Ok(join(&reports))
    }

    fn next_xid(&self) -> SqlResult<u64> {
        leases::next_xid(self, &self.side.node.root)
    }

    fn export(&self, snapshot: Exported) -> SqlResult<String> {
        Ok(self.side.node.sessions().export(self.backend, snapshot))
    }

    fn forget_export(&self, name: &str) {
        self.side.node.sessions().forget_export(name);
    }

    fn exported(&self, name: &str) -> SqlResult<Option<Exported>> {
        let answers = self.peers.ask(&NodeQuestion::Exported(name.to_owned()))?;
        Ok(answers
            .into_iter()
            .find_map(|a| if let Answer::Exported(found) = a { found } else { None }))
    }

    fn session(&self) -> u64 {
        self.number
    }

    fn lock(&self, ask: NodeAsk, everywhere: bool) -> SqlResult<Vec<Blocked>> {
        self.with_locks(ask, everywhere, &mut || Ok(()))
    }

    fn lock_alive(
        &self,
        ask: NodeAsk,
        everywhere: bool,
        goes_on: &mut dyn FnMut() -> SqlResult<()>,
    ) -> SqlResult<Vec<Blocked>> {
        self.with_locks(ask, everywhere, goes_on)
    }

    fn unlock(&self, ask: NodeAsk, everywhere: bool) {
        if everywhere {
            self.peers.tell(&NodeQuestion::Lock(ask));
        } else {
            self.side.node.sessions().lock(ask, self.side.node.handle.time_ms());
            self.side.tell_over();
        }
    }

    fn locks(&self) -> SqlResult<Vec<(Object, Owner, u8)>> {
        let mut all = Vec::new();
        for answer in self.peers.ask(&NodeQuestion::Locks)? {
            if let Answer::Locks(more) = answer {
                all.extend(more);
            }
        }
        // Those that every node has count once.
        all.sort_unstable();
        all.dedup();
        Ok(all)
    }

    fn waiting(&self, wait: Option<Wait>) {
        let mut sessions = self.side.node.sessions();
        let elsewhere = wait.as_ref().map(|w| sessions.elsewhere(w)).unwrap_or_default();
        sessions.waiting(self.backend, wait, self.side.node.handle.time_ms());
        drop(sessions);
        if !elsewhere.is_empty() {
            self.peers.tell(&NodeQuestion::Watch(elsewhere));
        }
    }

    fn sessions(&self) -> SqlResult<Vec<SessionView>> {
        let answers = self.peers.ask(&NodeQuestion::Waits)?;
        let views = answers.into_iter().filter_map(|a| match a {
            Answer::Waits(views) => Some(views),
            _ => None,
        });
        Ok(views.flatten().collect())
    }

    fn running(&self, pids: &[i32]) -> Vec<(i32, String)> {
        teseladb_rel_session::node::activity::statements(&self.peers, pids)
    }

    fn sleep_ms(&self, ms: u64) -> SqlResult<()> {
        let until = Instant::now() + Duration::from_millis(ms);
        loop {
            self.check()?;
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            wait::sleep(left.min(Duration::from_millis(50)));
        }
    }

    fn rest_ms(&self, ms: u64) -> SqlResult<()> {
        let Some(conn) = &self.conn else { return self.sleep_ms(ms) };
        self.check()?;
        conn.rest(Duration::from_millis(ms));
        self.check()
    }
}

impl NodeCluster {
    /// About what a part of a range takes in its store.
    /// Counts what is written in ranges that other nodes lead: their replicas here apply it later, and who wrote it plans
    /// with it at once.
    fn note_far(&self, asks: &[Ask]) {
        let handle = &self.side.node.handle;
        for ask in asks {
            let TxnOp::Rows(op) = &ask.op else { continue };
            let RowOp::Write { writes, .. } = &**op else { continue };
            let leader = handle.routes.lookup(&ask.at).as_ref().and_then(leader_of);
            if leader != Some(handle.node.0) {
                let written = writes.iter().map(|w| (w.key.as_slice(), &w.op));
                handle.routes.written().note(self.side.shard as usize, written);
            }
        }
    }

    fn taken(&self, start: &[u8], end: &[u8]) -> SqlResult<u64> {
        let request = RemoteReq::Taken { start: start.to_vec(), end: end.to_vec() };
        match self.ask(&[(start.to_vec(), request)])?.pop() {
            Some(Ok(RemoteReply::Live { bytes })) => Ok(bytes),
            other => Err(failed("the size of a range could not be told", &other)),
        }
    }
}

/// The keys a range is asked for in one request, at most: few enough to go before the long scans.
const KEYS_AT_ONCE: usize = 100;

/// The rows of some keys of a range, at least one, each after the one before.
fn read_of_keys(keys: &[Vec<u8>], read: &Read) -> RemoteReq {
    let last = &keys[keys.len() - 1];
    RemoteReq::ScanRows(Box::new(ScanRows {
        start: keys[0].clone(),
        end: [last.as_slice(), &[0]].concat(),
        limit: keys.len() as u32,
        at: read.ts,
        view: read.view.clone(),
        uncertain_to: read.uncertain_to,
        how: RowsScan::Keys(keys.into()),
    }))
}

fn read_of(key: &[u8], scan: Option<(Vec<u8>, u32)>, backward: bool, read: &Read) -> RemoteReq {
    RemoteReq::ReadWith {
        key: key.to_vec(),
        scan,
        backward,
        at: Some(read.ts),
        concern: ReadConcern::Majority,
        view: read.view.clone(),
        uncertain_to: read.uncertain_to,
    }
}

impl Side {
    /// Reserves some numbers for the transactions of the node.
    pub(super) fn reserve_numbers(self: &Rc<Self>) -> SqlResult<()> {
        self.node.reserving.fetch_add(1, Ordering::AcqRel);
        let first = leases::reserve_xids(&*self.cluster(), &self.node.root, BLOCK as u32);
        if let Ok(first) = &first {
            self.node.sessions().xids.add_block(*first..*first + BLOCK);
        }
        self.node.reserving.fetch_sub(1, Ordering::AcqRel);
        first.map(drop)
    }
}
