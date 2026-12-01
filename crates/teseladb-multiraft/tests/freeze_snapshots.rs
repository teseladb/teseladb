//! A core takes the snapshots of its groups right before its storage freezes what they wrote
//! (012 FR-042): each one at the group's last applied entry, so that the flush of what froze
//! lets it be saved and the log's entries go. One that already waited is replaced only when no
//! earlier flush is behind, and a group with more replicas keeps its snapshots as they were.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use teseladb_multiraft::{
    ApplyCtx, ApplyError, CoreConfig, GroupDesc, MultiRaftCore, RestoreError, StateMachine,
};
use teseladb_raftlog::{CoreStore, Disk, MemDisk, StorageConfig};
use teseladb_types::{GroupId, Nanos, NodeId};

const A: GroupId = GroupId(4);
const B: GroupId = GroupId(5);
const ME: NodeId = NodeId(1);
const TICK: Nanos = Nanos::from_millis(10);
const WALL0: u64 = 1_800_000_000_000;
/// Entries a memtable of the storage holds before it asks to be frozen.
const FULL: usize = 6;

/// The storage the groups of a core share: a memtable that fills, those frozen that wait for
/// their flush, and what each group has in a file.
#[derive(Default)]
struct Storage {
    active: Vec<(GroupId, u64)>,
    frozen: VecDeque<Vec<(GroupId, u64)>>,
    flushed: BTreeMap<GroupId, u64>,
    wants: bool,
    freezes: u64,
    /// Entries past the last one applied that the groups report as applied: a state machine
    /// reopened over storage that already holds them.
    ahead: u64,
}

impl Storage {
    /// Flushes the oldest frozen memtable.
    fn flush_one(&mut self) {
        for (g, index) in self.frozen.pop_front().expect("a frozen memtable") {
            let at = self.flushed.entry(g).or_default();
            *at = (*at).max(index);
        }
    }

    /// The highest index of `g` the storage no longer needs from the log, if it needs any.
    fn floor(&self, g: GroupId) -> Option<u64> {
        let flushed = self.flushed.get(&g).copied().unwrap_or(0);
        let held = self.frozen.iter().chain([&self.active]).flatten();
        held.filter(|(of, index)| *of == g && *index > flushed)
            .map(|(_, index)| *index)
            .min()
            .map(|first| (first - 1).max(flushed))
    }
}

/// A group over the shared storage: it holds the log until what it applied is flushed.
struct Stored {
    group: GroupId,
    applied: u64,
    storage: Rc<RefCell<Storage>>,
}

impl StateMachine for Stored {
    type Output = u64;
    const HOLDS_LOG: bool = true;

    fn release_floor(&self) -> Option<u64> {
        self.storage.borrow().floor(self.group)
    }

    fn apply(&mut self, _: &[u8], ctx: &ApplyCtx) -> Result<u64, ApplyError> {
        self.applied = ctx.index;
        let mut s = self.storage.borrow_mut();
        s.active.push((self.group, ctx.index));
        s.wants = s.active.len() >= FULL;
        Ok(ctx.index)
    }

    fn skip(&mut self, index: u64) {
        self.applied = index;
    }

    fn snapshot(&self) -> Vec<u8> {
        self.applied.to_le_bytes().to_vec()
    }

    fn restore(&mut self, snap: &[u8]) -> Result<(), RestoreError> {
        let word = snap.try_into().map_err(|_| RestoreError("short snapshot".into()))?;
        self.applied = u64::from_le_bytes(word);
        Ok(())
    }

    fn wants_freeze(&self) -> bool {
        self.storage.borrow().wants
    }

    fn flushes_pending(&self) -> bool {
        !self.storage.borrow().frozen.is_empty()
    }

    fn freeze(&mut self) {
        let mut s = self.storage.borrow_mut();
        let full = std::mem::take(&mut s.active);
        s.frozen.push_back(full);
        s.wants = false;
        s.freezes += 1;
    }

    fn snapshots_at_freeze(&self) -> bool {
        true
    }

    fn applied_index(&self) -> u64 {
        self.applied + self.storage.borrow().ahead
    }
}

/// One core over a `MemDisk`, driven by hand, whose groups share one storage.
struct Core {
    core: MultiRaftCore<Stored>,
    disk: MemDisk,
    now: Nanos,
    storage: Rc<RefCell<Storage>>,
}

impl Core {
    /// A core that takes a snapshot by count every `snapshot_entries` entries.
    fn open(snapshot_entries: u64) -> Core {
        let mut disk = MemDisk::new();
        let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
        let cfg = CoreConfig { snapshot_entries, ..CoreConfig::new(ME, 0) };
        let core = MultiRaftCore::new(cfg, store, 7);
        Core { core, disk, now: Nanos::ZERO, storage: Rc::default() }
    }

    fn group(&mut self, group: GroupId, learners: Vec<NodeId>) {
        let desc = GroupDesc { group, voters: vec![ME], learners };
        let sm = Stored { group, applied: 0, storage: self.storage.clone() };
        self.core.create_group(desc, sm).unwrap();
        self.tick();
    }

    fn settle(&mut self) {
        while let Some(op) = self.core.poll_io(self.now) {
            let d = self.disk.execute(op);
            self.core.on_io_done(d, self.now);
        }
        let _ = self.core.drain_actions();
    }

    fn tick(&mut self) {
        self.now = self.now + TICK;
        self.core.on_tick(self.now, WALL0 + self.now.as_millis());
        self.settle();
    }

    /// Proposes an entry to `g` and waits until it is applied; its index.
    fn write(&mut self, g: GroupId) -> u64 {
        let before = self.applied(g);
        // A group with a learner elects its one voter after its election timeout.
        let mut proposed = false;
        for _ in 0..2_000 {
            proposed = proposed || self.core.propose(g, b"w", self.now).is_ok();
            self.tick();
            if proposed && self.applied(g) > before {
                return self.applied(g);
            }
        }
        panic!("the entry of {g:?} was not applied");
    }

    fn applied(&self, g: GroupId) -> u64 {
        self.core.state_machine(g).unwrap().applied
    }

    fn snapshot_index(&self, g: GroupId) -> u64 {
        self.core.store().group(g).unwrap().snapshot_index
    }

    fn freezes(&self) -> u64 {
        self.storage.borrow().freezes
    }

    fn flush_one(&mut self) {
        self.storage.borrow_mut().flush_one();
        self.tick();
    }

    /// Writes to `g` until the storage froze once more; the index of the last entry written.
    fn fill(&mut self, g: GroupId) -> u64 {
        let freezes = self.freezes();
        let mut last = 0;
        while self.freezes() == freezes {
            last = self.write(g);
            let held = self.storage.borrow().active.len();
            assert!(held <= FULL, "the full memtable was not frozen: it holds {held} entries");
        }
        last
    }
}

/// The snapshots by count are out of the way of the tests that look at those of a freeze: a
/// group takes its snapshot there however few entries it applied.
const NEVER: u64 = 1 << 40;

#[test]
fn the_snapshots_of_a_core_s_groups_are_taken_where_its_storage_freezes() {
    let mut c = Core::open(NEVER);
    c.group(A, Vec::new());
    c.group(B, Vec::new());
    assert_eq!(c.freezes(), 0);
    let mut last = (0, 0);
    while c.freezes() == 0 {
        last = (c.write(A), c.write(B));
        assert!(c.storage.borrow().active.len() <= FULL, "the full memtable was not frozen");
    }
    // The storage froze once every group had its snapshot taken; nothing is saved before the
    // flush, which holds the log back.
    assert_eq!(c.freezes(), 1);
    assert!(c.storage.borrow().active.is_empty());
    assert_eq!((c.snapshot_index(A), c.snapshot_index(B)), (0, 0));
    // Writes go on in the next memtable while the frozen one is flushed.
    let after = (c.write(A), c.write(B));
    assert!(after.0 > last.0 && after.1 > last.1);
    c.flush_one();
    // Each snapshot is of its group's last entry in what froze: the log keeps only what came
    // after it.
    assert_eq!((c.snapshot_index(A), c.snapshot_index(B)), last);
    assert_eq!(c.core.store().group(A).unwrap().first_index(), last.0 + 1);
}

#[test]
fn a_snapshot_that_waits_gives_way_to_the_freeze_s_only_when_no_flush_is_behind() {
    // A snapshot by count every two entries: one always waits when the memtable fills.
    let mut c = Core::open(2);
    c.group(A, Vec::new());
    let first = c.fill(A);
    // No flush was behind: the one that waited, of an entry at the start of the memtable, gave
    // way to the one of its last entry, and the flush frees the whole memtable's entries.
    c.flush_one();
    assert_eq!(c.snapshot_index(A), first);
    // Two memtables fill with no flush between them. The snapshot taken at the first freeze
    // waits for the first flush; at the second freeze a flush is behind, so it stays.
    let second = c.fill(A);
    let third = c.fill(A);
    assert!(third > second);
    c.flush_one();
    assert_eq!(c.snapshot_index(A), second, "the snapshot of the first flush was left to wait");
    c.flush_one();
    // The next one is taken as the snapshots by count are, and saved by a later flush.
    assert!(c.snapshot_index(A) >= second);
}

#[test]
fn a_group_that_wrote_little_takes_its_snapshot_at_the_freeze_too() {
    // A snapshot by count every thousand entries: neither group is due when A fills the
    // memtable, and B wrote one entry of it.
    let mut c = Core::open(1_000);
    c.group(A, Vec::new());
    c.group(B, Vec::new());
    let little = c.write(B);
    let last = c.fill(A);
    c.write(A);
    c.flush_one();
    assert_eq!((c.snapshot_index(A), c.snapshot_index(B)), (last, little));
}

/// The snapshots someone waits for that the release floor holds back, each with its index: the
/// layer above flushes for them only what they cover (012 FR-044).
#[test]
fn the_core_names_the_snapshots_that_wait_for_a_flush() {
    let mut c = Core::open(NEVER);
    c.group(A, Vec::new());
    c.group(B, Vec::new());
    assert_eq!(c.core.snapshots_awaiting_flush().count(), 0);
    let (a, b) = (c.write(A), c.write(B));
    // Asked for now, A's snapshot waits for what it wrote to be flushed; B's was not asked.
    assert!(c.core.snapshot_now(A));
    assert_eq!(c.core.snapshots_awaiting_flush().collect::<Vec<_>>(), vec![(A, a)]);
    assert!(c.core.snapshot_now(B));
    let mut waiting: Vec<_> = c.core.snapshots_awaiting_flush().collect();
    waiting.sort_unstable();
    assert_eq!(waiting, vec![(A, a), (B, b)]);
    // The flush of what they wrote saves both.
    c.storage.borrow_mut().freezes += 1;
    let full = std::mem::take(&mut c.storage.borrow_mut().active);
    c.storage.borrow_mut().frozen.push_back(full);
    c.flush_one();
    assert_eq!((c.snapshot_index(A), c.snapshot_index(B)), (a, b));
    assert_eq!(c.core.snapshots_awaiting_flush().count(), 0);
}

/// A state machine reopened over storage that holds entries past the snapshot Raft restarts from
/// reports them as applied before Raft hands them out again. A snapshot taken now is at the entry
/// Raft applied: one at the state machine's index would let the log go of entries Raft still has
/// to hand out, and the group would commit without applying (seed 574 of the simulator's
/// `range-docs`).
#[test]
fn a_snapshot_asked_for_is_at_the_entry_raft_applied_whatever_the_state_machine_reports() {
    let mut c = Core::open(NEVER);
    c.group(A, Vec::new());
    let mut last = 0;
    for _ in 0..3 {
        last = c.write(A);
    }
    c.storage.borrow_mut().ahead = 2;
    assert_eq!(c.core.state_machine(A).unwrap().applied_index(), last + 2);
    assert!(c.core.snapshot_now(A), "a snapshot at the entry Raft applied");
    assert_eq!(c.core.snapshots_awaiting_flush().collect::<Vec<_>>(), vec![(A, last)]);
    c.storage.borrow_mut().ahead = 0;
    c.storage.borrow_mut().freezes += 1;
    let full = std::mem::take(&mut c.storage.borrow_mut().active);
    c.storage.borrow_mut().frozen.push_back(full);
    c.flush_one();
    assert_eq!(c.snapshot_index(A), last);
    // The log keeps every entry Raft has not handed out, and the group goes on applying.
    let next = c.write(A);
    assert_eq!(next, last + 1);
}

#[test]
fn a_group_with_another_replica_keeps_its_snapshots_as_they_were() {
    let mut c = Core::open(2);
    c.group(A, vec![NodeId(2)]);
    let last = c.fill(A);
    // The storage is frozen all the same. The snapshot by count that waited, of an entry at
    // the start of the memtable, is the one its flush saves.
    c.write(A);
    c.flush_one();
    let saved = c.snapshot_index(A);
    assert!(saved > 0 && saved < last, "saved at {saved}, the memtable's last entry is {last}");
}
