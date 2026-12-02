//! The I/O loop of [`Lsm`]: [`Lsm::poll_io`] hands out one disk operation at a time (block
//! reads first, then the flush, then the background job) and [`Lsm::on_io_done`] takes its
//! result. A full disk keeps the failed operation for a retry; any other error stops the core.
//! A flush or a compaction works in steps and yields between them (FR-030):
//! [`Lsm::poll_io_step`] does one step and says whether more is left.

use teseladb_raftlog::{DISK_FULL_RETRY, Disk, IoDone, IoErrno, IoOp};
use teseladb_types::Nanos;

use super::{Completions, Job, Lsm, Pressure, Request, Slot};
use crate::compaction::{CompactJob, JOB_TOKEN};
use crate::error::LsmError;
use crate::jobs::{FlushJob, Next};

/// The disk operations the background job takes between two flushes while memtables wait for
/// theirs: a flush lets the job go on, and the job lets the flushes go on.
pub(crate) const BG_TURN_OPS: u32 = 8;

/// What [`Lsm::poll_io_step`] gives.
#[derive(Debug)]
pub enum Polled {
    /// A disk operation to run.
    Op(IoOp),
    /// No operation yet, and background work left that waits for none: ask again (FR-030).
    More,
    /// Nothing to do until an operation ends or something is written.
    Idle,
}

/// What a step of background work ran ([`Lsm::last_step`]): whoever times the step can say which
/// work held its thread when one takes long (004 FR-030).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StepRan {
    /// A part of a memtable nobody reads was freed.
    pub bury: bool,
    /// A flush took a step.
    pub flush: bool,
    /// The background job that took a step, by its kind.
    pub job: Option<&'static str>,
    /// A flush or a job ended and its outcome was installed.
    pub install: bool,
}

impl Lsm {
    /// What the last [`Lsm::poll_io_step`] ran.
    #[must_use]
    pub fn last_step(&self) -> StepRan {
        self.step_ran
    }

    fn poll_flush(&mut self) -> Polled {
        loop {
            if self.flush_job.is_none() {
                let rotating = matches!(self.bg_job, Some(Job::Rotate(_)));
                if rotating || self.version.memtables.len() < 2 {
                    return Polled::Idle;
                }
                let mem = self.version.memtables.last().expect("a frozen memtable").clone();
                let numbers = (self.alloc_file(), self.alloc_file(), self.alloc_file());
                let job = FlushJob::new(&self.cfg, mem, numbers, self.next_file);
                self.flush_job = Some(match self.cfg.track_values {
                    true => job.tracking(self.value_track.clone()),
                    false => job,
                });
            }
            self.step_ran.flush = true;
            let job = self.flush_job.as_mut().expect("started");
            let next = job.next(&mut self.manifest);
            let written = job.take_written();
            self.keep_written(written);
            match next {
                Next::Op(op) => return Polled::Op(op),
                Next::More => return Polled::More,
                Next::Done(o) => {
                    self.flush_job = None;
                    self.step_ran.install = true;
                    self.install(*o);
                    // Another memtable waits: the background job (the one in progress, or the
                    // next) takes up to [`BG_TURN_OPS`] disk operations before the next flush
                    // starts. Each flush started as soon as the last one ended, and with
                    // memtables frozen faster than flushed (the node's relief for its log, every
                    // export and drop) no job took a step for minutes: an export stood still for
                    // 90 s and level 0 reached 534 files (lane STOR4).
                    if self.version.memtables.len() >= 2 {
                        self.bg_turn = BG_TURN_OPS;
                        return Polled::More;
                    }
                }
            }
        }
    }

    /// Whether an export is the next request and may start: the writes applied before it are in files
    /// ([`Lsm::front_ready`], which freezes the memtable that holds the last of them if it is still the active
    /// one, so that its flush runs beside the compaction).
    fn export_waits(&mut self) -> bool {
        matches!(self.requests.front(), Some(Request::Export { .. }))
            && self.front_ready() == Some(true)
    }

    /// Whether `job` is a compaction paced by the background budget that has none left now: it
    /// waits for its pace, and an export may run meanwhile.
    fn paced_out(&self, job: Option<&Job>) -> bool {
        let asked = !self.manual.is_empty() || !self.manual_compacting.is_empty();
        matches!(job, Some(Job::Compact(c))
            if !c.is_export() && !c.is_for_ingest() && !c.is_clearing() && !asked && self.budget <= 0)
    }

    fn poll_background(&mut self) -> Polled {
        loop {
            // An export does not wait for the compaction in progress (FR-028): whoever asked
            // for it serves nothing meanwhile (a range that changes core), and a compaction
            // takes seconds at its pace. No operation of the compaction is in flight here, so
            // it is set aside as it is. The export reads the current version, which still has
            // the compaction's inputs, and writes files of its own. Not when that compaction goes
            // first (`Lsm::compaction_first`): exports one after another never let it end. Nor a
            // step of a clearing, nor while one waits for the compaction set aside: an ingestion
            // waits for the clearing, and the range it brings serves nothing meanwhile.
            let compacting =
                matches!(&self.bg_job, Some(Job::Compact(c)) if !c.is_export() && !c.is_clearing());
            // A compaction that goes first still gives way to an export while it waits for its
            // pace: it spends its budget whenever it has some, and the export takes none of it
            // (lane STOR3: exports stopped 34 to 63 s behind a pressed compaction at its pace).
            // Nor a compaction that goes first, unless an export was passed over enough
            // ([`EXPORT_PASSES`](super::EXPORT_PASSES)): no export waits for good.
            let pressed = (self.compaction_first() && !self.paced_out(self.bg_job.as_ref()))
                || self.clearing_ready();
            let pressed = pressed && !self.export_due();
            if compacting && !pressed && self.parked.is_none() && self.export_waits() {
                self.parked = self.bg_job.take();
            }
            if self.bg_job.is_none() {
                let parked_paced = self.paced_out(self.parked.as_ref());
                let pressed = (self.compaction_first() && !parked_paced) || self.clearing_ready();
                let pressed = pressed && !self.export_due();
                let job = match self.parked.is_some() {
                    // Only exports run ahead of it: another compaction, an ingestion or a
                    // clearing would change the files it reads or the levels it writes to.
                    true if !pressed && self.export_waits() => self.take_request(),
                    true => self.parked.take(),
                    false => self.schedule(),
                };
                let Some(job) = job else { return Polled::Idle };
                self.count_pass(&job);
                self.bg_job = Some(job);
            }
            // The compactions the embedder asked for run now, and so does the one they wait
            // behind (007 FR-018).
            let asked = !self.manual.is_empty() || !self.manual_compacting.is_empty();
            let next = match self.bg_job.as_mut().expect("scheduled") {
                Job::Delete(s) | Job::Rotate(s) | Job::Reset(s) => s.next(),
                Job::Ingest(j) => j.next(&mut self.manifest, self.next_file, &self.version),
                Job::Compact(c) => {
                    // An export is not held back, nor a compaction asked for; a compaction for
                    // an ingestion, or a clearing's step before one, spends its own.
                    let budget = match (c.is_export(), c.is_for_ingest() || c.is_clearing()) {
                        (true, _) => None,
                        (false, true) => Some(&mut self.ingest_budget),
                        (false, false) if asked => None,
                        (false, false) => Some(&mut self.budget),
                    };
                    if budget.as_ref().is_some_and(|b| **b <= 0) {
                        return Polled::Idle;
                    }
                    match c.next(&mut self.manifest, &mut self.next_file) {
                        Ok(n) => {
                            if let (Next::Op(op), Some(budget)) = (&n, budget) {
                                let cost = CompactJob::takes_budget(op);
                                *budget -= i64::try_from(cost).unwrap_or(i64::MAX);
                                if c.is_for_ingest() {
                                    self.counters.ingest_compaction_bytes += cost;
                                }
                            }
                            n
                        }
                        Err(e) => {
                            self.reader.failure.get_or_insert(e);
                            return Polled::Idle;
                        }
                    }
                }
            };
            if matches!(next, Next::Op(_)) {
                self.count_job_op();
            }
            self.step_ran.job = self.bg_job.as_ref().map(|job| match job {
                Job::Delete(_) => "delete",
                Job::Rotate(_) => "rotate",
                Job::Reset(_) => "reset",
                Job::Ingest(_) => "ingest",
                Job::Compact(c) if c.is_export() => "export",
                Job::Compact(_) => "compact",
            });
            let written = match self.bg_job.as_mut() {
                Some(Job::Compact(c)) => c.take_written(),
                _ => Vec::new(),
            };
            self.keep_written(written);
            match next {
                Next::Op(op) => return Polled::Op(op),
                Next::More => return Polled::More,
                Next::Done(o) => {
                    self.bg_job = None;
                    self.step_ran.install = true;
                    self.install(*o);
                    // Its turn after a flush is over: the next flush goes before another job.
                    if std::mem::take(&mut self.bg_turn) > 0 {
                        return Polled::More;
                    }
                }
            }
        }
    }

    /// Counts a disk operation of the background job for the request it serves ([`RequestTimes`](super::RequestTimes)):
    /// an export, an ingestion or the compaction that makes room for it count for the request that started last, the
    /// steps of the clearings and their resets for the clearings that take them.
    fn count_job_op(&mut self) {
        let clearing = match &self.bg_job {
            Some(Job::Compact(c)) if c.is_clearing() => true,
            Some(Job::Reset(_)) => true,
            Some(Job::Compact(c)) if c.is_export() || c.is_for_ingest() => false,
            Some(Job::Ingest(_)) => false,
            _ => return,
        };
        if !clearing {
            if let Some(r) = self.running.last_mut() {
                r.ops = r.ops.saturating_add(1);
            }
            return;
        }
        let ids: Vec<u64> = match &self.bg_job {
            Some(Job::Reset(_)) => self.running.last().map(|r| r.id).into_iter().collect(),
            _ => self.stepping_ids(),
        };
        for r in self.running.iter_mut().filter(|r| ids.contains(&r.id)) {
            r.ops = r.ops.saturating_add(1);
        }
    }

    /// Leaves in the block cache the data blocks a flush or a compaction just wrote, as they
    /// wrote them (FR-048): the first read of each then asks the disk for nothing.
    fn keep_written(&mut self, written: Vec<crate::jobs::Written>) {
        for (file, block, payload) in written {
            self.reader.keep_written(file, block, payload);
        }
        self.drop_unwanted_values();
    }

    /// Takes out of both caches the blocks of value files whose value no read of today wants
    /// any more: a flush wrote a newer version of their key (FR-052). A read below that
    /// version asks the disk for the block, as for any other the cache does not hold.
    fn drop_unwanted_values(&mut self) {
        let track = &self.value_track;
        let dropped = track.lock().take_dropped();
        for (file, block) in dropped {
            self.reader.drop_value_block(file, block);
            self.counters.value_blocks_dropped += 1;
        }
    }

    /// The next disk operation, if any (`now` paces compactions and disk-full retries). A job
    /// that yields goes on at once: whoever drives the LSM this way (tests, the simulator, the
    /// recovery tools) serves nothing between two of its steps.
    pub fn poll_io(&mut self, now: Nanos) -> Option<IoOp> {
        loop {
            match self.poll_io_step(now) {
                Polled::Op(op) => return Some(op),
                Polled::More => {}
                Polled::Idle => return None,
            }
        }
    }

    /// As [`Lsm::poll_io`], with at most one step of background work (FR-030): a core asks once
    /// a turn and serves its requests between two steps.
    pub fn poll_io_step(&mut self, now: Nanos) -> Polled {
        self.clock = now;
        self.step_ran = StepRan {
            bury: !self.graveyard.is_empty() || !self.tearing.is_empty(),
            ..StepRan::default()
        };
        self.bury();
        if let Some(op) = self.reader.pop_op() {
            self.counters.ops_by_slot[0] += 1;
            return Polled::Op(op);
        }
        if self.reader.failure.is_some() || self.inflight.is_some() {
            return Polled::Idle;
        }
        if self.full_until.is_some_and(|until| now < until) {
            return Polled::Idle;
        }
        self.refill(now);
        if let Some((slot, op)) = self.retry.take() {
            self.full_until = None;
            self.inflight = Some((slot, op.clone()));
            return Polled::Op(op);
        }
        // Its flushes and compactions wait for the core's messages, unless they press.
        self.held = self.hold && self.pressure() == Pressure::Normal;
        if self.held {
            return Polled::Idle;
        }
        // The background job has its turn between two flushes; one that waits (for its budget)
        // gives it back.
        // A new job starts in that turn only when one is asked for or level 0 slows the writers:
        // an ordinary compaction waits for the memtables, as before.
        if self.bg_turn > 0 {
            let waits = self.bg_job.is_some()
                || self.compaction_first()
                || self.clearing_ready()
                || self.front_ready() == Some(true);
            if !waits {
                self.bg_turn = 0;
            }
        }
        if self.bg_turn > 0 {
            match self.poll_background() {
                Polled::Op(op) => {
                    self.bg_turn = self.bg_turn.saturating_sub(1);
                    return self.hand_out(Slot::Background, op);
                }
                Polled::More => return Polled::More,
                Polled::Idle => self.bg_turn = 0,
            }
        }
        match self.poll_flush() {
            Polled::Op(op) => return self.hand_out(Slot::Flush, op),
            Polled::More => return Polled::More,
            Polled::Idle => {}
        }
        match self.poll_background() {
            Polled::Op(op) => return self.hand_out(Slot::Background, op),
            Polled::More => return Polled::More,
            Polled::Idle => {}
        }
        // A rotation that just ended may have held a flush back.
        match self.poll_flush() {
            Polled::Op(op) => self.hand_out(Slot::Flush, op),
            rest @ (Polled::More | Polled::Idle) => rest,
        }
    }

    /// Whether `op`, given by [`Lsm::poll_io_step`], is background work (a flush or a job such
    /// as a compaction, with its reads) rather than a block read for a client: the executor caps
    /// the background's bandwidth while the clients' reads wait (012 FR-028). The clients' reads
    /// are the only operations with a token of their own; the jobs read with [`JOB_TOKEN`].
    pub fn is_background(&self, op: &IoOp) -> bool {
        !matches!(op, IoOp::ReadAt { token, .. } if *token != JOB_TOKEN)
    }

    /// Notes operation `op` of `slot` as the one in flight and gives it.
    fn hand_out(&mut self, slot: Slot, op: IoOp) -> Polled {
        let i = match slot {
            Slot::Flush => 1,
            Slot::Background => 2,
        };
        self.counters.ops_by_slot[i] += 1;
        self.inflight = Some((slot, op.clone()));
        Polled::Op(op)
    }

    /// Takes the result of an operation from [`Lsm::poll_io`].
    pub fn on_io_done(&mut self, done: IoDone, now: Nanos) -> Completions {
        match done {
            IoDone::Read { token: JOB_TOKEN, data } => {
                self.inflight = None;
                match &mut self.bg_job {
                    Some(Job::Compact(c)) => {
                        if let Err(e) = c.on_read(data) {
                            self.reader.failure.get_or_insert(e);
                        }
                    }
                    Some(Job::Ingest(j)) => j.on_read(data),
                    _ => unreachable!("only compactions and ingestions read with the job token"),
                }
            }
            IoDone::Read { token, data } => {
                self.reader.on_read(token, data);
            }
            IoDone::Ok(_) => self.inflight = None,
            IoDone::Err { op: IoOp::ReadAt { token: JOB_TOKEN, .. }, errno } => {
                self.inflight = None;
                self.reader.failure.get_or_insert(LsmError::Stopped(errno));
            }
            IoDone::Err { op: IoOp::ReadAt { token, .. }, errno } => {
                self.reader.on_read(token, Err(errno));
            }
            IoDone::Err { errno, .. } => {
                let failed = self.inflight.take();
                if errno == IoErrno::NoSpace {
                    self.retry = failed;
                    self.full_until = Some(now + DISK_FULL_RETRY);
                } else {
                    self.reader.failure.get_or_insert(LsmError::Stopped(errno));
                }
            }
        }
        std::mem::take(&mut self.done)
    }

    /// What finished inside [`Lsm::poll_io`] since the last [`Lsm::on_io_done`] (a job whose last
    /// step needs no I/O, such as an export): an embedder that runs the I/O itself calls it after
    /// `poll_io`, or an idle LSM keeps those completions.
    pub fn take_completions(&mut self) -> Completions {
        std::mem::take(&mut self.done)
    }

    /// Runs every pending operation on `disk` (tests, the simulator and recovery tools).
    pub fn run_io(&mut self, disk: &mut dyn Disk, now: Nanos) -> Completions {
        let mut all = std::mem::take(&mut self.done);
        while let Some(op) = self.poll_io(now) {
            let done = disk.execute(op);
            all.extend(self.on_io_done(done, now));
        }
        all.extend(std::mem::take(&mut self.done));
        all
    }
}
