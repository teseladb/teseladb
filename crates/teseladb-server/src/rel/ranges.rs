//! What a core asks of the ranges for the sessions of the relational layer (036 FR-009): each request goes to the core of
//! this node that has the range, which sends it to its leader.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use teseladb_io::engine::answer::{Receiver, channel};
use teseladb_io::engine::{CoreInput, CoreSender, CoreSenders, wait};
use teseladb_multiraft::Joint;
use teseladb_range::ack::{W, WriteConcern};
use teseladb_range::host::{JoinReq, RangeError, Reply, TxnOp};
use teseladb_range::intents::ABANDONED_AFTER_MS;
use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_txn::port::{JointAsk, Together};
use teseladb_types::GroupId;

use super::asked::Asked;
use super::here::Here;
use crate::authz_lease::{DEADLINE_SKEW, LATE_EVALUATION};
use crate::data::{DataReply, DataReq, JoinAnswer};
use crate::data_wire::{RemoteReply, RemoteReq};
use crate::log::{Level, Pending, defer_at};
use crate::logic::NodeMsg;
use crate::node_client::reply_of;
use crate::node_handle::NodeHandle;

/// How long a request may take, with those that take its place.
pub(super) const DEADLINE: Duration = Duration::from_secs(30);
/// How long a request waits before it goes again to a range without a leader.
pub(super) const PAUSE: Duration = Duration::from_millis(20);
/// From how long on the log says what some requests waited for.
const LONG_ASK: Duration = Duration::from_millis(50);

/// What some requests sent at once went through until all were answered.
#[derive(Default)]
struct Asking {
    tries: u32,
    not_leader: u32,
    overloaded: u32,
}

impl Asking {
    fn refused(&mut self, came: &Result<RemoteReply, RangeError>) {
        match came {
            Err(RangeError::NotLeader { .. }) => self.not_leader += 1,
            Err(RangeError::Overloaded) => self.overloaded += 1,
            _ => {}
        }
    }

    /// Says in the log what requests that took long waited for: whether they went again, and for how long the last time.
    fn tell(&self, requests: &[(Vec<u8>, RemoteReq)], (first, last): (Instant, Instant)) {
        let took = first.elapsed();
        if took < LONG_ASK {
            return;
        }
        let kind = requests.first().map_or("none", |(_, r)| Asked::of(r).label());
        let attr = format!(
            "{{\"ms\":{},\"lastTryMs\":{},\"tries\":{},\"notLeader\":{},\"overloaded\":{},\"requests\":{},\"kind\":\"{kind}\"}}",
            took.as_millis(),
            last.elapsed().as_millis(),
            self.tries,
            self.not_leader,
            self.overloaded,
            requests.len(),
        );
        let msg = "requests of SQL waited for their ranges".to_owned();
        defer_at(Level::Info, Pending { id: 0, msg, attr });
    }
}
/// How long what a node asks for goes on once it stops: its sessions undo what they left in course and it keeps what it
/// counted. A cluster that has its nodes answers at once, and one that lost most of them never does.
const LEAVE: Duration = Duration::from_secs(5);
/// How often a wait looks at whether its statement goes on.
const LOOK: Duration = Duration::from_millis(50);

/// How long a range has to do what says that a transaction goes on. As long as others wait before they undo one that is
/// silent: the core of a busy range takes seconds to come to a request, and those that ask for the transaction wait in the
/// same line behind it.
const BEAT: Duration = Duration::from_millis(ABANDONED_AFTER_MS);

/// What a request says of its wait: an error ends it.
pub(super) type Check<'a> = &'a dyn Fn() -> SqlResult<()>;

type Answer = Result<RemoteReply, RangeError>;

/// The cores of the node, as one of its shards sends to them.
pub(super) struct Ranges {
    pub(super) handle: NodeHandle,
    cores: Vec<CoreSender<NodeMsg>>,
    /// Until when they are waited for, once the node stops.
    leaves: Cell<Option<Instant>>,
    /// What the shard reads by itself.
    pub(super) here: Here,
}

impl Ranges {
    pub(super) fn new(handle: NodeHandle) -> Ranges {
        let cores = handle.senders.iter().map(CoreSenders::sender).collect();
        Ranges { handle, cores, leaves: Cell::default(), here: Here::default() }
    }

    /// The node stops: from here on what is asked for has little time.
    pub(super) fn leave(&self) {
        self.leaves.set(Some(Instant::now() + LEAVE));
    }

    /// Whether a node that stops still waits for the cluster: an error once its time passed.
    pub(super) fn stays(&self) -> SqlResult<()> {
        if self.leaves.get().is_some_and(|until| Instant::now() >= until) {
            let message = "the node stopped before the cluster answered";
            return Err(SqlError::new(states::ADMIN_SHUTDOWN, message));
        }
        Ok(())
    }

    /// Whether a wait goes on, for its statement and for the node.
    fn goes_on(&self, check: Check<'_>) -> SqlResult<()> {
        check()?;
        self.stays()
    }

    /// Waits for an answer up to a time; `None` when it did not come.
    pub(super) fn answer<T: Send + 'static>(
        &self,
        rx: &Receiver<T>,
        until: Instant,
        check: Check<'_>,
    ) -> SqlResult<Option<T>> {
        use std::sync::mpsc::RecvTimeoutError;
        loop {
            match rx.recv_deadline(until.min(Instant::now() + LOOK)) {
                Ok(value) => return Ok(Some(value)),
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => self.goes_on(check)?,
            }
            if Instant::now() >= until {
                return Ok(None);
            }
        }
    }

    /// Leaves a message in the mailbox of a core; whether it took it.
    pub(super) fn tell(&self, core: usize, message: NodeMsg) -> bool {
        self.cores.get(core).is_some_and(|c| c.send(CoreInput::App(message)).is_ok())
    }

    /// The mark, in milliseconds, past which nobody has to do a request any more.
    pub(super) fn deadline(&self, until: Instant) -> u64 {
        let left = (until.saturating_duration_since(Instant::now()) + DEADLINE_SKEW).as_millis();
        let now = self.handle.clock.0.peek().physical.max(self.handle.time_ms());
        now.saturating_add(u64::try_from(left).unwrap_or(u64::MAX))
    }

    /// Whether no range can do any more what the node asked for the other times that it ran. One that is alone took its
    /// ranges with it when it fell; those of the others do it until its time is over.
    pub(super) fn outlived(&self) -> bool {
        let running = self.handle.origin.elapsed();
        self.handle.routes.is_alone() || running > DEADLINE + LATE_EVALUATION
    }

    /// Sends a request to the range of a key; `None` when the node knows of none.
    fn send(
        &self,
        key: &[u8],
        request: &RemoteReq,
    ) -> Option<Receiver<Result<DataReply, RangeError>>> {
        let entry = self.handle.routes.lookup(key)?;
        let (tx, rx) = channel();
        let message = NodeMsg::Data(DataReq::Remote(entry.group, request.clone()), tx);
        self.tell(usize::from(entry.core), message);
        Some(rx)
    }

    /// Sends requests at once, each for the range of its key, and waits for their answers. One that finds its range without
    /// a leader goes again.
    pub(super) fn ask(
        &self,
        requests: &[(Vec<u8>, RemoteReq)],
        check: Check<'_>,
    ) -> SqlResult<Vec<Answer>> {
        self.ask_until(requests, Instant::now() + DEADLINE, check)
    }

    fn ask_until(
        &self,
        requests: &[(Vec<u8>, RemoteReq)],
        until: Instant,
        check: Check<'_>,
    ) -> SqlResult<Vec<Answer>> {
        let mut answers: Vec<Option<Answer>> = requests.iter().map(|_| None).collect();
        let first = Instant::now();
        let mut asking = Asking::default();
        loop {
            let last = Instant::now();
            asking.tries += 1;
            let left = answers.iter().enumerate().filter(|(_, a)| a.is_none()).map(|(n, _)| n);
            let sent: Vec<_> =
                left.map(|n| (n, self.send(&requests[n].0, &requests[n].1))).collect();
            for (n, rx) in sent {
                let came = match rx {
                    None => Err(RangeError::OutOfRange),
                    Some(rx) => match self.answer(&rx, until, check)? {
                        Some(Ok(DataReply::Remote(reply))) => Ok(reply),
                        Some(Ok(_)) => Err(RangeError::Unavailable),
                        Some(Err(e)) => Err(e),
                        None => Err(RangeError::Timeout),
                    },
                };
                asking.refused(&came);
                let again =
                    matches!(came, Err(RangeError::NotLeader { .. } | RangeError::Overloaded));
                if !again || Instant::now() >= until {
                    answers[n] = Some(came);
                }
            }
            if answers.iter().all(Option::is_some) {
                asking.tell(requests, (first, last));
                return Ok(answers.into_iter().flatten().collect());
            }
            self.goes_on(check)?;
            wait::sleep(PAUSE);
        }
    }

    /// Commits a transaction with an entry in each of the ranges where it left something, all at one mark, when this node
    /// is the only replica of them (033 FR-022). The core of each range is asked for its part at once; they share what
    /// says how many are ready and which mark the commit has.
    pub(super) fn commit_together(
        &self,
        parts: Vec<JointAsk>,
        soon: bool,
        check: Check<'_>,
    ) -> SqlResult<Together> {
        let Some((joint, routes)) = self.joint_of(&parts) else { return Ok(Together::Refused) };
        let wc = match soon {
            true => WriteConcern { w: W::Nodes(1), j: false },
            false => WriteConcern { w: W::Majority, j: true },
        };
        let until = Instant::now() + DEADLINE;
        let deadline = Some(self.deadline(until));
        let asked: Vec<_> = parts
            .into_iter()
            .zip(routes)
            .map(|(part, (g, core))| {
                let writes = part.writes();
                let JointAsk { txn, left, undone, floor, .. } = part;
                let joint = Arc::clone(&joint);
                let req = JoinReq { g, txn, left, undone, floor, joint, writes, wc };
                let (tx, rx) = channel();
                self.tell(usize::from(core), NodeMsg::CommitPart(req, deadline, tx));
                rx
            })
            .collect();
        let (mut at, mut refused, mut unknown) = (None, Vec::new(), None);
        for rx in asked {
            match self.answer(&rx, until, check)? {
                Some(Ok(DataReply::Joined(JoinAnswer::Committed(mark)))) => at = Some(mark),
                Some(Ok(DataReply::Joined(JoinAnswer::Refused(why)))) => refused.push(why),
                Some(Ok(_)) => unknown = Some(RangeError::Unavailable),
                Some(Err(e)) => unknown = Some(e),
                None => unknown = Some(RangeError::Timeout),
            }
        }
        // Every range does its part or none does: one that says how it ended says it for all.
        debug_assert!(at.is_none() || refused.is_empty(), "{at:?} and {refused:?}");
        Ok(match (at, unknown) {
            (Some(at), _) => Together::Committed(at),
            (None, _) if !refused.is_empty() => {
                super::commits::refused(&refused);
                Together::Refused
            }
            (None, Some(e)) => Together::Unknown(e),
            (None, None) => Together::Refused,
        })
    }

    /// What the parts of a commit share, with the range and the core of each one, in their order. `None` when the node
    /// cannot make the commit that way: it does not know a range, it is not the only replica of one, or two parts are of
    /// the same range.
    fn joint_of(&self, parts: &[JointAsk]) -> Option<(Arc<Joint>, Vec<(GroupId, u16)>)> {
        let me = self.handle.node;
        let route = |part: &JointAsk| {
            let entry = self.handle.routes.lookup(&part.at)?;
            (entry.voters == [me]).then_some((entry.group, entry.core))
        };
        let routes = parts.iter().map(route).collect::<Option<Vec<_>>>()?;
        let ranges: BTreeSet<GroupId> = routes.iter().map(|(g, _)| *g).collect();
        let cores: BTreeSet<u16> = routes.iter().map(|(_, core)| *core).collect();
        let entries = parts.iter().filter(|part| part.writes()).count();
        if ranges.len() != parts.len() || entries == 0 {
            return None;
        }
        let (ranges, entries) = (u32::try_from(parts.len()).ok()?, u16::try_from(entries).ok()?);
        let name = parts.first()?.txn.0;
        let joint = Joint::new(name, cores.into_iter().collect(), ranges, entries);
        Some((Arc::new(joint), routes))
    }

    /// Sends what says that some transactions go on, and gives what each record answered. It ends once they did or no range
    /// will do it any more: one that came late would take the place of what the transaction says next.
    pub(super) fn beat(&self, requests: Vec<(Vec<u8>, TxnOp)>) -> Vec<Result<Reply, RangeError>> {
        let last = Instant::now() + BEAT;
        // The clock of the leader may be as far behind this one as the mark is ahead of it.
        let (deadline, until) = (Some(self.deadline(last)), last + 2 * DEADLINE_SKEW);
        let request = |(key, op)| (key, RemoteReq::Txn { op, deadline });
        let requests: Vec<_> = requests.into_iter().map(request).collect();
        let answers = self.ask_until(&requests, until, &|| Ok(()));
        answers.unwrap_or_default().into_iter().map(|a| a.and_then(reply_of)).collect()
    }

    /// Sends the requests of transactions nobody waits for.
    pub(super) fn post(&self, requests: Vec<(Vec<u8>, TxnOp)>) {
        let deadline = Some(self.deadline(Instant::now() + DEADLINE));
        for (key, op) in requests {
            // Nobody has the other end of its answer.
            let _ = self.send(&key, &RemoteReq::Txn { op, deadline });
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use teseladb_hlc::Hlc;
    use teseladb_io::engine::{CoreReceiver, core_channel};
    use teseladb_meta::group0::RangeDesc;
    use teseladb_multiraft::NodeClock;
    use teseladb_range::intents::{Push, TxnId, push_txn};
    use teseladb_types::{GroupId, NodeId};

    use super::*;

    /// The ranges of a node with one core, which puts what it is asked in the mailbox.
    fn ranges() -> (Ranges, CoreReceiver<NodeMsg>) {
        let (core, mailbox) = core_channel();
        let routes = crate::routes::SharedRoutes::default();
        routes.publish(&[RangeDesc {
            group: GroupId(1),
            start: Vec::new(),
            end: Vec::new(),
            core: 0,
            replicas: Vec::new(),
            replica_epoch: 0,
            generation: 0,
            leader_hint: None,
            leader_term: 0,
            pending_split: None,
            settling: false,
            moved_ms: 0,
        }]);
        let handle = NodeHandle {
            node: NodeId(1),
            senders: vec![core],
            clock: NodeClock::for_node(NodeId(1)),
            audit: None,
            hide_values: false,
            routes,
            auth: Arc::default(),
            shutdown: Arc::default(),
            views: Vec::new(),
            origin: Instant::now(),
            data_dir: None,
        };
        (Ranges::new(handle), mailbox)
    }

    fn beat(txn: u128) -> (Vec<u8>, TxnOp) {
        (vec![1], TxnOp::PushByRead { txn: TxnId(txn), at: Hlc { physical: 1, logical: 0 } })
    }

    #[test]
    fn each_record_answers_what_says_that_its_transaction_goes_on() {
        let (ranges, mailbox) = ranges();
        let range = thread::spawn(move || {
            let mut asked = Vec::new();
            for _ in 0..2 {
                let request = mailbox.recv_timeout(DEADLINE).expect("a request");
                let CoreInput::App(NodeMsg::Data(DataReq::Remote(_, request), tx)) = request else {
                    panic!("another message");
                };
                asked.push((request, tx));
            }
            // They came at once, and are answered in another order.
            for (request, tx) in asked.into_iter().rev() {
                let RemoteReq::Txn { op: TxnOp::PushByRead { txn, at }, .. } = request else {
                    panic!("{request:?}");
                };
                let push = Push::AbortIfAbandoned { intent_ts: at };
                let record = push_txn(None, txn, push, at).expect("a record");
                assert!(tx.send(Ok(DataReply::Remote(RemoteReply::Record(record)))).is_ok());
            }
        });
        let answers = ranges.beat(vec![beat(7), beat(8)]);
        let of = |answer: &Result<Reply, RangeError>| match answer {
            Ok(Reply::Record(record)) => record.txn,
            other => panic!("{other:?}"),
        };
        assert_eq!(answers.iter().map(of).collect::<Vec<_>>(), [TxnId(7), TxnId(8)]);
        range.join().unwrap();
    }

    #[test]
    fn what_a_node_asked_for_before_it_fell_outlives_it_while_a_range_of_another_can_do_it() {
        let (mut ranges, _mailbox) = ranges();
        assert!(!ranges.outlived(), "it does not know yet whether there are others");
        ranges.handle.routes.publish_nodes(1);
        assert!(ranges.outlived(), "its ranges fell with it");
        ranges.handle.routes.publish_nodes(3);
        assert!(!ranges.outlived());
        ranges.handle.origin = Instant::now() - DEADLINE;
        assert!(!ranges.outlived(), "the clock of a leader may be behind");
        ranges.handle.origin = Instant::now() - DEADLINE - 2 * LATE_EVALUATION;
        assert!(ranges.outlived());
    }

    #[test]
    fn a_node_that_stops_waits_for_its_ranges_for_little() {
        let (ranges, _mailbox) = ranges();
        ranges.stays().expect("it does not stop");
        ranges.leave();
        ranges.stays().expect("what was left in course is undone meanwhile");
        ranges.leaves.set(Some(Instant::now()));
        assert_eq!(ranges.stays().expect_err("its time passed").code, states::ADMIN_SHUTDOWN);
        let request = |(key, op)| (key, RemoteReq::Txn { op, deadline: None });
        let began = Instant::now();
        let ended = ranges.ask(&[request(beat(7))], &|| Ok(())).expect_err("nobody answers");
        assert_eq!(ended.code, states::ADMIN_SHUTDOWN);
        assert!(began.elapsed() < LEAVE, "{:?}", began.elapsed());
    }

    #[test]
    fn what_no_range_answers_is_waited_for_until_none_would_do_it() {
        let (ranges, mailbox) = ranges();
        let began = (Instant::now(), ranges.handle.time_ms());
        assert_eq!(ranges.beat(vec![beat(7)]), [Err(RangeError::Timeout)]);
        let CoreInput::App(NodeMsg::Data(DataReq::Remote(_, request), _)) =
            mailbox.recv_timeout(DEADLINE).expect("the request")
        else {
            panic!("another message");
        };
        let RemoteReq::Txn { deadline: Some(deadline), .. } = request else {
            panic!("without a deadline");
        };
        // The clock of the leader may be behind.
        let waited = u64::try_from(began.0.elapsed().as_millis()).unwrap();
        let skew = u64::try_from(DEADLINE_SKEW.as_millis()).unwrap() / 2;
        assert!(waited + 1 >= deadline - began.1 + skew, "{waited} {}", deadline - began.1);
        assert!(Duration::from_millis(waited) < DEADLINE);
    }
}
