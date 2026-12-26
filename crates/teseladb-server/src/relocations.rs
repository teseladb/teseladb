//! Core changes of a core's ranges (007 FR-011, plan «Cambio de núcleo», `CoreRelocate.tla`).
//! Group 0 records the intent (`RelocateRange`); then, on every node:
//!
//! 1. The range's leader proposes `Relocate` with the target core and the intent.
//! 2. A replica that applies it on another core than the target goes on applying there while
//!    its core exports the range's two intervals (local keys and data) as SST files, from the
//!    state of its last applied entry, which names the target core already
//!    ([`MultiRaftCore::capture_export`]), and reads them. It stops at its cut
//!    ([`RangeSm::halted`]): a repeat of `Relocate` that the leader proposes once it has its
//!    files, a step after its host stopped proposing writes, or on its own if it does not lead.
//!    Its core then stops the group and takes its Raft state, the state of the export and the
//!    entries of its log past it ([`MultiRaftCore::export_group_from`]), and hands all that to
//!    the target core of the node ([`RelocateMsg::Handover`]). A replica that stopped without
//!    an export (opened with a state that names another core, a snapshot, a second `Relocate`
//!    before its files) exports stopped, with its state as it is
//!    ([`MultiRaftCore::export_group`]).
//! 3. The target core writes the files, ingests them with the state's index as the range's
//!    flushed index and writes the group whole to its log ([`MultiRaftCore::import_group`]). Once
//!    that is durable it says so ([`RelocateMsg::Imported`]) and the node's [`Hosting`] lists it.
//! 4. The old core removes its group, its log and the range's data from its LSM. Once the removal
//!    is durable it leaves the node's [`Hosting`], and the target core opens its copy as a
//!    recovered group (`Replicas::open`): two copies never run.
//! 5. The leader, once it runs on the target core, completes the change in Group 0
//!    (`CompleteRelocate`), which gives the descriptor the new core.
//!
//! After a restart the old copy, whose state says the range moved, hands it over again; a copy
//! imported and not started is not opened while another core holds the range, and is dropped
//! when the hand-over comes again ([`teseladb_range::relocate::step`]). A target core that cannot take a
//! hand-over says so ([`RelocateMsg::Failed`]) and the old core opens its group again to hand it
//! over anew.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use teseladb_hlc::Hlc;
use teseladb_lsm::{FileRef, Lsm, LsmError, RequestTimes};
use teseladb_meta::command::Group0Command;
use teseladb_multiraft::{Durable, ExportBase, GroupImport, MultiRaftCore, OpError, StateMachine};
use teseladb_raft::Role;
use teseladb_raftlog::{FileId, IoDone, IoOp};
use teseladb_range::command::Command;
use teseladb_range::host::RangeHost;
use teseladb_range::sm::RangeSm;
use teseladb_range::snapshot::write_ops;
use teseladb_types::{GroupId, Nanos};

use crate::coresm::CoreSm;
use crate::hosting::Hosting;
use crate::ranges::Replicas;

/// Pause between two sends of the same proposal or Group 0 command.
pub const RESEND_EVERY: Nanos = Nanos::from_millis(500);
/// How often a core looks for the replicas whose move is over in Group 0 and that still go on
/// applying on it ([`Relocations::cut_over`]): it walks the core's replicas.
const OVER_EVERY: Nanos = Nanos::from_millis(100);
/// The steps of a range's move away from a core, as [`Relocations::stage`] names them.
pub const STAGES: [&str; 9] = [
    "exporting",
    "exporting-running",
    "reading",
    "reading-running",
    "read",
    "read-running",
    "sent",
    "imported",
    "retiring",
];
/// File identifiers of this module on the core's disk thread: past the transfers' and below the
/// LSM's (from `0x8000_0000`).
const FILE_BASE: u32 = 0x7fff_0000;
/// Identifiers this module cycles through.
const FILE_SPAN: u32 = 0x0000_ffff;
/// The newest mark: an export carries every version.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };

/// The steps of core changes that began on this node's cores (a range leaves a core, or arrives on one), and those
/// that ended (handed over, imported), since the node started.
static MOVES_BEGUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MOVES_ENDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts the step `msg` of a core change ([`range_moves`]).
fn count_move(msg: &str) {
    let counter = match msg {
        "a range leaves this core: exporting it"
        | "a range leaves this core: exporting it while it runs"
        | "a range arrives on this core: writing its files" => &MOVES_BEGUN,
        "a range leaves this core: handed over" | "a range arrived on this core: imported" => {
            &MOVES_ENDED
        }
        _ => return,
    };
    counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The steps of core changes of the ranges of this node that began and that ended since it started (each change has
/// two of each: its leaving core's and its arriving core's): a test waits until they are equal and stay so, that is,
/// until no range moves between the node's cores.
pub fn range_moves() -> (u64, u64) {
    let load =
        |counter: &std::sync::atomic::AtomicU64| counter.load(std::sync::atomic::Ordering::Relaxed);
    (load(&MOVES_BEGUN), load(&MOVES_ENDED))
}
/// Disk operations of this module in the disk thread's queue at most (007 FR-011): what a core
/// asks of its disk meanwhile, an append to its log or a block for a read, waits behind four
/// of them and not behind every file of a hand-over.
const MAX_IN_FLIGHT: usize = 4;

/// A range's local keys and data intervals.
type Intervals = Vec<(Vec<u8>, Vec<u8>)>;

/// What a core hands over of a range to another core of its node.
#[derive(Debug)]
pub struct Handover {
    /// The range.
    pub group: GroupId,
    /// The core that hands it over.
    pub from: u16,
    /// Its Raft state, its state and the entries past it; `None` for a range born from a cut
    /// that never started on that core (007 FR-040): its files hold all of it, and the
    /// target core starts it from them as its parent's core would have.
    pub imp: Option<GroupImport>,
    /// Its local keys and data intervals.
    pub intervals: Intervals,
    /// The SST files of those intervals the export wrote, when the cores do not share a file
    /// system.
    pub files: Vec<Vec<u8>>,
    /// The files the export linked whole, with their history files (004 FR-033), and where the
    /// cores share a file system the files it wrote too: the target core ingests them where
    /// they are.
    pub linked: Vec<FileRef>,
}

/// A message of a core change between two cores of a node.
#[derive(Debug)]
pub enum RelocateMsg {
    /// From the old core to the target core.
    Handover(Box<Handover>),
    /// From the target core: the range is written whole to its log.
    Imported {
        /// The range.
        group: GroupId,
    },
    /// From the target core: it could not take the hand-over.
    Failed {
        /// The range.
        group: GroupId,
    },
}

/// What the old core does with a range it hands over.
enum Out {
    /// Its intervals are being exported: the LSM jobs left and the files so far. `at` is the
    /// index the copy had applied when the export was asked for: the files hold that state.
    Exporting { target: u16, jobs: Vec<u64>, files: Vec<FileRef>, at: u64 },
    /// The exported files are being read.
    /// The files linked whole are kept apart, unread (004 FR-033).
    Reading {
        target: u16,
        refs: Vec<FileRef>,
        data: Vec<Option<Vec<u8>>>,
        failed: bool,
        at: u64,
        linked: Vec<FileRef>,
    },
    /// Read whole: it goes once the group closes, if its copy still holds the state `at`.
    Read { target: u16, files: Vec<Vec<u8>>, at: u64, linked: Vec<FileRef> },
    /// Handed over: waits for the import.
    Sent { intervals: Intervals },
    /// Imported by the target core: its group goes.
    Imported { intervals: Intervals },
    /// Its removal is on its way to the disk.
    Retiring { intervals: Intervals },
}

/// An export taken of a range while its replica went on applying (007 FR-011): the state it
/// starts from and the intervals exported.
struct Ahead {
    base: ExportBase,
    intervals: Intervals,
}

/// What the target core does with a range handed to it.
enum In {
    /// An imported copy from before a restart is being removed first.
    Dropping(Box<Handover>),
    /// The files are being written: the writes left.
    Writing { h: Box<Handover>, refs: Vec<FileRef>, left: usize, failed: bool },
    /// The intervals are being cleared before the ingestion.
    Clearing { h: Box<Handover>, refs: Vec<FileRef>, job: u64 },
    /// The files are being ingested.
    Ingesting { h: Box<Handover>, refs: Vec<FileRef>, job: u64 },
    /// The group is being written to the log.
    Importing { from: u16 },
}

/// What a disk operation of this module is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tag {
    /// Reading file `i` of the export of `g`.
    Read { g: GroupId, i: usize },
    /// Writing the files handed over for `g`.
    Write(GroupId),
    /// Closing or removing what is no longer needed.
    Cleanup,
}

/// The core changes of one core.
pub struct Relocations {
    core: u16,
    dir: PathBuf,
    hosting: Hosting,
    /// Group 0's intents: the target core and the intent, by range.
    intents: BTreeMap<GroupId, (u16, u64)>,
    out: BTreeMap<GroupId, Out>,
    /// The exports of `out` taken while their range still ran.
    ahead: BTreeMap<GroupId, Ahead>,
    /// Ranges whose export could not be taken ahead: they stop first and export then.
    cold: BTreeSet<GroupId>,
    /// Ranges whose leader here proposes `Relocate`, or is about to: it proposes no more writes.
    closing: BTreeSet<GroupId>,
    /// Ranges exported while they ran whose replica a step of this module already saw stopped.
    stopped: BTreeSet<GroupId>,
    inbound: BTreeMap<GroupId, In>,
    msgs: Vec<(u16, RelocateMsg)>,
    group0: Vec<Group0Command>,
    ops: VecDeque<(IoOp, Tag)>,
    /// What each operation in flight is for, in order.
    inflight: VecDeque<Tag>,
    next_file: u32,
    next_name: u64,
    resend_at: BTreeMap<GroupId, Nanos>,
    /// The node's cores share one file system: a range that leaves hands over its whole files
    /// as hard links (004 FR-033, D-167).
    link: bool,
    /// When this core next looks for replicas whose move is over ([`OVER_EVERY`]).
    over_at: Nanos,
    /// The ranges of `out` born here from a cut for another core, which never started here
    /// (007 FR-040), with their target core and intervals: their files go without a
    /// group.
    born: BTreeMap<GroupId, (u16, Intervals)>,
    /// Those that their target core took, with their intervals: this core drops them once
    /// Group 0 has the range on that core, when the target core's copy is in its log.
    born_sent: BTreeMap<GroupId, Intervals>,
    /// How long the LSM's requests that ended waited and ran, by identifier, until the step
    /// they belong to tells them (lane STOR4).
    times: BTreeMap<u64, RequestTimes>,
    /// The times of the exports of each range of `out` that ended so far.
    export_times: BTreeMap<GroupId, Vec<RequestTimes>>,
    /// Ranges Group 0 moves to this core whose keys this core's LSM still holds something of
    /// (a drop's tombstone, an earlier copy): the clearing asked for them before their hand-over
    /// comes, by range: the clearing while it runs, `None` once it ended
    /// ([`Relocations::clear_ahead`]).
    clearing_ahead: BTreeMap<GroupId, Option<u64>>,
    /// The groups whose removal reached the disk that no move between cores asked for: those of
    /// replicas removed from their range (FR-041), for [`Relocations::take_removed`].
    removed: Vec<GroupId>,
}

/// The times of `jobs` in a log attribute: per job, milliseconds queued behind other requests,
/// waiting at the head of the queue (its flush, the job in progress), running, and its disk
/// operations and input files.
fn times_attr(jobs: &[RequestTimes]) -> String {
    let one = |t: &RequestTimes| {
        format!(
            "[{},{},{},{},{}]",
            t.queued.as_millis(),
            t.waited.as_millis(),
            t.ran.as_millis(),
            t.ops,
            t.inputs
        )
    };
    let all: Vec<String> = jobs.iter().map(one).collect();
    format!("[{}]", all.join(","))
}

/// The removals of the names of `linked` files, of their history files and of their value files
/// (004 FR-034), each name once: files share value files.
fn unlink(linked: &[FileRef]) -> impl Iterator<Item = IoOp> + '_ {
    let names: std::collections::BTreeSet<&std::path::PathBuf> =
        linked.iter().flat_map(FileRef::paths).collect();
    names.into_iter().map(|path| IoOp::Remove { path: path.clone() })
}

/// The state machine of range `g` on this core.
fn range_sm(core: &MultiRaftCore<CoreSm>, g: GroupId) -> Option<&RangeSm> {
    core.state_machine(g).and_then(CoreSm::range)
}

/// Whether a replica applied the `Relocate` of `moved` (target core and intent) and goes on
/// applying on its core until its cut (007 FR-011).
fn goes_on(sm: &RangeSm, moved: (u16, u64)) -> bool {
    sm.relocated() == Some(moved) && !sm.halted()
}

/// Whether the leader of `g` applied an entry of its own term: what the terms before left in
/// its log is applied then, a `Relocate` among it.
fn settled(core: &MultiRaftCore<CoreSm>, g: GroupId) -> bool {
    let (Some(st), Some(log)) = (core.status(g), core.store().group(g)) else { return false };
    log.term(st.applied) == Some(st.hard_state.term)
}

impl Relocations {
    /// The core changes of core `core`, with its files under `dir` and the node's `hosting`.
    pub fn new(core: u16, dir: PathBuf, hosting: Hosting) -> Relocations {
        Relocations {
            core,
            dir,
            hosting,
            intents: BTreeMap::new(),
            out: BTreeMap::new(),
            ahead: BTreeMap::new(),
            cold: BTreeSet::new(),
            closing: BTreeSet::new(),
            stopped: BTreeSet::new(),
            inbound: BTreeMap::new(),
            msgs: Vec::new(),
            group0: Vec::new(),
            ops: VecDeque::new(),
            inflight: VecDeque::new(),
            next_file: 0,
            next_name: 0,
            resend_at: BTreeMap::new(),
            link: false,
            over_at: Nanos::ZERO,
            born: BTreeMap::new(),
            born_sent: BTreeMap::new(),
            times: BTreeMap::new(),
            export_times: BTreeMap::new(),
            clearing_ahead: BTreeMap::new(),
            removed: Vec::new(),
        }
    }

    /// The groups whose removal reached the disk that no move between cores asked for, since the
    /// last call.
    pub fn take_removed(&mut self) -> Vec<GroupId> {
        std::mem::take(&mut self.removed)
    }

    /// Whether a move between cores of range `g` involves this core: its export, hand-over,
    /// import or clearing.
    pub fn handles(&self, g: GroupId) -> bool {
        self.out.contains_key(&g)
            || self.inbound.contains_key(&g)
            || self.ahead.contains_key(&g)
            || self.born.contains_key(&g)
            || self.born_sent.contains_key(&g)
            || self.clearing_ahead.contains_key(&g)
    }

    /// Keeps the times of the LSM's requests that ended, for the steps that tell them; those of
    /// requests that are not this module's go once a few thousand are kept.
    pub fn note_times(&mut self, times: &[RequestTimes]) {
        const KEPT: usize = 4096;
        self.times.extend(times.iter().map(|t| (t.id, *t)));
        while self.times.len() > KEPT {
            self.times.pop_first();
        }
    }

    /// The times of request `id`, taken.
    fn times_of(&mut self, id: u64) -> Vec<RequestTimes> {
        self.times.remove(&id).into_iter().collect()
    }

    /// [`Relocations::told`] with the times of the LSM's jobs of the step.
    fn told_times(&self, msg: &str, g: GroupId, other: u16, jobs: &[RequestTimes]) {
        count_move(msg);
        let attr = format!(
            "{{\"range\":{},\"core\":{},\"other\":{other},\"jobs\":{}}}",
            g.0,
            self.core,
            times_attr(jobs)
        );
        crate::log::defer_at(
            crate::log::Level::Info,
            crate::log::Pending { id: 0, msg: msg.to_owned(), attr },
        );
    }

    /// The core changes hand over whole files as hard links: the node's cores share one file
    /// system (004 FR-033).
    #[must_use]
    pub fn linking(self) -> Relocations {
        Relocations { link: true, ..self }
    }

    /// Exports `[start, end)` at `mark` into `dir`, linking the whole files when the cores share
    /// a file system.
    fn export(
        &self,
        lsm: &RefCell<Lsm>,
        (start, end): (&[u8], &[u8]),
        mark: Hlc,
        dir: &Path,
    ) -> u64 {
        let dir = dir.to_path_buf();
        match self.link {
            true => lsm.borrow_mut().export_linked(start, end, mark, dir),
            false => lsm.borrow_mut().export(start, end, mark, dir),
        }
    }

    /// Lets go of what this core has of the hand-over of `g`: the names it linked go.
    fn drop_out(&mut self, g: GroupId) {
        self.export_times.remove(&g);
        let linked = match self.out.remove(&g) {
            Some(Out::Reading { linked, .. } | Out::Read { linked, .. }) => linked,
            _ => return,
        };
        self.ops.extend(unlink(&linked).map(|op| (op, Tag::Cleanup)));
    }

    /// Group 0's core changes in progress.
    pub fn set_intents(&mut self, intents: &BTreeMap<GroupId, (u16, u64)>) {
        self.intents = intents.clone();
        let leaves = |g: &GroupId| intents.get(g).is_some_and(|(target, _)| *target != self.core);
        self.closing.retain(leaves);
        self.cold.retain(leaves);
    }

    /// The ranges this core's leaders propose no more writes for: those whose cut they propose,
    /// from the step before the proposal, so that every write proposed before it is applied on
    /// this core and none goes into the log behind it (H-025). Until then a range that leaves
    /// goes on taking writes while it is exported (H-059); a replica that stopped proposes none
    /// either, whoever proposed its cut.
    pub fn leaving(&self) -> impl Iterator<Item = GroupId> + '_ {
        self.closing.iter().copied()
    }

    /// Messages for other cores of the node, with their core.
    pub fn take_msgs(&mut self) -> Vec<(u16, RelocateMsg)> {
        std::mem::take(&mut self.msgs)
    }

    /// A message for core `to` that could not leave: it goes with the next ones.
    pub fn requeue(&mut self, to: u16, msg: RelocateMsg) {
        self.msgs.push((to, msg));
    }

    /// The other core of the node that holds range `g`, if exactly one core holds it and it is
    /// not this one.
    pub fn holder(&self, g: GroupId) -> Option<u16> {
        self.hosting.single(g).filter(|c| *c != self.core)
    }

    /// The step of the move of range `g` away from this core, as `admin ranges` names it
    /// (`None`: it is not leaving): `exporting`, `reading`, `read`, `sent`, `imported` or
    /// `retiring`, with `-running` while its replica goes on applying (an export taken ahead).
    pub fn stage(&self, g: GroupId) -> Option<&'static str> {
        let running = usize::from(self.ahead.contains_key(&g));
        let i = match self.out.get(&g)? {
            Out::Exporting { .. } => running,
            Out::Reading { .. } => 2 + running,
            Out::Read { .. } => 4 + running,
            Out::Sent { .. } => 6,
            Out::Imported { .. } => 7,
            Out::Retiring { .. } => 8,
        };
        STAGES.get(i).copied()
    }

    /// Group 0 commands for core 0.
    pub fn take_group0(&mut self) -> Vec<Group0Command> {
        std::mem::take(&mut self.group0)
    }

    /// A step of a core change in the node's log, with the other core: the range serves nothing
    /// between its export and its start on the target core, and the log says how long each step
    /// took.
    fn told(&self, msg: &str, g: GroupId, other: u16) {
        count_move(msg);
        crate::log::defer_at(
            crate::log::Level::Info,
            crate::log::Pending {
                id: 0,
                msg: msg.to_owned(),
                attr: format!("{{\"range\":{},\"core\":{},\"other\":{other}}}", g.0, self.core),
            },
        );
    }

    /// [`Relocations::told`] of an export, with the requests its LSM had queued when it was
    /// asked (exports, ingestions, clearings): the log tells how long each export waited and
    /// behind what (lane STOR3).
    fn told_queued(&self, msg: &str, g: GroupId, other: u16, (e, i, c): (usize, usize, usize)) {
        count_move(msg);
        let core = self.core;
        let attr = format!(
            "{{\"range\":{},\"core\":{core},\"other\":{other},\"queued\":[{e},{i},{c}]}}",
            g.0
        );
        crate::log::defer_at(
            crate::log::Level::Info,
            crate::log::Pending { id: 0, msg: msg.to_owned(), attr },
        );
    }

    fn file_id(&mut self) -> FileId {
        let id = FileId(FILE_BASE + self.next_file % FILE_SPAN);
        self.next_file = self.next_file.wrapping_add(1);
        id
    }

    fn name(&mut self, what: &str, g: GroupId) -> PathBuf {
        self.next_name += 1;
        self.dir.join(format!("{what}-{}-{}", g.0, self.next_name))
    }

    fn may(&mut self, g: GroupId, now: Nanos) -> bool {
        if self.resend_at.get(&g).is_some_and(|at| now < *at) {
            return false;
        }
        self.resend_at.insert(g, now + RESEND_EVERY);
        true
    }

    /// Moves the core changes: the durable steps, the hand-overs of the ranges that moved away
    /// and the leaders' proposals and completions.
    pub fn step(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        host: &mut RangeHost,
        replicas: &mut Replicas,
        lsm: &RefCell<Lsm>,
        now: Nanos,
    ) {
        for d in core.take_durable() {
            self.durable(replicas, lsm, d);
        }
        // An export taken ahead that was given up, or left, lets go of the log it held.
        let over = |o: Option<&Out>| {
            !matches!(o, Some(Out::Exporting { .. } | Out::Reading { .. } | Out::Read { .. }))
        };
        let gone: Vec<GroupId> =
            self.ahead.keys().filter(|g| over(self.out.get(g))).copied().collect();
        for g in gone {
            self.ahead.remove(&g);
            self.stopped.remove(&g);
            core.release_export(g);
        }
        let halted: Vec<(GroupId, u16, Intervals, u64)> = replicas
            .open_groups()
            .filter(|g| !self.out.contains_key(g))
            .filter_map(|g| range_sm(core, g).map(|sm| (g, sm)))
            .filter(|(_, sm)| sm.halted())
            .filter_map(|(g, sm)| {
                sm.relocated().map(|(t, _)| (g, t, sm.intervals(), sm.applied_index()))
            })
            .collect();
        // A halted replica is a running copy whose state moves it to another core: it is handed
        // over (`relocate::step` gives `Hand`).
        for (g, target, intervals, at) in halted {
            let dir = self.name("out", g);
            let queued = lsm.borrow().queued();
            let jobs = intervals
                .iter()
                .map(|(start, end)| self.export(lsm, (start, end), NEWEST, &dir))
                .collect();
            self.out.insert(g, Out::Exporting { target, jobs, files: Vec::new(), at });
            self.told_queued("a range leaves this core: exporting it", g, target, queued);
        }
        self.clear_ahead(core, replicas, lsm);
        self.export_born(replicas, lsm);
        self.drop_born(replicas, lsm);
        self.export_ahead(core, replicas, lsm);
        self.cut(core, replicas, now);
        self.send_read(core, host, replicas);
        self.retire(core, replicas);
        self.lead(core, host, replicas, now);
        replicas.set_arriving(self.inbound.keys().copied());
    }

    /// A replica that applied `Relocate` to another core and goes on applying exports the range
    /// meanwhile (FR-011, H-059 of the native tests): the state at its last applied entry, which
    /// names the new core already, the versions up to that entry's mark, and the log held from
    /// there. It stops at its cut and hands the files over with the entries applied since, which
    /// the new core applies. A range that stopped first was served by no one during its export
    /// and its import where it has a single voter: 0,25 to 1,2 s in the sustained load.
    fn export_ahead(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        replicas: &Replicas,
        lsm: &RefCell<Lsm>,
    ) {
        let due: Vec<(GroupId, (u16, u64))> = self
            .intents
            .iter()
            .filter(|(g, (target, _))| *target != self.core && !self.out.contains_key(g))
            .filter(|(g, _)| !self.cold.contains(g) && replicas.is_open(**g))
            .map(|(g, i)| (*g, *i))
            .collect();
        for (g, (target, intent)) in due {
            let moved = (target, intent);
            let Some(sm) = range_sm(core, g).filter(|sm| goes_on(sm, moved)) else { continue };
            let intervals = sm.intervals();
            let Ok(base) = core.capture_export(g) else {
                self.cold.insert(g);
                continue;
            };
            // Up to the mark of its last entry: what later entries write of the range's own
            // state is above it, and the new core writes it as it applies them.
            let (dir, mark) = (self.name("out", g), base.mark);
            let queued = lsm.borrow().queued();
            let jobs = intervals
                .iter()
                .map(|(start, end)| self.export(lsm, (start, end), mark, &dir))
                .collect();
            self.out.insert(g, Out::Exporting { target, jobs, files: Vec::new(), at: base.index });
            self.ahead.insert(g, Ahead { base, intervals });
            let msg = "a range leaves this core: exporting it while it runs";
            self.told_queued(msg, g, target, queued);
        }
    }

    /// The ranges born here from a cut that Group 0 moves to another core before they started
    /// (007 FR-040): their two intervals, as the cut left them in this core's LSM, are
    /// exported once and go to that core without a group, which starts the range from them.
    /// Nothing writes them meanwhile: the parent no longer holds the keys, and the range never
    /// runs here.
    fn export_born(&mut self, replicas: &mut Replicas, lsm: &RefCell<Lsm>) {
        // An export or a read of their files that failed goes again.
        let again: Vec<(GroupId, u16, Intervals)> = self
            .born
            .iter()
            .filter(|(g, _)| !self.out.contains_key(g))
            .map(|(g, (target, intervals))| (*g, *target, intervals.clone()))
            .collect();
        for (g, target, intervals) in replicas.take_born_away().into_iter().chain(again) {
            if self.out.contains_key(&g) {
                continue;
            }
            let dir = self.name("out", g);
            let queued = lsm.borrow().queued();
            let jobs = intervals
                .iter()
                .map(|(start, end)| self.export(lsm, (start, end), NEWEST, &dir))
                .collect();
            self.out.insert(g, Out::Exporting { target, jobs, files: Vec::new(), at: 0 });
            self.born.insert(g, (target, intervals));
            self.told_queued("a range leaves this core: exporting it", g, target, queued);
        }
    }

    /// Clears, before their hand-over comes, the keys of the ranges Group 0 moves to this core
    /// that its LSM would refuse to ingest ([`Lsm::ingest_refused`]): the tombstone a drop left
    /// when an earlier range with those keys left this core, or what a copy of the range left.
    /// The clearing runs while the old core exports the range, which goes on serving there; it
    /// ran once the hand-over came, after an ingestion refused, while the range served nothing
    /// (lane STOR4: for half of the ranges that came to a core, up to 11 s). Only for a range
    /// that has nothing on this core: no copy running, imported or arriving, and no range of this
    /// core holding any of its keys; nothing else writes them before its files are ingested.
    fn clear_ahead(
        &mut self,
        core: &MultiRaftCore<CoreSm>,
        replicas: &Replicas,
        lsm: &RefCell<Lsm>,
    ) {
        let here = self.core;
        // A move that ended, or that Group 0 gave up, needs nothing more.
        let (intents, inbound) = (&self.intents, &self.inbound);
        self.clearing_ahead
            .retain(|g, job| job.is_some() || intents.contains_key(g) || inbound.contains_key(g));
        let coming: Vec<GroupId> = self
            .intents
            .iter()
            .filter(|(g, (target, _))| *target == here && !self.clearing_ahead.contains_key(g))
            .map(|(g, _)| *g)
            .filter(|g| !self.inbound.contains_key(g) && !self.hosting.holds(*g, here))
            .filter(|g| core.status(*g).is_none() && core.store().group(*g).is_none())
            .collect();
        // Each move is looked at once: what a drop leaves after that, the hand-over finds when it
        // comes (`Relocations::written`). Looked at again on every step, the checks of a core's
        // incoming moves took its turns (lane STOR4).
        for g in coming {
            let Some(d) = replicas.any_desc(g) else { continue };
            if d.core == here || replicas.holds_keys_in(&d.start, &d.end) {
                self.clearing_ahead.insert(g, None);
                continue;
            }
            let intervals = teseladb_range::gc::intervals(g, &d.start, &d.end).to_vec();
            if lsm.borrow().flushed_index(g) == 0 && !lsm.borrow().ingest_refused(&intervals) {
                self.clearing_ahead.insert(g, None);
                continue;
            }
            let job = lsm.borrow_mut().clear_range(g, intervals);
            self.clearing_ahead.insert(g, Some(job));
        }
    }

    /// Drops what this core holds of the ranges born here for another core, once Group 0 has
    /// each on its target core: the target core's leader applied its `Relocate` then, so its
    /// copy is in that core's log, and a restart of the node finds it there.
    fn drop_born(&mut self, replicas: &Replicas, lsm: &RefCell<Lsm>) {
        let core = self.core;
        let placed = |g: &GroupId| match replicas.placed(*g) {
            Some((c, moving)) => (c != core && !moving).then_some(true),
            // Gone from Group 0: nothing here is dropped, compactions and clearings find it.
            None => Some(false),
        };
        let done: Vec<(GroupId, bool)> =
            self.born_sent.keys().filter_map(|g| placed(g).map(|drop| (*g, drop))).collect();
        for (g, drop) in done {
            let Some(intervals) = self.born_sent.remove(&g) else { continue };
            if drop {
                lsm.borrow_mut().drop_range(g, replicas.held_of(intervals));
            }
        }
    }

    /// Whether range `g`, which goes on applying after its `Relocate`, may stop: its files are
    /// read, or it could not export while running and exports stopped.
    fn exported(&self, g: GroupId) -> bool {
        match self.out.get(&g) {
            Some(Out::Read { .. }) => self.ahead.contains_key(&g),
            Some(_) => false,
            None => self.cold.contains(&g),
        }
    }

    /// Whether a replica of `g` that goes on applying after its `Relocate` stops on its own
    /// (FR-011): one that does not lead, once its files are read. A leader's cut goes through
    /// the log, behind the writes it proposed ([`Relocations::lead`]).
    fn stops_alone(&self, g: GroupId, leads: bool) -> bool {
        !leads && self.exported(g)
    }

    /// The cut of the replicas that do not lead, and of every replica whose move is over.
    fn cut(&mut self, core: &MultiRaftCore<CoreSm>, replicas: &Replicas, now: Nanos) {
        for (g, moved) in &self.intents {
            let leads = core.status(*g).is_some_and(|s| s.role == Role::Leader);
            if !replicas.is_open(*g) || !self.stops_alone(*g, leads) {
                continue;
            }
            if let Some(sm) = range_sm(core, *g).filter(|sm| goes_on(sm, *moved)) {
                sm.cut();
            }
        }
        if now >= self.over_at {
            self.over_at = now + OVER_EVERY;
            self.cut_over(core, replicas);
        }
    }

    /// Cuts each replica of this core that goes on applying after a `Relocate` whose move is
    /// over in Group 0: no move of it is recorded and its descriptor names the `Relocate`'s
    /// core. Its cut came from Group 0's intent or from a repeat of `Relocate` its leader
    /// proposes, and a replica that applied the `Relocate` after its leader completed the move
    /// has neither: it went on applying on its old core for good (025 drivers' battery,
    /// 2-12-2026). Stopped, it is handed over as it is.
    fn cut_over(&self, core: &MultiRaftCore<CoreSm>, replicas: &Replicas) {
        for g in replicas.open_groups() {
            let Some(sm) = range_sm(core, g) else { continue };
            let Some((target, _)) = sm.relocated() else { continue };
            if target == self.core || sm.halted() || replicas.moving(g) {
                continue;
            }
            if replicas.desc(g).is_some_and(|d| d.core == target) {
                sm.cut();
            }
        }
    }

    /// The old core removes the groups the target core imported.
    fn retire(&mut self, core: &mut MultiRaftCore<CoreSm>, replicas: &mut Replicas) {
        let imported: Vec<(GroupId, Intervals)> = self
            .out
            .iter()
            .filter_map(|(g, o)| match o {
                Out::Imported { intervals } => Some((*g, intervals.clone())),
                _ => None,
            })
            .collect();
        for (g, intervals) in imported {
            match core.retire_group(g) {
                Ok(()) => {
                    self.out.insert(g, Out::Retiring { intervals });
                }
                // Nothing of it is left on this core.
                Err(OpError::GroupNotFound) => {
                    self.out.remove(&g);
                    self.hosting.remove(g, self.core);
                    replicas.release(g);
                }
                // The store stopped: nothing more happens on this core.
                Err(_) => {}
            }
        }
    }

    /// A hand-over step reached the disk.
    fn durable(&mut self, replicas: &mut Replicas, lsm: &RefCell<Lsm>, d: Durable) {
        match d {
            Durable::Imported(g) => {
                if let Some(In::Importing { from }) = self.inbound.remove(&g) {
                    self.told("a range arrived on this core: imported", g, from);
                    self.hosting.add(g, self.core);
                    self.msgs.push((from, RelocateMsg::Imported { group: g }));
                }
            }
            Durable::Removed(g) => {
                self.hosting.remove(g, self.core);
                match self.out.remove(&g) {
                    Some(Out::Retiring { intervals }) => {
                        // Nothing here waits for the intervals to be empty: the whole files go,
                        // the rest is collected as compactions reach it (004 FR-032). Past the
                        // keys a collection may hold there is nothing to drop.
                        lsm.borrow_mut().drop_range(g, replicas.held_of(intervals));
                        replicas.release(g);
                    }
                    Some(other) => {
                        self.out.insert(g, other);
                    }
                    // Not a move between cores: a replica removed from its range (FR-041).
                    None if !self.inbound.contains_key(&g) => self.removed.push(g),
                    None => {}
                }
                if let Some(In::Dropping(h)) = self.inbound.remove(&g) {
                    let intervals = h.intervals.clone();
                    lsm.borrow_mut().clear_range(g, intervals);
                    self.take(lsm, h);
                }
            }
        }
    }

    /// The old core: once a range's files are read, it stops the group and hands it over.
    fn send_read(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        host: &mut RangeHost,
        replicas: &mut Replicas,
    ) {
        let ready: Vec<GroupId> = self
            .out
            .iter()
            .filter(|(_, o)| matches!(o, Out::Read { .. }))
            .map(|(g, _)| *g)
            .collect();
        for g in ready {
            let (target, at) = match self.out.get(&g) {
                Some(Out::Read { target, at, .. }) => (*target, *at),
                _ => continue,
            };
            // Born here for another core: its files are all of it, with no group to close.
            if self.born.contains_key(&g) {
                self.hand_born(g);
                continue;
            }
            if let Some(a) = self.ahead.get(&g) {
                // Exported while it ran: it goes once it stopped at its cut, with the entries
                // applied since. A range whose bounds or target moved meanwhile, or whose log
                // no longer has those entries, is exported again as it is then.
                let Some(sm) = range_sm(core, g) else { continue };
                let moves = sm.relocated().is_some_and(|(to, _)| to == target);
                if !moves || sm.intervals() != a.intervals {
                    self.drop_out(g);
                    continue;
                }
                if !sm.halted() {
                    continue;
                }
                // It goes the step after the one that saw it stopped. The node hands the host
                // what the core finished after each step of this module: a write applied in the
                // same turn as the cut is answered with its result first, and not with the
                // `Unavailable` of a range taken from its host (H-025).
                if self.stopped.insert(g) {
                    continue;
                }
                let intervals = sm.intervals();
                let imp = match core.export_group_from(g, a.base.clone()) {
                    Ok(imp) => imp,
                    // Something of the group is in flight with the disk: on the next turn.
                    Err(OpError::Busy) => continue,
                    Err(_) => {
                        self.drop_out(g);
                        continue;
                    }
                };
                self.hand(host, replicas, g, imp, intervals);
                continue;
            }
            let intervals = match range_sm(core, g) {
                Some(sm) if sm.halted() && sm.applied_index() == at => sm.intervals(),
                // A halted copy applies no entry, but it may install a snapshot of the range
                // while its export runs: the files hold the state before it, and the group would
                // go with the state after it, so the writes between the two would be lost (H-046
                // of the native tests). It is exported again.
                Some(sm) if sm.halted() => {
                    self.drop_out(g);
                    continue;
                }
                // Restored from its snapshot, its state does not move it: it runs on here.
                Some(_) => {
                    self.drop_out(g);
                    continue;
                }
                None => continue,
            };
            // Something of the group is in flight with the disk: it goes on the next turn.
            let Ok(imp) = core.export_group(g) else { continue };
            self.hand(host, replicas, g, imp, intervals);
        }
    }

    /// Hands range `g`, whose group just closed as `imp`, with the files read of it.
    fn hand(
        &mut self,
        host: &mut RangeHost,
        replicas: &mut Replicas,
        g: GroupId,
        imp: GroupImport,
        intervals: Intervals,
    ) {
        host.remove_range(g);
        replicas.hold(g);
        let sent = Out::Sent { intervals: intervals.clone() };
        let Some(Out::Read { target, files, linked, .. }) = self.out.insert(g, sent) else {
            return;
        };
        self.told("a range leaves this core: handed over", g, target);
        let h = Handover { group: g, from: self.core, imp: Some(imp), intervals, files, linked };
        self.msgs.push((target, RelocateMsg::Handover(Box::new(h))));
    }

    /// Hands range `g`, born here for another core, with the files read of it: its local keys
    /// and its data as the cut left them (007 FR-040).
    fn hand_born(&mut self, g: GroupId) {
        let Some((_, intervals)) = self.born.get(&g).cloned() else { return };
        let Some(Out::Read { target, files, linked, .. }) = self.out.remove(&g) else { return };
        self.out.insert(g, Out::Sent { intervals: intervals.clone() });
        self.told("a range leaves this core: handed over", g, target);
        let h = Handover { group: g, from: self.core, imp: None, intervals, files, linked };
        self.msgs.push((target, RelocateMsg::Handover(Box::new(h))));
    }

    /// The leaders of this core's ranges: `Relocate` for an intent their log has not applied,
    /// and `CompleteRelocate` once the range runs here, on its target core.
    fn lead(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        host: &mut RangeHost,
        replicas: &Replicas,
        now: Nanos,
    ) {
        // A leader that moved to another core applies nothing more here: another voter leads, so
        // that a copy on the target core does and this one closes.
        let halted: Vec<GroupId> = replicas
            .open_groups()
            .filter(|g| core.status(*g).is_some_and(|s| s.role == Role::Leader))
            .filter(|g| range_sm(core, *g).is_some_and(RangeSm::halted))
            .collect();
        for g in halted {
            let voters = core.conf(g).map(|c| c.voters.clone()).unwrap_or_default();
            if self.may(g, now) {
                let _ = voters.into_iter().any(|to| core.transfer_leader(g, to));
            }
        }
        let intents: Vec<(GroupId, (u16, u64))> =
            self.intents.iter().map(|(g, i)| (*g, *i)).collect();
        for (g, (target, intent)) in intents {
            let leads = core.status(g).is_some_and(|s| s.role == Role::Leader);
            let Some(sm) = range_sm(core, g).filter(|_| leads) else { continue };
            if sm.halted() {
                continue;
            }
            let payload = Command::Relocate { core: target, intent }.encode();
            let zero = Hlc { physical: 0, logical: 0 };
            let build = |_| Ok::<_, std::convert::Infallible>(payload);
            if sm.relocated() != Some((target, intent)) {
                // The intent's `Relocate`: the range goes on taking writes behind it while it
                // is exported. A leader that has applied nothing of its own term yet may have
                // it in its log from an earlier one: proposed again, it would be the cut.
                if settled(core, g) && self.may(g, now) {
                    let _ = core.propose_at(g, zero, now, build);
                }
                continue;
            }
            if target == self.core {
                if self.may(g, now) {
                    self.group0.push(Group0Command::CompleteRelocate { group: g, core: target });
                }
                continue;
            }
            // It goes on applying after its `Relocate`. Its cut, a repeat of it, waits for the
            // files; a range that could not export while running stops first and exports then.
            if !self.exported(g) {
                continue;
            }
            // What its leader only has in memory goes to the log before the cut (033 FR-004).
            if !host.may_leave(g, now) {
                continue;
            }
            // The step before the cut is proposed the host learns that the range proposes no
            // more writes (`Relocations::leaving`): those proposed before are applied here, and
            // none goes into the log behind the cut (H-025). Only once the proposal may leave:
            // until then the range goes on taking them.
            if !self.closing.contains(&g) {
                if self.resend_at.get(&g).is_none_or(|at| now >= *at) {
                    self.closing.insert(g);
                }
                continue;
            }
            if self.may(g, now) {
                let _ = core.propose_at(g, zero, now, build);
            }
        }
    }

    /// A message from another core of the node.
    pub fn on_message(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        replicas: &mut Replicas,
        lsm: &RefCell<Lsm>,
        msg: RelocateMsg,
    ) {
        match msg {
            RelocateMsg::Handover(h) => {
                self.handover(core, lsm, h);
                // Its copy waits for its import, whatever the node's table of cores says.
                replicas.set_arriving(self.inbound.keys().copied());
            }
            RelocateMsg::Imported { group } => match self.out.remove(&group) {
                // Born here for that core: nothing of it runs here, and what this core holds of
                // it goes once Group 0 has it there.
                Some(Out::Sent { intervals }) if self.born.remove(&group).is_some() => {
                    self.told("a range leaves this core: taken", group, self.core);
                    self.born_sent.insert(group, intervals);
                }
                Some(Out::Sent { intervals }) => {
                    self.out.insert(group, Out::Imported { intervals });
                    self.retire(core, replicas);
                }
                Some(other) => {
                    self.out.insert(group, other);
                }
                None => {}
            },
            RelocateMsg::Failed { group } if self.born.contains_key(&group) => {
                // Its files go again, from a new export.
                if matches!(self.out.get(&group), Some(Out::Sent { .. })) {
                    self.out.remove(&group);
                }
            }
            RelocateMsg::Failed { group } => match self.out.remove(&group) {
                // Its group is closed with its log: opened again, it hands the range over anew.
                Some(Out::Sent { .. }) => replicas.release(group),
                Some(other) => {
                    self.out.insert(group, other);
                }
                None => {}
            },
        }
    }

    /// The target core takes a hand-over.
    fn handover(&mut self, core: &mut MultiRaftCore<CoreSm>, lsm: &RefCell<Lsm>, h: Box<Handover>) {
        let g = h.group;
        let running = core.status(g).is_some();
        if running || self.inbound.contains_key(&g) {
            // Already here (the old core asks again after a restart), or on its way.
            if running {
                self.msgs.push((h.from, RelocateMsg::Imported { group: g }));
            }
            self.ops.extend(unlink(&h.linked).map(|op| (op, Tag::Cleanup)));
            return;
        }
        if core.store().group(g).is_some() {
            // A copy imported before a restart and never started: the old core still holds the
            // range, so it goes first.
            // `relocate::step` of an imported copy from an earlier run while the old core holds
            // the range: `Drop`.
            if core.retire_group(g).is_ok() {
                self.inbound.insert(g, In::Dropping(h));
            } else {
                self.ops.extend(unlink(&h.linked).map(|op| (op, Tag::Cleanup)));
                self.msgs.push((h.from, RelocateMsg::Failed { group: g }));
            }
            return;
        }
        self.take(lsm, h);
    }

    /// Writes the files of a hand-over.
    fn take(&mut self, lsm: &RefCell<Lsm>, h: Box<Handover>) {
        let g = h.group;
        self.told("a range arrives on this core: writing its files", g, h.from);
        let dir = self.name("in", g);
        let first = self.file_id();
        for _ in 1..h.files.len() {
            self.file_id();
        }
        let (ops, refs) = write_ops(&h.files, &dir, first);
        let left = ops.len();
        self.ops.extend(ops.into_iter().map(|op| (op, Tag::Write(g))));
        if left == 0 {
            self.written(lsm, h, refs, false);
        } else {
            self.inbound.insert(g, In::Writing { h, refs, left, failed: false });
        }
    }

    /// The files of `g` are written: its intervals are cleared if this core's LSM has something
    /// of the range, and the files ingested.
    fn written(
        &mut self,
        lsm: &RefCell<Lsm>,
        h: Box<Handover>,
        mut refs: Vec<FileRef>,
        failed: bool,
    ) {
        let g = h.group;
        if failed {
            self.ops.extend(unlink(&h.linked).map(|op| (op, Tag::Cleanup)));
            self.fail(h.from, g);
            return;
        }
        // The linked files go with the written ones, and are removed with them after the
        // ingestion, which renames them into the LSM's directory.
        refs.extend(h.linked.iter().cloned());
        // The clearing asked before it came is waited for; what the LSM would refuse is cleared
        // first, rather than after an ingestion refused (`IngestOverlap`).
        if let Some(Some(job)) = self.clearing_ahead.remove(&g) {
            self.inbound.insert(g, In::Clearing { h, refs, job });
            return;
        }
        let refused = {
            let lsm = lsm.borrow();
            lsm.flushed_index(g) > 0 || lsm.ingest_refused(&h.intervals)
        };
        if refused {
            let job = lsm.borrow_mut().clear_range(g, h.intervals.clone());
            self.inbound.insert(g, In::Clearing { h, refs, job });
        } else {
            self.ingest(lsm, h, refs);
        }
    }

    fn ingest(&mut self, lsm: &RefCell<Lsm>, h: Box<Handover>, refs: Vec<FileRef>) {
        // A range born from a cut has applied nothing of its own log yet.
        let (g, index) = (h.group, h.imp.as_ref().map_or(0, |i| i.index));
        let job = lsm.borrow_mut().ingest_range(refs.clone(), h.intervals.clone(), (g, index));
        self.inbound.insert(g, In::Ingesting { h, refs, job });
    }

    fn fail(&mut self, from: u16, g: GroupId) {
        self.msgs.push((from, RelocateMsg::Failed { group: g }));
    }

    /// An LSM export finished; the files back if it is not one of this module's.
    pub fn on_exported(&mut self, id: u64, written: Vec<FileRef>) -> Result<(), Vec<FileRef>> {
        let found = self.out.iter_mut().find_map(|(g, o)| match o {
            Out::Exporting { target, jobs, files, at } if jobs.contains(&id) => {
                Some((*g, target, jobs, files, *at))
            }
            _ => None,
        });
        let Some((g, target, jobs, files, at)) = found else { return Err(written) };
        jobs.retain(|j| *j != id);
        files.extend(written);
        let left = !jobs.is_empty();
        let target = *target;
        let all = match left {
            true => Vec::new(),
            false => std::mem::take(files),
        };
        let took = self.times_of(id);
        self.export_times.entry(g).or_default().extend(took);
        if left {
            return Ok(());
        }
        let took = self.export_times.remove(&g).unwrap_or_default();
        self.told_times("a range leaves this core: exported", g, target, &took);
        // The files linked whole are not read: their names go to the target core (FR-033).
        // Where the cores share a file system the files the export wrote go the same way: the
        // target core ingests them where they are, without this core reading them whole into
        // memory and the target writing them again while the range serves nothing (the time
        // from the hand-over to the import reached 1.2 s in the one-node load).
        let link = self.link;
        let (linked, refs): (Vec<FileRef>, Vec<FileRef>) =
            all.into_iter().partition(|f| link || f.group > 0);
        for (i, f) in refs.iter().enumerate() {
            let file = self.file_id();
            let len = u32::try_from(f.size).unwrap_or(u32::MAX);
            self.ops.push_back((IoOp::Open { file, path: f.path.clone() }, Tag::Cleanup));
            let read = IoOp::ReadAt { file, offset: 0, len, token: u64::from(file.0) };
            self.ops.push_back((read, Tag::Read { g, i }));
            self.ops.push_back((IoOp::Close { file }, Tag::Cleanup));
        }
        let data = vec![None; refs.len()];
        let next = match refs.is_empty() {
            true => Out::Read { target, files: Vec::new(), at, linked },
            false => Out::Reading { target, refs, data, failed: false, at, linked },
        };
        self.out.insert(g, next);
        Ok(())
    }

    /// An LSM ingestion finished; its result back if it is not one of this module's.
    pub fn on_ingested(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        lsm: &RefCell<Lsm>,
        id: u64,
        r: Result<(), LsmError>,
    ) -> Result<(), Result<(), LsmError>> {
        let mine = |_: &GroupId, i: &mut In| matches!(i, In::Ingesting { job, .. } if *job == id);
        let Some((g, In::Ingesting { h, refs, .. })) = self.inbound.extract_if(.., mine).next()
        else {
            return Err(r);
        };
        let took = self.times_of(id);
        self.told_times("a range arrives on this core: ingested", g, h.from, &took);
        // The files are kept for the ingestion that follows a clearing.
        if r != Err(LsmError::IngestOverlap) {
            self.ops.extend(unlink(&refs).map(|op| (op, Tag::Cleanup)));
        }
        match r {
            // A range born from a cut on that core (007 FR-040): its files are all of
            // it. The node's hosting lists it here, and `Replicas::open` starts it from them as
            // its parent's core would have, a range born from that parent.
            Ok(()) if h.imp.is_none() => {
                self.told("a range arrived on this core: imported", g, h.from);
                self.hosting.add(g, self.core);
                self.msgs.push((h.from, RelocateMsg::Imported { group: g }));
            }
            Ok(()) => {
                let from = h.from;
                let Some(imp) = h.imp else { return Ok(()) };
                match core.import_group(g, imp) {
                    Ok(()) => {
                        self.inbound.insert(g, In::Importing { from });
                    }
                    Err(_) => self.fail(from, g),
                }
            }
            // Something of the range was left here: cleared, the hand-over is ingested again.
            Err(LsmError::IngestOverlap) => {
                let job = lsm.borrow_mut().clear_range(g, h.intervals.clone());
                self.inbound.insert(g, In::Clearing { h, refs, job });
            }
            Err(_) => self.fail(h.from, g),
        }
        Ok(())
    }

    /// An LSM clearing finished; `false` if it is not one of this module's.
    pub fn on_cleared(&mut self, lsm: &RefCell<Lsm>, id: u64) -> bool {
        let ahead = self.clearing_ahead.iter().find(|(_, job)| **job == Some(id)).map(|(g, _)| *g);
        if let Some(g) = ahead {
            let took = self.times_of(id);
            self.told_times("a range is coming to this core: cleared ahead", g, self.core, &took);
            self.clearing_ahead.insert(g, None);
            return true;
        }
        let mine = |_: &GroupId, i: &mut In| matches!(i, In::Clearing { job, .. } if *job == id);
        let Some((g, In::Clearing { h, refs, .. })) = self.inbound.extract_if(.., mine).next()
        else {
            return false;
        };
        let took = self.times_of(id);
        self.told_times("a range arrives on this core: cleared", g, h.from, &took);
        self.ingest(lsm, h, refs);
        true
    }

    /// The next disk operation of this module, [`MAX_IN_FLIGHT`] at a time: the disk thread of
    /// the core takes its operations in order, and the hundreds of a hand-over, queued at once,
    /// held the log's and the reads' behind them for up to 0,26 s (007 FR-011).
    pub fn poll_io(&mut self) -> Option<IoOp> {
        if self.inflight.len() >= MAX_IN_FLIGHT {
            return None;
        }
        let (op, tag) = self.ops.pop_front()?;
        self.inflight.push_back(tag);
        Some(op)
    }

    /// The result of one of this module's disk operations.
    pub fn on_io_done(&mut self, lsm: &RefCell<Lsm>, done: IoDone) {
        let Some(tag) = self.inflight.pop_front() else { return };
        match tag {
            Tag::Cleanup => {}
            Tag::Read { g, i } => self.read(g, i, done),
            Tag::Write(g) => {
                let ok = matches!(done, IoDone::Ok(_));
                // Every write of `g` finds it writing: it leaves that state with its last one.
                let Some(In::Writing { h, refs, left, failed }) = self.inbound.remove(&g) else {
                    return;
                };
                let (left, failed) = (left.saturating_sub(1), failed || !ok);
                if left == 0 {
                    self.written(lsm, h, refs, failed);
                } else {
                    self.inbound.insert(g, In::Writing { h, refs, left, failed });
                }
            }
        }
    }

    /// A read of file `i` of the export of `g` came back.
    fn read(&mut self, g: GroupId, i: usize, done: IoDone) {
        let Some(Out::Reading { refs, data, failed, .. }) = self.out.get_mut(&g) else {
            return;
        };
        match done {
            IoDone::Read { data: Ok(bytes), .. } => data[i] = Some(bytes.to_vec()),
            _ => *failed = true,
        }
        if data.iter().any(Option::is_none) && !*failed {
            return;
        }
        for f in refs.iter() {
            self.ops.push_back((IoOp::Remove { path: f.path.clone() }, Tag::Cleanup));
        }
        if *failed {
            // The export goes again on the next turn.
            self.drop_out(g);
            return;
        }
        let Some(Out::Reading { target, data, at, linked, .. }) = self.out.remove(&g) else {
            return;
        };
        let files = data.into_iter().flatten().collect();
        self.out.insert(g, Out::Read { target, files, at, linked });
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use std::rc::Rc;
    use teseladb_lsm::{EntryWrite, Kind, Lookup, LsmConfig};
    use teseladb_meta::group0::{RangeDesc, ReplicaRole};
    use teseladb_multiraft::{CoreConfig, NodeClock};
    use teseladb_raftlog::{CoreStore, Disk, IoErrno, MemDisk, StorageConfig};
    use teseladb_range::ack::{W, WriteConcern};
    use teseladb_range::host::{DeleteReq, RangeError, Reply, TxnOp, TxnReq};
    use teseladb_range::intents::{IntentOp, TxnId};
    use teseladb_range::rows::{Expect, Left, LockMode, RowOp, RowReply, RowWrite, Writer};
    use teseladb_range::tscache::LEASE_MARGIN_MS;
    use teseladb_types::NodeId;

    use crate::ranges::Ranges;

    const ME: NodeId = NodeId(1);
    const G: GroupId = GroupId(1);
    const KEY: &[u8] = &[2, b'k'];

    /// A fault the test puts on the target core.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Fault {
        None,
        /// The first write of a handed-over file fails.
        Write,
        /// The first export read fails on the old core.
        Read,
    }

    /// One core of the node, with its own disk.
    struct Core {
        id: u16,
        core: MultiRaftCore<CoreSm>,
        host: RangeHost,
        lsm: Rc<RefCell<Lsm>>,
        disk: MemDisk,
        r: Replicas,
        rel: Relocations,
        group0: Vec<Group0Command>,
        /// The disk of the Raft log answers nothing while set: what is proposed meanwhile
        /// becomes durable together once it is cleared.
        slow_log: bool,
    }

    fn desc() -> RangeDesc {
        RangeDesc {
            group: G,
            start: vec![1],
            end: vec![4],
            core: 0,
            replicas: vec![(ME, ReplicaRole::Voter)],
            replica_epoch: 1,
            generation: 1,
            leader_hint: None,
            leader_term: 0,
            pending_split: None,
            settling: false,
            moved_ms: 0,
        }
    }

    impl Core {
        fn start(id: u16, disk: MemDisk, hosting: &Hosting) -> Core {
            Core::start_with(id, disk, hosting, None)
        }

        /// A core with the clock of its node, `clock`, as the cores of a node have it, or with
        /// clocks of its own.
        fn start_with(
            id: u16,
            mut disk: MemDisk,
            hosting: &Hosting,
            clock: Option<&NodeClock>,
        ) -> Core {
            let (store, _) = CoreStore::recover(&StorageConfig::default(), id, &mut disk).unwrap();
            for g in store.group_ids() {
                hosting.add(g, id);
            }
            let cfg = match clock {
                Some(c) => CoreConfig { clock: c.clone(), ..CoreConfig::new(ME, id) },
                None => CoreConfig::new(ME, id),
            };
            let core = MultiRaftCore::new(cfg, store, u64::from(id) + 1);
            let lcfg =
                LsmConfig { dir: format!("core-{id:02}/lsm").into(), ..LsmConfig::default() };
            let lsm = Rc::new(RefCell::new(Lsm::recover(&lcfg, &mut disk).unwrap().0));
            let host_clock = clock.cloned().unwrap_or_else(|| NodeClock::for_node(ME));
            let host = RangeHost::new(lsm.clone(), host_clock);
            let mut r = Replicas::new(ME, id, 1 << 30);
            r.set_hosting(hosting.clone());
            let dir = PathBuf::from(format!("core-{id:02}/relocate"));
            let rel = Relocations::new(id, dir, hosting.clone());
            Core { id, core, host, lsm, disk, r, rel, group0: Vec::new(), slow_log: false }
        }

        fn set(&mut self, relocations: &BTreeMap<GroupId, (u16, u64)>) {
            let ranges = Ranges {
                descs: vec![desc()],
                relocations: relocations.clone(),
                ..Ranges::default()
            };
            self.r.set(&ranges);
            self.rel.set_intents(&ranges.relocations);
            self.host.set_moving(self.rel.leaving());
        }

        /// One turn of 10 ms of the core, as the data core runs it; `fault` is spent once used.
        fn turn(&mut self, now: Nanos, fault: &mut Fault) {
            self.core.on_tick(now, now.0 / 1_000_000);
            while !self.slow_log
                && let Some(op) = self.core.poll_io(now)
            {
                let done = self.disk.execute(op);
                self.core.on_io_done(done, now);
            }
            let c = self.lsm.borrow_mut().run_io(&mut self.disk, now);
            for (id, files) in c.exported {
                assert!(self.rel.on_exported(id, files).is_ok());
            }
            for (id, r) in c.ingested {
                assert!(self.rel.on_ingested(&mut self.core, &self.lsm, id, r).is_ok());
            }
            for id in c.cleared {
                self.rel.on_cleared(&self.lsm, id);
            }
            while let Some(op) = self.rel.poll_io() {
                let failed = match (&op, *fault) {
                    (IoOp::WriteAt { .. }, Fault::Write) | (IoOp::ReadAt { .. }, Fault::Read) => {
                        *fault = Fault::None;
                        true
                    }
                    _ => false,
                };
                let done = match failed {
                    true => IoDone::Err { op, errno: IoErrno::NoSpace },
                    false => self.disk.execute(op),
                };
                self.rel.on_io_done(&self.lsm, done);
            }
            self.r.open(&mut self.core, &mut self.host, &self.lsm);
            self.host.follow_state(&self.core);
            self.host.poll(&mut self.core, now, now.0 / 1_000_000);
            let lsm = self.lsm.clone();
            self.rel.step(&mut self.core, &mut self.host, &mut self.r, &lsm, now);
            self.host.set_moving(self.rel.leaving());
            self.group0.extend(self.rel.take_group0());
            // What the core finished goes to the host after the step, as the node does it: its
            // data core moves first and then takes what the core produced.
            for (op, r) in self.core.drain_actions().done {
                self.host.on_done(&mut self.core, op, r);
            }
        }

        /// Whether this core's LSM has a visible `KEY`.
        fn has_key(&mut self) -> bool {
            self.holds(KEY)
        }

        /// Whether this core's LSM has a visible `key`.
        fn holds(&mut self, key: &[u8]) -> bool {
            for _ in 0..100 {
                let view = self.lsm.borrow().view();
                let found = view.get(&mut self.lsm.borrow_mut(), key, NEWEST);
                match found {
                    Lookup::Hit(_) => return true,
                    Lookup::NotFound | Lookup::Failed(_) => return false,
                    Lookup::Miss(_) => {
                        let _ = self.lsm.borrow_mut().run_io(&mut self.disk, Nanos::ZERO);
                    }
                }
            }
            false
        }
    }

    /// Two cores of one node: range `G` starts on core 0.
    struct Node {
        cores: [Core; 2],
        hosting: Hosting,
        now: Nanos,
        /// Messages from core 1 to core 0 are kept back while set.
        hold_back: bool,
        /// The hand-overs each core sent.
        handed: [u32; 2],
    }

    impl Node {
        fn new() -> Node {
            Node::over(None)
        }

        /// A node whose two cores share `clock`, if given.
        fn over(clock: Option<&NodeClock>) -> Node {
            let hosting = Hosting::default();
            let cores = [0, 1].map(|id| Core::start_with(id, MemDisk::new(), &hosting, clock));
            let mut n = Node { cores, hosting, now: Nanos::ZERO, hold_back: false, handed: [0; 2] };
            n.set(&BTreeMap::new());
            n.run_until(|n| n.leads(0), &mut [Fault::None; 2]);
            let value = [7u8; 64];
            let w = [EntryWrite { key: KEY, kind: Kind::Put, value: &value }];
            let ts = Hlc { physical: 1, logical: 0 };
            n.cores[0].lsm.borrow_mut().write_entry(GroupId(90), 1, ts, &w).unwrap();
            n
        }

        fn set(&mut self, relocations: &BTreeMap<GroupId, (u16, u64)>) {
            for c in &mut self.cores {
                c.set(relocations);
            }
        }

        /// Group 0's ranges as `ranges` has them, on both cores.
        fn set_ranges(&mut self, ranges: &Ranges) {
            for c in &mut self.cores {
                c.r.set(ranges);
                c.rel.set_intents(&ranges.relocations);
                c.host.set_moving(c.rel.leaving());
            }
        }

        /// A turn in which the leaders also carry out their duties ([`Replicas::lead`]), with
        /// their Group 0 commands kept with the others.
        fn lead_turn(&mut self) {
            self.turn(&mut [Fault::None; 2]);
            for c in &mut self.cores {
                let lsm = c.lsm.clone();
                let cmds = c.r.lead(&mut c.core, &mut c.host, &lsm.borrow(), self.now);
                c.group0.extend(cmds);
            }
        }

        /// The node stopped and started again with what its disks hold: nothing of what its
        /// LSMs had not flushed.
        fn restart(self) -> Node {
            let [d0, d1] = self.cores.map(|c| c.disk);
            let hosting = Hosting::default();
            let cores = [Core::start(0, d0, &hosting), Core::start(1, d1, &hosting)];
            Node { cores, hosting, now: Nanos::ZERO, hold_back: false, handed: [0; 2] }
        }

        fn leads(&self, core: usize) -> bool {
            let c = &self.cores[core];
            c.r.is_open(G) && c.core.status(G).is_some_and(|s| s.role == Role::Leader)
        }

        /// Whether core `core` applied every entry of its log of `G`: those a hand-over brought
        /// past its state among them.
        fn caught_up(&self, core: usize) -> bool {
            let c = &self.cores[core].core;
            c.status(G).map(|s| s.applied) == c.store().group(G).map(|l| l.last_index())
        }

        /// Has `G` apply a `Relocate` to core 1 with `intent` and its cut, proposed by no one
        /// this node's `Relocations` know of, and runs until its replica on core 0 stopped: a
        /// copy that exports stopped.
        fn stop(&mut self, intent: u64) {
            let now = self.now;
            let c = &mut self.cores[0];
            for _ in 0..2 {
                let payload = Command::Relocate { core: 1, intent }.encode();
                let build = |_| Ok::<_, std::convert::Infallible>(payload);
                c.core.propose_at(G, Hlc { physical: 0, logical: 0 }, now, build).unwrap();
            }
            let stopped = |n: &Node| range_sm(&n.cores[0].core, G).is_some_and(RangeSm::halted);
            self.run_until(stopped, &mut [Fault::None; 2]);
        }

        fn turn(&mut self, faults: &mut [Fault; 2]) {
            self.now = self.now + Nanos::from_millis(10);
            for (c, fault) in self.cores.iter_mut().zip(faults.iter_mut()) {
                c.turn(self.now, fault);
            }
            for from in 0..2 {
                for (to, msg) in self.cores[from].rel.take_msgs() {
                    let to = usize::from(to);
                    if from == 1 && self.hold_back {
                        self.cores[from].rel.requeue(u16::try_from(to).unwrap(), msg);
                        continue;
                    }
                    self.handed[from] += u32::from(matches!(msg, RelocateMsg::Handover(_)));
                    let c = &mut self.cores[to];
                    c.rel.on_message(&mut c.core, &mut c.r, &c.lsm, msg);
                }
            }
        }

        /// Deletes `key` on core `i` through its range's log: its answer, the node run until
        /// it comes.
        fn delete(&mut self, i: usize, key: &[u8]) -> Result<Reply, RangeError> {
            let (now, wall) = (self.now, self.now.0 / 1_000_000);
            let c = &mut self.cores[i];
            let wc = WriteConcern { w: W::Majority, j: true };
            let req = DeleteReq { g: G, key: key.to_vec(), dedup: None, wc };
            let id = c.host.delete(&mut c.core, req, now, wall);
            for _ in 0..500 {
                let replies = self.cores[i].host.take_replies();
                if let Some((_, r)) = replies.into_iter().find(|(r, _)| *r == id) {
                    return r;
                }
                self.turn(&mut [Fault::None; 2]);
            }
            panic!("the write was never answered");
        }

        /// What the leader on core `i` answers to a request on the rows of SQL, the node run until it does. A core that has
        /// just become the leader says that it is not until its host follows it: it is asked again, as its clients do.
        fn rows(&mut self, i: usize, op: &RowOp) -> RowReply {
            let wc = WriteConcern { w: W::Majority, j: true };
            let ask = |n: &mut Node| {
                let (now, wall) = (n.now, n.now.0 / 1_000_000);
                let c = &mut n.cores[i];
                let req = TxnReq { g: G, op: TxnOp::Rows(Box::new(op.clone())), wc };
                c.host.txn(&mut c.core, req, now, wall)
            };
            let mut id = ask(self);
            for _ in 0..500 {
                let replies = self.cores[i].host.take_replies();
                let answer = replies.into_iter().find(|(r, _)| *r == id).map(|(_, answer)| answer);
                match answer {
                    Some(Ok(Reply::Rows(r))) => return *r,
                    Some(Err(RangeError::NotLeader { .. })) => {
                        self.turn(&mut [Fault::None; 2]);
                        id = ask(self);
                    }
                    Some(other) => panic!("{other:?}"),
                    None => self.turn(&mut [Fault::None; 2]),
                }
            }
            panic!("the request was never answered");
        }

        fn run_until(&mut self, done: impl Fn(&Node) -> bool, faults: &mut [Fault; 2]) {
            for _ in 0..3_000 {
                if done(self) {
                    return;
                }
                self.turn(faults);
            }
            panic!("the node never got there");
        }

        /// Asks to move `G` to core 1 and runs until core 1 leads it and asks to complete it.
        fn relocate(&mut self, faults: &mut [Fault; 2]) {
            self.set(&BTreeMap::from([(G, (1, 7))]));
            let completes = Group0Command::CompleteRelocate { group: G, core: 1 };
            self.run_until(|n| n.leads(1) && n.cores[1].group0.contains(&completes), faults);
            let old = &self.cores[0];
            assert!(!old.r.is_open(G) && old.core.store().group(G).is_none());
            assert!(!self.hosting.holds(G, 0) && self.hosting.single(G) == Some(1));
            // Once the move is completed in Group 0 the descriptor names core 1.
            self.cores[1].lsm.borrow_mut().flush();
            assert!(self.cores[1].has_key());
        }
    }

    /// 033 FR-004: a transaction goes on when its range changes core, though what it did was only in the memory of the leader.
    #[test]
    fn what_a_leader_only_has_in_memory_goes_with_the_range() {
        const ROW: &[u8] = &[2, b'r'];
        let mut n = Node::new();
        let (txn, mode) = (TxnId(7), LockMode::NoKeyUpdate);
        let (undone, keep, had) = (Vec::new(), Vec::new(), Vec::new());
        let by = Writer { txn, order: 1, undone, keep, in_memory: true, had };
        let op = IntentOp::Put { value_type: 1, value: vec![7] };
        let write = RowWrite { key: ROW.to_vec(), op, expect: Expect::Any, mode };
        let last = |n: &Node| n.cores[0].core.store().group(G).map(|l| l.last_index());
        let before = last(&n);
        let written = n.rows(0, &RowOp::Write { by, writes: vec![write] });
        assert!(matches!(written, RowReply::Written(_)), "{written:?}");
        assert_eq!(last(&n), before, "nothing went to the log");
        n.relocate(&mut [Fault::None; 2]);
        let left = vec![Left { key: ROW.to_vec(), mode, order: Some(1) }];
        let proved = n.rows(1, &RowOp::Prove { txn, left });
        assert!(matches!(proved, RowReply::Proved(Some(_))), "{proved:?}");
    }

    /// 025 drivers' battery, runs arc3b and arc3d (2-12-2026): a replica applied the `Relocate`
    /// of a move that its leader, on another node, had already completed in Group 0. Nothing
    /// cut it any more (the cut of a replica that goes on applying followed Group 0's intents,
    /// which no longer had the move, and its leader had proposed no cut in its log): it kept
    /// applying on its old core for minutes, "a range leaves this core: exporting it while it
    /// runs" with no hand-over, and the node's requests to the range timed out meanwhile. A
    /// replica whose move is over in Group 0 stops at once and is handed over.
    #[test]
    fn a_replica_of_a_move_group_0_completed_stops_and_is_handed_over() {
        let mut n = Node::new();
        // Group 0 completed the move to core 1: its descriptor names core 1, no intent is left.
        let mut moved = desc();
        moved.core = 1;
        for c in &mut n.cores {
            c.r.set(&Ranges { descs: vec![moved.clone()], ..Ranges::default() });
            c.rel.set_intents(&BTreeMap::new());
        }
        let now = n.now;
        let payload = Command::Relocate { core: 1, intent: 9 }.encode();
        let build = |_| Ok::<_, std::convert::Infallible>(payload);
        n.cores[0].core.propose_at(G, Hlc { physical: 0, logical: 0 }, now, build).unwrap();
        n.run_until(|n| n.leads(1), &mut [Fault::None; 2]);
        assert!(!n.cores[0].r.is_open(G), "the old core no longer runs it");
        n.cores[1].lsm.borrow_mut().flush();
        assert!(n.cores[1].has_key(), "with its data");
    }

    #[test]
    fn a_range_moves_to_another_core_of_the_node() {
        let mut n = Node::new();
        n.relocate(&mut [Fault::None; 2]);
        // The leader of the old core asks for nothing more.
        assert!(n.cores[0].group0.is_empty());
    }

    /// A range that changes core leads on its new core at the clock of its node (005 FR-005,
    /// H-057 of the native tests): the core that hands it over says which term it led, and the
    /// reads of its keys were this node's whichever core served them. Taking the margin over
    /// the wall clock again, every core change left the node's clock 250 ms ahead, and the reads
    /// of a transaction at a mark of that clock waited for the wall clock on every other range.
    /// The host follows the term once the core saw the replica win it: the only voter of a
    /// group leads while the group still reads its snapshot, and a read cache built then
    /// started 250 ms above the clock whatever the core decided later.
    #[test]
    fn a_range_that_changes_core_leads_on_its_new_core_at_the_clock_of_its_node() {
        /// Turns after which the wall clock is past the clock the first election raised.
        const PAST_THE_MARGIN: usize = 60;
        let clock = NodeClock::for_node(ME);
        let mut n = Node::over(Some(&clock));
        for _ in 0..PAST_THE_MARGIN {
            n.turn(&mut [Fault::None; 2]);
        }
        n.set(&BTreeMap::from([(G, (1, 7))]));
        n.run_until(|n| n.cores[1].core.lease_mark(G).is_some(), &mut [Fault::None; 2]);
        let wall = n.now.0 / 1_000_000;
        let lease = n.cores[1].core.lease_mark(G).expect("core 1 leads it");
        let minimum = lease.physical + LEASE_MARGIN_MS;
        assert!(minimum <= wall + 1, "its cache starts {} ms above the wall clock", minimum - wall);
        // A write takes its mark above the host's read cache: at the wall clock too. The host
        // refuses it until it follows the term.
        let mut proposed = None;
        for _ in 0..20 {
            n.turn(&mut [Fault::None; 2]);
            let (now, wall) = (n.now, n.now.0 / 1_000_000);
            let c = &mut n.cores[1];
            let wc = WriteConcern { w: W::Majority, j: true };
            let req = DeleteReq { g: G, key: KEY.to_vec(), dedup: None, wc };
            let id = c.host.delete(&mut c.core, req, now, wall);
            if let Some((mark, _)) = c.host.proposed(id) {
                proposed = Some((mark, wall));
                break;
            }
            c.host.take_replies();
        }
        let (mark, wall) = proposed.expect("core 1 proposes the write");
        assert!(mark.physical <= wall + 1, "a write went {} ms ahead", mark.physical - wall);
        assert!(clock.0.peek().physical <= wall + 1, "the node's clock stays at its wall clock");
    }

    /// The view a thread took of a range serves nothing once the range is handed over to
    /// another core (005 FR-028, H-058 of the native tests): with one voter the core that takes
    /// it leads at once, and its writes take their marks from the same clock as that thread.
    #[test]
    fn a_view_of_a_range_serves_nothing_once_the_range_is_handed_over() {
        use teseladb_range::read::ReadConcern;
        use teseladb_range::view::FastRead;
        let mut n = Node::new();
        for _ in 0..3 {
            n.turn(&mut [Fault::None; 2]);
        }
        let view = n.cores[0].host.views().get(G).expect("core 0 publishes the view of its range");
        let taken = n.now;
        // A thread stopped since it took the view: by its own time the view has not run out.
        let read = |n: &Node| {
            let mut cache = teseladb_lsm::ViewCache::default();
            view.read(&mut cache, KEY, n.now.0 / 1_000_000, || taken, ReadConcern::Local)
        };
        assert!(!matches!(read(&n), FastRead::Core), "served on the thread while core 0 leads");
        n.relocate(&mut [Fault::None; 2]);
        assert!(matches!(read(&n), FastRead::Core), "the core that handed it over withdrew it");
    }

    #[test]
    fn a_hand_over_the_target_core_cannot_write_is_refused_and_handed_over_again() {
        let mut n = Node::new();
        n.relocate(&mut [Fault::None, Fault::Write]);
    }

    #[test]
    fn an_export_read_that_fails_is_exported_again() {
        let mut n = Node::new();
        n.relocate(&mut [Fault::Read, Fault::None]);
    }

    #[test]
    fn an_ingestion_over_data_left_on_the_target_core_clears_it_and_ingests_again() {
        let mut n = Node::new();
        // A version of the range's keys left in the target core's memtable, written by no range
        // the core knows: the core has no flushed index of the range, so it does not clear first.
        let value = [1u8; 8];
        let w = [EntryWrite { key: &[3, b'x'], kind: Kind::Put, value: &value }];
        let ts = Hlc { physical: 1, logical: 0 };
        n.cores[1].lsm.borrow_mut().write_entry(GroupId(91), 1, ts, &w).unwrap();
        n.relocate(&mut [Fault::None; 2]);
    }

    /// A range that already changed core changes again while it takes writes (007 FR-011,
    /// H-059): the state its new core receives names that core, whatever core the range came
    /// to before. A copy whose state named the core it had just left applied nothing on the
    /// new one, and was exported back.
    #[test]
    fn a_range_that_moved_before_moves_again_while_it_takes_writes() {
        const OTHER: &[u8] = &[2, b'o'];
        let mut n = Node::new();
        n.relocate(&mut [Fault::None; 2]);
        let value = [9u8; 64];
        let w = [EntryWrite { key: OTHER, kind: Kind::Put, value: &value }];
        let ts = Hlc { physical: 2, logical: 0 };
        n.cores[1].lsm.borrow_mut().write_entry(GroupId(90), 2, ts, &w).unwrap();
        // The host of the new core follows its replica's term on its next turns.
        for _ in 0..20 {
            n.turn(&mut [Fault::None; 2]);
        }
        let first = n.delete(1, OTHER);
        assert!(matches!(first, Ok(Reply::Mutated { .. })), "{first:?}");
        n.set(&BTreeMap::from([(G, (0, 8))]));
        n.run_until(|n| n.cores[1].rel.ahead.contains_key(&G), &mut [Fault::None; 2]);
        assert!(n.leads(1), "it runs on while it is exported");
        assert!(matches!(n.delete(1, KEY), Ok(Reply::Mutated { .. })), "it still takes writes");
        let completes = Group0Command::CompleteRelocate { group: G, core: 0 };
        n.run_until(
            |n| n.leads(0) && n.cores[0].group0.contains(&completes) && n.caught_up(0),
            &mut [Fault::None; 2],
        );
        assert!(n.cores[1].core.store().group(G).is_none(), "the old copy is gone");
        assert!(n.hosting.single(G) == Some(0));
        assert_eq!(n.handed, [1, 1], "each core handed the range over once");
        assert!(!n.cores[0].holds(KEY), "the new core applied the deletion that followed");
        assert!(!n.cores[0].holds(OTHER));
    }

    #[test]
    fn a_copy_imported_before_a_restart_is_dropped_and_imported_again() {
        let mut n = Node::new();
        n.hold_back = true;
        n.set(&BTreeMap::from([(G, (1, 7))]));
        // Core 1 imported the range; core 0 does not learn it before the node stops.
        n.run_until(|n| n.hosting.holds(G, 1), &mut [Fault::None; 2]);
        for _ in 0..20 {
            n.turn(&mut [Fault::None; 2]);
        }
        assert!(n.cores[0].core.store().group(G).is_some());
        let disks = n.cores.map(|c| {
            c.lsm.borrow_mut().flush();
            let Core { mut disk, lsm, .. } = c;
            let _ = lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
            disk
        });
        let hosting = Hosting::default();
        let [d0, d1] = disks;
        let cores = [Core::start(0, d0, &hosting), Core::start(1, d1, &hosting)];
        assert!(hosting.holds(G, 0) && hosting.holds(G, 1));
        assert!(cores.iter().all(|c| c.id < 2));
        let mut n = Node { cores, hosting, now: Nanos::ZERO, hold_back: false, handed: [0; 2] };
        // The old copy says the range moved and hands it over again; the target core drops the
        // copy it never started and takes the new one.
        n.relocate(&mut [Fault::None; 2]);
    }

    /// A node that stops with a range exported while it ran on both of its cores finds on the
    /// old one a state that names the new one (007 FR-011, H-059): the export made it durable,
    /// whatever the node had flushed since. The old copy hands the range over again with the
    /// entries it had applied after the export, which only its log kept, and the new core drops
    /// the copy it never started. With the state from before `Relocate` neither copy told
    /// which one the imported was.
    #[test]
    fn a_range_exported_while_it_ran_is_found_moved_after_a_restart() {
        let mut n = Node::new();
        n.hold_back = true;
        n.set(&BTreeMap::from([(G, (1, 7))]));
        n.run_until(|n| n.cores[0].rel.ahead.contains_key(&G), &mut [Fault::None; 2]);
        assert!(matches!(n.delete(0, KEY), Ok(Reply::Mutated { .. })));
        // Core 1 imported the range; core 0 does not learn it before the node stops.
        n.run_until(|n| n.hosting.holds(G, 1), &mut [Fault::None; 2]);
        for _ in 0..20 {
            n.turn(&mut [Fault::None; 2]);
        }
        assert!(n.cores[0].core.store().group(G).is_some());
        let mut n = n.restart();
        assert!(n.hosting.holds(G, 0) && n.hosting.holds(G, 1));
        n.set(&BTreeMap::from([(G, (1, 7))]));
        let completes = Group0Command::CompleteRelocate { group: G, core: 1 };
        n.run_until(
            |n| n.leads(1) && n.cores[1].group0.contains(&completes) && n.caught_up(1),
            &mut [Fault::None; 2],
        );
        assert!(n.cores[0].core.store().group(G).is_none(), "the old copy is gone");
        assert!(n.hosting.single(G) == Some(1));
        assert_eq!(n.handed, [1, 0], "the old copy handed the range over again");
        assert!(!n.cores[1].holds(KEY), "the deletion came with its log");
    }

    /// A node that stops after its range applied `Relocate` and before anything of it reached
    /// its LSM's files finds `Relocate` in its log (007 FR-011): the replica applies it again,
    /// goes on applying and is exported while it runs.
    #[test]
    fn a_range_that_restarts_after_relocate_goes_on_and_is_exported_again() {
        let mut n = Node::new();
        n.set(&BTreeMap::from([(G, (1, 7))]));
        n.run_until(|n| n.cores[0].rel.ahead.contains_key(&G), &mut [Fault::None; 2]);
        let mut n = n.restart();
        assert!(n.hosting.holds(G, 0) && !n.hosting.holds(G, 1));
        n.set(&BTreeMap::from([(G, (1, 7))]));
        n.run_until(|n| n.cores[0].rel.ahead.contains_key(&G), &mut [Fault::None; 2]);
        assert!(n.leads(0), "it runs on while it is exported again");
        let completes = Group0Command::CompleteRelocate { group: G, core: 1 };
        n.run_until(
            |n| n.leads(1) && n.cores[1].group0.contains(&completes) && n.caught_up(1),
            &mut [Fault::None; 2],
        );
        assert!(n.cores[0].core.store().group(G).is_none(), "the old copy is gone");
        assert_eq!(n.handed, [1, 0]);
    }

    #[test]
    fn a_range_whose_restored_state_does_not_move_it_is_not_handed_over() {
        // A replica opened from what its LSM holds may look halted until its snapshot restores
        // the state it really has: once read, its files go only if it is still halted.
        let mut n = Node::new();
        let c = &mut n.cores[0];
        c.rel.out.insert(G, Out::Read { target: 1, files: Vec::new(), at: 0, linked: Vec::new() });
        let lsm = c.lsm.clone();
        c.rel.step(&mut c.core, &mut c.host, &mut c.r, &lsm, Nanos::from_secs(9));
        assert!(c.rel.take_msgs().is_empty() && c.r.is_open(G) && c.core.status(G).is_some());
        assert!(c.rel.out.is_empty());
    }

    #[test]
    fn messages_for_ranges_this_core_does_not_move_change_nothing() {
        let mut n = Node::new();
        let c = &mut n.cores[0];
        c.rel.on_message(&mut c.core, &mut c.r, &c.lsm, RelocateMsg::Imported { group: G });
        c.rel.on_message(&mut c.core, &mut c.r, &c.lsm, RelocateMsg::Failed { group: G });
        assert!(c.r.is_open(G) && c.rel.take_msgs().is_empty());
        // Completions of jobs that are not this module's go back.
        assert_eq!(c.rel.on_exported(999, Vec::new()), Err(Vec::new()));
        assert!(c.rel.on_ingested(&mut c.core, &c.lsm, 999, Ok(())).is_err());
        assert!(!c.rel.on_cleared(&c.lsm, 999));
        // A disk result nobody waits for is dropped.
        c.rel.on_io_done(
            &c.lsm,
            IoDone::Err { op: IoOp::Close { file: FileId(1) }, errno: IoErrno::NotFound },
        );
        // A hand-over of a range already running here is answered as imported, and one on its
        // way is not taken twice.
        let imp = GroupImport {
            conf: Default::default(),
            hard: Default::default(),
            index: 0,
            term: 0,
            state: Vec::new(),
            entries: Vec::new(),
            led: None,
            leader: None,
        };
        let h = Handover {
            group: G,
            from: 1,
            imp: Some(imp),
            intervals: Vec::new(),
            files: Vec::new(),
            linked: Vec::new(),
        };
        c.rel.on_message(&mut c.core, &mut c.r, &c.lsm, RelocateMsg::Handover(Box::new(h)));
        let msgs = c.rel.take_msgs();
        assert!(matches!(msgs[..], [(1, RelocateMsg::Imported { group: G })]));
    }

    fn handover(g: GroupId, files: Vec<Vec<u8>>) -> Box<Handover> {
        let imp = GroupImport {
            conf: Default::default(),
            hard: Default::default(),
            index: 0,
            term: 0,
            state: Vec::new(),
            entries: Vec::new(),
            led: None,
            leader: None,
        };
        Box::new(Handover {
            group: g,
            from: 0,
            imp: Some(imp),
            intervals: vec![(vec![1], vec![4])],
            files,
            linked: Vec::new(),
        })
    }

    #[test]
    fn the_holder_is_the_other_core_that_has_the_range() {
        let n = Node::new();
        assert_eq!(n.cores[1].rel.holder(G), Some(0));
        assert_eq!(n.cores[0].rel.holder(G), None, "this core");
        assert_eq!(n.cores[1].rel.holder(GroupId(55)), None, "nobody");
    }

    /// A range that leaves goes on taking writes after its `Relocate`, while it is exported, and
    /// proposes no more from the step before its leader proposes its cut (007 FR-011, H-059):
    /// the writes proposed before are applied on this core, and none goes into the log behind
    /// the cut (H-025).
    #[test]
    fn a_range_that_leaves_takes_writes_after_relocate_and_none_as_its_cut_is_proposed() {
        let mut n = Node::new();
        let arriving = GroupId(56);
        n.set(&BTreeMap::from([(G, (1, 8)), (arriving, (0, 9))]));
        assert_eq!(n.cores[0].rel.leaving().count(), 0, "it still takes writes");
        assert_eq!(n.cores[1].rel.leaving().count(), 0);
        let went_on =
            |n: &Node| range_sm(&n.cores[0].core, G).is_some_and(|sm| goes_on(sm, (1, 8)));
        let (mut open_after, mut closed_first) = (false, false);
        for _ in 0..400 {
            n.turn(&mut [Fault::None; 2]);
            if n.handed[0] == 1 {
                break;
            }
            let leaving: Vec<GroupId> = n.cores[0].rel.leaving().collect();
            open_after |= went_on(&n) && leaving.is_empty();
            closed_first |= went_on(&n) && leaving == [G];
            assert!(leaving.is_empty() || leaving == [G], "{leaving:?}");
        }
        assert_eq!(n.handed, [1, 0], "it stopped at its cut and was handed over");
        assert!(open_after, "it took writes after its `Relocate`");
        assert!(closed_first, "it stopped proposing writes before its cut went into the log");
    }

    /// A replica that goes on applying and does not lead stops on its own once its files are
    /// read, and one that leads waits for its cut in the log (007 FR-011).
    #[test]
    fn a_replica_that_does_not_lead_stops_on_its_own_once_its_files_are_read() {
        let mut n = Node::new();
        n.set(&BTreeMap::from([(G, (1, 7))]));
        n.run_until(|n| n.cores[0].rel.ahead.contains_key(&G), &mut [Fault::None; 2]);
        let c = &n.cores[0];
        assert!(matches!(c.rel.out.get(&G), Some(Out::Exporting { .. })));
        assert!(!c.rel.stops_alone(G, false), "its files are not read yet");
        let read = |n: &Node| matches!(n.cores[0].rel.out.get(&G), Some(Out::Read { .. }));
        n.run_until(read, &mut [Fault::None; 2]);
        let now = n.now;
        let c = &mut n.cores[0];
        assert!(c.rel.stops_alone(G, false));
        assert!(!c.rel.stops_alone(G, true), "a leader's cut goes through its log");
        // The leader this replica is goes on: its own cut is not due yet, and its move is not
        // over in Group 0.
        c.rel.cut(&c.core, &c.r, now);
        let sm = range_sm(&c.core, G).expect("the range");
        assert!(goes_on(sm, (1, 7)));
        sm.cut();
        assert!(sm.halted());
    }

    /// A write that the cut of its range finds applied is answered with its result (H-025). The
    /// node moves its data core and then hands the host what the core finished, so a range
    /// handed over in the step that saw it stopped took with it the writes applied in that turn:
    /// one made durable together with the cut got `Unavailable`, and its client could not tell
    /// whether it was applied. The first run of the sustained load on Linux with io_uring ended
    /// with four documents unlike the model (13-11-2026).
    #[test]
    fn a_write_applied_with_the_cut_is_answered_before_the_range_is_handed_over() {
        let mut n = Node::new();
        n.set(&BTreeMap::from([(G, (1, 7))]));
        let read = |n: &Node| matches!(n.cores[0].rel.out.get(&G), Some(Out::Read { .. }));
        n.run_until(read, &mut [Fault::None; 2]);
        assert_eq!(n.cores[0].rel.leaving().count(), 0, "its cut is not due yet");
        // The log's disk answers nothing from here: the write and the cut reach it together.
        n.cores[0].slow_log = true;
        let (now, wall) = (n.now, n.now.0 / 1_000_000);
        let c = &mut n.cores[0];
        let last = c.core.status(G).expect("the range").last_index;
        let wc = WriteConcern { w: W::Majority, j: true };
        let req = DeleteReq { g: G, key: KEY.to_vec(), dedup: None, wc };
        let id = c.host.delete(&mut c.core, req, now, wall);
        let both =
            move |n: &Node| n.cores[0].core.status(G).is_some_and(|s| s.last_index == last + 2);
        n.run_until(both, &mut [Fault::None; 2]);
        n.cores[0].slow_log = false;
        n.run_until(|n| n.handed[0] == 1, &mut [Fault::None; 2]);
        let replies = n.cores[0].host.take_replies();
        let answer = replies.into_iter().find(|(r, _)| *r == id).map(|(_, a)| a);
        assert!(matches!(answer, Some(Ok(Reply::Mutated { .. }))), "{answer:?}");
    }

    /// A replica that stopped proposes no writes, even if nothing told its host that the range
    /// leaves (H-025): a leader of a later term does not know the proposals of an earlier one.
    #[test]
    fn a_replica_that_stopped_proposes_no_writes_whoever_proposed_its_cut() {
        let mut n = Node::new();
        n.stop(8);
        let (now, wall) = (n.now, n.now.0 / 1_000_000);
        let c = &mut n.cores[0];
        assert_eq!(c.rel.leaving().count(), 0);
        let wc = WriteConcern { w: W::Majority, j: true };
        let req = DeleteReq { g: G, key: KEY.to_vec(), dedup: None, wc };
        let id = c.host.delete(&mut c.core, req, now, wall);
        let answer = c.host.take_replies().into_iter().find(|(r, _)| *r == id).map(|(_, a)| a);
        assert_eq!(answer, Some(Err(RangeError::NotLeader { hint: NodeId(0) })));
    }

    /// A range takes writes while its files are exported, and its new core applies the entries
    /// that followed (007 FR-011, H-059 of the native tests). A range that stopped for its whole
    /// export was served by no one meanwhile where it has a single voter: the 16 clients of
    /// the sustained load had a command of 0,25 to 1,2 s at once in each core change.
    #[test]
    fn a_range_takes_writes_while_it_is_exported_and_its_new_core_applies_them() {
        const OTHER: &[u8] = &[2, b'o'];
        let mut n = Node::new();
        let value = [9u8; 64];
        let w = [EntryWrite { key: OTHER, kind: Kind::Put, value: &value }];
        let ts = Hlc { physical: 2, logical: 0 };
        n.cores[0].lsm.borrow_mut().write_entry(GroupId(90), 2, ts, &w).unwrap();
        // A write through the range's log: its last entry has a mark to export up to.
        assert!(matches!(n.delete(0, OTHER), Ok(Reply::Mutated { .. })));
        n.set(&BTreeMap::from([(G, (1, 7))]));
        n.run_until(|n| n.cores[0].rel.ahead.contains_key(&G), &mut [Fault::None; 2]);
        assert!(n.leads(0), "it runs on while it is exported");
        // Written after the state the export starts from: only the hand-over's entries carry it.
        assert!(matches!(n.delete(0, KEY), Ok(Reply::Mutated { .. })), "it still takes writes");
        let completes = Group0Command::CompleteRelocate { group: G, core: 1 };
        n.run_until(
            |n| n.leads(1) && n.cores[1].group0.contains(&completes) && n.caught_up(1),
            &mut [Fault::None; 2],
        );
        assert!(n.cores[0].core.store().group(G).is_none(), "the old copy is gone");
        assert!(!n.cores[1].holds(KEY), "the new core applied the deletion that followed");
        assert!(!n.cores[1].holds(OTHER));
    }

    #[test]
    fn an_imported_range_already_gone_from_the_old_core_leaves_at_once() {
        let mut n = Node::new();
        let gone = GroupId(55);
        n.hosting.add(gone, 0);
        let c = &mut n.cores[0];
        c.rel.out.insert(gone, Out::Imported { intervals: Vec::new() });
        let lsm = c.lsm.clone();
        c.rel.step(&mut c.core, &mut c.host, &mut c.r, &lsm, Nanos::from_secs(9));
        assert!(!c.rel.out.contains_key(&gone) && !n.hosting.holds(gone, 0));
        // Durable steps of ranges this module is not moving change nothing.
        let c = &mut n.cores[0];
        c.rel.out.insert(gone, Out::Sent { intervals: Vec::new() });
        c.rel.durable(&mut c.r, &lsm, Durable::Imported(gone));
        c.rel.durable(&mut c.r, &lsm, Durable::Removed(gone));
        assert!(matches!(c.rel.out.get(&gone), Some(Out::Sent { .. })));
        assert!(!n.hosting.holds(gone, 0));
    }

    /// The files of a hand-over go to the disk a few operations at a time (007 FR-011, H-060
    /// of the native tests): the disk thread takes a core's operations in order, and with every
    /// file queued at once the appends to the log and the blocks of the reads waited behind
    /// them, up to 0,26 s.
    #[test]
    fn the_operations_of_a_hand_over_go_to_the_disk_a_few_at_a_time() {
        let mut n = Node::new();
        let c = &mut n.cores[1];
        let g = GroupId(58);
        let files = vec![vec![7u8; 16]; 8];
        c.rel.on_message(&mut c.core, &mut c.r, &c.lsm, RelocateMsg::Handover(handover(g, files)));
        let queued = c.rel.ops.len();
        assert!(queued > 2 * MAX_IN_FLIGHT, "{queued} operations for eight files");
        let mut handed: VecDeque<IoOp> = std::iter::from_fn(|| c.rel.poll_io()).collect();
        assert_eq!(handed.len(), MAX_IN_FLIGHT);
        // Each one that comes back lets the next one go.
        let done = c.disk.execute(handed.pop_front().unwrap());
        c.rel.on_io_done(&c.lsm, done);
        handed.extend(std::iter::from_fn(|| c.rel.poll_io()));
        assert_eq!(handed.len(), MAX_IN_FLIGHT);
        assert_eq!(c.rel.ops.len(), queued - MAX_IN_FLIGHT - 1);
    }

    #[test]
    fn a_hand_over_on_its_way_is_not_taken_twice() {
        let mut n = Node::new();
        let c = &mut n.cores[1];
        let g = GroupId(56);
        c.rel.on_message(
            &mut c.core,
            &mut c.r,
            &c.lsm,
            RelocateMsg::Handover(handover(g, vec![vec![7; 16]])),
        );
        let left = |r: &Relocations| match r.inbound.get(&g) {
            Some(In::Writing { left, .. }) => *left,
            _ => 0,
        };
        let first = left(&c.rel);
        assert!(first > 0);
        c.rel.on_message(
            &mut c.core,
            &mut c.r,
            &c.lsm,
            RelocateMsg::Handover(handover(g, Vec::new())),
        );
        assert_eq!(left(&c.rel), first, "the first stays");
        assert!(c.rel.take_msgs().is_empty());
        // A hand-over without files goes straight to its ingestion.
        let empty = GroupId(57);
        c.rel.on_message(
            &mut c.core,
            &mut c.r,
            &c.lsm,
            RelocateMsg::Handover(handover(empty, Vec::new())),
        );
        assert!(matches!(c.rel.inbound.get(&empty), Some(In::Ingesting { .. })));
    }

    /// The files an export linked whole are not read: their names go with the hand-over, and
    /// they are removed when the hand-over is given up (004 FR-033).
    #[test]
    fn linked_files_go_unread_and_their_names_go_when_the_export_is_given_up() {
        let mut n = Node::new();
        let c = &mut n.cores[1];
        let linked = FileRef {
            path: "relocate/out-55-1/000007.sst".into(),
            size: 4096,
            history: Some(("relocate/out-55-1/000008.sst".into(), 4096)),
            group: 2,
            // A value file both point to goes once (004 FR-034).
            values: vec![("relocate/out-55-1/000009.sst".into(), 8192)],
            history_values: vec![
                ("relocate/out-55-1/000009.sst".into(), 8192),
                ("relocate/out-55-1/000010.sst".into(), 8192),
            ],
        };
        c.rel.out.insert(
            GroupId(55),
            Out::Exporting { target: 0, jobs: vec![5], files: Vec::new(), at: 0 },
        );
        assert_eq!(c.rel.on_exported(5, vec![linked.clone()]), Ok(()));
        let read = c.rel.out.get(&GroupId(55));
        assert!(
            matches!(read, Some(Out::Read { files, linked: l, .. }) if files.is_empty() && *l == [linked.clone()])
        );
        assert!(c.rel.ops.is_empty(), "nothing is read");
        c.rel.drop_out(GroupId(55));
        let removed: Vec<IoOp> = c.rel.ops.drain(..).map(|(op, _)| op).collect();
        assert_eq!(
            removed,
            vec![
                IoOp::Remove { path: linked.path.clone() },
                IoOp::Remove { path: linked.history.clone().expect("history").0 },
                IoOp::Remove { path: linked.values[0].0.clone() },
                IoOp::Remove { path: linked.history_values[1].0.clone() },
            ]
        );
    }

    /// Where the cores share a file system, the files an export wrote go unread like the linked
    /// ones: their names go with the hand-over, and they are removed when it is given up. Without
    /// a shared file system they are read.
    #[test]
    fn written_files_go_by_name_where_the_cores_share_a_file_system() {
        let written = FileRef::new("relocate/out-55-1/000011.sst".into(), 8192);
        let exporting = Out::Exporting { target: 0, jobs: vec![5], files: Vec::new(), at: 0 };
        let mut n = Node::new();
        let c = &mut n.cores[1];
        c.rel.link = true;
        c.rel.out.insert(GroupId(55), exporting);
        assert_eq!(c.rel.on_exported(5, vec![written.clone()]), Ok(()));
        let read = c.rel.out.get(&GroupId(55));
        assert!(
            matches!(read, Some(Out::Read { files, linked, .. }) if files.is_empty() && *linked == [written.clone()]),
            "the written file goes by name"
        );
        assert!(c.rel.ops.is_empty(), "nothing is read");
        c.rel.drop_out(GroupId(55));
        let removed: Vec<IoOp> = c.rel.ops.drain(..).map(|(op, _)| op).collect();
        assert_eq!(removed, vec![IoOp::Remove { path: written.path.clone() }]);
        // Cores with disks of their own read it.
        let c = &mut n.cores[0];
        c.rel.out.insert(
            GroupId(56),
            Out::Exporting { target: 1, jobs: vec![6], files: Vec::new(), at: 0 },
        );
        assert_eq!(c.rel.on_exported(6, vec![written.clone()]), Ok(()));
        assert!(matches!(c.rel.out.get(&GroupId(56)), Some(Out::Reading { .. })));
        let reads = c.rel.ops.iter().filter(|(op, _)| matches!(op, IoOp::ReadAt { .. })).count();
        assert_eq!(reads, 1);
    }

    #[test]
    fn job_completions_of_other_jobs_go_back() {
        let mut n = Node::new();
        let c = &mut n.cores[1];
        c.rel.out.insert(
            GroupId(55),
            Out::Exporting { target: 0, jobs: vec![5], files: Vec::new(), at: 0 },
        );
        c.rel.inbound.insert(
            GroupId(56),
            In::Ingesting { h: handover(GroupId(56), Vec::new()), refs: Vec::new(), job: 5 },
        );
        c.rel.inbound.insert(
            GroupId(57),
            In::Clearing { h: handover(GroupId(57), Vec::new()), refs: Vec::new(), job: 6 },
        );
        assert_eq!(c.rel.on_exported(999, Vec::new()), Err(Vec::new()));
        assert!(c.rel.on_ingested(&mut c.core, &c.lsm, 999, Ok(())).is_err());
        assert!(!c.rel.on_cleared(&c.lsm, 999));
        // The right ones move their range on.
        assert_eq!(c.rel.on_exported(5, Vec::new()), Ok(()));
        assert!(matches!(c.rel.out.get(&GroupId(55)), Some(Out::Read { target: 0, .. })));
        assert!(c.rel.on_cleared(&c.lsm, 6));
        assert!(matches!(c.rel.inbound.get(&GroupId(57)), Some(In::Ingesting { .. })));
    }

    #[test]
    fn a_range_with_data_flushed_on_the_target_core_is_cleared_before_the_ingestion() {
        let mut n = Node::new();
        let value = [1u8; 8];
        let w = [EntryWrite { key: &[3, b'x'], kind: Kind::Put, value: &value }];
        let ts = Hlc { physical: 1, logical: 0 };
        n.cores[1].lsm.borrow_mut().write_entry(G, 1, ts, &w).unwrap();
        n.cores[1].lsm.borrow_mut().flush();
        let mut faults = [Fault::None; 2];
        n.run_until(|n| n.cores[1].lsm.borrow().flushed_index(G) > 0, &mut faults);
        n.relocate(&mut faults);
    }

    /// The target core clears what a drop left over a range's keys as soon as Group 0 moves the
    /// range to it, while the old core exports the range, which goes on serving there (lane
    /// STOR4: half of the ranges that came to a core were refused by the ingestion once the
    /// hand-over came, then cleared, then ingested, serving nothing for up to 11 s meanwhile).
    #[test]
    fn the_target_core_clears_what_a_drop_left_of_the_range_before_its_hand_over_comes() {
        let mut n = Node::new();
        // An earlier range with the same keys left core 1: its drop left a tombstone there.
        n.cores[1].lsm.borrow_mut().drop_range(GroupId(91), vec![(vec![1], vec![4])]);
        for _ in 0..5 {
            n.turn(&mut [Fault::None; 2]);
        }
        assert!(n.cores[1].lsm.borrow().ingest_refused(&[(vec![1], vec![4])]));
        n.set(&BTreeMap::from([(G, (1, 7))]));
        n.run_until(
            |n| n.cores[1].rel.clearing_ahead.contains_key(&G) || n.handed[0] > 0,
            &mut [Fault::None; 2],
        );
        assert_eq!(n.handed[0], 0, "core 1 asked for the clearing once the hand-over came");
        let completes = Group0Command::CompleteRelocate { group: G, core: 1 };
        n.run_until(
            |n| n.leads(1) && n.cores[1].group0.contains(&completes),
            &mut [Fault::None; 2],
        );
        n.cores[1].lsm.borrow_mut().flush();
        assert!(n.cores[1].has_key(), "with its data");
    }

    #[test]
    fn a_read_export_waits_while_its_group_is_busy_with_the_disk() {
        let mut n = Node::new();
        n.stop(7);
        let c = &mut n.cores[0];
        let at = range_sm(&c.core, G).map(StateMachine::applied_index).expect("the range");
        c.rel.out.insert(G, Out::Read { target: 1, files: Vec::new(), at, linked: Vec::new() });
        // An entry on its way to the disk: the group cannot close yet.
        let payload = Command::Relocate { core: 1, intent: 7 }.encode();
        let build = |_| Ok::<_, std::convert::Infallible>(payload);
        let now = n.now + Nanos::from_millis(1);
        let _ = c.core.propose_at(G, Hlc { physical: 0, logical: 0 }, now, build);
        let lsm = c.lsm.clone();
        c.rel.step(&mut c.core, &mut c.host, &mut c.r, &lsm, now);
        assert!(matches!(c.rel.out.get(&G), Some(Out::Read { .. })), "it waits");
        assert!(c.rel.take_msgs().is_empty() && c.core.status(G).is_some());
    }

    #[test]
    fn an_export_older_than_the_state_it_would_go_with_is_exported_again() {
        // H-046 of the native tests: a halted copy that installs a snapshot while its export runs
        // would hand over the files from before the snapshot with the state after it.
        let mut n = Node::new();
        n.stop(7);
        let c = &mut n.cores[0];
        let applied = range_sm(&c.core, G).map(StateMachine::applied_index).expect("the range");
        c.rel.out.insert(
            G,
            Out::Read { target: 1, files: Vec::new(), at: applied - 1, linked: Vec::new() },
        );
        let lsm = c.lsm.clone();
        c.rel.step(&mut c.core, &mut c.host, &mut c.r, &lsm, n.now);
        assert!(c.rel.take_msgs().is_empty(), "nothing is handed over");
        assert!(c.core.status(G).is_some(), "the group stays open");
        c.rel.step(&mut c.core, &mut c.host, &mut c.r, &lsm, n.now);
        assert!(
            matches!(c.rel.out.get(&G), Some(Out::Exporting { at, .. }) if *at == applied),
            "exported again, at the state it goes with"
        );
    }

    /// 007 FR-040: the new half of a cut that Group 0 records for another core (its move
    /// recorded with the split's completion) never starts on its parent's core. That core
    /// exports the half's local keys and data from the files of the cut, once, and the target
    /// core starts it from them; the parent's core drops them once Group 0 has the half there.
    /// Started on the parent's core and then moved, every new collection's partitions were cut
    /// and exported from one core, two moves each, and the writes of a range between its
    /// hand-over and its import were refused (`tables_made_in_a_row`, lanes STOR and STOR2).
    /// The range born from the cut of `G` at `[3]` in the tests of FR-040.
    const HALF: GroupId = GroupId(2);
    /// A key of `HALF`.
    const UPPER: &[u8] = &[3, b'x'];

    /// Group 0's descriptors of `G` and `HALF` once the cut is completed, `HALF` on `core`.
    fn cut_descs(core: u16) -> Vec<RangeDesc> {
        let mut left = desc();
        left.end = vec![3];
        left.generation = 2;
        let mut half = desc();
        half.group = HALF;
        half.start = vec![3];
        half.core = core;
        vec![left, half]
    }

    /// A node whose range `G`, with `UPPER` past `[3]`, applied the cut Group 0 recorded at
    /// `[3]` into `HALF`, and Group 0's completion of it, with `HALF`'s move to core 1.
    fn cut_for_core_one() -> Node {
        let mut n = Node::new();
        let value = [7u8; 64];
        let w = [EntryWrite { key: UPPER, kind: Kind::Put, value: &value }];
        let ts = Hlc { physical: 2, logical: 0 };
        n.cores[0].lsm.borrow_mut().write_entry(GroupId(90), 2, ts, &w).unwrap();
        let mut parent = desc();
        parent.pending_split = Some(vec![3]);
        let splits = BTreeMap::from([(G, HALF)]);
        n.set_ranges(&Ranges { descs: vec![parent], splits, ..Ranges::default() });
        let cut = |n: &Node| {
            n.cores[0].group0.iter().any(|c| matches!(c, Group0Command::CompleteSplit { .. }))
        };
        for _ in 0..3_000 {
            if cut(&n) {
                break;
            }
            n.lead_turn();
        }
        assert!(cut(&n), "the leader cuts");
        n.set_born_move();
        n
    }

    impl Node {
        /// Group 0 completed the cut of `G` with `HALF`'s move to core 1.
        fn set_born_move(&mut self) {
            let relocations = BTreeMap::from([(HALF, (1, 9))]);
            self.set_ranges(&Ranges { descs: cut_descs(0), relocations, ..Ranges::default() });
        }

        /// Runs until core 1 leads `HALF` and asks to complete its move; `HALF` never runs on
        /// core 0 meanwhile.
        fn born_on_one(&mut self) {
            let completes = Group0Command::CompleteRelocate { group: HALF, core: 1 };
            for _ in 0..3_000 {
                let c0 = &self.cores[0];
                assert!(c0.core.store().group(HALF).is_none(), "it never starts on core 0");
                let c1 = &self.cores[1];
                let done = c1.r.is_open(HALF)
                    && c1.core.status(HALF).is_some_and(|s| s.role == Role::Leader)
                    && c1.group0.contains(&completes);
                if done {
                    return;
                }
                self.lead_turn();
            }
            panic!("core 1 never led the half");
        }
    }

    #[test]
    fn a_half_born_for_another_core_starts_there_from_the_files_of_its_cut_exported_once() {
        let mut n = cut_for_core_one();
        n.born_on_one();
        assert_eq!(n.handed, [1, 0], "its files were handed over once");
        assert!(n.cores[1].holds(UPPER), "with its data");
        assert!(n.cores[0].holds(UPPER), "kept on core 0 until Group 0 has the half on core 1");
        // Group 0 has it on core 1: core 0 drops what it held of it.
        n.set_ranges(&Ranges { descs: cut_descs(1), ..Ranges::default() });
        for _ in 0..50 {
            n.lead_turn();
        }
        assert!(!n.cores[0].holds(UPPER), "dropped on core 0");
        assert!(n.cores[1].holds(UPPER));
        assert_eq!(n.handed, [1, 0]);
    }

    /// 026 drivers' battery (rust, r2, tdb3, 7-12-2026, range 163): the leader on another node
    /// completed the half's move in Group 0 while core 1 of this node still wrote its files. Core
    /// 0 found the keys of its cut in its LSM, no core of the node holding the half, and took it
    /// back and started it; core 1 imported it at once, core 0 handed its copy over a second time,
    /// and the copy that started on core 1 stopped («its snapshot could not be saved»). The half
    /// is handed over once, never starts on core 0, and starts on core 1.
    #[test]
    fn a_half_whose_move_ends_in_group_0_before_its_target_core_took_it_is_handed_over_once() {
        let mut n = cut_for_core_one();
        let arriving = |n: &Node| n.cores[1].rel.inbound.contains_key(&HALF);
        for _ in 0..3_000 {
            if arriving(&n) {
                break;
            }
            n.lead_turn();
        }
        assert!(arriving(&n), "core 1 takes the files");
        // The move ends in Group 0: the descriptor names core 1, no intent is left.
        n.set_ranges(&Ranges { descs: cut_descs(1), ..Ranges::default() });
        let led = |n: &Node| {
            let c1 = &n.cores[1];
            c1.r.is_open(HALF) && c1.core.status(HALF).is_some_and(|s| s.role == Role::Leader)
        };
        for _ in 0..3_000 {
            assert!(n.cores[0].core.store().group(HALF).is_none(), "it never starts on core 0");
            assert!(n.cores[1].core.take_stops().is_empty(), "no range stops on core 1");
            if led(&n) && !n.hosting.holds(HALF, 0) {
                break;
            }
            n.lead_turn();
        }
        assert!(led(&n), "core 1 leads the half");
        assert_eq!(n.handed, [1, 0], "its files were handed over once");
        assert!(n.cores[1].holds(UPPER), "with its data");
        for _ in 0..50 {
            n.lead_turn();
        }
        assert!(!n.cores[0].holds(UPPER), "dropped on core 0");
        assert!(n.cores[1].holds(UPPER));
    }

    /// The other half of range 163's stop on tdb3: core 1 opened its copy at 20.715 while its
    /// import was not durable yet («imported» at 22.259), no other core of the node listing the
    /// range, and the copy stopped at once («its snapshot could not be saved»). The target core
    /// opens nothing of a range whose hand-over it is still taking, whatever the node's table of
    /// cores says.
    #[test]
    fn the_target_core_opens_no_copy_of_a_range_whose_import_is_not_durable() {
        let mut n = Node::new();
        n.set(&BTreeMap::from([(G, (1, 7))]));
        let importing =
            |n: &Node| matches!(n.cores[1].rel.inbound.get(&G), Some(In::Importing { .. }));
        for _ in 0..3_000 {
            if importing(&n) {
                break;
            }
            n.cores[1].slow_log = n.cores[1].rel.inbound.contains_key(&G);
            n.turn(&mut [Fault::None; 2]);
        }
        assert!(importing(&n), "core 1 writes the range to its log");
        n.cores[1].slow_log = true;
        // The node's table lists core 1 from an earlier import of the range (the born one on
        // tdb3) and no longer core 0.
        n.hosting.add(G, 1);
        n.hosting.remove(G, 0);
        for _ in 0..20 {
            n.turn(&mut [Fault::None; 2]);
            assert!(!n.cores[1].r.is_open(G), "opened before its import is durable");
        }
        n.cores[1].slow_log = false;
        n.run_until(|n| n.leads(1), &mut [Fault::None; 2]);
        assert!(n.cores[1].core.take_stops().is_empty(), "its copy runs");
    }

    /// A node that stops while core 1 ingests the half's files, before it started the half,
    /// finds the half again on core 0, never started: core 0 hands its files over once more,
    /// and core 1 clears whatever it ingested before and takes them (007 FR-040).
    #[test]
    fn a_half_born_for_another_core_is_handed_over_again_after_a_restart() {
        let mut n = cut_for_core_one();
        let ingesting =
            |n: &Node| matches!(n.cores[1].rel.inbound.get(&HALF), Some(In::Ingesting { .. }));
        for _ in 0..3_000 {
            if ingesting(&n) {
                break;
            }
            n.lead_turn();
        }
        assert!(ingesting(&n), "core 1 ingests the files");
        let disks = n.cores.map(|c| {
            c.lsm.borrow_mut().flush();
            let Core { mut disk, lsm, .. } = c;
            for _ in 0..20 {
                let _ = lsm.borrow_mut().run_io(&mut disk, Nanos::ZERO);
            }
            disk
        });
        let hosting = Hosting::default();
        let [d0, d1] = disks;
        let cores = [Core::start(0, d0, &hosting), Core::start(1, d1, &hosting)];
        let mut n = Node { cores, hosting, now: Nanos::ZERO, hold_back: false, handed: [0; 2] };
        assert!(n.hosting.single(HALF).is_none(), "no core started it");
        n.set_born_move();
        n.born_on_one();
        assert_eq!(n.handed, [1, 0], "core 0 handed it over again");
        assert!(n.cores[1].holds(UPPER));
    }

    #[test]
    fn a_leader_halted_for_an_earlier_intent_proposes_nothing_for_a_newer_one() {
        let mut n = Node::new();
        n.stop(7);
        let c = &mut n.cores[0];
        assert!(c.core.status(G).is_some_and(|s| s.role == Role::Leader), "the only voter");
        let last = c.core.store().group(G).map(|l| l.last_index());
        c.rel.set_intents(&BTreeMap::from([(G, (1, 8))]));
        c.rel.lead(&mut c.core, &mut c.host, &c.r, Nanos::from_secs(60));
        assert_eq!(c.core.store().group(G).map(|l| l.last_index()), last, "no new entry");
        assert!(c.rel.take_group0().is_empty());
    }
}
