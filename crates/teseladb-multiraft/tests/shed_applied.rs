//! A group with no other replica lets its log go of the data of the entries it applied (012
//! FR-043): nobody asks for them again, the WAL keeps them for a restart and the log keeps
//! their terms. A group with another replica keeps its entries, and an export taken while the
//! group runs keeps those past its start.

use teseladb_multiraft::{
    ApplyCtx, ApplyError, CoreConfig, GroupDesc, MultiRaftCore, RestoreError, StateMachine,
};
use teseladb_raftlog::{CoreStore, Disk, MemDisk, StorageConfig};
use teseladb_types::{GroupId, Nanos, NodeId};

const A: GroupId = GroupId(4);
const ME: NodeId = NodeId(1);
const TICK: Nanos = Nanos::from_millis(10);
const WALL0: u64 = 1_800_000_000_000;
/// Bytes of each write.
const WRITE: usize = 1_000;
/// No snapshot by count gets in the way: the log is never compacted here.
const NEVER: u64 = 1 << 40;

/// A state machine that counts what it applied, and says whether its group keeps its entries.
struct Counted {
    applied: u64,
    keeps: bool,
}

impl StateMachine for Counted {
    type Output = u64;

    fn apply(&mut self, _: &[u8], ctx: &ApplyCtx) -> Result<u64, ApplyError> {
        self.applied = ctx.index;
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

    fn applied_index(&self) -> u64 {
        self.applied
    }

    fn sheds_applied(&self) -> bool {
        !self.keeps
    }
}

/// One core over a `MemDisk`, driven by hand.
struct Core {
    core: MultiRaftCore<Counted>,
    disk: MemDisk,
    now: Nanos,
}

impl Core {
    fn open(shed_applied: bool, learners: Vec<NodeId>) -> Core {
        Core::open_with(shed_applied, learners, false)
    }

    /// [`Core::open`], with a group whose state machine keeps its entries if `keeps`.
    fn open_with(shed_applied: bool, learners: Vec<NodeId>, keeps: bool) -> Core {
        let mut disk = MemDisk::new();
        let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
        let cfg = CoreConfig { snapshot_entries: NEVER, shed_applied, ..CoreConfig::new(ME, 0) };
        let mut core = MultiRaftCore::new(cfg, store, 7);
        let desc = GroupDesc { group: A, voters: vec![ME], learners };
        core.create_group(desc, Counted { applied: 0, keeps }).unwrap();
        let mut c = Core { core, disk, now: Nanos::ZERO };
        c.tick();
        c
    }

    fn tick(&mut self) {
        self.now = self.now + TICK;
        self.core.on_tick(self.now, WALL0 + self.now.as_millis());
        while let Some(op) = self.core.poll_io(self.now) {
            let d = self.disk.execute(op);
            self.core.on_io_done(d, self.now);
        }
        let _ = self.core.drain_actions();
    }

    fn applied(&self) -> u64 {
        self.core.state_machine(A).unwrap().applied
    }

    /// Proposes an entry of [`WRITE`] bytes and waits until it is applied; its index.
    fn write(&mut self) -> u64 {
        let before = self.applied();
        let mut proposed = false;
        for _ in 0..2_000 {
            proposed = proposed || self.core.propose(A, &[7; WRITE], self.now).is_ok();
            self.tick();
            if proposed && self.applied() > before {
                return self.applied();
            }
        }
        panic!("the entry was not applied");
    }

    /// Bytes of the entries the log holds in memory.
    fn held(&self) -> u64 {
        self.core.store().entries_bytes()
    }
}

#[test]
fn a_group_with_no_other_replica_holds_no_data_of_what_it_applied() {
    let mut c = Core::open(true, Vec::new());
    let mut last = 0;
    for _ in 0..20 {
        last = c.write();
    }
    // The log is whole, knows the term of each entry and holds the data of none.
    let log = c.core.store().group(A).unwrap();
    assert_eq!((log.snapshot_index, log.last_index(), log.shed_index()), (0, last, last));
    assert!(log.term(last).is_some() && log.term(1).is_some());
    assert_eq!(c.held(), 0, "{} bytes of applied entries in memory", c.held());
    // The next ones are written and applied as before.
    assert_eq!(c.write(), last + 1);
}

/// A group whose state machine keeps its entries sheds none (the cluster's first group, which a
/// node that joins takes from the log): alone and with the setting on, its log holds them all.
#[test]
fn a_group_that_keeps_its_entries_holds_them_though_it_is_alone() {
    let mut c = Core::open_with(true, Vec::new(), true);
    let mut last = 0;
    for _ in 0..20 {
        last = c.write();
    }
    let log = c.core.store().group(A).unwrap();
    assert_eq!((log.last_index(), log.shed_index()), (last, 0));
    assert!(c.held() >= 20 * WRITE as u64, "{} bytes of entries in memory", c.held());
}

#[test]
fn without_the_setting_the_log_holds_every_entry_until_a_snapshot() {
    let mut c = Core::open(false, Vec::new());
    for _ in 0..20 {
        c.write();
    }
    assert!(c.held() >= 20 * WRITE as u64, "{} bytes", c.held());
    assert_eq!(c.core.store().group(A).unwrap().shed_index(), 0);
}

#[test]
fn a_group_with_another_replica_keeps_its_entries() {
    // One voter and a learner: the learner is sent every entry.
    let mut c = Core::open(true, vec![NodeId(2)]);
    for _ in 0..20 {
        c.write();
    }
    assert!(c.held() >= 20 * WRITE as u64, "{} bytes", c.held());
    assert_eq!(c.core.store().group(A).unwrap().shed_index(), 0);
}

#[test]
fn an_export_taken_while_the_group_runs_keeps_the_entries_past_its_start() {
    let mut c = Core::open(true, Vec::new());
    let mut last = 0;
    for _ in 0..5 {
        last = c.write();
    }
    assert_eq!(c.held(), 0);
    // The export starts at the last applied entry, whose mark the group kept.
    let base = c.core.capture_export(A).expect("the export starts");
    assert_eq!(base.index, last);
    // What it applies from here on goes with the export: the log keeps it.
    for _ in 0..3 {
        c.write();
    }
    assert!(c.held() >= 3 * WRITE as u64, "{} bytes", c.held());
    let import = c.core.export_group_from(A, base).expect("the export ends");
    assert_eq!(import.entries.len(), 3);
    assert!(import.entries.iter().all(|e| e.data.len() >= WRITE));
}
