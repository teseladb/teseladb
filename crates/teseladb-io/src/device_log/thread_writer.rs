//! The writer of a device log on a thread of its own (012 FR-041), off the shards: it takes what
//! every core sent, writes it as one record with a system call that blocks until the record is
//! durable, then answers each core's syncs, as the writer on a shard does ([`super::writer`]).
//!
//! On a shard the writer waits for its reactor three times for each group: to see the cores'
//! message, to hand its write to the device and to see the write's result, each when the reactor
//! next polls between its tasks. A thread of its own waits for none: a core's message wakes it,
//! and its write returns to it. The cores' requests come through a channel without locks, which
//! wakes the thread only when it sleeps; the answers go back to each core's shard as before.
//!
//! The log's next file is made ahead, and the reads of a copy forward of the oldest file run, on
//! a thread that lives for that job, so the writer goes on meanwhile; their outcomes come back
//! through the writer's channel.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::thread;

use teseladb_devlog::state::{CopyJob, LogState};
use teseladb_raftlog::{Disk, IoDone, IoErrno, IoOp};
use teseladb_sys::process::{self, Cpus};

use super::bound::{DeviceLogConfig, LogBound};
use super::writer::{
    CopyRead, DISK_FULL_RETRY, Flight, IDLE, Req, Shared, Started, Stopped, answer, open_sinks,
};
use crate::durable_files::DurableDisk;

/// The stack of the writer's thread: the system's own for a thread, whatever the process's
/// limit says.
const STACK: usize = 8 << 20;

/// What reaches the writer's thread.
pub(crate) enum Msg {
    /// What a core asked during a turn.
    Reqs(u16, Vec<Req>),
    /// The outcome of the file made ahead, by number.
    Spare(u64, Result<(), IoErrno>),
    /// What the reads of a copy forward read, by file.
    Copy(u64, CopyRead),
    /// Nothing: it looks at whether to stop.
    Wake,
}

/// A writer started on its thread.
pub(super) struct Running {
    pub(super) started: Started,
    pub(super) mail: Sender<Msg>,
    pub(super) stopped: Receiver<Stopped>,
}

/// Recovers the log of the files under `root` on a thread of its own, free to run on `cpus`
/// (those of the thread that starts it, without them), and starts its writer there.
///
/// # Errors
///
/// The error of starting the thread, of freeing it to run on `cpus`, or of reading the log.
pub(super) fn start(
    root: PathBuf,
    cores: u16,
    cfg: DeviceLogConfig,
    (shared, bound): (Arc<Shared>, Arc<LogBound>),
    cpus: Option<Cpus>,
) -> io::Result<Running> {
    let (mail, inbox) = mpsc::channel();
    let (started_tx, started_rx) = mpsc::sync_channel::<io::Result<Started>>(1);
    let (stopped_tx, stopped_rx) = mpsc::sync_channel::<Stopped>(1);
    let own = mail.clone();
    thread::Builder::new().name("teseladb-log".into()).stack_size(STACK).spawn(move || {
        if let Some(Err(e)) = cpus.as_ref().map(process::run_on) {
            return drop(started_tx.send(Err(e)));
        }
        shared.room.store(STACK as u64, Ordering::Relaxed);
        let disk = match DurableDisk::open(root) {
            Ok(d) => d,
            Err(e) => return drop(started_tx.send(Err(e))),
        };
        run(disk, cores, cfg, (&shared, &bound), (own, inbox), &started_tx, &stopped_tx);
    })?;
    let gone = || io::Error::other("the log's writer stopped");
    let started = started_rx.recv().map_err(|_| gone())??;
    Ok(Running { started, mail, stopped: stopped_rx })
}

/// The CPU time the calling thread used, counted into the node's metrics as it grows.
#[derive(Default)]
struct CpuUsed {
    counted: u64,
}

impl CpuUsed {
    /// Counts what the thread used since the last call. A system that does not say counts
    /// nothing.
    fn count(&mut self) {
        let used = teseladb_sys::host::thread_cpu_nanos().unwrap_or(self.counted);
        crate::counters::record_log_thread_cpu(used.saturating_sub(self.counted));
        self.counted = self.counted.max(used);
    }
}

/// Runs `work` on a thread of its own named `name`, whose CPU time counts as the writer's;
/// `false`, with `work` dropped, if the system gave none.
fn aside(name: &str, work: impl FnOnce() + Send + 'static) -> bool {
    let counted = move || {
        work();
        CpuUsed::default().count();
    };
    thread::Builder::new().name(name.into()).spawn(counted).is_ok()
}

/// Runs the operations of a file made ahead on `disk`, one after another on a thread of their
/// own, and hands the outcome to the writer.
fn make_spare(mut disk: DurableDisk, seq: u64, ops: Vec<IoOp>, mail: Sender<Msg>) {
    let unmade = mail.clone();
    let making = aside("teseladb-logfile", move || {
        let made = ops.into_iter().try_for_each(|op| match disk.execute(op) {
            IoDone::Err { errno, .. } => Err(errno),
            _ => Ok(()),
        });
        let _ = mail.send(Msg::Spare(seq, made));
    });
    if !making {
        let _ = unmade.send(Msg::Spare(seq, Err(IoErrno::Io)));
    }
}

/// Runs the reads of a copy forward on `disk`, on a thread of their own, and hands what they read
/// to the writer.
fn read_copy(mut disk: DurableDisk, job: CopyJob, mail: Sender<Msg>) {
    let file = job.file;
    let unread = mail.clone();
    let reading = aside("teseladb-logcopy", move || {
        let read: CopyRead = job
            .reads
            .into_iter()
            .map(|op| {
                let (offset, len) = match &op {
                    IoOp::ReadAt { offset, len, .. } => (*offset, *len as usize),
                    _ => (0, 0),
                };
                match disk.execute(op) {
                    IoDone::Read { data: Ok(d), .. } if d.len() == len => Ok((offset, d)),
                    IoDone::Read { data: Err(errno), .. } | IoDone::Err { errno, .. } => Err(errno),
                    _ => Err(IoErrno::Io),
                }
            })
            .collect();
        let _ = mail.send(Msg::Copy(file, read));
    });
    if !reading {
        let _ = unread.send(Msg::Copy(file, Err(IoErrno::Io)));
    }
}

/// The writer: recovers the log on `disk`, tells the starter what it found, then serves the cores
/// until stopped.
fn run(
    mut disk: DurableDisk,
    cores: u16,
    cfg: DeviceLogConfig,
    (shared, bound): (&Shared, &LogBound),
    (mail, inbox): (Sender<Msg>, Receiver<Msg>),
    started: &SyncSender<io::Result<Started>>,
    stopped: &SyncSender<Stopped>,
) {
    let mut state = match LogState::recover(&mut disk, cfg.file_bytes) {
        Ok(s) => s,
        Err(e) => return drop(started.send(Err(io::Error::other(format!("raft log: {e:?}"))))),
    };
    bound.set_durable(state.durable_bound());
    // Each write ends durable, so nothing is written ahead of its group (012 FR-035).
    state.set_write_through(true);
    let (mut sinks, start) = open_sinks(&state, cores);
    let _ = started.send(Ok(start));
    // The cores that recover from this log before it tidies its files.
    let mut recovering = usize::from(cores);
    if recovering == 0 {
        state.allow_tidying();
    }
    let mut flight = Flight::default();
    let mut ops = Vec::new();
    let mut mailed: Vec<Msg> = Vec::new();
    // Files being made ahead and copies being read.
    let mut making = 0usize;
    let mut woke_by_timer = false;
    // What the writer counted into the node's metrics so far.
    let mut published = state.stats();
    let mut cpu = CpuUsed::default();
    loop {
        // The records written from here on carry the bound offered (D-172).
        state.offer_bound(bound.offered());
        mailed.extend(inbox.try_iter());
        let mut took = false;
        for msg in mailed.drain(..) {
            match msg {
                Msg::Reqs(core, reqs) => {
                    took = true;
                    for req in reqs {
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
                }
                Msg::Spare(seq, made) => {
                    making = making.saturating_sub(1);
                    state.spare_done(seq, made);
                }
                Msg::Copy(file, read) => {
                    making = making.saturating_sub(1);
                    answer(&mut sinks, state.copy_done(file, read));
                }
                Msg::Wake => {}
            }
        }
        flight.count_held(&state);
        let mut worked = took;
        // A full disk is tried again after its wait, or when something new comes.
        if took || !state.disk_full() || woke_by_timer {
            let ready = state.next(&mut disk, &mut ops);
            if state.syncing() {
                flight.group_started(&ops);
            }
            if !state.has_waiting() && !state.syncing() {
                flight.forget_taken();
            }
            shared.disk_full.store(state.disk_full(), Ordering::Release);
            worked |= !ready.is_empty() || !ops.is_empty();
            answer(&mut sinks, ready);
            // The group's write blocks until it is durable; its cores are answered as it ends.
            for op in ops.drain(..) {
                flight.handed_out();
                let done = disk.execute(op);
                let before = state.syncs();
                let ready = state.on_done(&done);
                let ended = state.syncs() != before;
                if ended {
                    crate::counters::record_log_sync();
                }
                flight.on_result(&done, ended);
                answer(&mut sinks, ready);
            }
            if let Some(job) = state.spare_job() {
                making += 1;
                make_spare(disk.another(), job.seq, job.ops, mail.clone());
            }
            if let Some(job) = state.copy_job() {
                making += 1;
                read_copy(disk.another(), job, mail.clone());
            }
        }
        shared.syncs.store(state.syncs(), Ordering::Relaxed);
        bound.set_durable(state.durable_bound());
        let now = state.stats();
        crate::counters::record_log_stats(&published, &now);
        published = now;
        cpu.count();
        woke_by_timer = false;
        if worked {
            continue;
        }
        if shared.stop.load(Ordering::Acquire) && making == 0 {
            // What came since the mail was read is served before the end.
            match inbox.try_recv() {
                Ok(msg) => {
                    mailed.push(msg);
                    continue;
                }
                Err(_) => break,
            }
        }
        let wait = if state.disk_full() { DISK_FULL_RETRY } else { IDLE };
        match inbox.recv_timeout(wait) {
            Ok(msg) => mailed.push(msg),
            Err(RecvTimeoutError::Timeout) => woke_by_timer = true,
            // The writer keeps a sender of its own for its jobs: its channel never closes.
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    // What was written without a sync (a removal, the copy of old files) is made durable.
    state.sync(0, IoOp::SyncDir { path: teseladb_devlog::format::DIR.into() });
    let before = state.syncs();
    let _ = state.flush(&mut disk);
    for _ in before..state.syncs() {
        crate::counters::record_log_sync();
    }
    shared.syncs.store(state.syncs(), Ordering::Relaxed);
    bound.set_durable(state.durable_bound());
    crate::counters::record_log_stats(&published, &state.stats());
    cpu.count();
    let _ = stopped.send(None);
}
