//! The writer of a device log (012 FR-035, 023 FR-013): a task of shard 0 that takes what every
//! core sent, writes it as one record and makes it durable with one sync, then answers each core's
//! syncs. It works in a pipeline: its operations go to shard 0's disk executor in the log's class
//! and it goes on while they run, so what arrives during a sync is written at once and its group's
//! sync starts as soon as that one ends; each group's cores are answered the moment its sync ends.
//! The cores' requests come in one message per turn of each core ([`super::LogPort::pump`]); the
//! answers go back to each core's shard. The writer runs in an engine thread of shard 0, as the
//! log's rarer steps (a new file nobody made ahead, removing old files, a core's read of its
//! segment) run on the executor synchronously. The next file is made ahead, and the reads of a
//! copy forward of the oldest file run, in the background class while the writer goes on.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use teseladb::engine::core::future::{ExceptionPtr, Promise, make_ready_future};
use teseladb::engine::core::thread::{ThreadAttributes, async_with_attributes as in_thread_with};
use teseladb::engine::core::timer::{Clock, SteadyClockType, SteadyTimePoint};
use teseladb::engine::core::with_timeout::with_timeout;
use teseladb_devlog::port::LogReq;
use teseladb_devlog::state::{CopyJob, LogState};
use teseladb_raftlog::{Disk, IoDone, IoErrno, IoOp};
use teseladb_stages::Stage;
use teseladb_sys::process::Cpus;
use teseladb_types::Bytes;

use super::bound::{DeviceLogConfig, LogBound, LogDisk, Sink};
use super::port::LogPort;
use super::thread_writer::{self, Msg};
use crate::IoClass;
use crate::engine::NodeEngine;
use crate::engine::disk::{IoGroups, ShardDisk};
use crate::engine::post::ShardPost;

/// How long the writer sleeps with nothing to do (a request or a result wakes it before that).
pub(super) const IDLE: Duration = Duration::from_millis(100);
/// How long it waits before trying again on a full disk.
pub(super) const DISK_FULL_RETRY: Duration = Duration::from_secs(1);
/// The stack of the writer's engine thread, the engine's default (128 KiB, as the reference
/// engine's, from the shard's memory and without a guard page in a release build). The writer
/// itself runs on a stack of its own ([`crate::engine::stacks::deep`]): in a debug build its
/// frames went past the engine thread's (the node aborted at the writer's first wait, a future's
/// state found already set in `set_urgent_state`), and 1 MiB of the shard's memory only moved
/// the limit.
const WRITER_STACK: usize = crate::engine::stacks::ENGINE_STACK;

/// What a core asks of the writer.
pub enum Req {
    /// A request for the log, with when it was asked if it is a sync.
    Log(LogReq, Option<Instant>),
    /// The contents of a WAL segment.
    Read { wal: u64, reply: mpsc::SyncSender<Result<Vec<u8>, IoErrno>> },
    /// The core recovered; its answers go to this sink from now on.
    Attach(Sink),
}

/// What the writer and the ports share: atomics only.
#[derive(Debug, Default)]
#[repr(align(64))]
pub struct Shared {
    pub(super) stop: AtomicBool,
    pub(super) disk_full: AtomicBool,
    pub(super) syncs: AtomicU64,
    /// The bytes of stack the writer found below it when it started.
    pub(super) room: AtomicU64,
}

/// How a core's requests reach the writer.
#[derive(Clone, Debug)]
pub(crate) enum Way {
    /// To a task of a shard: `log` names the writer there.
    Shard { post: ShardPost, log: u64 },
    /// To a thread of its own (012 FR-041).
    Thread(mpsc::Sender<Msg>),
}

impl Way {
    /// Hands what core `core` asked during a turn to the writer, in one message; `false` once
    /// the writer is gone.
    pub(crate) fn send(&self, core: u16, batch: Vec<Req>) -> bool {
        match self {
            Way::Shard { post, log } => {
                let log = *log;
                post.post(move || deliver(log, core, batch))
            }
            Way::Thread(mail) => mail.send(Msg::Reqs(core, batch)).is_ok(),
        }
    }

    /// Wakes the writer, which looks at whether to stop.
    fn wake(&self) {
        match self {
            Way::Shard { post, log } => {
                let log = *log;
                let _ = post.post(move || {
                    if let Some(inbox) = WRITERS.with(|w| w.borrow().get(&log).cloned()) {
                        inbox.signal.notify();
                    }
                });
            }
            Way::Thread(mail) => {
                let _ = mail.send(Msg::Wake);
            }
        }
    }
}

impl Shared {
    pub(crate) fn disk_full(&self) -> bool {
        self.disk_full.load(Ordering::Acquire)
    }
}

/// What a stopped writer gives back: the model of a disk it ran on.
pub(super) type Stopped = Option<Box<dyn Disk + Send>>;

/// What wakes the writer: a request, a result of its disk, or its stop.
#[derive(Default)]
struct Signal {
    set: Cell<bool>,
    waiter: RefCell<Option<Promise<()>>>,
}

impl Signal {
    fn notify(&self) {
        self.set.set(true);
        if let Some(mut p) = self.waiter.borrow_mut().take() {
            p.set_value(());
        }
    }

    /// Waits in the writer's engine thread until notified or `limit` passes; whether `limit`
    /// passed.
    fn wait(&self, limit: Duration) -> bool {
        if self.set.replace(false) {
            return false;
        }
        let mut p = Promise::new();
        let f = p.get_future();
        *self.waiter.borrow_mut() = Some(p);
        let nanos = i64::try_from(limit.as_nanos()).unwrap_or(i64::MAX);
        let until = SteadyTimePoint(SteadyClockType::now().0.saturating_add(nanos));
        let timed_out = with_timeout::<SteadyClockType, ()>(until, f).get().is_err();
        self.waiter.borrow_mut().take();
        self.set.set(false);
        timed_out
    }
}

/// A writer's mailbox on shard 0.
#[derive(Default)]
struct Inbox {
    reqs: RefCell<Vec<(u16, Req)>>,
    /// The outcomes of the files made ahead, by number.
    spares: RefCell<Vec<(u64, Result<(), IoErrno>)>>,
    /// What the reads of a copy forward read, by file.
    copies: RefCell<Vec<(u64, CopyRead)>>,
    /// Files being made ahead and copies being read.
    making: Cell<usize>,
    signal: Signal,
}

/// What the reads of a copy forward read, each at its offset, or their first error.
pub(super) type CopyRead = Result<Vec<(u64, Bytes)>, IoErrno>;

/// Runs the reads of a copy forward on `disk` all at once, in the background class apart from the
/// log's, and hands what they read to the writer's `inbox`.
fn read_copy(disk: &ShardDisk, job: CopyJob, inbox: &Rc<Inbox>) {
    let file = job.file;
    let total = job.reads.len();
    if total == 0 {
        return copy_read(inbox, file, Ok(Vec::new()));
    }
    let got: Rc<RefCell<(usize, CopyRead)>> = Rc::new(RefCell::new((0, Ok(Vec::new()))));
    for op in job.reads {
        let (offset, len) = match &op {
            IoOp::ReadAt { offset, len, .. } => (*offset, *len as usize),
            _ => (0, 0),
        };
        let (got, inbox) = (got.clone(), inbox.clone());
        drop(disk.call(op, IoClass::Background).then(move |done: IoDone| {
            let piece = match done {
                IoDone::Read { data: Ok(d), .. } if d.len() == len => Ok(d),
                IoDone::Read { data: Err(errno), .. } | IoDone::Err { errno, .. } => Err(errno),
                _ => Err(IoErrno::Io),
            };
            let mut g = got.borrow_mut();
            g.0 += 1;
            match piece {
                Ok(d) => {
                    if let Ok(v) = &mut g.1 {
                        v.push((offset, d));
                    }
                }
                Err(errno) => {
                    if g.1.is_ok() {
                        g.1 = Err(errno);
                    }
                }
            }
            if g.0 == total {
                let read = std::mem::replace(&mut g.1, Ok(Vec::new()));
                drop(g);
                copy_read(&inbox, file, read);
            }
            make_ready_future(())
        }));
    }
}

fn copy_read(inbox: &Inbox, file: u64, read: CopyRead) {
    inbox.copies.borrow_mut().push((file, read));
    inbox.making.set(inbox.making.get().saturating_sub(1));
    inbox.signal.notify();
}

/// Runs the operations of a file made ahead on `disk`, one after another in the background class
/// apart from the log's, and hands the outcome to the writer's `inbox`.
fn make_spare(
    disk: ShardDisk,
    seq: u64,
    mut ops: std::collections::VecDeque<IoOp>,
    inbox: Rc<Inbox>,
) {
    let Some(op) = ops.pop_front() else {
        return spare_made(&inbox, seq, Ok(()));
    };
    let next = disk.clone();
    drop(disk.call(op, IoClass::Background).then(move |done: IoDone| {
        match done {
            IoDone::Err { errno, .. } => spare_made(&inbox, seq, Err(errno)),
            _ => make_spare(next, seq, ops, inbox),
        }
        make_ready_future(())
    }));
}

fn spare_made(inbox: &Inbox, seq: u64, made: Result<(), IoErrno>) {
    inbox.spares.borrow_mut().push((seq, made));
    inbox.making.set(inbox.making.get().saturating_sub(1));
    inbox.signal.notify();
}

thread_local! {
    /// The mailboxes of the writers running on this shard, by identifier.
    static WRITERS: RefCell<HashMap<u64, Rc<Inbox>>> = RefCell::new(HashMap::new());
}

/// The identifiers of the writers.
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Hands core `core`'s requests to writer `log` (on its shard).
fn deliver(log: u64, core: u16, batch: Vec<Req>) {
    let Some(inbox) = WRITERS.with(|w| w.borrow().get(&log).cloned()) else { return };
    inbox.reqs.borrow_mut().extend(batch.into_iter().map(|r| (core, r)));
    inbox.signal.notify();
}

/// A running device log.
#[derive(Debug)]
pub struct DeviceLog {
    shared: Arc<Shared>,
    recovered_files: usize,
    /// How its writer is reached.
    way: Way,
    /// The writer's end, with the disk in memory it ran on.
    stopped: mpsc::Receiver<Stopped>,
}

/// What the writer found on start, for the ports.
pub(super) struct Started {
    files: usize,
    wals: Vec<BTreeSet<u64>>,
    answers: Vec<mpsc::Receiver<IoDone>>,
}

impl DeviceLog {
    /// Recovers the log of `disk` on shard 0 of `engine` and starts its writer there, with a port
    /// for each of `cores` cores; its records carry the HLC bound `bound` offers, and it publishes
    /// in it the bound found on start and each one made durable (005 FR-003, D-172).
    ///
    /// # Errors
    ///
    /// The error of reading the log, or the engine stopped.
    pub fn start(
        engine: &NodeEngine,
        disk: LogDisk,
        cores: u16,
        cfg: DeviceLogConfig,
        bound: Arc<LogBound>,
    ) -> io::Result<(DeviceLog, Vec<LogPort>)> {
        DeviceLog::start_on(engine, 0, disk, (cores, None), cfg, bound)
    }

    /// [`DeviceLog::start`] with the writer on shard `shard`. With `only`, the log is of that
    /// core alone, of a node of `cores` cores, and the one port is its own: a log on its core's
    /// shard takes the core's batches and answers its syncs without a message between shards
    /// (012 FR-038).
    ///
    /// # Errors
    ///
    /// The error of reading the log, or the engine stopped.
    pub fn start_on(
        engine: &NodeEngine,
        shard: u16,
        disk: LogDisk,
        (cores, only): (u16, Option<u16>),
        cfg: DeviceLogConfig,
        bound: Arc<LogBound>,
    ) -> io::Result<(DeviceLog, Vec<LogPort>)> {
        let log = NEXT.fetch_add(1, Ordering::Relaxed);
        let shared = Arc::new(Shared::default());
        let (started_tx, started_rx) = mpsc::sync_channel::<io::Result<Started>>(1);
        let (stopped_tx, stopped_rx) = mpsc::sync_channel::<Stopped>(1);
        let s = shared.clone();
        let post = engine.post_to(shard);
        let sent = post.post(move || {
            let attr = ThreadAttributes { sched_group: None, stack_size: WRITER_STACK };
            drop(in_thread_with(attr, move || {
                crate::engine::stacks::deep(move || {
                    s.room.store(
                        teseladb_sys::deep_stack::room_here().unwrap_or(0) as u64,
                        Ordering::Relaxed,
                    );
                    let opened = match open_disk(disk) {
                        Ok(d) => d,
                        Err(e) => return drop(started_tx.send(Err(e))),
                    };
                    run(opened, log, (cores, only), cfg, (&s, &bound), started_tx, stopped_tx);
                });
            }));
        });
        let gone = || io::Error::other("the engine stopped");
        if !sent {
            return Err(gone());
        }
        let started = started_rx.recv().map_err(|_| gone())??;
        let way = Way::Shard { post, log };
        Ok(DeviceLog::with_ports(started, only, way, shared, stopped_rx))
    }

    /// [`DeviceLog::start`] over the files under `root`, with the writer on a thread of its own
    /// instead of a shard (012 FR-041): the thread is free to run on `cpus`, the node's, or
    /// without them on those of the thread that starts the log. The log's files and their
    /// format are the same, so a data directory starts either way.
    ///
    /// # Errors
    ///
    /// The error of starting the thread or of reading the log.
    pub fn start_on_thread(
        root: PathBuf,
        cores: u16,
        cfg: DeviceLogConfig,
        bound: Arc<LogBound>,
        cpus: Option<Cpus>,
    ) -> io::Result<(DeviceLog, Vec<LogPort>)> {
        let shared = Arc::new(Shared::default());
        let running = thread_writer::start(root, cores, cfg, (shared.clone(), bound), cpus)?;
        let way = Way::Thread(running.mail);
        Ok(DeviceLog::with_ports(running.started, None, way, shared, running.stopped))
    }

    /// The log of a writer that started, with the port of each of its cores (of `only` alone,
    /// for a core's own log).
    fn with_ports(
        started: Started,
        only: Option<u16>,
        way: Way,
        shared: Arc<Shared>,
        stopped: mpsc::Receiver<Stopped>,
    ) -> (DeviceLog, Vec<LogPort>) {
        let ports = started
            .wals
            .into_iter()
            .zip(started.answers)
            .enumerate()
            .map(|(core, port)| {
                (u16::try_from(core).expect("a node has fewer than 65,536 cores"), port)
            })
            .filter(|(core, _)| only.is_none_or(|k| k == *core))
            .map(|(core, (wals, answers))| {
                LogPort::new(core, way.clone(), wals, answers, shared.clone())
            })
            .collect();
        (DeviceLog { shared, recovered_files: started.files, way, stopped }, ports)
    }

    /// Files of the log found when it started.
    #[must_use]
    pub fn recovered_files(&self) -> usize {
        self.recovered_files
    }

    /// The bytes of stack the writer had below it when it started: it runs on a stack of its own
    /// with a guard below, not on its engine thread's ([`WRITER_STACK`]).
    #[must_use]
    pub fn writer_stack_room(&self) -> u64 {
        self.shared.room.load(Ordering::Relaxed)
    }

    /// Syncs of the log since it started.
    #[must_use]
    pub fn syncs(&self) -> u64 {
        self.shared.syncs.load(Ordering::Relaxed)
    }

    /// Stops the writer once every port is gone or idle, and waits for it: what was written
    /// without a sync is made durable. Gives back the model of a disk it ran on.
    pub fn stop(self) -> Option<Box<dyn Disk + Send>> {
        self.halt();
        self.stopped.recv().ok().flatten()
    }

    fn halt(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.way.wake();
    }
}

impl Drop for DeviceLog {
    fn drop(&mut self) {
        self.halt();
    }
}

/// The executor of the log's disk, on shard 0.
fn open_disk(disk: LogDisk) -> io::Result<ShardDisk> {
    match disk {
        LogDisk::Memory(m) => Ok(ShardDisk::model(m)),
        LogDisk::Files(root) => {
            let groups = IoGroups::get_or_create().get().map_err(engine_error)?;
            // Each group of records waits for durability: its files write through, so a group is
            // one durable write and its sync costs nothing.
            ShardDisk::open_durable(root, groups).get().map_err(engine_error)
        }
    }
}

fn engine_error(e: ExceptionPtr) -> io::Error {
    io::Error::other(e.to_string())
}

/// Nanoseconds since `at`, for a stage.
fn since(at: Instant) -> u64 {
    u64::try_from(at.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// The group whose sync runs, for its stages.
struct Group {
    started: Instant,
    /// Results of operations handed out before the group's, which come back first.
    before: usize,
    /// Whether it started with the write of a record.
    write: bool,
    wrote: Option<Instant>,
}

/// What the writer handed to its disk.
#[derive(Default)]
pub(super) struct Flight {
    in_flight: usize,
    /// When the oldest sync waiting for the next group was taken.
    first_taken: Option<Instant>,
    group: Option<Group>,
    /// The cores whose requests the log holds back, each since when (012 FR-047).
    held: BTreeMap<u16, Instant>,
}

impl Flight {
    /// A sync of a core taken from its queue.
    pub(super) fn taken(&mut self, asked: Instant) {
        let now = Instant::now();
        let waited = u64::try_from(now.saturating_duration_since(asked).as_nanos());
        teseladb_stages::record(Stage::LogQueueWait, waited.unwrap_or(u64::MAX));
        self.first_taken.get_or_insert(now);
    }

    /// The requests taken are in `state`: counts how long it held back those of each core that it let go.
    pub(super) fn count_held(&mut self, state: &LogState) {
        let held: BTreeSet<u16> = state.held_cores().collect();
        self.held.retain(|core, at| {
            let still = held.contains(core);
            if !still {
                teseladb_stages::record(Stage::LogHeld, since(*at));
            }
            still
        });
        for core in held {
            self.held.entry(core).or_insert_with(Instant::now);
        }
    }

    /// No sync waits for a group any more.
    pub(super) fn forget_taken(&mut self) {
        self.first_taken = None;
    }

    /// An operation handed to the disk.
    pub(super) fn handed_out(&mut self) {
        self.in_flight += 1;
    }

    /// The sync of a group starts with `ops`.
    pub(super) fn group_started(&mut self, ops: &[IoOp]) {
        let now = Instant::now();
        if let Some(t) = self.first_taken.take() {
            teseladb_stages::record(Stage::LogTurnWait, since(t));
        }
        let write = matches!(ops.first(), Some(IoOp::WriteAt { .. }));
        self.group = Some(Group { started: now, before: self.in_flight, write, wrote: None });
    }

    /// A result back; `ended` if it ended the group's sync.
    pub(super) fn on_result(&mut self, done: &IoDone, ended: bool) {
        self.in_flight -= 1;
        let Some(g) = self.group.as_mut() else { return };
        if g.before > 0 {
            g.before -= 1;
            return;
        }
        if g.write && g.wrote.is_none() {
            teseladb_stages::record(Stage::LogWrite, since(g.started));
            g.wrote = Some(Instant::now());
        } else if ended {
            teseladb_stages::record(Stage::LogSync, since(g.wrote.unwrap_or(g.started)));
        }
        if ended || matches!(done, IoDone::Err { .. }) {
            self.group = None;
        }
    }
}

/// Hands each core its answers.
pub(super) fn answer(sinks: &mut [Sink], answers: teseladb_devlog::state::Answers) {
    for (core, done) in answers {
        let _ = (sinks[usize::from(core)])(done);
    }
}

/// Where the answers of each of `cores` cores go until its task takes them, and what the log
/// `state` recovered holds for the cores' ports.
pub(super) fn open_sinks(state: &LogState, cores: u16) -> (Vec<Sink>, Started) {
    let mut sinks: Vec<Sink> = Vec::new();
    let mut answers = Vec::new();
    let mut wals = Vec::new();
    for core in 0..cores {
        let (tx, rx) = mpsc::channel();
        sinks.push(Box::new(move |d| tx.send(d).is_ok()));
        answers.push(rx);
        wals.push(state.segments_of(core).into_iter().collect());
    }
    (sinks, Started { files: state.files(), wals, answers })
}

/// The writer: recovers the log on `disk`, tells the starter what it found, then serves the cores
/// until stopped. Runs in an engine thread of the log's shard: shard 0, or its one core's.
#[allow(clippy::too_many_lines)]
fn run(
    mut disk: ShardDisk,
    log: u64,
    (cores, only): (u16, Option<u16>),
    cfg: DeviceLogConfig,
    (shared, bound): (&Shared, &LogBound),
    started: mpsc::SyncSender<io::Result<Started>>,
    stopped: mpsc::SyncSender<Stopped>,
) {
    // The log's own steps, run synchronously, go in its class like the rest.
    disk.set_sync_class(IoClass::Log);
    let mut state = match LogState::recover(&mut disk, cfg.file_bytes) {
        Ok(s) => s,
        Err(e) => return drop(started.send(Err(io::Error::other(format!("raft log: {e:?}"))))),
    };
    bound.set_durable(state.durable_bound());
    // A record written ahead on files that write through is a durable write the next group waits
    // for: none is written ahead there (012 FR-035, measured p29).
    state.set_write_through(disk.writes_through());
    let inbox = Rc::new(Inbox::default());
    WRITERS.with(|w| w.borrow_mut().insert(log, inbox.clone()));
    let (mut sinks, start) = open_sinks(&state, cores);
    let _ = started.send(Ok(start));
    // The cores that recover from this log before it tidies its files: all of them, or its one.
    let mut recovering = if only.is_some() { 1 } else { usize::from(cores) };
    if recovering == 0 {
        state.allow_tidying();
    }
    let mut flight = Flight::default();
    let mut ops = Vec::new();
    let mut results = Vec::new();
    let mut reqs = Vec::new();
    let mut woke_by_timer = false;
    // What the writer counted into the node's metrics so far.
    let mut published = state.stats();
    // Whether a wake-up on the disk's next result is armed.
    let armed = Rc::new(Cell::new(false));
    loop {
        // The records written from here on carry the bound offered (D-172).
        state.offer_bound(bound.offered());
        reqs.append(&mut inbox.reqs.borrow_mut());
        let took = !reqs.is_empty();
        for (seq, made) in inbox.spares.borrow_mut().drain(..) {
            state.spare_done(seq, made);
        }
        let copies: Vec<(u64, CopyRead)> = inbox.copies.borrow_mut().drain(..).collect();
        for (file, read) in copies {
            answer(&mut sinks, state.copy_done(file, read));
        }
        for (core, req) in reqs.drain(..) {
            match req {
                Req::Log(r, asked) => {
                    if let Some(at) = asked {
                        flight.taken(at);
                    }
                    r.apply(&mut state, core);
                }
                Req::Read { wal, reply } => {
                    let _ = reply.send(state.read(&mut disk, core, wal));
                }
                Req::Attach(s) => {
                    sinks[usize::from(core)] = s;
                    recovering -= 1;
                    if recovering == 0 {
                        state.allow_tidying();
                    }
                }
            }
        }
        flight.count_held(&state);
        let mut worked = took;
        disk.take_done(&mut results);
        for (done, _) in results.drain(..) {
            worked = true;
            let before = state.syncs();
            let ready = state.on_done(&done);
            let ended = state.syncs() != before;
            if ended {
                crate::counters::record_log_sync();
            }
            flight.on_result(&done, ended);
            answer(&mut sinks, ready);
        }
        // A full disk is tried again after its wait, or when something new comes.
        if took || !state.disk_full() || woke_by_timer {
            let starting = !state.syncing();
            let ready = state.next(&mut disk, &mut ops);
            if starting && state.syncing() {
                flight.group_started(&ops);
            }
            if !state.has_waiting() && !state.syncing() {
                flight.forget_taken();
            }
            shared.disk_full.store(state.disk_full(), Ordering::Release);
            worked |= !ready.is_empty() || !ops.is_empty();
            answer(&mut sinks, ready);
            for op in ops.drain(..) {
                flight.handed_out();
                disk.submit(op, IoClass::Log);
            }
            if let Some(job) = state.spare_job() {
                inbox.making.set(inbox.making.get() + 1);
                make_spare(disk.clone(), job.seq, job.ops.into(), inbox.clone());
            }
            if let Some(job) = state.copy_job() {
                inbox.making.set(inbox.making.get() + 1);
                read_copy(&disk, job, &inbox);
            }
        }
        shared.syncs.store(state.syncs(), Ordering::Relaxed);
        bound.set_durable(state.durable_bound());
        let now = state.stats();
        crate::counters::record_log_stats(&published, &now);
        published = now;
        if worked {
            continue;
        }
        if shared.stop.load(Ordering::Acquire)
            && flight.in_flight == 0
            && inbox.making.get() == 0
            && inbox.reqs.borrow().is_empty()
        {
            break;
        }
        if flight.in_flight > 0 && !armed.replace(true) {
            // The disk's next result wakes the writer.
            let (sig, armed) = (inbox.clone(), armed.clone());
            drop(disk.ready().then(move |()| {
                armed.set(false);
                sig.signal.notify();
                make_ready_future(())
            }));
        }
        let wait = if state.disk_full() { DISK_FULL_RETRY } else { IDLE };
        woke_by_timer = inbox.signal.wait(wait);
    }
    for (seq, made) in inbox.spares.borrow_mut().drain(..) {
        state.spare_done(seq, made);
    }
    // What was written without a sync (a removal, the copy of old files) is made durable.
    state.sync(0, IoOp::SyncDir { path: super::format::DIR.into() });
    let before = state.syncs();
    let _ = state.flush(&mut disk);
    for _ in before..state.syncs() {
        crate::counters::record_log_sync();
    }
    shared.syncs.store(state.syncs(), Ordering::Relaxed);
    bound.set_durable(state.durable_bound());
    crate::counters::record_log_stats(&published, &state.stats());
    WRITERS.with(|w| w.borrow_mut().remove(&log));
    let _ = stopped.send(disk.into_model());
}
