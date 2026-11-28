//! The task of a shard that drives its core's logic (023 FR-009): a turn takes what arrived (the
//! bytes of the core's connections, the results of its disk and of the node's device log, its
//! messages), feeds the logic, ticks it, and hands out what the logic asks for; between turns the
//! task waits on an engine timer at the logic's next deadline or until something arrives. With
//! the same inputs the logic gets the same calls in the same order as with the loop this replaces.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::pin::Pin;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use teseladb::engine::core::future::{ExceptionPtr, Future};
use teseladb::engine::core::preempt::need_preempt;
use teseladb::engine::core::reactor::yield_;
use teseladb::engine::core::temporary_buffer::TemporaryBuffer;
use teseladb::engine::core::timer::{Clock, SteadyClockType, SteadyTimePoint, Timer};
use teseladb_raftlog::IoDone;
use teseladb_types::{Nanos, NodeId};

use super::core_loop::{CoreInput, CoreLogic, REST_AFTER, REST_TICK, STOP_SETTLE_LIMIT};
use super::disk_port::CoreDisk;
use super::peers::Net;
use super::post::{CoreIo, Inbox};
use crate::IoClass;
use crate::admission::Admission;
use crate::device_log::LogPort;
use crate::file_send::FileSend;
use crate::peer::PeerMsg;
use crate::service::ServiceClass;

/// A turn this long or longer has its parts recorded: a message that reaches the shard while
/// it runs waits for its end (002 run p80b: one turn in five).
const LONG_TURN: Duration = Duration::from_micros(256);

/// The parts of a turn, in the order of [`TurnParts::spent`].
#[derive(Clone, Copy)]
enum TurnPart {
    Io,
    Log,
    Net,
    Inputs,
    Background,
    Resume,
    Tick,
    Pump,
}

/// What each part of a turn took.
struct TurnParts {
    began: Instant,
    last: Instant,
    spent: [Duration; 8],
}

impl TurnParts {
    fn start() -> TurnParts {
        let now = Instant::now();
        TurnParts { began: now, last: now, spent: [Duration::ZERO; 8] }
    }

    /// The time since the part before ended goes to `part`.
    fn end(&mut self, part: TurnPart) {
        let now = Instant::now();
        self.spent[part as usize] += now.saturating_duration_since(self.last);
        self.last = now;
    }

    /// Records the parts of a turn of [`LONG_TURN`] or more.
    fn record(&self) {
        use teseladb_stages::Stage;
        if self.last.saturating_duration_since(self.began) < LONG_TURN {
            return;
        }
        let stages = [
            Stage::TurnLongIo,
            Stage::TurnLongLog,
            Stage::TurnLongNet,
            Stage::TurnLongInputs,
            Stage::TurnLongBackground,
            Stage::TurnLongResume,
            Stage::TurnLongTick,
            Stage::TurnLongPump,
        ];
        for (stage, spent) in stages.into_iter().zip(self.spent) {
            teseladb_stages::record(stage, nanos(spent));
        }
    }
}

/// How soon a core tries again to queue WAL operations for the device log when its queue was full.
const LOG_QUEUE_RETRY: Nanos = Nanos::from_millis(1);
/// Longest wait between two looks at a stopping core's disk, so that an executor that died
/// while the core waits for it is noticed.
const STOP_SETTLE_POLL: Duration = Duration::from_millis(10);

fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Lets the shard run its other tasks. Not generic: every await of an engine future is in
/// non-generic code of this crate (see the workspace's profile).
async fn yield_now() {
    let _ = yield_().await;
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// The bytes of a file read for an answer to a node.
type FileRead = (NodeId, FileSend, Option<TemporaryBuffer<u8>>);

/// The state of a core's task.
pub(crate) struct Driver<L: CoreLogic, X: CoreDisk> {
    pub(crate) logic: L,
    pub(crate) disk: X,
    pub(crate) net: Net,
    io: Rc<CoreIo>,
    inbox: Rc<Inbox<L::Msg>>,
    log: Option<LogPort>,
    origin: Instant,
    step: Nanos,
    next_tick: Nanos,
    /// The last turn with work, or that handed something to the disk or the network.
    busy_at: Nanos,
    /// It ticks every [`REST_TICK`].
    resting: bool,
    stopped: bool,
    /// The disk can take no more operations: a stop does not wait for it.
    pub(crate) disk_gone: bool,
    /// Refuses new requests while the queue wait stays high (012 FR-029).
    admission: Admission,
    /// Background requests waiting for a turn with nothing else to do (012 FR-030), each with the
    /// instant it was queued.
    background: VecDeque<(Instant, L::Msg)>,
    inputs: Vec<(Instant, CoreInput<L::Msg>)>,
    reaped: Vec<(IoDone, IoClass)>,
    logs: Vec<(Instant, IoDone)>,
    outbox: Vec<(NodeId, PeerMsg)>,
    file_outbox: Vec<(NodeId, FileSend)>,
    /// The bytes of the answers that end with a file's (023 FR-017) read by the disk executor
    /// since the last turn: each with its node and answer, `None` when they could not be read.
    file_reads: Rc<RefCell<Vec<FileRead>>>,
    timer: Pin<Box<Timer>>,
    /// Where the timer is armed, in the core's clock.
    armed: Option<Nanos>,
    /// The bound of a background request's wait in a diagnosis run
    /// ([`super::options::BACKGROUND_AGE_ENV`]).
    background_age: Option<Duration>,
    /// The longest the logic's storage leaves its background work behind the core's messages
    /// ([`super::options::BACKGROUND_HOLD`]), and since when it does.
    background_hold: Option<Duration>,
    held_since: Option<Instant>,
    /// How long a turn hands messages to the logic before it lets the shard run its other
    /// tasks, once the engine asks for preemption, and how long it goes on with the work a turn
    /// before left: the engine's task quota (`--task-quota-ms`) unless a diagnosis run changes
    /// it ([`super::options::TURN_QUOTA_ENV`]). The quota the turn finds used up may have gone
    /// to the tasks before it, so the turn's own time counts.
    turn_quota: Duration,
}

impl<L: CoreLogic, X: CoreDisk> Driver<L, X> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        mut logic: L,
        disk: X,
        net: Net,
        io: Rc<CoreIo>,
        inbox: Rc<Inbox<L::Msg>>,
        log: Option<LogPort>,
        tick: Duration,
        origin: Instant,
    ) -> Driver<L, X> {
        let wake = io.clone();
        let timer = Box::pin(Timer::with_callback(move || wake.wake.wake()));
        // The task sends the bytes of files itself where its disk executor reads them and the
        // links to other nodes are plaintext (023 FR-017); over TLS the logic answers whole.
        logic.file_sends(disk.sends_files() && net.plaintext());
        let step = Nanos(nanos(tick));
        let now = Nanos(nanos(origin.elapsed()));
        Driver {
            logic,
            disk,
            net,
            io,
            inbox,
            log,
            origin,
            step,
            next_tick: Nanos(now.0 + step.0),
            busy_at: now,
            resting: false,
            stopped: false,
            disk_gone: false,
            admission: Admission::new(),
            background: VecDeque::new(),
            inputs: Vec::new(),
            reaped: Vec::new(),
            logs: Vec::new(),
            outbox: Vec::new(),
            file_outbox: Vec::new(),
            file_reads: Rc::default(),
            timer,
            armed: None,
            background_age: super::options::background_age(
                std::env::var(super::options::BACKGROUND_AGE_ENV).ok().as_deref(),
            ),
            background_hold: super::options::background_hold(
                std::env::var(super::options::BACKGROUND_HOLD_ENV).ok().as_deref(),
            ),
            held_since: None,
            turn_quota: super::options::turn_quota(
                std::env::var(super::options::TURN_QUOTA_ENV).ok().as_deref(),
            ),
        }
    }

    fn now(&self) -> Nanos {
        Nanos(nanos(self.origin.elapsed()))
    }

    /// Runs turns until a [`CoreInput::Stop`], then settles the logic's writes.
    pub(crate) async fn run(&mut self) {
        while !self.stopped {
            self.turn();
            if self.stopped {
                break;
            }
            self.sleep().await;
        }
        // The background requests still waiting are answered before the core goes.
        while let Some((_, m)) = self.background.pop_front() {
            let now = self.now();
            self.logic.on_message(m, now);
        }
        self.settle().await;
        self.timer.as_mut().cancel();
    }

    /// The deadline of the next turn without any input.
    fn deadline(&mut self, now: Nanos) -> Nanos {
        let mut deadline = self.next_tick;
        if let Some(d) = self.logic.next_deadline() {
            deadline = deadline.min(d);
        }
        if let Some(d) = self.net.next_deadline() {
            deadline = deadline.min(d);
        }
        // What waits for room in the log's queue is tried again soon.
        if self.log.as_mut().is_some_and(LogPort::pump) {
            deadline = deadline.min(Nanos(now.0 + LOG_QUEUE_RETRY.0));
        }
        deadline
    }

    /// Arms the timer at `at` (core clock) unless it already is.
    fn arm(&mut self, at: Nanos, now: Nanos) {
        if self.armed == Some(at) && self.timer.armed() {
            return;
        }
        let delta = i64::try_from(at.0.saturating_sub(now.0)).unwrap_or(i64::MAX);
        let until = SteadyTimePoint(SteadyClockType::now().0.saturating_add(delta));
        self.timer.as_mut().rearm(until, None);
        self.armed = Some(at);
    }

    /// Waits for the next turn: until something arrives or the deadline passes. A core with
    /// messages its last turn left, background requests, or disk results nothing will announce,
    /// only lets the shard run its other tasks.
    async fn sleep(&mut self) {
        let now = self.now();
        let deadline = self.deadline(now);
        let left = !self.inputs.is_empty() || !self.background.is_empty() || self.logic.runnable();
        if left || self.disk.ready() || deadline <= now {
            yield_now().await;
            return;
        }
        self.arm(deadline, now);
        self.io.wake.wait().await;
    }

    /// One turn.
    pub(crate) fn turn(&mut self) {
        let woke = self.now();
        // Where a long turn goes (012 FR-015): each part's end, read once a part.
        let mut parts = TurnParts::start();
        self.net.collect();
        // What the connections read goes first, as a poller's reads did.
        let mut worked = self.net.read(&mut self.logic, woke);
        parts.end(TurnPart::Net);
        self.disk.reap(&mut self.reaped);
        let file_reads = std::mem::take(&mut *self.file_reads.borrow_mut());
        worked |= !file_reads.is_empty();
        for (node, send, data) in file_reads {
            match data {
                Some(d) => self.net.send_file_bytes(node, &send, d.as_slice(), &mut self.logic),
                None => self.net.send_to(node, &send.fallback(), &mut self.logic),
            }
        }
        self.io.take_log(&mut self.logs);
        self.inbox.drain_into(&mut self.inputs);
        worked |= !self.reaped.is_empty()
            || !self.logs.is_empty()
            || !self.inputs.is_empty()
            || self.net.has_inputs()
            || !self.background.is_empty();
        if worked {
            let now = self.now();
            self.busy_at = now;
            if self.resting {
                // The rest ends with the clock part of a tick before the work, as every mark
                // comes from a wall clock read and checked then; the whole tick comes at its time.
                self.resting = false;
                self.logic.wake(now, wall_ms());
                self.next_tick = Nanos(now.0 + self.step.0);
            } else {
                self.logic.clock(now, wall_ms());
            }
        }
        let now = self.now();
        for (done, class) in std::mem::take(&mut self.reaped) {
            self.logic.on_io_done(done, class, now);
        }
        parts.end(TurnPart::Io);
        let started = Instant::now();
        for (queued, done) in std::mem::take(&mut self.logs) {
            // How long the device log's answer waited for the core (012 FR-035).
            let waited = started.saturating_duration_since(queued);
            self.admission.observe(waited, started);
            teseladb_stages::record(teseladb_stages::Stage::LogNotify, nanos(waited));
            self.logic.on_io_done(done, IoClass::Log, now);
        }
        parts.end(TurnPart::Log);
        self.net.inputs(&mut self.logic, now);
        parts.end(TurnPart::Net);
        self.take_inputs();
        parts.end(TurnPart::Inputs);
        self.run_background();
        // What the messages added to the log goes out now (012 FR-040): a write waits for it.
        self.pump_log();
        parts.end(TurnPart::Background);
        // Work the last turn left for this one (a scan that stopped at its share of a turn) goes
        // on once the shard ran its other tasks, part after part until the engine asks for the
        // shard (its tasks' quota is used up, or another shard sent it a message), a message
        // waits in the core's inbox, or the turn's own quota ends. One part a turn made a scan
        // of a collection wait for hundreds of turns: four fifths of its time (002 run p52).
        let from = Instant::now();
        while self.logic.runnable() {
            self.logic.resume(self.now(), wall_ms());
            if need_preempt() || !self.inbox.is_empty() || from.elapsed() >= self.turn_quota {
                break;
            }
        }
        parts.end(TurnPart::Resume);
        let now = self.now();
        if now >= self.next_tick {
            // How late it runs (012 FR-015): its groups' beats go out with it.
            let late = now.0.saturating_sub(self.next_tick.0);
            teseladb_stages::record(teseladb_stages::Stage::CoreTickLate, late);
            self.logic.tick(now, wall_ms());
            self.resting =
                self.logic.resting() && now.0.saturating_sub(self.busy_at.0) >= REST_AFTER.0;
            let step = if self.resting { Nanos(nanos(REST_TICK)) } else { self.step };
            self.next_tick = Nanos(self.next_tick.0 + step.0).max(Nanos(now.0 + 1));
        }
        self.net.backoffs_done(&self.logic);
        parts.end(TurnPart::Tick);
        self.hold_background();
        self.pump(now);
        parts.end(TurnPart::Pump);
        parts.record();
        if worked {
            let busy = self.now().0.saturating_sub(woke.0);
            teseladb_stages::record(teseladb_stages::Stage::CoreStep, busy);
        }
    }

    /// Tells the logic whether its storage leaves its background work for a later turn (012
    /// FR-030): while messages wait for the core, for at most its bound.
    fn hold_background(&mut self) {
        let Some(most) = self.background_hold else { return };
        let waits = !self.inbox.is_empty() || !self.inputs.is_empty();
        let held = self.held_since.map(|since| since.elapsed());
        let hold = super::options::holds_background(waits, held, most);
        self.held_since = match hold {
            true => self.held_since.or_else(|| Some(Instant::now())),
            false => None,
        };
        self.logic.hold_background(hold);
    }

    /// Hands the messages that arrived to the logic, in order, until the turn has used up its task
    /// quota (at least one): the rest wait for the next turn, which comes once the shard ran its
    /// other tasks. What the turn's messages asked of the disk, the device log and the network
    /// goes out at its end, so a turn with many messages (scans of thousands of documents among
    /// writes) no longer holds the writes it took first until it took them all.
    fn take_inputs(&mut self) {
        let from = Instant::now();
        let mut all = std::mem::take(&mut self.inputs);
        let mut inputs = all.drain(..);
        for (queued, input) in inputs.by_ref() {
            self.on_input(queued, input);
            // The quota may have gone to the tasks before the turn: the turn's own messages
            // count. A stopping core takes all, as its last turn.
            if need_preempt() && from.elapsed() >= self.turn_quota && !self.stopped {
                break;
            }
        }
        let rest: Vec<_> = inputs.collect();
        // The buffer goes back for the next turn's inputs when all were taken.
        self.inputs = if rest.is_empty() { all } else { rest };
    }

    fn on_input(&mut self, queued: Instant, input: CoreInput<L::Msg>) {
        let started = Instant::now();
        let waited = started.saturating_duration_since(queued);
        teseladb_stages::record(teseladb_stages::Stage::MailboxWait, nanos(waited));
        let overloaded = self.admission.observe(waited, started);
        let now = self.now();
        match input {
            CoreInput::App(m) if overloaded => {
                // 012 FR-029: a new request is refused before the core spends CPU on it.
                match self.logic.refuse_overloaded(m) {
                    Some(m) => self.logic.on_message(m, now),
                    None => self.admission.count_refusal(),
                }
            }
            CoreInput::App(m) => match self.logic.service_class(&m) {
                ServiceClass::Foreground => self.logic.on_message(m, now),
                ServiceClass::Background => self.background.push_back((Instant::now(), m)),
            },
            CoreInput::Stop => self.stopped = true,
        }
    }

    /// Runs one background request if nothing new waits (012 FR-030), or if the oldest one
    /// waited the bound of a diagnosis run.
    fn run_background(&mut self) {
        let Some((oldest, _)) = self.background.front() else { return };
        let others_wait = !self.inbox.is_empty() || !self.inputs.is_empty();
        if !super::options::serves_background(others_wait, oldest.elapsed(), self.background_age) {
            return;
        }
        let (queued, m) = self.background.pop_front().expect("a background request");
        // Its wait in the queue (012 FR-015).
        teseladb_stages::record(teseladb_stages::Stage::BackgroundWait, nanos(queued.elapsed()));
        let now = self.now();
        self.logic.on_message(m, now);
    }

    /// Hands the operations of the logic's log to their executor as soon as the turn took its
    /// messages (012 FR-040), ahead of the work the turn goes on with, its tick and the storage's
    /// background step, which the turn's other operations still wait for ([`Driver::pump`]).
    fn pump_log(&mut self) {
        let now = self.now();
        let (mut to_port, mut to_disk) = (false, false);
        while let Some(op) = self.logic.poll_log(now) {
            self.busy_at = now;
            if let Some(port) = self.log.as_mut().filter(|p| p.takes(&op)) {
                to_port = true;
                // Answered at once but for a sync, which the writer answers through the shard.
                if let Some(done) = port.submit(op) {
                    self.logic.on_io_done(done, IoClass::Log, now);
                }
                continue;
            }
            if !self.disk.submit(op, IoClass::Log) {
                // Nothing can be made durable any more.
                (self.stopped, self.disk_gone) = (true, true);
                return;
            }
            to_disk = true;
        }
        if let Some(port) = self.log.as_mut().filter(|_| to_port) {
            port.pump();
        }
        if to_disk && !self.disk.flush() {
            (self.stopped, self.disk_gone) = (true, true);
        }
    }

    /// Hands the logic's disk operations and frames to their executors. Anything handed out
    /// keeps the core from resting ([`REST_AFTER`]).
    fn pump(&mut self, now: Nanos) {
        let (handed, alive) = self.submit_io(now);
        if handed > 0 {
            self.busy_at = now;
        }
        if !alive {
            return;
        }
        self.logic.take_outbound(&mut self.outbox);
        if !self.outbox.is_empty() {
            self.busy_at = now;
        }
        for (node, msg) in std::mem::take(&mut self.outbox) {
            self.net.send_to(node, &msg, &mut self.logic);
        }
        self.logic.take_file_sends(&mut self.file_outbox);
        if !self.file_outbox.is_empty() {
            self.busy_at = now;
        }
        for (node, send) in std::mem::take(&mut self.file_outbox) {
            match self.disk.read_for_send(send.file, send.offset, send.len) {
                Some(read) => self.read_file(read, node, send),
                None => self.net.send_to(node, &send.fallback(), &mut self.logic),
            }
        }
    }

    /// When the bytes of `send` are read, they go to `node` with its answer in the next turn.
    fn read_file(&self, read: Future<Option<TemporaryBuffer<u8>>>, node: NodeId, send: FileSend) {
        let (reads, io) = (self.file_reads.clone(), self.io.clone());
        drop(read.then(move |data: Option<TemporaryBuffer<u8>>| {
            reads.borrow_mut().push((node, send, data));
            io.wake.wake();
            Ok::<_, ExceptionPtr>(())
        }));
    }

    /// Hands the logic's disk operations to their executor: how many, and `false` if the disk
    /// is gone.
    fn submit_io(&mut self, now: Nanos) -> (usize, bool) {
        let mut handed = 0;
        while let Some((op, class)) = self.logic.poll_io(now) {
            handed += 1;
            if let Some(port) = self.log.as_mut().filter(|p| p.takes(&op)) {
                // Answered at once but for a sync, which the writer answers through the shard.
                if let Some(done) = port.submit(op) {
                    self.logic.on_io_done(done, IoClass::Log, now);
                }
                continue;
            }
            if !self.disk.submit(op, class) {
                // Nothing can be made durable any more.
                (self.stopped, self.disk_gone) = (true, true);
                return (handed, false);
            }
        }
        if let Some(port) = self.log.as_mut() {
            port.pump();
        }
        // One submission to the device for the whole turn.
        if !self.disk.flush() {
            (self.stopped, self.disk_gone) = (true, true);
            return (handed, false);
        }
        (handed, true)
    }

    /// After a stop, hands the logic's pending writes to the disk and feeds it their results
    /// until [`CoreLogic::io_settled`], the disk is gone or [`STOP_SETTLE_LIMIT`] passes. Nothing
    /// else reaches the logic: no frame, message or tick, so it takes no new work, and no frame
    /// leaves.
    async fn settle(&mut self) {
        // The connections close now.
        self.net.close_all();
        let end = self.now().0.saturating_add(nanos(STOP_SETTLE_LIMIT));
        loop {
            let now = self.now();
            self.submit_io(now);
            self.disk.reap(&mut self.reaped);
            self.io.take_log(&mut self.logs);
            for (done, class) in std::mem::take(&mut self.reaped) {
                self.logic.on_io_done(done, class, now);
            }
            for (_, done) in std::mem::take(&mut self.logs) {
                self.logic.on_io_done(done, IoClass::Log, now);
            }
            if self.disk_gone || self.logic.io_settled() || !self.disk.alive() || now.0 >= end {
                return;
            }
            let mut at = end.min(now.0.saturating_add(nanos(STOP_SETTLE_POLL)));
            if let Some(d) = self.logic.next_deadline() {
                at = at.min(d.0);
            }
            if self.disk.ready() {
                yield_now().await;
                continue;
            }
            self.arm(Nanos(at), now);
            self.io.wake.wait().await;
        }
    }
}
