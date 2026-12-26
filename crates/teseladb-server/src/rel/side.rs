//! The relational layer on a shard: the services its sessions share, and what it does for them from time to time.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ops::Range;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use teseladb::engine::core::condition_variable::ConditionVariable;
use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::{Future, make_ready_future};
use teseladb::engine::core::reactor::internal_misc::run_in_background;
use teseladb::engine::core::sleep::sleep_steady;
use teseladb::engine::core::smp::Smp;
use teseladb_hlc::Hlc;
use teseladb_io::engine::wait;
use teseladb_range::host::RangeError;
use teseladb_rel_catalog::bootstrap::initial;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_session::logical::apply::{self, launcher::Launcher};
use teseladb_rel_session::logical::workers::{Applying, Job};
use teseladb_rel_session::node::leases::{self, Seat};
use teseladb_rel_session::node::shared::Kept;
use teseladb_rel_session::node::{Activity, Answer, Ask, Kind, Peers, Statements, shared};
use teseladb_rel_session::stat::statements_are_kept;
use teseladb_rel_session::wiring::{Core, Place};
use teseladb_rel_session::{background, channel};
use teseladb_rel_store::index::derived::Derived;
use teseladb_rel_store::maintenance::database_span;
use teseladb_rel_txn::client::Pulses;
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::prepared;
use teseladb_rel_txn::size::Sizes;
use teseladb_sqlwire::rel::cancel::CancelKey;
use teseladb_txn::record::HEARTBEAT_EVERY_MS;
use teseladb_types::NodeId;

use super::cluster::{NodeCluster, leader_of};
use super::conn::Conn;
use super::crew;
use super::outside::{self, CorePort};
use super::peers::{NodePeers, Outboxes};
use super::ranges::Ranges;
use super::requests::Cursors;
use super::zones::Watch;
use super::{Handle, RelNode, now, random};
use crate::catalog_ops::{CatalogAnswer, CatalogReq};
use crate::log::{Level, defer_failure};
use crate::logic::NodeMsg;
use crate::server_files::SERVER_FILES;
use crate::server_programs::SERVER_PROGRAMS;
use crate::spill::ShardSpillDisk;
use crate::temp_files::NodeDisk;

/// How long core 0 has to give the settings of Group 0.
const SETTINGS_WAIT: Duration = Duration::from_secs(5);
/// How often a shard does what it has to do from time to time.
const TICK: Duration = Duration::from_secs(1);
/// How often it looks at which transactions have to say that they go on.
const BEATS: Duration = Duration::from_millis(HEARTBEAT_EVERY_MS / 4);
/// The most that the leases of a node that stops wait for the sessions that end.
const ENDING: Duration = Duration::from_secs(2);
/// How often they look.
const LOOK: Duration = Duration::from_millis(5);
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
/// The version of the protocol of a session that speaks none.
pub(super) const PROTOCOL: u32 = 3 << 16;
/// What the numbers of the connections of the workers have.
const WORKERS: u64 = 1 << 63;
/// The bits of the number of a core in the cluster that tell it from the others of its node.
const CORE_BITS: u32 = 16;

thread_local! {
    static HERE: RefCell<Option<Rc<Side>>> = const { RefCell::new(None) };
    /// The layer that the node stops, until its last work is done.
    static LAST: RefCell<Option<Rc<Side>>> = const { RefCell::new(None) };
}

/// The layer of this shard, if it has one.
pub(super) fn here() -> Option<Rc<Side>> {
    HERE.with_borrow(Clone::clone)
}

/// Keeps the layer of this shard for what [`leave_schemas`] does once the port stopped.
pub(super) fn will_leave() {
    LAST.set(here());
}

/// Gives back the leases of the schemas of this shard, so that no change of a schema waits until they run out. What is still
/// in use then, or cannot be given back, lasts until it does.
pub(super) fn leave_schemas() -> Future<()> {
    let Some(side) = LAST.take() else { return make_ready_future(()) };
    make_coroutine(async move {
        let until = Instant::now() + ENDING;
        // The sessions of the HTTP port end by themselves.
        while (side.ticking.get() || !side.conns().is_empty()) && Instant::now() < until {
            sleep_steady(LOOK).await?;
        }
        if side.core.borrow().is_none() {
            return Ok(());
        }
        let leave =
            move || side.session().and_then(|(core, mut s)| core.leases().leave_all(&mut s));
        if let Err(e) = crate::engine_jobs::run(leave).await? {
            defer_failure(Level::Warn, "The leases of the schemas were not given back", &e);
        }
        Ok(())
    })
}

/// The numbers that the cores of a node can have among those of the cluster.
fn holders(node: NodeId) -> Range<u64> {
    node.0 << CORE_BITS..(node.0 + 1) << CORE_BITS
}

/// The layer of a shard.
pub(super) struct Side {
    pub(super) node: Arc<RelNode>,
    pub(super) shard: u32,
    pub(super) ranges: Ranges,
    pub(super) outboxes: Outboxes,
    /// What goes to the boxes of the other nodes.
    pub(super) roads: crew::Roads,
    /// The rows of the indexes of a search, which its sessions share.
    pub(super) derived: Rc<Derived>,
    /// The sizes of the tables that its sessions share for their plans.
    pub(super) sizes: Rc<Sizes>,
    core: RefCell<Option<Rc<Core>>>,
    conns: RefCell<BTreeMap<u64, Weak<Conn>>>,
    /// The messages that run now, and what tells that one ended.
    pub(super) running: Cell<usize>,
    pub(super) places: Pin<Rc<ConditionVariable>>,
    /// Those of the transactions of its sessions and of its own.
    pub(super) pulses: Pulses,
    stopped: Cell<bool>,
    /// Whether its work from time to time runs now.
    ticking: Cell<bool>,
    /// Whether the node is saying that it is there.
    appearing: Cell<bool>,
    /// Whether the leases that the node left the other times that it ran are out.
    cleaned: Cell<bool>,
    /// Whether the statistics are being worked out, and when they have to be again, in microseconds.
    analyzing: Cell<bool>,
    analyze_at: Cell<i64>,
    /// Who starts the workers of the subscriptions, while it does not.
    launcher: RefCell<Option<Launcher>>,
    /// What keeps the zones of the tables on their keys.
    pub(super) zones: Watch,
    /// The number of the next connection.
    next: Cell<u64>,
    /// The statements of the HTTP port that have rows left.
    pub(super) cursors: Cursors,
}

impl Side {
    /// Makes the layer of this shard, which starts to do its work.
    pub(super) fn start(node: Arc<RelNode>) -> Rc<Side> {
        let side = Rc::new(Side {
            shard: wait::this_shard().unwrap_or_default(),
            derived: Rc::default(),
            sizes: Rc::default(),
            ranges: Ranges::new(node.handle.clone()),
            node,
            outboxes: Outboxes::default(),
            roads: crew::Roads::default(),
            core: RefCell::default(),
            conns: RefCell::default(),
            running: Cell::new(0),
            places: Rc::pin(ConditionVariable::new()),
            stopped: Cell::new(false),
            ticking: Cell::new(false),
            appearing: Cell::new(false),
            cleaned: Cell::new(false),
            analyzing: Cell::new(false),
            analyze_at: Cell::new(now() + background::NAP * 1_000_000),
            launcher: RefCell::new(Some(Launcher::default())),
            zones: Watch::default(),
            next: Cell::new(1),
            pulses: Pulses::default(),
            cursors: Cursors::default(),
        });
        HERE.set(Some(side.clone()));
        let own = side.clone();
        run_in_background(make_coroutine(async move {
            while !own.stopped.get() {
                own.beat();
                sleep_steady(BEATS).await?;
            }
            Ok(())
        }));
        let own = side.clone();
        run_in_background(make_coroutine(async move {
            let mut ticks = 0u32;
            while !own.stopped.get() {
                // It can wait for other nodes, and the transactions of the sessions have to go on meanwhile.
                if !own.ticking.replace(true) {
                    ticks = ticks.wrapping_add(1);
                    let side = own.clone();
                    run_in_background(make_coroutine(async move {
                        let work = side.clone();
                        if let Err(e) = crate::engine_jobs::run(move || work.tick(ticks)).await {
                            let what = "The work of the relational layer failed";
                            defer_failure(Level::Error, what, &e);
                        }
                        side.ticking.set(false);
                        Ok(())
                    }));
                }
                own.stay();
                let side = own.clone();
                if let Err(e) = crate::engine_jobs::run(move || side.keep_alive()).await {
                    defer_failure(Level::Error, "The sessions did not say that they go on", &e);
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
        self.ranges.leave();
        self.end_all();
    }

    /// Ends every session of the shard, which tells its client.
    fn end_all(&self) {
        self.conns().iter().for_each(|c| c.end_soon());
        self.cursors.end(true);
    }

    /// The cluster for the shard itself.
    pub(super) fn cluster(self: &Rc<Self>) -> Rc<dyn Cluster> {
        Rc::new(NodeCluster::of_core(self))
    }

    fn peers(self: &Rc<Self>) -> Rc<NodePeers> {
        Rc::new(NodePeers::of_core(self))
    }

    /// Tells the other nodes of those that ended and that their sessions wait for.
    pub(super) fn tell_over(self: &Rc<Self>) {
        let over = self.node.sessions().take_over();
        if !over.is_empty() {
            let side = self.clone();
            crate::engine_jobs::spawn(move || side.peers().tell(&Ask::Over(over)));
        }
    }

    /// The services of the sessions of the shard, made the first time.
    pub(super) fn core(self: &Rc<Self>) -> SqlResult<Rc<Core>> {
        if let Some(core) = &*self.core.borrow() {
            return Ok(core.clone());
        }
        let place = Place {
            cluster: self.cluster(),
            peers: self.peers(),
            seat: Seat {
                holder: holders(self.node.handle.node).start | u64::from(self.shard),
                run: self.node.run,
            },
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
    pub(super) fn session(self: &Rc<Self>) -> SqlResult<(Rc<Core>, Session)> {
        let core = self.core()?;
        let session = self.session_for(&core, false)?;
        Ok((core, session))
    }

    /// One for work that can be long, which ends when the node stops.
    fn session_of_long_work(self: &Rc<Self>) -> SqlResult<Session> {
        self.session_for(&*self.core()?, true)
    }

    fn session_for(self: &Rc<Self>, core: &Core, is_long: bool) -> SqlResult<Session> {
        let (port, peers) = (Rc::new(CorePort { side: self.clone(), is_long }), self.peers());
        let (mut session, _) = core.session_among(self.cluster(), peers.clone(), port);
        peers.watch(&channel::of(&mut session)?);
        Ok(session)
    }

    /// Puts a connection among those of the node and gives its key.
    pub(super) fn enter(&self, conn: &Rc<Conn>, protocol: u32) -> CancelKey {
        self.conns.borrow_mut().insert(conn.id, Rc::downgrade(conn));
        let handle = Handle::new(self.shard, conn.id);
        let key = self.node.sessions().enter(protocol, random(), handle);
        conn.set_backend(key.backend.0);
        key
    }

    /// Starts a worker of a subscription in one of the shards, and says at once that it is there.
    pub(super) fn start_worker(&self, job: &Job) -> bool {
        if self.node.is_stopping() || !self.node.ready.load(Ordering::Acquire) {
            return false;
        }
        let nth = self.node.workers.fetch_add(1, Ordering::Relaxed);
        let shard = (nth % u64::from(Smp::count())) as u32;
        let note = |a: &mut Activity| {
            (a.kind, a.database, a.user) = (Kind::Applier, job.database, job.owner);
            let (subscription, work) = (job.subscription, job.work);
            a.applying = Some(Applying { subscription, work, ..Applying::default() });
        };
        let job = job.clone();
        self.start_session(shard, note, move |s, _| apply::run(s, &job), || ());
        true
    }

    /// Starts a session without a client in a shard, which says at once that it is there, and gives its number. `ended` runs
    /// when it is gone, whether it did its work or not.
    pub(super) fn start_session(
        &self,
        shard: u32,
        note: impl FnOnce(&mut Activity),
        work: impl FnOnce(&mut Session, &Rc<Conn>) + Send + 'static,
        ended: impl FnOnce() + Send + 'static,
    ) -> i32 {
        let nth = self.node.sessions_started.fetch_add(1, Ordering::Relaxed);
        // No connection of a client has a number so high.
        let number = WORKERS | nth;
        let handle = Handle::new(shard, number);
        let mut sessions = self.node.sessions();
        let backend = sessions.enter(PROTOCOL, random(), handle).backend.0;
        sessions.note(backend, note);
        drop(sessions);
        let run = move || {
            let Some(side) = here() else { return ended() };
            let conn = Conn::worker(&side, number, backend);
            side.conns.borrow_mut().insert(conn.id, Rc::downgrade(&conn));
            run_in_background(make_coroutine(async move {
                if let Err(e) = conn.work(work).await {
                    defer_failure(Level::Error, "A session without a client failed", &e);
                }
                ended();
                Ok(())
            }));
        };
        wait::post(shard, Box::new(run));
        backend
    }

    /// Starts the workers of the subscriptions, in the first of the nodes that are there, when there is something to look
    /// at and nothing does it.
    fn launch_if_due(self: &Rc<Self>) {
        let Ok(mut launcher) = self.launcher.try_borrow_mut() else { return };
        let Some(due) = launcher.take() else { return };
        drop(launcher);
        let side = self.clone();
        crate::engine_jobs::spawn(move || {
            let mut launcher = due;
            if let Err(e) = side.launch(&mut launcher)
                && !side.node.is_stopping()
            {
                outside::log(&e);
            }
            side.launcher.replace(Some(launcher));
        });
    }

    fn launch(self: &Rc<Self>, launcher: &mut Launcher) -> SqlResult<()> {
        let mut session = self.session_of_long_work()?;
        // First what the node knows by itself: with nothing to look at, it asks no range.
        if !launcher.is_due(&mut session)? {
            return Ok(());
        }
        let (node, root) = (self.node.handle.node.0, &self.node.root);
        if shared::first_there(&self.cluster(), root, now())? != Some(node) {
            return launcher.yields(&mut session);
        }
        launcher.look(&mut session)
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

    /// The node was told something of the schema of a database.
    pub(super) fn told(self: Rc<Self>, ask: Ask) {
        // Without services it has no lease.
        if self.core.borrow().is_none() {
            return;
        }
        crate::engine_jobs::spawn(move || {
            let told = self.session().and_then(|(core, mut s)| core.leases().told(&mut s, &ask));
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

    /// Says that the transactions of its sessions go on, whatever each one does or waits for. Those whose records are in a
    /// range go together, and nobody waits for the other ranges: one that takes long would leave them silent.
    fn beat(self: &Rc<Self>) {
        let mut by_range = BTreeMap::<_, Vec<_>>::new();
        let handle = &self.node.handle;
        let now = handle.clock.0.peek().max(Hlc { physical: handle.time_ms(), logical: 0 });
        for (pulse, ask) in self.pulses.due(now) {
            let range = handle.routes.lookup(&ask.at).map(|r| r.group);
            by_range.entry(range).or_default().push((pulse, ask));
        }
        for some in by_range.into_values() {
            let side = self.clone();
            crate::engine_jobs::spawn(move || {
                let (pulses, asks): (Vec<_>, Vec<_>) = some.into_iter().unzip();
                let answers = side.ranges.beat(asks.into_iter().map(|a| (a.at, a.op)).collect());
                let none = std::iter::repeat_n(Err(RangeError::Timeout), pulses.len());
                for (pulse, answer) in pulses.iter().zip(answers.into_iter().chain(none)) {
                    pulse.heard(now, &answer);
                }
            });
        }
    }

    /// The transactions of the sessions that wait for their clients say that they go on, and the cursors that nobody reads end.
    /// A drained node ends them all: their clients would stay with a node that is about to go.
    fn keep_alive(&self) {
        if self.node.presence.closed() {
            self.end_all();
            return;
        }
        self.conns().iter().for_each(|c| c.beat());
        self.cursors.end(false);
    }

    fn tick(self: &Rc<Self>, ticks: u32) {
        self.ranges.here.rest();
        if self.node.presence.closed() {
            // It does not come back: it says no more that it is there, so that another does the work of the first.
            return;
        }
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
        let ready = self.node.ready.load(Ordering::Acquire);
        if !ready {
            let begins = self.may_begin();
            self.node.begins.store(begins, Ordering::Release);
            if !begins {
                return Ok(());
            }
        }
        if !self.node.is_there() {
            self.appear()?;
        }
        if !self.node.is_there() {
            // Someone else is at it.
            return Ok(());
        }
        if !self.cleaned.get() && self.ranges.outlived() {
            let mine = holders(self.node.handle.node);
            leases::clean(&self.cluster(), &self.node.root, self.node.run, &|h| mine.contains(&h))?;
            self.cleaned.set(true);
        }
        if !ready && !self.make_ready()? {
            return Ok(());
        }
        if !self.node.knows_locks() {
            self.learn_locks()?;
        }
        if !self.node.sessions().hears() {
            super::peers::learn_changes(self)?;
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
        crew::look_after(self);
        self.analyze_if_due();
        self.launch_if_due();
        self.zones.look_if_due(self);
        Ok(())
    }

    /// Whether the databases may be made or read: the range of the rows is there, and the cluster does not wait for a
    /// backup (039 FR-006). The range is asked for first: whoever knows of it knows whether the cluster waits.
    fn may_begin(&self) -> bool {
        let first = teseladb_meta::bootstrap::SQL_START;
        let holds = |e: &teseladb_router::table::RouteEntry| {
            e.start.as_slice() <= &first[..] && (e.end.is_empty() || &first[..] < e.end.as_slice())
        };
        if !self.node.handle.routes.entries().iter().any(holds) {
            return false;
        }
        let (tx, rx) = teseladb_io::engine::answer::channel();
        self.ranges.tell(0, NodeMsg::Catalog(CatalogReq::Settings, tx));
        let Ok(CatalogAnswer::Settings(settings)) = rx.recv_timeout(SETTINGS_WAIT) else {
            return false;
        };
        let waits = teseladb_meta::bootstrap::waits_for_restore(&settings);
        self.node.waits.store(waits, Ordering::Release);
        !waits
    }

    /// Works out the statistics of the tables that changed, when `autovacuum_naptime` is over and nothing does it.
    fn analyze_if_due(self: &Rc<Self>) {
        if self.analyzing.get() || now() < self.analyze_at.get() {
            return;
        }
        self.analyzing.set(true);
        let side = self.clone();
        crate::engine_jobs::spawn(move || {
            let is_mine = |database| side.leads_catalogs_of(database);
            let done = background::analyze(&mut || side.session_of_long_work(), &is_mine);
            let (errors, nap) = done.unwrap_or_else(|e| (vec![e], background::NAP));
            if !side.node.is_stopping() {
                errors.iter().for_each(outside::log);
            }
            side.analyze_at.set(now() + nap * 1_000_000);
            side.analyzing.set(false);
        });
    }

    /// Whether this node leads the range where the catalogs of a database begin, so that of all the nodes one looks after
    /// it. While they do not agree on the leader two of them may, or none until the next time.
    fn leads_catalogs_of(&self, database: Oid) -> bool {
        let start = database_span(database.0).start;
        let range = self.node.handle.routes.lookup(&start);
        range.as_ref().and_then(leader_of) == Some(self.node.handle.node.0)
    }

    /// Says that the node is still there, on its own: making the databases or waiting for another node takes longer than it
    /// lasts, and once it is over the node may have missed something and has to learn it all again.
    fn stay(self: &Rc<Self>) {
        if self.shard != 0 || !self.node.is_there() || self.node.presence.closed() {
            return;
        }
        let side = self.clone();
        crate::engine_jobs::spawn(move || {
            if let Err(e) = side.appear() {
                defer_failure(Level::Warn, "The node could not say that it is there", &e);
            }
        });
    }

    /// Says that the node is there, unless it is being said.
    fn appear(self: &Rc<Self>) -> SqlResult<()> {
        if self.appearing.replace(true) {
            return Ok(());
        }
        let said = self.say_there();
        self.appearing.set(false);
        said
    }

    fn say_there(self: &Rc<Self>) -> SqlResult<()> {
        let (now, until) = (now(), self.node.there_until.load(Ordering::Acquire));
        if until > now + PRESENCE / 2 {
            return Ok(());
        }
        let next = now + PRESENCE;
        shared::appear(&self.cluster(), &self.node.root, self.node.handle.node.0, Some(next))?;
        // Looked at once the others see it: it can take long to write.
        if until <= super::now() {
            // Others may have locked, or changed a schema, without it meanwhile.
            self.node.lapses.fetch_add(1, Ordering::AcqRel);
            self.node.sessions().misses();
        }
        self.node.there_until.store(next, Ordering::Release);
        Ok(())
    }

    /// Makes the cluster if nobody did, and reads its settings. `false` while another node has to make it.
    fn make_ready(self: &Rc<Self>) -> SqlResult<bool> {
        let made = {
            let (core, mut s) = self.session()?;
            core.is_made(&mut s)?
        };
        let leaves = !made && self.node.access.leaves_the_first_rows(self.node.handle.node);
        self.node.leaves.store(leaves, Ordering::Release);
        if leaves {
            return Ok(false);
        }
        let mut initial = initial()?;
        if !made {
            self.node.access.set_first_password(&mut initial)?;
        }
        // The C library reads UTC in a system that names no zone.
        let own = crate::local_zone::local_zone().map_or("UTC", |zone| zone.name());
        let zone = shared::zone(&self.cluster(), &self.node.root, own)?;
        let _ = self.node.zone.set(zone);
        let port = Rc::new(CorePort { side: self.clone(), is_long: false });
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
        let kept = shared::kept(&cluster, &self.node.root, node, Kept::Statements)?;
        let statements = match Statements::decode(&kept) {
            Ok(statements) => statements,
            Err(e) => {
                if !kept.is_empty() {
                    defer_failure(Level::Warn, "The node forgets the statements it ran", &e);
                }
                Statements::new(now())
            }
        };
        self.node.sessions().statements = statements;
        self.node.ready.store(true, Ordering::Release);
        Ok(true)
    }

    /// Keeps what the node counted, for when it starts again.
    pub(super) fn keep_counted(self: &Rc<Self>) -> SqlResult<()> {
        if !self.node.ready.load(Ordering::Acquire) {
            // What was kept before was not read yet.
            return Ok(());
        }
        let counted = self.node.sessions().stats.encode();
        let node = self.node.handle.node.0;
        shared::keep(&self.cluster(), &self.node.root, node, Kept::Counters, &counted)?;
        let ran = match statements_are_kept(&self.node.reloaded.get()) {
            true => self.node.sessions().statements.encode(),
            false => Vec::new(),
        };
        shared::keep(&self.cluster(), &self.node.root, node, Kept::Statements, &ran)
    }

    /// Takes the locks that every node has from one that has them, or from the prepared transactions when none does.
    fn learn_locks(self: &Rc<Self>) -> SqlResult<()> {
        let lapse = self.node.lapses.load(Ordering::Acquire);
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
            sessions.locks.apply(lock, self.node.handle.time_ms());
        }
        drop(sessions);
        self.node.knows.store(lapse, Ordering::Release);
        Ok(())
    }

    /// Forgets when the transactions ended that ended before any that goes on began.
    fn forget_ends(self: &Rc<Self>) -> SqlResult<()> {
        let mut oldest = self.node.handle.time_ms().saturating_sub(RECENT_MS);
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
