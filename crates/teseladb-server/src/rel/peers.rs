//! The other nodes, as the sessions of the relational layer ask them (036 FR-009), and what this one answers.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;
use std::time::Instant;

use teseladb_io::engine::answer::channel;
use teseladb_io::engine::wait;
use teseladb_rel_catalog::lease::{MAX_SKEW, Notices};
use teseladb_rel_core::services::{Env, SchemaSeen};
use teseladb_rel_core::{Oid, SqlError, SqlResult, states};
use teseladb_rel_session::channel::Channel;
use teseladb_rel_session::logical::workers::Job;
use teseladb_rel_session::node::{Activity, Answer, Ask, Peers, shared};
use teseladb_types::NodeId;

use super::conn::Conn;
use super::crew;
use super::ranges::{Check, DEADLINE, PAUSE};
use super::side::Side;
use crate::logic::NodeMsg;

/// What is told to a node, in order, until it has it.
#[derive(Default)]
pub(super) struct Outbox {
    waiting: RefCell<VecDeque<Vec<u8>>>,
    /// Whether something sends them.
    sends: Cell<bool>,
}

/// The nodes for a session, or for the core itself.
#[derive(Clone)]
pub(super) struct NodePeers {
    side: Rc<Side>,
    conn: Option<Rc<Conn>>,
    /// The session without a connection that asks, once it is made.
    session: OnceCell<Weak<Channel>>,
}

/// What came of a question to a node.
pub(super) enum Asked {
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
pub(super) fn others(side: &Side, check: Check<'_>) -> SqlResult<Vec<NodeId>> {
    if side.node.handle.routes.is_alone() {
        return Ok(Vec::new());
    }
    named(side, check)
}

/// The same, as Group 0 names them now.
fn named(side: &Side, check: Check<'_>) -> SqlResult<Vec<NodeId>> {
    let (tx, rx) = channel();
    side.ranges.tell(0, NodeMsg::OtherNodes(tx));
    let nodes = side.ranges.answer(&rx, Instant::now() + DEADLINE, check)?;
    nodes.ok_or_else(|| SqlError::internal("the node does not know the others"))
}

/// Asks the others which changes of the schemas they were told of, for a node that missed some or may have. Those it did
/// not know are told to its cores.
pub(super) fn learn_changes(side: &Rc<Side>) -> SqlResult<()> {
    let lapse = side.node.lapses.load(Ordering::Acquire);
    let named = named(side, &|| Ok(()))?;
    let peers = NodePeers::of_core(side);
    let mut answers = peers.ask(&Ask::Told(side.node.handle.node.0))?;
    // The first one is of this node.
    answers.remove(0);
    if answers.iter().any(|a| matches!(a, Answer::Found(_))) {
        // One of them does not tell this node of anything yet.
        return Ok(());
    }
    // Those that are there answered.
    let (now, mut gone) = (super::now(), None);
    for node in named {
        let until = shared::there_until(&side.cluster(), &side.node.root, node.0)?;
        gone = gone.max(until.filter(|until| *until <= now));
    }
    let mut sessions = side.node.sessions();
    if side.node.lapses.load(Ordering::Acquire) != lapse {
        // Its time was over meanwhile: it may have missed what came after they answered.
        return Ok(());
    }
    let new = sessions.learn(answers, gone, now);
    drop(sessions);
    for (database, version) in new {
        tell_cores(&Ask::Changing(database, version));
    }
    Ok(())
}

/// Tells every core of this node something of the schema of a database.
fn tell_cores(ask: &Ask) {
    let ask = ask.clone();
    super::on_every_shard(move |side| side.told(ask.clone()));
}

/// Whether a node is there, or may be: one that says nothing is only when its time is not over.
pub(super) fn may_be_there(side: &Rc<Side>, node: NodeId) -> SqlResult<bool> {
    let until = shared::there_until(&side.cluster(), &side.node.root, node.0)?;
    Ok(until.is_some_and(|until| until + MAX_SKEW > super::now()))
}

pub(super) fn ask_one(side: &Side, node: NodeId, ask: &[u8], check: Check<'_>) -> SqlResult<Asked> {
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
pub(super) fn ask_until(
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
            // Of a node that is gone it is known at once: no wait before this one looked at the session.
            Asked::Unknown => {
                check()?;
                wait::sleep(PAUSE);
            }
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
        Ask::Hire(terms, count) => return Answer::Boxes(crew::engage(side, terms, *count)),
        Ask::Boxes { from, at, bytes } => {
            return Answer::Boxes(crew::land(node, *from, *at, bytes));
        }
        // Its next change has to find who asks.
        Ask::Told(from) if *from != node.handle.node.0 => {
            let finds = others(side, &|| Ok(())).is_ok_and(|all| all.contains(&NodeId(*from)));
            if !finds {
                return Answer::Found(false);
            }
        }
        _ => {}
    }
    let mut answer = node.sessions().answer(ask, node.handle.time_ms());
    if let Answer::Told(hears, _) = &mut answer {
        *hears &= node.is_there();
    }
    side.tell_over();
    match ask {
        Ask::Changing(..) | Ask::Changed(..) => tell_cores(ask),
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
    /// Those of a core.
    pub(super) fn of_core(side: &Rc<Side>) -> NodePeers {
        NodePeers { side: side.clone(), conn: None, session: OnceCell::new() }
    }

    /// Those of a connection.
    pub(super) fn of(conn: &Rc<Conn>) -> NodePeers {
        NodePeers { conn: Some(conn.clone()), ..NodePeers::of_core(&conn.side) }
    }

    /// From here on a session without a connection is looked at while it waits: its transaction says that it goes on.
    pub(super) fn watch(&self, session: &Rc<Channel>) {
        let _ = self.session.set(Rc::downgrade(session));
    }

    fn check(&self) -> SqlResult<()> {
        match (&self.conn, self.session.get().and_then(Weak::upgrade)) {
            (Some(conn), _) => conn.check(),
            (None, Some(session)) => session.check(),
            (None, None) => Ok(()),
        }?;
        self.side.ranges.stays()
    }

    fn outbox(&self, node: NodeId) -> Rc<Outbox> {
        self.side.outboxes.borrow_mut().entry(node).or_default().clone()
    }
}

impl NodePeers {
    /// Asks every node, and looks at who asks with `check` while one of them does not answer.
    pub(super) fn ask_while(&self, ask: &Ask, check: Check<'_>) -> SqlResult<Vec<Answer>> {
        let mut answers = vec![answer_here(&self.side, ask)];
        let others = others(&self.side, check)?;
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
            let came = self.side.ranges.answer(&rx, Instant::now() + DEADLINE, check)?.flatten();
            match came.as_deref() {
                Some([first, ..]) if first.is_empty() => {}
                Some([first, ..]) if let Ok(answer) = Answer::decode(first) => answers.push(answer),
                _ => answers.extend(ask_until(&self.side, node, &bytes, check)?),
            }
        }
        Ok(answers)
    }
}

impl Peers for NodePeers {
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>> {
        self.ask_while(ask, &|| self.check())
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

    fn changes(&self, database: Oid) -> Notices {
        // First whether it is there: when it is again, it says that it misses changes before.
        let there = self.side.node.is_there();
        let told = self.side.node.sessions().changes(database);
        Notices { since: told.since.filter(|_| there), ..told }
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

    fn round(&self) -> u64 {
        self.side.node.sessions().round()
    }

    fn schema_of(&self, backend: i32) -> Option<Rc<dyn SchemaSeen>> {
        self.side.node.sessions().schema_of(backend)
    }

    fn note(&self, backend: i32, change: &mut dyn FnMut(&mut Activity)) {
        self.side.node.sessions().note(backend, change);
        self.side.tell_over();
    }
}

/// What waits for each node.
pub(super) type Outboxes = RefCell<BTreeMap<NodeId, Rc<Outbox>>>;
