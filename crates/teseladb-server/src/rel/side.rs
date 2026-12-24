//! The relational layer on a shard: the services its sessions share, and what it does for them from time to time.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use teseladb::engine::core::condition_variable::ConditionVariable;
use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb::engine::core::sleep::sleep_steady;
use teseladb_hlc::Hlc;
use teseladb_io::engine::wait;
use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_session::background;
use teseladb_rel_session::node::shared::Kept;
use teseladb_rel_session::node::{Answer, Ask, Peers, shared};
use teseladb_rel_session::wiring::{Core, Place};
use teseladb_rel_store::index::derived::Derived;
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::prepared;
use teseladb_sqlwire::rel::cancel::CancelKey;
use teseladb_types::NodeId;

use super::cluster::NodeCluster;
use super::conn::Conn;
use super::outside::CorePort;
use super::peers::{NodePeers, Outboxes};
use super::ranges::Ranges;
use super::{Handle, RelNode, now, random};
use crate::log::{Level, defer_failure};
use crate::logic::NodeMsg;
use crate::spill::ShardSpillDisk;
use crate::sql::server_files::SERVER_FILES;
use crate::sql::server_programs::SERVER_PROGRAMS;
use crate::sql::temp_files::NodeDisk;

/// How often a shard does what it has to do from time to time.
const TICK: Duration = Duration::from_secs(1);
/// How long a node is there for the others since it last said so, in microseconds.
const PRESENCE: i64 = 10_000_000;
/// Every how many ticks the ends of the transactions nobody reads below are forgotten.
const FORGET: u32 = 10;
/// Every how many ticks the node keeps what it counted, for when it starts again.
const KEEP: u32 = 60;
/// How far below now a mark is always asked for, in milliseconds.
const RECENT_MS: u64 = 10_000;
/// The messages of the sessions that run at once in a shard. Those of a transaction in course do not wait for a place.
pub(super) const RUNNING: usize = 128;

thread_local! {
    static HERE: RefCell<Option<Rc<Side>>> = const { RefCell::new(None) };
}

/// The layer of this shard, if it has one.
pub(super) fn here() -> Option<Rc<Side>> {
    HERE.with_borrow(Clone::clone)
}

/// The layer of a shard.
pub(super) struct Side {
    pub(super) node: Arc<RelNode>,
    pub(super) shard: u32,
    pub(super) ranges: Ranges,
    pub(super) outboxes: Outboxes,
    /// The rows of the indexes of a search, which its sessions share.
    pub(super) derived: Rc<Derived>,
    core: RefCell<Option<Rc<Core>>>,
    conns: RefCell<BTreeMap<u64, Weak<Conn>>>,
    /// The messages that run now, and what tells that one ended.
    pub(super) running: Cell<usize>,
    pub(super) places: Pin<Rc<ConditionVariable>>,
    stopped: Cell<bool>,
    /// Whether the statistics are being worked out, and when they have to be again, in microseconds.
    analyzing: Cell<bool>,
    analyze_at: Cell<i64>,
    /// The number of the next connection.
    next: Cell<u64>,
}

impl Side {
    /// Makes the layer of this shard, which starts to do its work.
    pub(super) fn start(node: Arc<RelNode>) -> Rc<Side> {
        let side = Rc::new(Side {
            shard: wait::this_shard().unwrap_or_default(),
            derived: Rc::default(),
            ranges: Ranges::new(node.handle.clone()),
            node,
            outboxes: Outboxes::default(),
            core: RefCell::default(),
            conns: RefCell::default(),
            running: Cell::new(0),
            places: Rc::pin(ConditionVariable::new()),
            stopped: Cell::new(false),
            analyzing: Cell::new(false),
            analyze_at: Cell::new(now() + background::NAP * 1_000_000),
            next: Cell::new(1),
        });
        HERE.set(Some(side.clone()));
        let own = side.clone();
        run_in_background(make_coroutine(async move {
            let mut ticks = 0u32;
            while !own.stopped.get() {
                let side = own.clone();
                ticks = ticks.wrapping_add(1);
                if let Err(e) = crate::engine_jobs::run(move || side.tick(ticks)).await {
                    defer_failure(Level::Error, "The work of the relational layer failed", &e);
                }
                sleep_steady(TICK).await?;
            }
            HERE.set(None);
            Ok(())
        }));
        side
    }

    /// The node stops: nothing more is done from time to time.
    pub(super) fn stop(&self) {
        self.node.stopping.store(true, Ordering::Release);
        self.stopped.set(true);
        self.conns().iter().for_each(|c| c.end_soon());
    }

    /// The cluster for the shard itself.
    pub(super) fn cluster(self: &Rc<Self>) -> Rc<dyn Cluster> {
        Rc::new(NodeCluster::of_core(self))
    }

    fn peers(self: &Rc<Self>) -> Rc<NodePeers> {
        Rc::new(NodePeers { side: self.clone(), conn: None })
    }

    /// The services of the sessions of the shard, made the first time.
    pub(super) fn core(self: &Rc<Self>) -> SqlResult<Rc<Core>> {
        if let Some(core) = &*self.core.borrow() {
            return Ok(core.clone());
        }
        let place = Place {
            cluster: self.cluster(),
            peers: self.peers(),
            holder: (self.node.handle.node.0 << 16) | u64::from(self.shard),
            root: self.node.root.clone(),
            files: SERVER_FILES,
            programs: SERVER_PROGRAMS,
        };
        let core = Core::new(place, &initial()?)?;
        // A node without a folder of its own keeps everything in memory.
        let temp = self.node.temp.clone();
        let core = Rc::new(match temp {
            Some(temp) => {
                let disks = ShardSpillDisk::new(temp.root().to_path_buf());
                core.with_disk(Rc::new(NodeDisk::new(disks, temp)))
            }
            None => core,
        });
        *self.core.borrow_mut() = Some(core.clone());
        Ok(core)
    }

    /// A session of the shard itself, for no client.
    fn session(self: &Rc<Self>) -> SqlResult<(Rc<Core>, Session)> {
        let core = self.core()?;
        let port = Rc::new(CorePort { side: self.clone() });
        let (session, _) = core.session(self.cluster(), port);
        Ok((core, session))
    }

    /// Puts a connection among those of the node and gives its key.
    pub(super) fn enter(&self, conn: &Rc<Conn>, protocol: u32) -> CancelKey {
        self.conns.borrow_mut().insert(conn.id, Rc::downgrade(conn));
        let handle = Handle { shard: self.shard, conn: conn.id };
        let key = self.node.sessions().enter(protocol, random(), handle);
        conn.set_backend(key.backend.0);
        key
    }

    /// A connection goes, with what it left in every node.
    pub(super) fn leave(self: &Rc<Self>, conn: &Conn, number: u64) {
        self.conns.borrow_mut().remove(&conn.id);
        self.node.sessions().leave(conn.backend());
        let all = teseladb_rel_txn::locks::node::NodeAsk::LeaveAll { session: number };
        self.peers().tell(&Ask::Lock(all));
    }

    /// A connection of the shard.
    pub(super) fn conn(&self, id: u64) -> Option<Rc<Conn>> {
        self.conns.borrow().get(&id).and_then(Weak::upgrade)
    }

    /// The number of a new connection.
    pub(super) fn next_conn(&self) -> u64 {
        self.next.replace(self.next.get() + 1)
    }

    fn conns(&self) -> Vec<Rc<Conn>> {
        self.conns.borrow().values().filter_map(Weak::upgrade).collect()
    }

    /// Answers a question of another node.
    pub(super) fn answer(&self, from: NodeId, request: u64, answer: Vec<u8>) {
        self.ranges.tell(0, NodeMsg::HttpAnswer(from, request, answer));
    }

    /// The schema of a database is about to change.
    pub(super) fn schema_changes(self: Rc<Self>, database: Oid) {
        // Without services it has no lease.
        if self.core.borrow().is_none() {
            return;
        }
        crate::engine_jobs::spawn(move || {
            let told =
                self.session().and_then(|(core, mut s)| core.leases().told(&mut s, database));
            if let Err(e) = told {
                defer_failure(Level::Warn, "The leases of a schema were not given back", &e);
            }
        });
    }

    /// Reads the settings of the cluster and the rules of access again. What cannot be read stays as it was.
    pub(super) fn reload(self: &Rc<Self>) {
        match self.node.access.rules() {
            Ok(rules) => self.node.rules.publish(Arc::new(rules)),
            Err(e) => defer_failure(Level::Warn, "The rules of access stay as they were", &e),
        }
        match shared::settings(&self.cluster(), &self.node.root) {
            Ok(settings) => {
                self.node.reloaded.publish(Arc::new(settings));
                self.node.loaded_at.store(now(), Ordering::Release);
            }
            Err(e) => defer_failure(Level::Warn, "The settings stay as they were", &e),
        }
    }

    fn tick(self: &Rc<Self>, ticks: u32) {
        self.conns().iter().for_each(|c| c.beat());
        if self.shard == 0
            && let Err(e) = self.tick_node(ticks)
        {
            defer_failure(Level::Warn, "The relational layer waits for the cluster", &e);
        }
        if self.core.borrow().is_none() {
            return;
        }
        let renewed = self.session().and_then(|(core, mut s)| core.leases().renew(&mut s));
        if let Err(e) = renewed {
            defer_failure(Level::Warn, "The leases of the schemas were not renewed", &e);
        }
    }

    /// What one shard does for the whole node.
    fn tick_node(self: &Rc<Self>, ticks: u32) -> SqlResult<()> {
        self.appear()?;
        if !self.node.ready.load(Ordering::Acquire) {
            self.make_ready()?;
        }
        if !self.node.knows_locks() {
            self.learn_locks()?;
        }
        if self.node.sessions().xids.wants_block() {
            self.reserve_numbers()?;
        }
        if ticks.is_multiple_of(FORGET) {
            self.forget_ends()?;
        }
        if ticks.is_multiple_of(KEEP) {
            self.keep_counted()?;
        }
        self.analyze_if_due();
        Ok(())
    }

    /// Works out the statistics of the tables that changed, when `autovacuum_naptime` is over and nothing does it.
    fn analyze_if_due(self: &Rc<Self>) {
        if self.analyzing.get() || now() < self.analyze_at.get() {
            return;
        }
        self.analyzing.set(true);
        let side = self.clone();
        crate::engine_jobs::spawn(move || {
            let done = background::analyze(&mut || side.session().map(|(_, s)| s));
            let (errors, nap) = done.unwrap_or_else(|e| (vec![e], background::NAP));
            errors.iter().for_each(super::outside::log);
            side.analyze_at.set(now() + nap * 1_000_000);
            side.analyzing.set(false);
        });
    }

    /// Says that the node is there.
    fn appear(self: &Rc<Self>) -> SqlResult<()> {
        let (now, until) = (now(), self.node.there_until.load(Ordering::Acquire));
        if until > now + PRESENCE / 2 {
            return Ok(());
        }
        if until <= now {
            // Others may have locked without it meanwhile.
            self.node.knows.store(false, Ordering::Release);
        }
        let until = now + PRESENCE;
        shared::appear(&self.cluster(), &self.node.root, self.node.handle.node.0, Some(until))?;
        self.node.there_until.store(until, Ordering::Release);
        Ok(())
    }

    /// Makes the cluster if nobody did, and reads its settings.
    fn make_ready(self: &Rc<Self>) -> SqlResult<()> {
        let mut initial = initial()?;
        self.node.access.set_first_password(&mut initial)?;
        let port = Rc::new(CorePort { side: self.clone() });
        self.core()?.found(&initial, self.cluster(), port)?;
        let settings = shared::settings(&self.cluster(), &self.node.root)?;
        self.node.reloaded.publish(Arc::new(settings.clone()));
        let _ = self.node.started.set(settings);
        let (cluster, node) = (self.cluster(), self.node.handle.node.0);
        let kept = shared::kept(&cluster, &self.node.root, node, Kept::Counters)?;
        let mut sessions = self.node.sessions();
        if !kept.is_empty() && !sessions.stats.restore(&kept) {
            defer_failure(Level::Warn, "The node counts from 0", &"what it kept cannot be read");
        }
        sessions.stats.start(now());
        drop(sessions);
        self.node.ready.store(true, Ordering::Release);
        Ok(())
    }

    /// Keeps what the node counted, for when it starts again.
    pub(super) fn keep_counted(self: &Rc<Self>) -> SqlResult<()> {
        if !self.node.ready.load(Ordering::Acquire) {
            // What was kept before was not read yet.
            return Ok(());
        }
        let counted = self.node.sessions().stats.encode();
        let node = self.node.handle.node.0;
        shared::keep(&self.cluster(), &self.node.root, node, Kept::Counters, &counted)
    }

    /// Takes the locks that every node has from one that has them, or from the prepared transactions when none does.
    fn learn_locks(self: &Rc<Self>) -> SqlResult<()> {
        let answers = self.peers().ask(&Ask::Strong)?;
        let found = answers.into_iter().find_map(|a| match a {
            Answer::Strong(locks) => Some(locks),
            _ => None,
        });
        let locks = match found {
            Some(locks) => locks,
            None => prepared::locks(&self.cluster())?,
        };
        let mut sessions = self.node.sessions();
        for lock in locks {
            sessions.locks.apply(lock, crate::clock::wall_ms());
        }
        drop(sessions);
        self.node.knows.store(true, Ordering::Release);
        Ok(())
    }

    /// Forgets when the transactions ended that ended before any that goes on began.
    fn forget_ends(self: &Rc<Self>) -> SqlResult<()> {
        let mut oldest = crate::clock::wall_ms().saturating_sub(RECENT_MS);
        for answer in self.peers().ask(&Ask::Activity(None))? {
            let Answer::Activity(sessions) = answer else { continue };
            for began in sessions.iter().map(|a| a.transaction).filter(|at| *at != 0) {
                let unix = began / 1_000 + super::EPOCH * 1_000;
                oldest = oldest.min(u64::try_from(unix).unwrap_or(0));
            }
        }
        self.node.sessions().xids.forget(Hlc { physical: oldest, logical: 0 });
        Ok(())
    }
}
