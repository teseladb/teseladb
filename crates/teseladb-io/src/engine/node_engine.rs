//! The engine of a node (023 FR-008): one shard per core, core `k` on shard `k`. A node starts it,
//! opens each core on its shard ([`NodeEngine::start_core`]), listens for its peers on the
//! engine's network ([`NodeEngine::listen_peers`]) and stops it once its cores stopped.
//!
//! The engine runs on a thread of its own, which becomes shard 0; the node's other threads reach
//! the shards through `alien` while the engine runs (D4: one engine per process).

use std::cell::RefCell;
use std::io;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::atomic::{AtomicPtr, AtomicU16, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use teseladb::engine::core::alien;
use teseladb::engine::core::app_template::{AppTemplate, Config};
use teseladb::engine::core::coroutine::make_coroutine;
use teseladb::engine::core::future::ExceptionPtr;
use teseladb::engine::core::memory;
use teseladb::engine::core::scheduling::default_scheduling_group;
use teseladb::engine::core::thread::async_ as in_thread;
use teseladb::engine::core::with_scheduling_group::with_scheduling_group;

use super::core_loop::{CoreLogic, CoreSender};
use super::disk::IoGroups;
use super::disk_port::{CoreDisk, DiskWaker};
use super::driver::Driver;
use super::options::{AioShare, EngineConfig, START_LIMIT};
use super::peers::{self, AcceptCtx, Net};
use super::post::{self, CoreIo, Gate, Inbox, ShardPost, Wake};
use super::stats::EngineProbe;
use crate::device_log::LogPort;
use crate::handshake::AcceptorOptions;
use crate::peer::Hello;
use crate::secure::PeerTls;

/// What a core's task needs besides its logic and disk.
#[derive(Clone, Debug)]
pub struct CoreConfig {
    /// The core's `Hello` (with its core).
    pub hello: Hello,
    /// Tick period (10 ms in production).
    pub tick: Duration,
    /// Seed of the backoff jitter.
    pub seed: u64,
    /// TLS for the connections the core dials (013 FR-006); `None` in clear.
    pub tls: Option<PeerTls>,
    /// Where the monotonic time of the node's cores starts (005 FR-028).
    pub origin: Instant,
}

thread_local! {
    /// Shard 0's wait for the stop of the engine.
    static EXIT: RefCell<Option<Rc<Wake>>> = const { RefCell::new(None) };
}

/// How long a start waits for the node engine running in the process to stop.
const TURN_WAIT: Duration = Duration::from_secs(600);

/// How long an engine that stops waits for the exchanges of its leases ([`EngineLease`]).
const LEASE_WAIT: Duration = Duration::from_secs(60);

/// The memory of the client engine, in bytes: a client needs little.
const CLIENT_MEMORY: u64 = 256 << 20;

/// The engine of the process (D4: one at a time) as the threads that are not shards see it.
struct Process {
    /// Whether an engine holds the turn, from its start until its thread ended.
    running: bool,
    /// The gate of the engine that runs and is ready, until its stop begins.
    gate: Option<Arc<Gate>>,
    /// The client engine, when the engine that runs is one ([`lease_engine`]).
    client: Option<NodeEngine>,
    /// The leases of the engine that runs not yet dropped.
    busy: usize,
}

static PROCESS: Mutex<Process> =
    Mutex::new(Process { running: false, gate: None, client: None, busy: 0 });
/// Signalled when the turn, the gate, the client engine or its leases change.
static CHANGED: Condvar = Condvar::new();

/// The `alien` instance known to have its queues: the process's default one once a shard of its
/// engine ran ([`mark_queues_ready`]), null when none is known. An instance is the default from the
/// moment its application is made, before its reactors give it queues, and `alien::run_on` aborts
/// the process on an instance without them; a thread that is not a shard posts only while the
/// default instance is this one ([`queues_ready`]). A node's engine marks it in its first task and
/// clears it when its application returns, before its instance goes; any other engine (the tests'
/// runner) is marked by its shards as they make answer channels and park, since a shard that runs
/// means its reactors gave the instance its queues. Kept by instance and not as a flag, so that a
/// mark is never taken for an engine that starts after the marked one.
static READY_INSTANCE: AtomicPtr<alien::Instance> = AtomicPtr::new(std::ptr::null_mut());

/// Whether a thread that is not a shard may queue a closure on the process's default `alien`
/// instance: a shard of its engine has run.
pub(crate) fn queues_ready() -> bool {
    let default = alien::internal::default_instance();
    !default.is_null() && READY_INSTANCE.load(Ordering::Acquire) == default
}

/// Marks the process's default `alien` instance as having its queues; called on a shard, whose
/// running says so. One load when the mark is already there.
pub(crate) fn mark_queues_ready() {
    let default = alien::internal::default_instance();
    if READY_INSTANCE.load(Ordering::Relaxed) != default {
        READY_INSTANCE.store(default, Ordering::Release);
    }
}

fn process() -> std::sync::MutexGuard<'static, Process> {
    PROCESS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The process's turn to run an engine, from its start until its thread ended. Starts in
/// threads of their own (the tests of one binary) take turns instead of racing for the
/// process's single `alien` instance. A client engine ([`lease_engine`]) gives its turn up to a
/// start once its leases are gone.
struct Turn;

impl Turn {
    /// Waits up to [`TURN_WAIT`] for the engine running in the process to stop; an idle client
    /// engine is stopped for it.
    fn take() -> io::Result<Turn> {
        let deadline = Instant::now() + TURN_WAIT;
        let mut p = process();
        loop {
            if !p.running {
                p.running = true;
                return Ok(Turn);
            }
            if p.client.is_some() && p.busy == 0 {
                let client = p.client.take();
                p.gate = None;
                drop(p);
                // Its stop gives the turn back (and signals it).
                drop(client);
                p = process();
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::other("an engine already runs in this process"));
            }
            p = CHANGED.wait_timeout(p, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        process().running = false;
        CHANGED.notify_all();
    }
}

/// A way into the engine of the process for a thread that is not a shard (a command of the
/// command line, a node's own threads): the engine of the node that runs, or else a client
/// engine of one shard started for it, which runs until a node engine wants the turn and no
/// lease of it is left. While a lease lives, its engine does not stop: a node engine stopped
/// meanwhile waits for it (at most [`LEASE_WAIT`]), and what is posted after the stop fails.
#[derive(Debug)]
pub struct EngineLease {
    gate: Arc<Gate>,
}

impl EngineLease {
    /// Runs `f` on shard 0; `false` (and `f` dropped) once the engine stopped.
    pub fn post(&self, f: impl FnOnce() + Send + 'static) -> bool {
        ShardPost::new(0, self.gate.clone()).post(f)
    }

    /// Runs the future `f` makes on shard 0 and gives the channel of its result, as
    /// `alien::submit_to` does; `None` (and `f` dropped) once the engine stopped.
    pub fn submit<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> teseladb::engine::core::future::Future<T> + Send + 'static,
    ) -> Option<alien::StdFuture<T>> {
        ShardPost::new(0, self.gate.clone()).submit(f)
    }
}

impl Drop for EngineLease {
    fn drop(&mut self) {
        process().busy -= 1;
        CHANGED.notify_all();
    }
}

/// A lease of the engine of the process: the one that runs, or a client engine started now when
/// none does and `start_client` allows it. Waits while an engine starts or stops.
///
/// # Errors
///
/// When no engine runs and none may start, or the client engine cannot start.
pub fn lease_engine(start_client: bool) -> io::Result<EngineLease> {
    let mut p = process();
    loop {
        if let Some(gate) = &p.gate {
            let gate = gate.clone();
            p.busy += 1;
            return Ok(EngineLease { gate });
        }
        if !p.running {
            if !start_client {
                return Err(io::Error::other("no engine runs in this process"));
            }
            p.running = true;
            drop(p);
            let cfg = EngineConfig {
                shards: 1,
                memory: Some(CLIENT_MEMORY),
                aio: AioShare::Command,
                ..EngineConfig::default()
            };
            // On failure the turn goes back with the dropped `Turn`.
            let engine = NodeEngine::start_with(&cfg, Turn, false)?;
            p = process();
            p.gate = Some(engine.gate.clone());
            p.client = Some(engine);
            CHANGED.notify_all();
            continue;
        }
        p = CHANGED.wait(p).unwrap_or_else(PoisonError::into_inner);
    }
}

/// A running engine.
pub struct NodeEngine {
    thread: Option<JoinHandle<i32>>,
    gate: Arc<Gate>,
    shards: u16,
    /// The longest a request of the node's start waits for its shard ([`NodeEngine::run_on`]).
    limit: Duration,
    /// Released once the engine's thread ended.
    turn: Option<Turn>,
}

impl std::fmt::Debug for NodeEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NodeEngine").field("shards", &self.shards).finish()
    }
}

/// Queues closures on the shards of a running engine, from any thread, each on the next shard in
/// turn; its clones share the turn.
#[derive(Clone, Debug)]
pub struct EnginePost {
    gate: Arc<Gate>,
    shards: u16,
    next: Arc<AtomicU16>,
}

impl EnginePost {
    /// Queues `f` on a shard; `false` (and `f` dropped) once the engine stopped.
    pub fn post(&self, f: impl FnOnce() + Send + 'static) -> bool {
        let shard = self.next.fetch_add(1, Ordering::Relaxed) % self.shards.max(1);
        ShardPost::new(u32::from(shard), self.gate.clone()).post(f)
    }
}

/// A core running on its shard.
pub struct CoreHandle<M, R> {
    sender: CoreSender<M>,
    done: Receiver<R>,
}

impl<M: Send + 'static, R> CoreHandle<M, R> {
    /// The core's sender.
    pub fn sender(&self) -> CoreSender<M> {
        self.sender.clone()
    }

    /// Waits for the core's task to end (after a [`crate::engine::CoreInput::Stop`]) and returns
    /// what its `finish` made; `None` if the engine stopped first.
    pub fn join(self) -> Option<R> {
        self.done.recv().ok()
    }
}

impl NodeEngine {
    /// Starts the engine with `cfg` and waits for its shards.
    ///
    /// # Errors
    ///
    /// When another engine runs in the process, or the engine cannot start (its options, its
    /// memory or its CPUs).
    pub fn start(cfg: &EngineConfig) -> io::Result<NodeEngine> {
        NodeEngine::start_with(cfg, Turn::take()?, true)
    }

    /// Starts the engine in `turn`: a node's (`node`, which handles SIGINT and SIGTERM and is
    /// the process's engine once ready) or the client engine of [`lease_engine`], which leaves the
    /// signals to the process.
    fn start_with(cfg: &EngineConfig, turn: Turn, node: bool) -> io::Result<NodeEngine> {
        if !alien::internal::default_instance().is_null() {
            return Err(io::Error::other("an engine already runs in this process"));
        }
        // A request a shard's memory cannot serve gets a block of the system's allocator
        // instead of ending the process (023 FR-030).
        memory::set_system_fallback(true);
        let args = cfg.args();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<()>>(1);
        let thread = thread::Builder::new().name("engine".into()).spawn(move || {
            let config = Config {
                name: "teseladb".into(),
                auto_handle_sigint_sigterm: false,
                ..Config::default()
            };
            let mut app = AppTemplate::new(config);
            let code = app.run(args, move || {
                // The first task: the reactors run and the `alien` queues are in.
                mark_queues_ready();
                let wake = Rc::new(Wake::default());
                EXIT.with(|e| *e.borrow_mut() = Some(wake.clone()));
                // SIGINT and SIGTERM through shard 0's reactor (023 FR-031).
                let _ = ready_tx.send(if node { super::signals::install_here() } else { Ok(()) });
                make_coroutine(async move {
                    wake.wait().await;
                    Ok(())
                })
            });
            // The reactors ended: nothing is queued on their instance any more.
            READY_INSTANCE.store(std::ptr::null_mut(), Ordering::Release);
            drop(app);
            // The next engine of the process registers its own instance.
            alien::internal::DEFAULT_INSTANCE.store(std::ptr::null_mut(), Ordering::Release);
            code
        })?;
        let limit = cfg.start_limit.unwrap_or(START_LIMIT);
        let engine_of = |thread, turn| NodeEngine {
            thread: Some(thread),
            gate: Arc::default(),
            shards: cfg.shards.max(1),
            limit,
            turn: Some(turn),
        };
        match ready_rx.recv_timeout(limit) {
            Ok(Ok(())) => {
                let engine = engine_of(thread, turn);
                if node {
                    process().gate = Some(engine.gate.clone());
                    CHANGED.notify_all();
                }
                Ok(engine)
            }
            Ok(Err(e)) => {
                // The engine runs: it is stopped like any other before the error goes back.
                engine_of(thread, turn).stop();
                Err(e)
            }
            // Its thread ended before its first task: its exit code is the reason.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let code = thread.join().unwrap_or(-1);
                alien::internal::DEFAULT_INSTANCE.store(std::ptr::null_mut(), Ordering::Release);
                Err(io::Error::other(format!("the engine did not start (exit code {code})")))
            }
            // The engine runs no task yet, and may never: the start fails now and says so. A
            // thread of its own goes on waiting, with the process's turn, and stops the engine
            // should it come up. Joining the engine's thread here, as before, never returned:
            // an engine that comes up late waits for its stop, which nobody would ask for, so
            // the node stayed there without a port, an error or a line in its log (a node that
            // joined a cluster on 21-11-2026: five threads asleep for more than fifteen minutes).
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let shards = cfg.shards.max(1);
                let waiter = thread::Builder::new().name("engine-late".into()).spawn(move || {
                    match ready_rx.recv() {
                        // It came up: it stops as any other engine does.
                        Ok(_) => {
                            let gate = Arc::default();
                            let (thread, turn) = (Some(thread), Some(turn));
                            NodeEngine { thread, gate, shards, limit, turn }.stop();
                        }
                        // It ended before its first task, as the arm above finds it.
                        Err(_) => {
                            let _ = thread.join();
                            let none = std::ptr::null_mut();
                            alien::internal::DEFAULT_INSTANCE.store(none, Ordering::Release);
                            drop(turn);
                        }
                    }
                });
                // If that thread cannot start, the engine's thread and the turn are let go as
                // they are: the process that asked for the start ends with its error.
                drop(waiter);
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "the engine did not run its first task within {} ms of its start",
                        limit.as_millis()
                    ),
                ))
            }
        }
    }

    /// Its shards.
    pub fn shards(&self) -> u16 {
        self.shards
    }

    /// A way to its shards' metrics and allocator counters from other threads (FR-028, FR-030);
    /// it reaches nothing once the engine stops.
    pub fn probe(&self) -> EngineProbe {
        EngineProbe::new(self.gate.clone(), self.shards)
    }

    fn post(&self, shard: u16) -> ShardPost {
        ShardPost::new(u32::from(shard), self.gate.clone())
    }

    /// What posts to `shard` while the engine runs (the device log's writer on shard 0).
    pub(crate) fn post_to(&self, shard: u16) -> ShardPost {
        self.post(shard)
    }

    /// A handle that queues closures on the shards from any thread while the engine runs (the
    /// node's outbound clients, 023 FR-024).
    pub fn poster(&self) -> EnginePost {
        EnginePost {
            gate: self.gate.clone(),
            shards: self.shards,
            next: Arc::new(AtomicU16::new(0)),
        }
    }

    /// Runs `f` on `shard` and waits for its result (from a thread that is not a shard), no
    /// longer than the engine's start limit ([`EngineConfig::start_limit`]): the requests of a
    /// node's start (its peer port, its listeners) are answered at once by a shard that runs,
    /// and a shard that does not run them leaves the start with an error that names it instead
    /// of a node asleep without a port.
    ///
    /// # Errors
    ///
    /// When the engine stopped, or the shard did not run `f` within the limit (`TimedOut`).
    pub fn run_on<T: Send + 'static>(
        &self,
        shard: u16,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<T> {
        let (tx, rx) = mpsc::sync_channel(1);
        if !self.post(shard).post(move || drop(tx.send(f()))) {
            return Err(io::Error::other("the engine stopped"));
        }
        match rx.recv_timeout(self.limit) {
            Ok(v) => Ok(v),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("the engine stopped"))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "shard {shard} of the engine did not run a request of the node within {} ms",
                    self.limit.as_millis()
                ),
            )),
        }
    }

    /// Opens a core on `shard`: `build` makes its logic, its disk executor and its part of the
    /// node's device log (012 FR-035) there, after the recovery of its log and LSM (its state is
    /// built on its shard, so it need not be `Send`, in an engine thread, so it may wait on the
    /// shard's futures with `get()`); the task drives it with `cfg` until a stop,
    /// and `finish` turns the logic and the executor (and whether the executor died) into what
    /// [`CoreHandle::join`] gives back.
    ///
    /// # Errors
    ///
    /// What `build` failed with, or an error of `E` made from the engine's when it stopped.
    pub fn start_core<L, X, R, E, B, F>(
        &self,
        shard: u16,
        cfg: CoreConfig,
        build: B,
        finish: F,
    ) -> Result<CoreHandle<L::Msg, R>, E>
    where
        L: CoreLogic + 'static,
        X: CoreDisk,
        R: Send + 'static,
        E: Send + 'static + From<io::Error>,
        B: FnOnce() -> Result<(L, X, Option<LogPort>), E> + Send + 'static,
        F: FnOnce(L, X, bool) -> R + Send + 'static,
    {
        let (built_tx, built_rx) = mpsc::sync_channel::<Result<(), E>>(1);
        let (done_tx, done_rx) = mpsc::sync_channel::<R>(1);
        let post = self.post(shard);
        let gate = self.gate.clone();
        // `build` runs in an engine thread of the shard: the recovery of the core's log and LSM
        // waits on the shard's disk executor through the synchronous `Disk` (023 FR-010). It
        // runs on a deep stack of its own, as a client's command does ([`super::stacks`]): the
        // engine thread's stack is 128 KiB of the shard's memory, and a recovery that went past
        // it wrote over the blocks beside it, which crashed the node later in an allocation. The
        // driver is made there too: it takes the logic, which may be large, by value.
        let sent = post.clone().post(move || {
            drop(in_thread(move || {
                // The group the core's loop runs in: the default one, or the cores' own in a
                // diagnosis run. Asked here, on the engine thread's own stack.
                let group = IoGroups::get_or_create()
                    .get()
                    .map_or_else(|_| default_scheduling_group(), |groups| groups.core());
                super::stacks::deep(move || {
                    let (logic, mut disk, mut log) = match build() {
                        Ok(v) => v,
                        Err(e) => return drop(built_tx.send(Err(e))),
                    };
                    let io = Rc::new(CoreIo::default());
                    let inbox = Rc::new(Inbox::<L::Msg>::new());
                    disk.attach(DiskWaker::new(io.clone()));
                    if let Some(port) = log.as_mut() {
                        let back = post.clone();
                        port.attach(Box::new(move |d| back.post_log(Instant::now(), d)));
                    }
                    let net = Net::new(cfg.hello, cfg.tls, cfg.seed, io.clone(), gate, cfg.origin);
                    let mut driver = Driver::new(
                        logic,
                        disk,
                        net,
                        io.clone(),
                        inbox.clone(),
                        log,
                        cfg.tick,
                        cfg.origin,
                    );
                    post::install(io, inbox);
                    let _ = built_tx.send(Ok(()));
                    // A coroutine keeps the group it was made in for all its turns.
                    drop(with_scheduling_group(group, move || {
                        drop(make_coroutine(async move {
                            driver.run().await;
                            post::uninstall();
                            let Driver { logic, disk, disk_gone, .. } = driver;
                            let _ = done_tx.send(finish(logic, disk, disk_gone));
                            Ok::<(), ExceptionPtr>(())
                        }));
                    }));
                });
            }))
        });
        if !sent {
            return Err(E::from(io::Error::other("the engine stopped")));
        }
        match built_rx.recv() {
            Ok(Ok(())) => {
                Ok(CoreHandle { sender: CoreSender::on_shard(self.post(shard)), done: done_rx })
            }
            Ok(Err(e)) => Err(e),
            Err(_) => Err(E::from(io::Error::other("the engine stopped"))),
        }
    }

    /// Reserves the node's peer port at `at` on shard 0 before its cores run (023 FR-015, T055):
    /// the engine listens there, so the address (a port 0 picks one) is known before the node
    /// joins, and [`NodeEngine::listen_peers`] at that address takes the socket over. Returns the
    /// address taken.
    ///
    /// # Errors
    ///
    /// When the address cannot be listened on (its kind says why: an address in use is
    /// [`io::ErrorKind::AddrInUse`]), or the engine stopped.
    pub fn reserve_peers(&self, at: SocketAddr, base: u16, cores: u16) -> io::Result<SocketAddr> {
        self.run_on(0, move || peers::reserve_here(at, cores, u32::from(base)))?
    }

    /// Listens for the node's peers at `at` (023 FR-015): the shards `base..base + cores` hold
    /// the node's cores, and the engine hands each connection to the shard of the core the
    /// dialer's source port names (one core: to `base`). Returns the address listened on.
    ///
    /// # Errors
    ///
    /// When the address cannot be listened on, or the engine stopped.
    pub fn listen_peers(
        &self,
        at: SocketAddr,
        local: &Hello,
        opts: &AcceptorOptions,
        base: u16,
        cores: u16,
    ) -> io::Result<SocketAddr> {
        let ctx = |shard: u16| AcceptCtx {
            local: local.clone(),
            opts: opts.clone(),
            base: u32::from(base),
            gate: self.gate.clone(),
            shard: u32::from(shard),
        };
        // Shard 0 owns the listening socket; the others listen on the concrete address it took,
        // by which it hands their connections over.
        let c = ctx(0);
        let bound = self
            .run_on(0, move || peers::listen_here(at, None, cores, c))??
            .ok_or_else(|| io::Error::other("the listening socket has no address"))?;
        for shard in base..base + cores {
            if shard == 0 {
                continue;
            }
            let c = ctx(shard);
            self.run_on(shard, move || peers::listen_here(at, Some(bound), cores, c))??;
        }
        Ok(bound)
    }

    /// Stops listening for peers on every shard: at `at` (as given to
    /// [`NodeEngine::listen_peers`]), or everywhere with `None`.
    pub fn stop_peers(&self, at: Option<SocketAddr>) {
        for shard in 0..self.shards {
            let _ = self.run_on(shard, move || peers::stop_listening_here(at));
        }
    }

    /// Stops the engine and waits for its thread. The node stopped its cores first.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let Some(thread) = self.thread.take() else { return };
        // A peer port reserved and never listened on goes while shard 0 still runs: queued
        // before the stop below, it runs first.
        let _ = self.post(0).post(peers::release_here);
        // No new lease reaches it, and the exchanges of the leases taken end first: one left
        // waiting on a stopped engine would never get its answer. Then no thread that is not a
        // shard enters it.
        {
            let mut p = process();
            if p.gate.as_ref().is_some_and(|g| Arc::ptr_eq(g, &self.gate)) {
                p.gate = None;
                let until = Instant::now() + LEASE_WAIT;
                while p.busy > 0 {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    p = CHANGED.wait_timeout(p, left).unwrap_or_else(PoisonError::into_inner).0;
                }
            }
        }
        self.gate.close();
        #[allow(deprecated)]
        alien::run_on_default(0, || {
            if let Some(w) = EXIT.with(|e| e.borrow_mut().take()) {
                w.wake();
            }
        });
        let _ = thread.join();
        // The thread ended and took its `alien` instance away: the next engine may start.
        self.turn.take();
    }
}

impl Drop for NodeEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::engine::wait;

    #[test]
    fn a_post_while_an_engine_starts_and_has_no_queues_yet_is_not_sent() {
        // In the process's turn: no engine runs meanwhile, and none starts.
        let turn = Turn::take().expect("the process's turn");
        // An engine between its start and its reactors: its instance is the process's default
        // already, without the queues an alien thread posts into (a unit test's message posted
        // while another test's engine started aborted the whole test binary).
        // Kept for the rest of the process, as an engine's would be while a post may read it.
        let starting: &'static mut alien::Instance = Box::leak(Box::default());
        alien::internal::DEFAULT_INSTANCE.store(starting, Ordering::Release);
        let posted = wait::post(0, Box::new(|| {}));
        alien::internal::DEFAULT_INSTANCE.store(std::ptr::null_mut(), Ordering::Release);
        drop(turn);
        assert!(!posted, "a post into an instance without queues");
    }
}
