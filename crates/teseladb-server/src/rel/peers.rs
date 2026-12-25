//! The other nodes, as the sessions of the relational layer ask them (036 FR-009), and what this one answers.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use teseladb_io::engine::answer::channel;
use teseladb_io::engine::wait;
use teseladb_rel_catalog::lease::MAX_SKEW;
use teseladb_rel_core::{Oid, SqlError, SqlResult, states};
use teseladb_rel_session::logical::workers::Job;
use teseladb_rel_session::node::{Activity, Answer, Ask, Peers, shared};
use teseladb_types::NodeId;

use super::conn::Conn;
use super::ranges::{Check, DEADLINE, PAUSE};
use super::side::Side;
use crate::clock::wall_ms;
use crate::logic::NodeMsg;

/// What is told to a node, in order, until it has it.
#[derive(Default)]
pub(super) struct Outbox {
    waiting: RefCell<VecDeque<Vec<u8>>>,
    /// Whether something sends them.
    sends: Cell<bool>,
}

/// The nodes for a session, or for the core itself.
pub(super) struct NodePeers {
    pub(super) side: Rc<Side>,
    pub(super) conn: Option<Rc<Conn>>,
}

/// What came of a question to a node.
enum Asked {
    Answered(Box<Answer>),
    /// It has no sessions of the relational layer.
    Nothing,
    /// Nobody knows.
    Unknown,
}

fn no_answer(node: NodeId) -> SqlError {
    let message = format!("node {} did not answer", node.0);
    SqlError::new(states::CONNECTION_FAILURE, message)
}

/// The nodes of the cluster but this one.
fn others(side: &Side, check: Check<'_>) -> SqlResult<Vec<NodeId>> {
    if side.node.handle.routes.nodes() <= 1 {
        return Ok(Vec::new());
    }
    let (tx, rx) = channel();
    side.ranges.tell(0, NodeMsg::OtherNodes(tx));
    let nodes = side.ranges.answer(&rx, Instant::now() + DEADLINE, check)?;
    nodes.ok_or_else(|| SqlError::internal("the node does not know the others"))
}

/// Whether a node is there, or may be: one that says nothing is only when its time is not over.
fn may_be_there(side: &Rc<Side>, node: NodeId) -> SqlResult<bool> {
    let until = shared::there_until(&side.cluster(), &side.node.root, node.0)?;
    Ok(until.is_some_and(|until| until + MAX_SKEW > super::now()))
}

fn ask_one(side: &Side, node: NodeId, ask: &[u8], check: Check<'_>) -> SqlResult<Asked> {
    let (tx, rx) = channel();
    side.ranges.tell(0, NodeMsg::AskRel(node, ask.to_vec(), tx));
    Ok(match side.ranges.answer(&rx, Instant::now() + DEADLINE, check)?.flatten().as_deref() {
        None | Some([]) => Asked::Unknown,
        Some([bytes, ..]) if bytes.is_empty() => Asked::Nothing,
        Some([bytes, ..]) => {
            Answer::decode(bytes).map_or(Asked::Unknown, |answer| Asked::Answered(Box::new(answer)))
        }
    })
}

/// Asks a node until it answers or its time is over.
fn ask_until(
    side: &Rc<Side>,
    node: NodeId,
    ask: &[u8],
    check: Check<'_>,
) -> SqlResult<Option<Answer>> {
    let until = Instant::now() + DEADLINE;
    loop {
        match ask_one(side, node, ask, check)? {
            Asked::Answered(answer) => return Ok(Some(*answer)),
            Asked::Nothing => return Ok(None),
            Asked::Unknown if !may_be_there(side, node)? => return Ok(None),
            Asked::Unknown if Instant::now() >= until => return Err(no_answer(node)),
            Asked::Unknown => wait::sleep(PAUSE),
        }
    }
}

/// Sends what waits for a node, in an engine thread.
fn send_all(side: &Rc<Side>, node: NodeId, outbox: &Outbox) {
    let next = || outbox.waiting.borrow().front().cloned();
    while let Some(bytes) = next() {
        match ask_until(side, node, &bytes, &|| Ok(())) {
            Ok(_) => {
                outbox.waiting.borrow_mut().pop_front();
            }
            // It is there and does not answer yet.
            Err(_) if side.node.is_stopping() => outbox.waiting.borrow_mut().clear(),
            Err(_) => wait::sleep(PAUSE),
        }
    }
    outbox.sends.set(false);
}

/// Answers a question, of this node or of another. It runs in an engine thread.
pub(super) fn answer_here(side: &Rc<Side>, ask: &Ask) -> Answer {
    let node = &side.node;
    match ask {
        Ask::Running(at) => {
            node.handle.clock.0.update(*at);
            // A block that is on its way has numbers nobody would tell of.
            while node.is_reserving() {
                wait::sleep(PAUSE);
            }
        }
        // Above every one it gave, whatever its shard.
        Ask::Clock => return Answer::Clock(node.handle.clock.0.peek()),
        // It does not have those of the others yet.
        Ask::Strong if !node.knows_locks() => return Answer::Found(false),
        _ => {}
    }
    let answer = node.sessions().answer(ask, wall_ms());
    side.tell_over();
    match ask {
        Ask::Changing(database) => {
            let database = *database;
            super::on_every_shard(move |side| side.schema_changes(database));
        }
        Ask::Notified(database, _) => {
            let sessions = node.sessions();
            let listeners: Vec<i32> = sessions.listeners(*database).collect();
            listeners.iter().filter_map(|b| sessions.reach(*b)).for_each(super::Handle::wake);
        }
        Ask::Reload => {
            let side = side.clone();
            crate::engine_jobs::spawn(move || side.reload());
        }
        _ => {}
    }
    answer
}

impl NodePeers {
    fn check(&self) -> SqlResult<()> {
        self.conn.as_ref().map_or(Ok(()), |c| c.check())
    }

    fn outbox(&self, node: NodeId) -> Rc<Outbox> {
        self.side.outboxes.borrow_mut().entry(node).or_default().clone()
    }
}

impl Peers for NodePeers {
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>> {
        let check = || self.check();
        let mut answers = vec![answer_here(&self.side, ask)];
        let others = others(&self.side, &check)?;
        let bytes = ask.encode();
        for node in &others {
            // What was told before comes before: an old release would take away a new lock.
            let outbox = self.outbox(*node);
            while matches!(ask, Ask::Lock(_)) && outbox.sends.get() {
                check()?;
                wait::sleep(PAUSE);
            }
        }
        // All at once, and then again those that did not answer.
        let sent: Vec<_> = others
            .into_iter()
            .map(|node| {
                let (tx, rx) = channel();
                self.side.ranges.tell(0, NodeMsg::AskRel(node, bytes.clone(), tx));
                (node, rx)
            })
            .collect();
        for (node, rx) in sent {
            let came = self.side.ranges.answer(&rx, Instant::now() + DEADLINE, &check)?.flatten();
            match came.as_deref() {
                Some([first, ..]) if first.is_empty() => {}
                Some([first, ..]) if let Ok(answer) = Answer::decode(first) => answers.push(answer),
                _ => answers.extend(ask_until(&self.side, node, &bytes, &check)?),
            }
        }
        Ok(answers)
    }

    fn tell(&self, ask: &Ask) {
        answer_here(&self.side, ask);
        let nodes = loop {
            match others(&self.side, &|| Ok(())) {
                Ok(nodes) => break nodes,
                Err(_) if self.side.node.is_stopping() => return,
                Err(_) => wait::sleep(PAUSE),
            }
        };
        let bytes = ask.encode();
        for node in nodes {
            let outbox = self.outbox(node);
            outbox.waiting.borrow_mut().push_back(bytes.clone());
            if !outbox.sends.replace(true) {
                let side = self.side.clone();
                crate::engine_jobs::spawn(move || send_all(&side, node, &outbox));
            }
        }
    }

    fn changes(&self, database: Oid) -> u64 {
        self.side.node.sessions().changes(database)
    }

    fn notified(&self, database: Oid) -> u64 {
        self.side.node.sessions().notified(database)
    }

    fn woken(&self, since: u64) -> (u64, Vec<Oid>) {
        self.side.node.sessions().woken(since)
    }

    fn hear(&self, database: Oid, backend: i32, from: Option<u64>) {
        self.side.node.sessions().hear(database, backend, from);
    }

    fn start(&self, job: &Job) -> bool {
        self.side.start_worker(job)
    }

    fn note(&self, backend: i32, change: &mut dyn FnMut(&mut Activity)) {
        self.side.node.sessions().note(backend, change);
        self.side.tell_over();
    }
}

/// What waits for each node.
pub(super) type Outboxes = RefCell<BTreeMap<NodeId, Rc<Outbox>>>;
