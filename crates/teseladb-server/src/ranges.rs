//! The replicas of a core's data ranges (007 FR-002, FR-004, FR-005, FR-007): core 0 hands every
//! core Group 0's descriptors ([`Ranges`]); each core creates and opens the replicas Group 0 gives
//! its node on that core ([`Replicas::open`]) and, where it leads one, brings the range's
//! configuration to Group 0's replicas, splits it when it grows past the split size and carries
//! out the splits Group 0 recorded ([`Replicas::lead`]).
//!
//! A replica is opened without the disk ([`RangeSm::try_open`]), in key order, and a range born
//! from a split waits until the local replica of its parent applied the cut, which writes its
//! local keys. A replica that has nothing of the range opens with Group 0's bounds. Every range
//! compacts its log before its first replica change and changes none before: a replica added
//! later receives the range as a snapshot, with its bounds, and never replays the log from its
//! first entry, which neither has the data a split left in the parent's LSM nor the bounds a
//! split since then cut. No replica change goes either while the range's snapshot is older than
//! its last split: that snapshot is never sent (D-067).

use std::collections::{BTreeMap, BTreeSet};

use teseladb_lsm::{Lsm, LsmError};
use teseladb_meta::command::Group0Command;
use teseladb_meta::group0::{Group0Sm, RangeDesc, ReplicaRole};
use teseladb_meta::meta2::{Meta2Sm, in_interval};
use teseladb_multiraft::{GroupDesc, MultiRaftCore, OpId, StateMachine};
use teseladb_raft::{Role, Status};
use teseladb_range::host::RangeHost;
use teseladb_range::sm::{RangeOpening, RangeSm};
use teseladb_types::{GroupId, Nanos, NodeId};
use teseladb_wire::commands::parameters;

use crate::coresm::CoreSm;
use crate::hosting::Hosting;
use crate::replicas::{Step, next_step_with, successor_with};
use std::cell::RefCell;
use std::rc::Rc;

/// Exports queued on a core's LSM below which a range born there for another core goes there
/// as the files of its cut (007 FR-040); from there on it starts here and moves while it serves.
const BORN_EXPORTS: usize = 2;

/// Live bytes of a range at which its leader asks Group 0 to split it (FR-005, D-068).
pub const SPLIT_BYTES: u64 = 64 << 20;

/// Bytes on disk, versions included, at which a range splits, as a multiple of the live size
/// (FR-005: 512 MiB against 64 MiB).
pub const SPLIT_DISK_FACTOR: u64 = 8;

/// How often a leader measures its ranges.
pub const SIZE_CHECK_EVERY: Nanos = Nanos::from_secs(1);

/// Pause between two sends of the same Group 0 command for a range (`ReplicasSettled`,
/// `SplitRange`, `CompleteSplit`): Group 0 refuses a repeated one, and a lost one goes again.
const RESEND_EVERY: Nanos = Nanos::from_millis(500);

/// How long the core of a new range's descriptor waits before it creates the range with nothing
/// of its own, while the range it was cut from runs on another core of the node, whose replica
/// takes it with the keys its cut writes ([`Replicas::open`]). A replica of the parent that
/// installed a snapshot past the cut never takes it.
pub const PARENT_CORE_WAIT: Nanos = Nanos::from_secs(10);

/// How often a core looks for the ranges its replicas cut that Group 0 gives another core
/// ([`Replicas::open`]): it walks every descriptor, so not at every turn of the core.
const TAKE_EVERY: Nanos = Nanos::from_millis(100);

/// A range this core leads, as its duties need it.
struct Led {
    desc: RangeDesc,
    st: Status,
    /// Its bounds as its state machine applied them.
    bounds: (Vec<u8>, Vec<u8>),
    applied: u64,
    /// Its live bytes.
    live: u64,
    /// Whether its state machine applied the split Group 0 recorded for it, by the cut into the
    /// split's new range (A007-3-1).
    cut: bool,
    /// Whether it changes core: asked for, or recorded by Group 0 and not ended.
    moving: bool,
}

/// Group 0's ranges as core 0 hands them to the cores.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ranges {
    /// Every range's descriptor.
    pub descs: Vec<RangeDesc>,
    /// The number each recorded split gives its new range, by the range being split.
    pub splits: BTreeMap<GroupId, GroupId>,
    /// The merges recorded, by the range that absorbs: the range absorbed and the merge.
    pub merges: BTreeMap<GroupId, (GroupId, u64)>,
    /// The last range number Group 0 gave: a lower one it no longer has was merged away.
    pub last_group: u64,
    /// The reference server's UUID of each collection of the catalog, by its identifier (the
    /// rollback files are named after it, 005 FR-010).
    pub collections: BTreeMap<u32, [u8; 16]>,
    /// The core changes recorded (007 FR-011): the target core and the intent, by range.
    pub relocations: BTreeMap<GroupId, (u16, u64)>,
    /// The history each range keeps, in milliseconds, once `teselaHistoryRetention` was set
    /// (007 FR-019); `None`: the hosts keep theirs.
    pub history_ms: Option<u64>,
    /// The load split threshold, once `teselaLoadSplitOpsPerSecond` was set (D-075).
    pub load_split_ops: Option<u64>,
    /// `config.settings` turned automatic merges off (007 FR-017).
    pub automerge_off: bool,
    /// The last number each `Meta2` range gave from its block, by that range's group (007
    /// FR-014): a lower number of the block it no longer has was merged away.
    pub last_ids: BTreeMap<u64, u64>,
    /// The `Meta2` ranges, which are no data ranges.
    pub meta2_groups: BTreeSet<GroupId>,
    /// The capped collections, each of which has a range of its own (007 FR-009).
    pub capped: BTreeSet<(u32, u32)>,
    /// The first key of every partition but the first of each collection spread over partitions
    /// (003 FR-012, D-186): each partition is cut into a range of its own from the start.
    pub partition_edges: BTreeMap<Vec<u8>, u8>,
    /// The split size of the collections that have their own (`configureCollectionBalancing`'s
    /// `chunkSize`, 018 FR-004), by tenant and collection.
    pub chunk_bytes: BTreeMap<(u32, u32), u64>,
    /// The split size of the other ranges, once `config.settings` has a `chunksize`.
    pub chunk_size: Option<u64>,
    /// Every node reads the writes that carry their change of documents (007 FR-039).
    pub counted_writes: bool,
    /// Whether every node reads the writes whose records keep their greatest key (FR-022).
    pub reaching_records: bool,
    /// Every node reads the transactions' commits that carry their change of documents.
    pub counted_resolutions: bool,
    /// Every node reads the writes that number their new documents (009 FR-023).
    pub local_ids: bool,
    /// Every node reads the changes of documents that carry their bytes (`collStats`).
    pub sized_counts: bool,
    /// The pieces of the column blocks every node reads (025 FR-056) whose measure let them in
    /// (FR-059): those the cores' flushes and compactions write.
    pub column_pieces: teseladb_keys::columns::Pieces,
    /// Some node that is not removed does not read the ranges' newer state (025 FR-056): the
    /// sections of their snapshots and the intents in their local key of counts, which 0.2.2
    /// refuses. False by default, as in a cluster of this binary alone.
    pub older_range_state: bool,
    /// Every node reads the range snapshots that carry their exact counts (007 FR-039): range
    /// format 7. False by default, as in a cluster whose versions were not read yet.
    pub snapshot_counts: bool,
    /// Every node reads the requests for a range snapshot's data that ask for the last entry it
    /// holds, and states it in the data it serves (007 FR-039): range format 8. False by default,
    /// as in a cluster whose versions were not read yet.
    pub stated_index: bool,
    /// Every node reads Group 0's format 28, whose `SplitRangeTo` names the core a split's new
    /// half is born on (007 FR-040), and Group 0 still holds the descriptors (a Meta2
    /// range records plain splits). False by default, as in a cluster whose versions were not
    /// read yet: the leader cuts and then moves the half.
    pub split_cores: bool,
    /// The non-voting nodes that are not removed (025 FR-080): their replicas are no voters of any range, whatever
    /// role a settled descriptor gives them ([`teseladb_router::table::route_voters`]).
    pub non_voting: Vec<NodeId>,
    /// What the catalog holds of the data space: a range that holds none of it is vacant.
    pub occupied: Occupied,
    /// The search indexes whose vectors come from derived writes (026 FR-065), which every range
    /// of the node asks ([`crate::embed_ranges::RangeCatalog`]).
    pub embed: std::sync::Arc<crate::embed_ranges::EmbedIndexes>,
}

/// What the catalog holds of the data space (007 FR-009): the key span of each of its collections,
/// every partition included, by first key, and the dropped collections whose documents are still to
/// delete. A range that holds none of it is vacant: the collections it held were dropped and purged
/// (a run of SQL logic tests creates and drops a database per file), and it merges into its left
/// neighbour without waiting to be cold, moving first to that neighbour's core. Without it the
/// partitions of every dropped collection kept their ranges, one per core, for good: ranges on two
/// cores never merge (lane LOAD: about 960 range numbers on a node of 3 cores, none freed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Occupied {
    /// The first key of each collection and the first key after it.
    spans: BTreeMap<Vec<u8>, Vec<u8>>,
    /// The first number of each dropped collection not purged yet: its tenant and partitions are no
    /// longer known.
    dropped: BTreeSet<u32>,
}

impl Occupied {
    /// The spans of `collections` (tenant and numbers) and the `dropped` ones.
    pub fn of(
        collections: impl Iterator<Item = (u32, teseladb_keys::partition::Partitions)>,
        dropped: &BTreeSet<u32>,
    ) -> Occupied {
        let spans = collections
            .map(|(t, p)| (p.start(t).as_bytes().to_vec(), p.end(t).as_bytes().to_vec()))
            .collect();
        Occupied { spans, dropped: dropped.clone() }
    }

    /// Whether `[start, end)` holds no key of a collection of the catalog. Only a range of the data
    /// space whose both bounds name a collection number can be: the first range and the last one,
    /// which reach the other spaces, never are.
    pub fn vacant(&self, start: &[u8], end: &[u8]) -> bool {
        use std::ops::Bound::{Excluded, Included, Unbounded};
        let (Some((t0, n0)), Some((t1, n1))) = (collection_of(start), collection_of(end)) else {
            return false;
        };
        if start >= end {
            return false;
        }
        let inside = self.spans.range::<[u8], _>((Included(start), Excluded(end))).next();
        let before = self.spans.range::<[u8], _>((Unbounded, Excluded(start))).next_back();
        if inside.is_some() || before.is_some_and(|(_, e)| e.as_slice() > start) {
            return false;
        }
        // A dropped collection may have any number from its first up to the most partitions, in
        // any tenant the range spans.
        let most = u32::from(teseladb_keys::partition::MAX_PARTITIONS);
        !self.dropped.iter().any(|d| t0 != t1 || (*d <= n1 && d.saturating_add(most) > n0))
    }

    /// Where the keys of `[start, end)` that a collection of the catalog may hold end: the end
    /// of the last collection whose keys reach into it, or `start` if none does. `end` when that
    /// cannot be told: `start` is not a key of the data space, or a dropped collection not purged
    /// yet may be anywhere. A range whose interval reaches past the newest collection (an empty
    /// `end`) holds nothing past it.
    pub fn data_end(&self, start: &[u8], end: &[u8]) -> Vec<u8> {
        use std::ops::Bound::{Excluded, Unbounded};
        if collection_of(start).is_none() || !self.dropped.is_empty() {
            return end.to_vec();
        }
        let upper = match end.is_empty() {
            true => Unbounded,
            false => Excluded(end),
        };
        let last = self.spans.range::<[u8], _>((Unbounded, upper)).next_back();
        match last {
            Some((_, e)) if e.as_slice() > start => match end.is_empty() || e.as_slice() < end {
                true => e.clone(),
                false => end.to_vec(),
            },
            _ => start.to_vec(),
        }
    }
}

/// The tenant and collection number a key of the data space starts with.
fn collection_of(key: &[u8]) -> Option<(u32, u32)> {
    if key.first() != Some(&teseladb_keys::space::DATA) {
        return None;
    }
    let word = |i: usize| key.get(i..i + 4).and_then(|w| w.try_into().ok()).map(u32::from_be_bytes);
    Some((word(1)?, word(5)?))
}

/// The stored value of cluster parameter `name` in a copy of Group 0.
fn parameter<'a>(sm: &'a Group0Sm, name: &str) -> Option<&'a [u8]> {
    let mut key = crate::backend::PARAMETER_PREFIX.to_vec();
    key.extend_from_slice(name.as_bytes());
    sm.settings.get(&key).map(Vec::as_slice)
}

impl Ranges {
    /// The ranges of a copy of Group 0 and of the copies of the `Meta2` ranges (007 FR-014): a
    /// `Meta2` range that applied its seed holds the descriptors of its interval, which replace
    /// those Group 0 still has.
    pub fn of_all(sm: &Group0Sm, meta2: &[&Meta2Sm]) -> Ranges {
        let mut r = Ranges::of(sm);
        r.meta2_groups = sm.meta1.iter().flat_map(|m| m.ranges.iter().map(|x| x.group)).collect();
        for m in meta2.iter().filter(|m| m.seeded) {
            let moved: BTreeSet<GroupId> = r
                .descs
                .iter()
                .filter(|d| in_interval(&d.end, &m.start, &m.end))
                .map(|d| d.group)
                .collect();
            r.descs.retain(|d| !moved.contains(&d.group));
            r.splits.retain(|g, _| !moved.contains(g));
            r.merges.retain(|g, _| !moved.contains(g));
            r.relocations.retain(|g, _| !moved.contains(g));
            r.descs.extend(m.ranges.values().cloned());
            r.splits.extend(m.split_ids.iter().map(|(a, b)| (*a, *b)));
            r.merges.extend(m.merges.iter().map(|(a, b)| (*a, *b)));
            r.relocations.extend(m.relocations.iter().map(|(a, b)| (*a, *b)));
            r.last_ids.insert(m.group.0, m.last_id);
        }
        r.descs.sort_by_key(|d| d.group);
        r
    }

    /// The ranges of a copy of Group 0.
    pub fn of(sm: &Group0Sm) -> Ranges {
        Ranges {
            descs: sm.ranges.values().cloned().collect(),
            splits: sm.split_ids.clone(),
            merges: sm.merges.clone(),
            last_group: sm.last_group,
            collections: sm.catalog.collections.values().map(|c| (c.id, c.uuid)).collect(),
            relocations: sm.relocations.clone(),
            history_ms: parameter(sm, parameters::HISTORY_RETENTION)
                .map(|v| parameters::history_retention_ms(Some(v))),
            load_split_ops: parameter(sm, parameters::LOAD_SPLIT_OPS)
                .map(|v| parameters::load_split_ops(Some(v))),
            automerge_off: !teseladb_meta::config_settings::automerge(&sm.settings),
            last_ids: BTreeMap::new(),
            meta2_groups: BTreeSet::new(),
            capped: sm.capped_collections(),
            partition_edges: partition_edges(
                sm.catalog
                    .collections
                    .values()
                    .filter_map(|c| c.partitions().ok().map(|p| (c.tenant, p))),
            ),
            chunk_bytes: sm
                .catalog
                .collections
                .values()
                .filter_map(|c| {
                    let bytes = teseladb_wire::commands::balancing::max_chunk_bytes(&c.options)?;
                    Some(((c.tenant, c.id), bytes))
                })
                .collect(),
            chunk_size: teseladb_meta::config_settings::chunk_size_bytes(&sm.settings),
            counted_writes: crate::node_versions::counted_writes(sm),
            reaching_records: crate::node_versions::reaching_records(sm),
            counted_resolutions: crate::node_versions::counted_resolutions(sm),
            local_ids: crate::node_versions::local_ids(sm),
            sized_counts: crate::node_versions::sized_counts(sm),
            column_pieces: crate::node_versions::column_pieces(sm),
            older_range_state: !crate::node_versions::newer_range_state(sm),
            snapshot_counts: crate::node_versions::snapshot_counts(sm),
            stated_index: crate::node_versions::stated_index(sm),
            split_cores: crate::node_versions::split_cores(sm),
            non_voting: sm.permanent_learners(),
            occupied: Occupied::of(
                sm.catalog.collections.values().map(|c| {
                    let single = teseladb_keys::partition::Partitions::single(c.id);
                    (c.tenant, c.partitions().unwrap_or(single))
                }),
                &sm.catalog.dropped,
            ),
            embed: std::sync::Arc::new(crate::embed_ranges::EmbedIndexes::of(sm)),
        }
    }
}

/// The replicas of one core.
pub struct Replicas {
    me: NodeId,
    core: u16,
    split_bytes: u64,
    /// Group 0's descriptors of the ranges this node holds on this core.
    descs: BTreeMap<GroupId, RangeDesc>,
    /// The ranges of `descs` by first key.
    by_start: BTreeMap<Vec<u8>, GroupId>,
    splits: BTreeMap<GroupId, GroupId>,
    merges: BTreeMap<GroupId, (GroupId, u64)>,
    /// Every range Group 0 has, on any node and core, and the last number it gave.
    known: (BTreeSet<GroupId>, u64, BTreeMap<u64, u64>),
    /// Replicas created and opened.
    open: BTreeSet<GroupId>,
    /// Replicas closed while their data is rebuilt (005 FR-014): not opened again until released.
    held: BTreeSet<GroupId>,
    /// Replicas another one absorbed (FR-009): never opened again.
    retired: BTreeSet<GroupId>,
    /// Configuration changes in flight, by range.
    conf_ops: BTreeMap<GroupId, OpId>,
    /// When each range may send its next Group 0 command.
    resend_at: BTreeMap<GroupId, Nanos>,
    /// Next measure of the ranges' sizes.
    check_at: Nanos,
    /// Which cores of the node hold each range (007 FR-011), and the version of it `descs`
    /// reflects.
    hosting: (Hosting, u64),
    /// Every descriptor of Group 0, which `descs` filters.
    all: Vec<RangeDesc>,
    /// The capped collections, cut out into ranges of their own.
    capped: BTreeSet<(u32, u32)>,
    /// The partitions' edges, each partition cut out into a range of its own (D-186).
    partition_edges: BTreeMap<Vec<u8>, u8>,
    /// The split sizes of `Ranges::chunk_bytes` and `Ranges::chunk_size`.
    chunks: (BTreeMap<(u32, u32), u64>, Option<u64>),
    /// The cores of the node, among which the new half of a split moves (FR-040).
    cores: u16,
    /// The splits this core asked for, by range, with their cut: the new half moves to the least
    /// loaded core once Group 0 has it (FR-040, D-161).
    cuts: BTreeMap<GroupId, Vec<u8>>,
    /// The core each range is moving to: the moves Group 0 recorded and those this core asked
    /// for and Group 0 has not recorded yet, which the least loaded core counts (FR-040).
    moving_to: BTreeMap<GroupId, u16>,
    asked_moves: BTreeMap<GroupId, u16>,
    /// The cut each range asked for, as the node's log said it (FR-005): a request Group 0 has
    /// not applied goes again every second, and its line once.
    told: BTreeMap<GroupId, Vec<u8>>,
    /// What the catalog holds of the data space, which tells the vacant ranges.
    occupied: Occupied,
    /// The time of the last [`Replicas::lead`].
    now: Nanos,
    /// Since when each range waits for another core of the node to take it
    /// ([`PARENT_CORE_WAIT`]).
    parent_wait: BTreeMap<GroupId, Nanos>,
    /// What [`Replicas::open`] last did with each range it did not open yet: a line goes to the
    /// node's log each time that changes.
    open_told: BTreeMap<GroupId, &'static str>,
    /// When this core next looks for the ranges its replicas cut ([`TAKE_EVERY`]).
    take_at: Nanos,
    /// A split may name the core its new half is born on ([`Ranges::split_cores`]).
    split_to: bool,
    /// The ranges born here from a cut that Group 0 moves to another core before they started
    /// (007 FR-040): they never start here, and their files go to that core.
    born_away: BTreeSet<GroupId>,
    /// Those of `born_away` found since [`Replicas::take_born_away`]: the range, its target core
    /// and its intervals.
    fresh_away: Vec<BornAway>,
    /// The catalog of the indexes with derived writes every replica of the core asks (026 FR-065).
    embed: std::rc::Rc<crate::embed_ranges::RangeCatalog>,
    /// The openings of ranges waiting for the disk, with the bounds they open: each goes on from
    /// the block it missed. Started again at each attempt, an opening whose local keys took more
    /// blocks than the cache kept at once never ended (026 T375).
    openings: BTreeMap<GroupId, (Vec<u8>, Vec<u8>, RangeOpening)>,
    /// The ranges imported here whose old core of the node still holds them, as their state read
    /// once said: they are not read again until that core lets them go. Read again at every pass
    /// (each step of the core), their local keys and their derived writes held tdb2's core 1 for
    /// up to 1.7 s per step while eight of them waited (026 drivers' battery, C#, 7-12-2026): its
    /// memtables were not flushed, every read went through more of them, and the core stopped
    /// answering for three hours.
    waits_old_core: BTreeSet<GroupId>,
    /// The ranges of another core that start where a range of this core ends whose local keys
    /// said no cut of this core wrote them, with the bounds and generation of the descriptor read:
    /// kept once every range of this core that ends there applied its end, after which no cut of
    /// theirs writes them. [`Replicas::take_cut_here`] looks every `TAKE_EVERY`; it opened each such
    /// range in full every time (lane e026-jk).
    not_cut_here: BTreeMap<GroupId, (Vec<u8>, Vec<u8>, u64)>,
    /// The ranges whose hand-over this core is taking (007 FR-011), as the core's
    /// [`crate::relocations::Relocations`] last said: none opens before its import is durable,
    /// whatever the node's table of cores says. tdb3's core 1, listed for range 163 by an earlier
    /// import, opened it while its second import was still on its way to the log, and the copy
    /// stopped (026 drivers' battery, rust, 7-12-2026).
    arriving: BTreeSet<GroupId>,
    /// The openings started ([`poll_opening`]), for the tests.
    #[cfg(test)]
    openings_started: u64,
    /// The reads of a range's local keys by [`Replicas::take_cut_here`], for the tests.
    #[cfg(test)]
    cut_reads: std::cell::Cell<u64>,
}

/// A range born on a core for another one (007 FR-040): the range, its target core and its
/// intervals (local keys and data).
pub type BornAway = (GroupId, u16, Vec<(Vec<u8>, Vec<u8>)>);

/// The rule that asked for a split (FR-005, FR-006, FR-009), as the node's log says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitRule {
    /// A capped collection gets a range of its own.
    Capped,
    /// The range passed its live bytes.
    Live,
    /// The range passed its bytes on disk, versions included.
    Disk,
    /// The range served more than the load threshold for 10 s.
    Load,
    /// The range holds the edge of a partition (D-186).
    Partition,
}

impl SplitRule {
    /// The rule as the log names it.
    pub fn name(self) -> &'static str {
        match self {
            SplitRule::Capped => "capped",
            SplitRule::Live => "live",
            SplitRule::Disk => "disk",
            SplitRule::Load => "load",
            SplitRule::Partition => "partition",
        }
    }

    /// The rule of a split by size or by load: the live bytes first, then the bytes on disk.
    fn of(live: bool, disk: bool) -> SplitRule {
        match (live, disk) {
            (true, _) => SplitRule::Live,
            (false, true) => SplitRule::Disk,
            (false, false) => SplitRule::Load,
        }
    }
}

/// The steps of splits of this node's ranges (asked, waiting, done, dropped) since the node started.
static SPLIT_STEPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The steps of splits of the ranges of this node since it started: a test waits until it stays still, that is,
/// until no range of the node is being cut.
pub fn split_steps() -> u64 {
    SPLIT_STEPS.load(std::sync::atomic::Ordering::Relaxed)
}

/// A line of the node's log about a split of range `g` at `at`.
fn tell_split(msg: &str, g: GroupId, at: &[u8], attr: &str) {
    SPLIT_STEPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let key: String = at.iter().map(|b| format!("{b:02x}")).collect();
    crate::log::defer_at(
        crate::log::Level::Info,
        crate::log::Pending {
            id: 0,
            msg: msg.to_owned(),
            attr: format!("{{\"range\":{},\"at\":\"{key}\"{attr}}}", g.0),
        },
    );
}

/// A line of the node's log of severity `level` about range `g`, with the attributes `attr`
/// (each led by a comma).
pub(crate) fn tell_range(level: crate::log::Level, msg: &str, g: GroupId, attr: &str) {
    crate::log::defer_at(
        level,
        crate::log::Pending {
            id: 0,
            msg: msg.to_owned(),
            attr: format!("{{\"range\":{}{attr}}}", g.0),
        },
    );
}

/// A line of the node's log saying what [`Replicas::open`] of core `core` did with range `g`,
/// once each time that changes (`told` keeps the last one): the drivers' runs could not tell
/// from the logs which range a core never opened, nor why.
fn tell_open(
    told: &mut BTreeMap<GroupId, &'static str>,
    g: GroupId,
    core: u16,
    what: &'static str,
) {
    if told.insert(g, what) == Some(what) {
        return;
    }
    let attr = format!(",\"core\":{core},\"what\":{what:?}");
    tell_range(crate::log::Level::Info, "a core's replica of a range", g, &attr);
}

/// The next step of the opening of range `d` kept in `openings`, started now if there is none
/// of its bounds: the replica once every local key it needs was read, `Ok(None)` while a block
/// is missing. An opening that ended leaves `openings`: a replica built from it and not created
/// is read again at the next attempt, from the LSM as it is then.
fn poll_opening(
    openings: &mut BTreeMap<GroupId, (Vec<u8>, Vec<u8>, RangeOpening)>,
    d: &RangeDesc,
    lsm: &Rc<RefCell<Lsm>>,
) -> Result<Option<RangeSm>, LsmError> {
    let same = |(s, e, _): &(Vec<u8>, Vec<u8>, RangeOpening)| *s == d.start && *e == d.end;
    if !openings.get(&d.group).is_some_and(same) {
        let opening = RangeOpening::new(d.group, d.start.clone(), d.end.clone(), lsm.clone());
        openings.insert(d.group, (d.start.clone(), d.end.clone(), opening));
    }
    let (_, _, opening) = openings.get_mut(&d.group).expect("inserted above");
    let opened = opening.poll();
    if !matches!(opened, Ok(None)) {
        openings.remove(&d.group);
    }
    opened
}

impl Replicas {
    /// The replicas of core `core` of node `me`; a range splits at `split_bytes`.
    pub fn new(me: NodeId, core: u16, split_bytes: u64) -> Replicas {
        Replicas {
            me,
            core,
            split_bytes,
            descs: BTreeMap::new(),
            by_start: BTreeMap::new(),
            splits: BTreeMap::new(),
            merges: BTreeMap::new(),
            known: (BTreeSet::new(), 0, BTreeMap::new()),
            open: BTreeSet::new(),
            held: BTreeSet::new(),
            retired: BTreeSet::new(),
            conf_ops: BTreeMap::new(),
            resend_at: BTreeMap::new(),
            check_at: Nanos::ZERO,
            hosting: (Hosting::default(), 0),
            all: Vec::new(),
            capped: BTreeSet::new(),
            partition_edges: BTreeMap::new(),
            cores: 1,
            cuts: BTreeMap::new(),
            moving_to: BTreeMap::new(),
            asked_moves: BTreeMap::new(),
            chunks: (BTreeMap::new(), None),
            told: BTreeMap::new(),
            occupied: Occupied::default(),
            now: Nanos::ZERO,
            parent_wait: BTreeMap::new(),
            open_told: BTreeMap::new(),
            take_at: Nanos::ZERO,
            split_to: false,
            born_away: BTreeSet::new(),
            fresh_away: Vec::new(),
            embed: std::rc::Rc::default(),
            openings: BTreeMap::new(),
            waits_old_core: BTreeSet::new(),
            not_cut_here: BTreeMap::new(),
            arriving: BTreeSet::new(),
            #[cfg(test)]
            openings_started: 0,
            #[cfg(test)]
            cut_reads: std::cell::Cell::new(0),
        }
    }

    /// The core of these replicas.
    pub fn core(&self) -> u16 {
        self.core
    }

    /// Hands `sm` the core's catalog of the indexes with derived writes; the host reads their
    /// vectors back by version (026 FR-065).
    pub fn embed_into(&self, sm: &mut teseladb_range::sm::RangeSm) {
        sm.set_embed_catalog(self.embed.clone());
        sm.set_reads_back(true);
    }

    /// The ranges whose hand-over this core is taking now: none of them opens.
    pub fn set_arriving(&mut self, arriving: impl Iterator<Item = GroupId>) {
        self.arriving.clear();
        self.arriving.extend(arriving);
    }

    /// The node's table of which cores hold each range, shared with the other cores.
    pub fn set_hosting(&mut self, hosting: Hosting) {
        self.hosting = (hosting, u64::MAX);
    }

    /// This core's replica of range `g` goes, absorbed by another range, with `kept` of its log
    /// (005 FR-036): the barriers of the commands that wrote in it are answered from it.
    pub fn note_merged(&self, g: GroupId, kept: crate::hosting::MergedAway) {
        self.hosting.0.merged(g, kept);
    }

    /// The descriptors of the ranges this node holds on this core: Group 0's core, or a core
    /// change that brought the range here before Group 0 records it.
    fn refresh(&mut self) {
        let version = self.hosting.0.version();
        if version == self.hosting.1 {
            return;
        }
        let (me, core, hosting) = (self.me, self.core, &self.hosting.0);
        self.descs = self
            .all
            .iter()
            .filter(|d| d.core == core || hosting.holds(d.group, core))
            .filter(|d| d.nodes().contains(&me))
            .map(|d| (d.group, d.clone()))
            .collect();
        self.by_start = self.descs.values().map(|d| (d.start.clone(), d.group)).collect();
        self.hosting.1 = version;
    }

    /// Group 0's ranges changed.
    pub fn set(&mut self, ranges: &Ranges) {
        self.embed.set(ranges.embed.clone());
        self.all.clone_from(&ranges.descs);
        self.moving_to = ranges.relocations.iter().map(|(g, (core, _))| (*g, *core)).collect();
        // A move Group 0 recorded, or one that ended, no longer waits as asked.
        let all = &self.all;
        let moving = &self.moving_to;
        self.asked_moves.retain(|g, core| {
            !moving.contains_key(g) && all.iter().any(|d| d.group == *g && d.core != *core)
        });
        self.hosting.1 = u64::MAX;
        self.refresh();
        self.splits = ranges.splits.clone();
        self.merges = ranges.merges.clone();
        self.capped.clone_from(&ranges.capped);
        self.partition_edges.clone_from(&ranges.partition_edges);
        self.chunks = (ranges.chunk_bytes.clone(), ranges.chunk_size);
        self.occupied.clone_from(&ranges.occupied);
        self.split_to = ranges.split_cores;
        self.keep_born_away();
        let ids = ranges.descs.iter().map(|d| d.group).chain(ranges.meta2_groups.iter().copied());
        self.known = (ids.collect(), ranges.last_group, ranges.last_ids.clone());
        let known = &self.known.0;
        self.not_cut_here.retain(|g, _| known.contains(g));
    }

    /// Keeps of the ranges born here for another core those still that core's: while Group 0
    /// moves them, and after it ended the move until another core of the node holds them (their
    /// import is in), unless Group 0 gives them back to this core. Dropped as soon as Group 0 ended
    /// the move, a range whose files were still on their way was taken back here by
    /// [`Replicas::take_cut_here`], with the keys of its cut, and started: tdb3 handed range 163
    /// to core 1 twice and the copy that started there stopped (026 drivers' battery, rust,
    /// 7-12-2026).
    fn keep_born_away(&mut self) {
        let (moving, all, hosting, here) = (&self.moving_to, &self.all, &self.hosting.0, self.core);
        self.born_away.retain(|g| {
            let elsewhere = all.iter().any(|d| d.group == *g && d.core != here);
            moving.contains_key(g) || (elsewhere && !hosting.others(*g, here))
        });
    }

    /// Whether Group 0 merged range `g` away: it gave its number and no longer has it (a range
    /// leaves Group 0 only by a completed merge). A copy of Group 0 behind the range's creation
    /// does not say so.
    pub fn merged_away(&self, g: GroupId) -> bool {
        let (ids, last, blocks) = &self.known;
        // A range numbered by a `Meta2` range carries that range's group in its high bits.
        let given = match g.0 >> 32 {
            0 => g.0 <= *last,
            owner => blocks.get(&owner).is_some_and(|l| g.0 & u64::from(u32::MAX) <= *l),
        };
        given && !ids.contains(&g)
    }

    /// Group 0's descriptors of the ranges this node holds on this core.
    pub fn descs(&self) -> impl Iterator<Item = &RangeDesc> {
        self.descs.values()
    }

    /// Group 0's descriptor of range `g`, if this node holds it on this core.
    pub fn desc(&self, g: GroupId) -> Option<&RangeDesc> {
        self.descs.get(&g)
    }

    /// The range of this core that starts at `key`.
    pub fn starting_at(&self, key: &[u8]) -> Option<&RangeDesc> {
        self.by_start.get(key).and_then(|g| self.descs.get(g))
    }

    /// Whether range `d` holds no key of a collection of the catalog ([`Occupied::vacant`]).
    pub fn vacant(&self, d: &RangeDesc) -> bool {
        self.occupied.vacant(&d.start, &d.end)
    }

    /// The intervals of a range that left this core, each cut where the keys a collection of the
    /// catalog may hold end ([`Occupied::data_end`]), and those left empty out: what this core
    /// drops of the range. The range of the keys after the newest collection, which moves with
    /// every collection made, otherwise left a tombstone over every collection made later on each
    /// core it passed through, and each partition of those that came to one of them was refused
    /// by the ingestion and cleared first (lane STOR2: 127 of 295 ingestions).
    pub fn held_of(&self, intervals: Vec<(Vec<u8>, Vec<u8>)>) -> Vec<(Vec<u8>, Vec<u8>)> {
        intervals
            .into_iter()
            .map(|(start, end)| {
                let held = self.occupied.data_end(&start, &end);
                (start, held)
            })
            .filter(|(start, end)| end.is_empty() || start < end)
            .collect()
    }

    /// The range that ends where `d` starts, on whichever core of the node, with the core it runs on
    /// or Group 0 moves it to.
    pub fn left_neighbour(&self, d: &RangeDesc) -> Option<(&RangeDesc, u16)> {
        let left = self.all.iter().find(|l| !l.end.is_empty() && l.end == d.start)?;
        Some((left, self.moving_to.get(&left.group).copied().unwrap_or(left.core)))
    }

    /// Whether Group 0 recorded a move of range `g` to another core that has not ended.
    pub fn moving(&self, g: GroupId) -> bool {
        self.moving_to.contains_key(&g)
    }
    /// The replicas open on this core.
    pub fn open_groups(&self) -> impl Iterator<Item = GroupId> + '_ {
        self.open.iter().copied()
    }

    /// The merge in which range `g` absorbs another: that range and the merge.
    pub fn merging(&self, g: GroupId) -> Option<(GroupId, u64)> {
        self.merges.get(&g).copied()
    }

    /// The merge in which range `g` is absorbed: the range that absorbs it and the merge.
    pub fn absorbing(&self, g: GroupId) -> Option<(GroupId, u64)> {
        self.merges.iter().find(|(_, (r, _))| *r == g).map(|(l, (_, m))| (*l, *m))
    }

    /// Replica `g` was absorbed by another one of this core: it is not open and never opens
    /// again. `false` if it was not open.
    pub fn retire(&mut self, g: GroupId) -> bool {
        self.retired.insert(g);
        self.open.remove(&g)
    }

    /// Whether this core has range `g` open.
    pub fn is_open(&self, g: GroupId) -> bool {
        self.open.contains(&g)
    }

    /// The replicas created and opened on this core.
    pub fn open_ranges(&self) -> impl Iterator<Item = GroupId> + '_ {
        self.open.iter().copied()
    }

    /// Replica `g` was closed for a rebuild: it is not open, and is not opened again until
    /// [`Replicas::release`].
    pub fn hold(&mut self, g: GroupId) {
        self.open.remove(&g);
        self.held.insert(g);
    }

    /// The rebuild of replica `g` cleared its data: the next [`Replicas::open`] opens it again.
    pub fn release(&mut self, g: GroupId) {
        self.held.remove(&g);
    }

    /// Tells the node which replicas of this core that waited for the data of a snapshot hold it
    /// now (026 FR-035): their snapshot was ingested, or they applied an entry of their log. The
    /// segments of the search indexes that came with the snapshot were taken before.
    pub fn note_data(&self, core: &MultiRaftCore<CoreSm>) {
        let hosting = &self.hosting.0;
        let awaiting = hosting.awaiting();
        for g in awaiting.iter().filter(|g| self.open.contains(g)) {
            if core.state_machine(*g).is_some_and(|sm| !sm.needs_snapshot()) {
                hosting.has_data(*g);
            }
        }
    }

    /// The replicas of range `g` this node knows of.
    pub fn nodes(&self, g: GroupId) -> Vec<NodeId> {
        self.descs.get(&g).map(RangeDesc::nodes).unwrap_or_default()
    }

    /// Creates and opens, in key order, the replicas Group 0 gives this core that are not open
    /// yet; it stops at the first one that has to read from the disk. One that waits for the cut
    /// of the range it was cut from is passed over: the ranges cut from it wait with it, and the
    /// others of the core open (stopped there, one range whose parent never cut it on this node
    /// held up every later range of the core, 026 drivers' battery, 6-12-2026).
    pub fn open(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        host: &mut RangeHost,
        lsm: &Rc<RefCell<Lsm>>,
    ) {
        self.refresh();
        // Looked at every `TAKE_EVERY`: the core of the descriptor waits `PARENT_CORE_WAIT`.
        if self.now >= self.take_at {
            self.take_at = self.now + TAKE_EVERY;
            if !self.born_away.is_empty() {
                self.keep_born_away();
            }
            if self.take_cut_here(core, lsm) {
                self.refresh();
            }
        }
        let mut waiting: Vec<&RangeDesc> = self
            .descs
            .values()
            .filter(|d| !self.open.contains(&d.group) && !self.held.contains(&d.group))
            .filter(|d| !self.retired.contains(&d.group) && !self.born_away.contains(&d.group))
            .collect();
        waiting.sort_by(|a, b| a.start.cmp(&b.start));
        let mut opened = Vec::new();
        let mut away = Vec::new();
        for d in waiting {
            // Another core of the node holds the range (it moves between cores, 007 FR-011): no
            // replica of it is created here.
            let others = self.hosting.0.others(d.group, self.core);
            let (g, here) = (d.group, self.core);
            if self.arriving.contains(&g) {
                tell_open(&mut self.open_told, g, here, "arrives, waits for its import");
                continue;
            }
            if others && core.store().group(d.group).is_none() {
                self.waits_old_core.remove(&g);
                tell_open(&mut self.open_told, g, here, "held by another core of the node");
                continue;
            }
            // Read once while its old core holds it: the state of a range imported here changes
            // only once it runs here.
            if !others {
                self.waits_old_core.remove(&g);
            } else if self.waits_old_core.contains(&g) {
                continue;
            }
            if self.parent_uncut(core, &opened, &d.start) {
                tell_open(&mut self.open_told, g, here, "waits for its parent's cut");
                continue;
            }
            if self.parent_away(core, &opened, d) {
                tell_open(&mut self.open_told, g, here, "waits for its parent to open");
                continue;
            }
            #[cfg(test)]
            if !self.openings.contains_key(&g) {
                self.openings_started += 1;
            }
            let Ok(Some(mut sm)) = poll_opening(&mut self.openings, d, lsm) else {
                tell_open(&mut self.open_told, g, here, "waits for the disk");
                break;
            };
            // Born here from a cut and moved by Group 0 to another core before it started (a
            // split that named that core, 007 FR-040): it starts there, from the files of
            // the cut, and never here.
            // Only while its export starts at once: a half born elsewhere serves nothing until its
            // files are in, and a core's exports run about one a second. Behind a queue of them
            // (240 collections made in 3 s queued up to 392) it waited up to 135 s; it starts
            // here then and moves while it serves, as Group 0's move says.
            let exports = lsm.borrow().queued().0 + away.len();
            let target = self.moving_to.get(&d.group).copied().filter(|t| *t != self.core);
            if let Some(target) = target.filter(|_| exports < BORN_EXPORTS)
                && sm.born().is_some()
                && core.store().group(d.group).is_none()
            {
                tell_open(&mut self.open_told, g, here, "born for another core");
                away.push((d.group, target, sm.intervals()));
                continue;
            }
            sm.set_core(self.core);
            self.embed_into(&mut sm);
            // A replica whose range moves to another core goes on applying here while its files
            // are exported, until its cut (007 FR-011, H-059 of the native tests).
            sm.set_lingers(true);
            // A copy imported here starts once no other core holds the range.
            if others && sm.relocated().is_some_and(|(t, _)| t == self.core) {
                tell_open(&mut self.open_told, g, here, "imported, waits for the old core");
                self.waits_old_core.insert(g);
                continue;
            }
            // Taken from the core that cut it while Group 0 gives it another one, it stops at
            // its `Relocate` and is handed over: that move is over, and no other one waits for
            // its replica to go on applying while it is exported.
            if d.core != self.core && !self.moving_to.contains_key(&d.group) {
                sm.set_lingers(false);
            }
            // With nothing of the range here, while the range it was cut from runs on another
            // core of the node: that core takes it with the keys its cut writes (025 drivers'
            // battery, 2-12-2026). Only once it did not for `PARENT_CORE_WAIT` (its replica of
            // the parent installed a snapshot past the cut) is it created here with nothing.
            let empty = core.store().group(d.group).is_none()
                && sm.applied_index() == 0
                && !sm.from_split();
            if empty && self.parent_elsewhere(d) {
                let since = *self.parent_wait.entry(d.group).or_insert(self.now);
                if self.now.saturating_since(since) < PARENT_CORE_WAIT {
                    tell_open(&mut self.open_told, g, here, "waits for its parent's core");
                    continue;
                }
            }
            // A replica opened with nothing of its range gets it as a snapshot: the range's log
            // lacks what a split left in its parent's LSM, and what its compaction dropped
            // (D-067). The first replica of the first range takes its entries as their leader.
            // One restarted over a snapshot of its own already had the range: with nothing
            // flushed yet its LSM is empty, and its log holds the rest. Taken for a new replica,
            // it waited for its own snapshot's data and applied nothing again, so no read ended.
            if core.store().group(d.group).is_none_or(|log| log.snapshot_index == 0) {
                sm.expect_snapshot();
            }
            // Until its data comes, the node builds no search index over it (026 FR-035).
            let waits_data = sm.needs_snapshot();
            let (start, end) = (sm.bounds().0.to_vec(), sm.bounds().1.to_vec());
            let born = sm.born();
            let role = |r: ReplicaRole| d.replicas.iter().filter(move |(_, x)| *x == r);
            let desc = GroupDesc {
                group: d.group,
                voters: role(ReplicaRole::Voter).map(|(n, _)| *n).collect(),
                learners: role(ReplicaRole::Learner).map(|(n, _)| *n).collect(),
            };
            // A range a split cut from another says so to the core: on the node that leads the
            // range it was cut from, its first leader takes no margin over the wall clock (005
            // FR-005).
            let created = match born {
                Some(cut) => core.create_group_cut_from(desc, CoreSm::Range(sm), cut),
                None => core.create_group(desc, CoreSm::Range(sm)),
            };
            if created.is_err() {
                tell_open(&mut self.open_told, g, here, "refused by the core");
                break;
            }
            tell_open(&mut self.open_told, g, here, "opened");
            self.open_told.remove(&g);
            // A half born on another core of this node for this one (FR-040), cut by this node's
            // leader of its parent, stands at once as the half that stays does (SC-002): left to
            // the election timeout it served nothing for 150 to 250 ms after its import.
            if let Some((parent, _)) = born
                && core.status(parent).is_none()
                && self.leads_by_hint(parent)
            {
                core.stand_born_here(g);
            }
            if waits_data {
                self.hosting.0.await_data(d.group);
            }
            self.hosting.0.add(d.group, self.core);
            match born {
                Some((parent, at_index)) => {
                    host.add_born_range(d.group, start, end, parent, at_index)
                }
                None => host.add_range(d.group, start, end),
            }
            opened.push(d.group);
        }
        self.open.extend(opened);
        self.born_away.extend(away.iter().map(|(g, _, _)| *g));
        self.fresh_away.extend(away);
        if !self.parent_wait.is_empty() {
            let (open, descs) = (&self.open, &self.descs);
            self.parent_wait.retain(|g, _| !open.contains(g) && descs.contains_key(g));
        }
        let (open, descs) = (&self.open, &self.descs);
        self.open_told.retain(|g, _| !open.contains(g) && descs.contains_key(g));
        self.waits_old_core.retain(|g| !open.contains(g) && descs.contains_key(g));
        let (open, held, retired) = (&self.open, &self.held, &self.retired);
        self.openings.retain(|g, _| {
            !open.contains(g) && !held.contains(g) && !retired.contains(g) && descs.contains_key(g)
        });
    }

    /// Takes the ranges this core's replicas cut, or are about to cut, that Group 0 gives
    /// another core and no core of the node holds: the keys the cut writes are in this core's
    /// LSM, and the core of the descriptor, with nothing of them, would wait for a snapshot that
    /// its leader never sends (D-067). Once open here, such a range stops at its `Relocate` and
    /// is handed over to the core of its descriptor (007 FR-011). Whether one was taken.
    fn take_cut_here(&mut self, core: &MultiRaftCore<CoreSm>, lsm: &Rc<RefCell<Lsm>>) -> bool {
        // Each open range of this core: its bounds and whether it applied its end.
        let mine: Vec<(&[u8], &[u8], bool)> = self
            .open
            .iter()
            .filter_map(|g| core.state_machine(*g).and_then(CoreSm::range))
            .map(|sm| (sm.bounds().0, sm.bounds().1, sm.end_applied()))
            .collect();
        let (me, here, hosting) = (self.me, self.core, &self.hosting.0);
        let (retired, held, born_away) = (&self.retired, &self.held, &self.born_away);
        let not_cut_here = &mut self.not_cut_here;
        let candidates = self
            .all
            .iter()
            .filter(|d| d.core != here && d.nodes().contains(&me))
            .filter(|d| !hosting.holds(d.group, here) && !hosting.others(d.group, here))
            .filter(|d| !retired.contains(&d.group) && !held.contains(&d.group))
            // A range born here for another core (007 FR-040) never starts here.
            .filter(|d| !born_away.contains(&d.group))
            .filter(|d| core.store().group(d.group).is_none());
        let mut taken = Vec::new();
        for d in candidates {
            let start = d.start.as_slice();
            // A range of this core holds its first key: its cut is still to apply here.
            if mine.iter().any(|(s, e, _)| *s < start && (e.is_empty() || start < *e)) {
                taken.push(d.group);
                continue;
            }
            // A range of this core ends where it starts: it applied a cut there, which wrote the
            // range's local keys if it cut this one.
            let ending: Vec<bool> =
                mine.iter().filter(|(_, e, _)| *e == start).map(|(_, _, a)| *a).collect();
            if ending.is_empty() {
                continue;
            }
            let read = (d.start.clone(), d.end.clone(), d.generation);
            if not_cut_here.get(&d.group) == Some(&read) {
                continue;
            }
            #[cfg(test)]
            self.cut_reads.set(self.cut_reads.get() + 1);
            match RangeSm::cut_wrote(lsm, d.group) {
                Some(true) => taken.push(d.group),
                // Once every range that ends there applied its end, no cut of theirs writes it.
                Some(false) if ending.iter().all(|a| *a) => {
                    not_cut_here.insert(d.group, read);
                }
                Some(false) | None => {}
            }
        }
        for g in &taken {
            hosting.add(*g, here);
        }
        !taken.is_empty()
    }

    /// Whether the range that ends where `d` starts, which `d` may have been cut from, runs on
    /// another core of this node, or is to open on one.
    fn parent_elsewhere(&self, d: &RangeDesc) -> bool {
        let (me, here, hosting) = (self.me, self.core, &self.hosting.0);
        self.all.iter().any(|l| {
            !l.end.is_empty()
                && l.end == d.start
                && l.nodes().contains(&me)
                && (hosting.others(l.group, here)
                    || (!hosting.holds(l.group, here) && l.core != here))
        })
    }

    /// Whether Group 0 names this node as the leader of range `g` (its published leader).
    fn leads_by_hint(&self, g: GroupId) -> bool {
        self.all.iter().any(|d| d.group == g && d.leader_hint == Some(self.me))
    }

    /// The ranges born here from a cut that Group 0 moves to another core before they started,
    /// found since the last call: each with its target core and its intervals, whose files that
    /// core takes (007 FR-040).
    pub fn take_born_away(&mut self) -> Vec<BornAway> {
        std::mem::take(&mut self.fresh_away)
    }

    /// Group 0's descriptor of range `g`, on whichever core of whichever node.
    pub fn any_desc(&self, g: GroupId) -> Option<&RangeDesc> {
        self.all.iter().find(|d| d.group == g)
    }

    /// Whether a range this node holds on this core has keys in `[start, end)` (an empty `end`: up to the end
    /// of the keys).
    pub fn holds_keys_in(&self, start: &[u8], end: &[u8]) -> bool {
        self.descs.values().any(|d| {
            let before_end = end.is_empty() || d.start.as_slice() < end;
            let after_start = d.end.is_empty() || start < d.end.as_slice();
            before_end && after_start
        })
    }

    /// The core Group 0's descriptor of range `g` names, and whether Group 0 records a move of it.
    pub fn placed(&self, g: GroupId) -> Option<(u16, bool)> {
        let d = self.all.iter().find(|d| d.group == g)?;
        Some((d.core, self.moving_to.contains_key(&g)))
    }

    /// Whether a range of this core, open before or in this pass (`opened`), still holds `start`:
    /// the range that starts there was split off it and its local keys, and the documents it
    /// left the new range, arrive with the cut (007 FR-007, FR-039). It holds it strictly inside
    /// its bounds, or at its end while that end is still Group 0's and not its own: after a
    /// restart Group 0's descriptor may already end at a cut the range applies again from its
    /// log. A range opened before that cut took a split range for a new, empty one, with counts
    /// of no documents that no recount corrected.
    fn parent_uncut(&self, core: &MultiRaftCore<CoreSm>, opened: &[GroupId], start: &[u8]) -> bool {
        self.open.iter().chain(opened).any(|g| {
            let Some(sm) = core.state_machine(*g).and_then(CoreSm::range) else { return false };
            let (s, e) = sm.bounds();
            let moved = self.descs.get(g).is_some_and(|d| d.generation > 1);
            s < start && (start < e || (start == e && moved && !sm.end_applied()))
        })
    }

    /// Whether the range that ends where `d` starts, the one `d` was cut from, belongs on this
    /// core and has not opened here yet, while `d` has nothing of its own in this core's log:
    /// the range moves here from another core of the node, and applies the cut here once it
    /// opens. Created before, `d` had nothing of the range and waited for a snapshot its leader
    /// never sends (D-067), and the node's requests to it went unanswered (025 drivers' battery,
    /// 2-12-2026). A range held for a rebuild or retired is not waited for.
    fn parent_away(&self, core: &MultiRaftCore<CoreSm>, opened: &[GroupId], d: &RangeDesc) -> bool {
        if core.store().group(d.group).is_some() {
            return false;
        }
        self.descs.values().any(|l| {
            !l.end.is_empty()
                && l.end == d.start
                && !self.open.contains(&l.group)
                && !opened.contains(&l.group)
                && !self.held.contains(&l.group)
                && !self.retired.contains(&l.group)
        })
    }

    /// The duties of this core's leaders: each range's configuration brought to Group 0's
    /// replicas, the splits Group 0 recorded carried out and completed, and the ranges that grew
    /// past the split size measured. The Group 0 commands for core 0.
    pub fn lead(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        host: &mut RangeHost,
        lsm: &Lsm,
        now: Nanos,
    ) -> Vec<Group0Command> {
        self.now = now;
        let mut out = Vec::new();
        for done in host.take_splits() {
            let at_index = core.status(done.g).map_or(0, |s| s.applied);
            self.told.remove(&done.g);
            let attr = format!(",\"newRange\":{}", done.new_range.0);
            tell_split("a range was cut", done.g, &done.at, &attr);
            out.push(Group0Command::CompleteSplit { group: done.g, at: done.at, at_index });
        }
        for (g, why) in host.take_split_drops() {
            let at = self.told.get(&g).cloned().unwrap_or_default();
            tell_split("a range's cut was dropped", g, &at, &format!(",\"why\":{why:?}"));
        }
        for (g, why) in host.take_lost_entries() {
            tell_range(
                crate::log::Level::Warn,
                "a barrier found an entry its range's leader does not hold",
                g,
                &format!(",\"why\":{why:?}"),
            );
        }
        self.spread_halves(&mut out);
        let measure = now >= self.check_at;
        if measure {
            self.check_at = now + SIZE_CHECK_EVERY;
        }
        // A range this core still runs and leads, though Group 0 moved it off this node: its leader
        // brings the new replicas in and hands the range over before it leaves.
        let me = self.me;
        let leaving =
            self.all.iter().filter(|d| self.open.contains(&d.group) && !d.nodes().contains(&me));
        let led: Vec<Led> = self
            .descs
            .values()
            .filter(|d| self.open.contains(&d.group))
            .chain(leaving)
            .filter_map(|d| {
                let st = core.status(d.group).filter(|s| s.role == Role::Leader)?;
                let sm = core.state_machine(d.group).and_then(CoreSm::range)?;
                let (start, end) = sm.bounds();
                let bounds = (start.to_vec(), end.to_vec());
                let (applied, live) = (sm.applied_index(), sm.live_bytes());
                let cut = (d.pending_split.as_ref())
                    .zip(self.splits.get(&d.group))
                    .is_some_and(|(at, new_range)| sm.applied_split(at, *new_range));
                let moving = self.moving_to.contains_key(&d.group)
                    || self.asked_moves.contains_key(&d.group);
                Some(Led { desc: d.clone(), st, bounds, applied, live, cut, moving })
            })
            .collect();
        for l in led {
            if !self.compacted(core, l.desc.group) {
                continue;
            }
            self.replicas(core, &l, now, &mut out);
            let named = l.desc.nodes().contains(&me);
            if named {
                self.split(host, lsm, &l, (measure, now), &mut out);
            }
            // A leader on a node that became non-voting hands the range over too (025 FR-080).
            if !named || core.permanent_learners().contains(&me) {
                self.hand_over(core, &l, now);
            }
        }
        out
    }

    /// Whether range `g` may change its replicas: once its log no longer starts at its first
    /// entry, which this asks for, and its snapshot is not older than its last split, which the
    /// core takes after it and this asks for too (D-067): a replica added sooner would wait for it
    /// anyway.
    fn compacted(&self, core: &mut MultiRaftCore<CoreSm>, g: GroupId) -> bool {
        let floor = core.state_machine(g).map_or(0, StateMachine::snapshot_floor);
        if let Some(saved) = core.store().group(g).map(|l| l.snapshot_index).filter(|i| *i > 0) {
            if saved >= floor {
                return true;
            }
            // The core took the newer one by itself after the cut; asked for, it owes the flush
            // the release floor waits for (a busy core is never idle long enough to flush).
            core.snapshot_now(g);
            return false;
        }
        // A range born from a split takes its snapshot once it wrote (its `SplitGenesis`): a
        // snapshot with no write says the replica that receives it needs no data, and the data
        // the split left in the parent's LSM would not go.
        let ready = core
            .state_machine(g)
            .and_then(CoreSm::range)
            .is_some_and(|sm| sm.applied_index() > 0 && (sm.last_write() > 0 || !sm.from_split()));
        if ready {
            core.snapshot_now(g);
        }
        false
    }

    fn may_send(&mut self, g: GroupId, now: Nanos) -> bool {
        if self.resend_at.get(&g).is_some_and(|at| now < *at) {
            return false;
        }
        self.resend_at.insert(g, now + RESEND_EVERY);
        true
    }

    /// The leader of a range Group 0 moved off this node hands it to a new voter with the whole log.
    fn hand_over(&mut self, core: &mut MultiRaftCore<CoreSm>, l: &Led, now: Nanos) {
        let (g, st) = (l.desc.group, &l.st);
        if self.conf_ops.contains_key(&g) {
            return;
        }
        let conf = core.conf(g).cloned().unwrap_or_default();
        let permanent = core.permanent_learners();
        let commit = st.hard_state.commit;
        let to = successor_with(&l.desc, &conf, &st.progress, commit, self.me, permanent);
        if let Some(to) = to.filter(|_| self.may_send(g, now)) {
            core.transfer_leader(g, to);
        }
    }

    /// The leader brings the range's configuration to Group 0's replicas.
    fn replicas(
        &mut self,
        core: &mut MultiRaftCore<CoreSm>,
        l: &Led,
        now: Nanos,
        out: &mut Vec<Group0Command>,
    ) {
        let (g, st) = (l.desc.group, &l.st);
        if self.conf_ops.contains_key(&g) {
            return;
        }
        let conf = core.conf(g).cloned().unwrap_or_default();
        let (commit, permanent) = (st.hard_state.commit, core.permanent_learners());
        match next_step_with(&l.desc, &conf, &st.progress, commit, self.me, permanent) {
            Some(Step::Conf(cc)) => {
                if let Ok(op) = core.propose_conf_change(g, cc, now) {
                    self.conf_ops.insert(g, op);
                }
            }
            Some(Step::Settle { epoch }) if self.may_send(g, now) => {
                out.push(Group0Command::ReplicasSettled { group: g, epoch });
            }
            Some(Step::Settle { .. }) | None => {}
        }
    }

    /// The leader carries out the split Group 0 recorded, completes it once the cut is applied,
    /// or asks for one when the range grew past the split size (FR-005: the cut key comes from the
    /// files' block index and never falls between two versions of a key) or served more than the
    /// load threshold for 10 s (FR-006: the cut key comes from the keys it served).
    fn split(
        &mut self,
        host: &mut RangeHost,
        lsm: &Lsm,
        l: &Led,
        (measure, now): (bool, Nanos),
        out: &mut Vec<Group0Command>,
    ) {
        let (g, desc) = (l.desc.group, &l.desc);
        let (start, end) = (&l.bounds.0, &l.bounds.1);
        if let Some(at) = &desc.pending_split {
            if measure && let Some(phase) = host.split_phase(g) {
                tell_split("a range's cut waits", g, at, &format!(",\"phase\":\"{phase}\""));
            }
            // The cut into the split's new range, never an end that matches: a leader that has
            // not applied the merge that undid an earlier cut at the same key ends there too.
            if l.cut {
                if self.may_send(g, now) {
                    let at_index = l.applied;
                    out.push(Group0Command::CompleteSplit { group: g, at: at.clone(), at_index });
                }
            } else if self.moving_to.contains_key(&g) {
                // A range that changes core cuts once it is on its new core: from the start of a
                // cut no write past it takes its latches, and the cut waited for the move while
                // the writes waited for the cut (aggregate.slt: an insert gave up after 30 s on a
                // range whose export sat queued 40 s, lane STOR2). Only a move Group 0 recorded:
                // one this core asked for is refused while the cut is pending, and the cut that
                // waited for it never came (026 T192: writes past it gave up after 30 s).
            } else if let Some(new_range) = self.splits.get(&g) {
                // `false` while a split is in progress: it goes on by itself.
                host.split(g, at, *new_range);
            }
            return;
        }
        // A range whose bounds Group 0 does not have yet (a cut not completed) is not measured, nor
        // one that changes core: it asks on its new core.
        if desc.settling || *end != desc.end || l.moving {
            return;
        }
        // Each partition of a collection spread over partitions gets a range of its own on the
        // least loaded core, without waiting for load, size or the measure of the second (D-186):
        // at the middle edge, so that both halves go on cutting at once.
        if let Some(at) = partition_cut(start, end, &self.partition_edges) {
            if self.may_send(g, now) {
                self.cuts.insert(g, at.clone());
                let target = self.half_core(&at);
                self.ask_split(g, (at, target), SplitRule::Partition, l.live, out);
            }
            return;
        }
        if !measure {
            return;
        }
        // A capped collection gets a range of its own first (FR-009).
        if let Some(at) = capped_cut(start, end, &self.capped) {
            // Its half stays here, as before: a capped collection's range does not move.
            let own = self.core;
            self.ask_split(g, (at, own), SplitRule::Capped, l.live, out);
            return;
        }
        let split_bytes = split_size(start, &self.chunks, self.split_bytes);
        let disk_limit = split_bytes.saturating_mul(SPLIT_DISK_FACTOR);
        // By size (FR-005) at the files' middle key, or else by load (FR-006) at the median of the
        // keys the leader served. The keys are walked only when the range could be past the disk
        // limit by its bound, or splits by its live bytes and needs the middle key: the walk of
        // a full memtable held the core's thread for tens of milliseconds every second (H-049).
        let could = l.live >= split_bytes || lsm.interval_size_bound(start, end) >= disk_limit;
        let size = could.then(|| lsm.interval_size(start, end));
        let by_disk = size.as_ref().is_some_and(|s| s.bytes >= disk_limit);
        let by_size = l.live >= split_bytes || by_disk;
        let rule = SplitRule::of(l.live >= split_bytes, by_disk);
        let at = match size {
            Some(s) if by_size => s.cut.map(|cut| {
                let below = |k: &[u8]| lsm.interval_size(start, k).bytes;
                size_cut((start, end), cut, below, s.bytes)
            }),
            _ => host.load_cut(g, now),
        };
        // A cut at a change meta (014) goes before its document, which it belongs with.
        let at = at.map(|k| {
            let word =
                |i: usize| k.get(i..i + 4).and_then(|w| w.try_into().ok()).map(u32::from_be_bytes);
            let capped = match (word(1), word(5)) {
                (Some(t), Some(c)) => self.capped.contains(&(t, c)),
                _ => false,
            };
            teseladb_keys::space::meta_document(&k, capped).map_or(k.clone(), <[u8]>::to_vec)
        });
        // Measured once a second: a request Group 0 has not applied yet goes again then.
        if let Some(at) = at {
            self.cuts.insert(g, at.clone());
            // A half cut by size or load holds data and serves it: it starts here and moves
            // while it runs ([`Replicas::spread_halves`]). Born elsewhere, its keys would serve
            // nothing until its files were exported and ingested.
            let own = self.core;
            self.ask_split(g, (at, own), rule, l.live, out);
        }
    }

    /// The core the new half of a cut at partition edge `at` goes to (FR-040): its partition's.
    fn half_core(&self, at: &[u8]) -> u16 {
        match self.partition_edges.get(at) {
            Some(place) => partition_core(*place, self.cores),
            None => self.core,
        }
    }

    /// Asks Group 0 to split range `g` at `at`, and says so in the node's log once per cut. Once
    /// every node reads it ([`Ranges::split_cores`]), a half that goes to another core than this
    /// one is born there (`SplitRangeTo`, 007 FR-040): this core exports the files of the
    /// cut once, rather than starting the half, exporting it while it runs and handing it over.
    fn ask_split(
        &mut self,
        g: GroupId,
        (at, target): (Vec<u8>, u16),
        rule: SplitRule,
        live: u64,
        out: &mut Vec<Group0Command>,
    ) {
        let elsewhere = self.split_to && self.cores > 1 && target != self.core;
        if self.told.get(&g) != Some(&at) {
            let core = if elsewhere { format!(",\"core\":{target}") } else { String::new() };
            let attr = format!(",\"rule\":\"{}\",\"liveBytes\":{live}{core}", rule.name());
            tell_split("a range asks to be cut", g, &at, &attr);
            self.told.insert(g, at.clone());
        }
        out.push(match elsewhere {
            true => Group0Command::SplitRangeTo { group: g, at, core: target },
            false => Group0Command::SplitRange { group: g, at },
        });
    }

    /// The node's cores, among which the new half of a split moves (FR-040).
    pub fn set_cores(&mut self, cores: u16) {
        self.cores = cores;
    }

    /// Asks Group 0 to move to the least loaded core of this node each new half of a split that
    /// Group 0 has completed (FR-040, D-161): a range born from a split stays on the core of its
    /// parent, and ranges that split by size and stay on one core use one core of the node for
    /// all their load (H-054: four collections of the sustained load of 002 on one core, at 85%
    /// with seventeen idle).
    fn spread_halves(&mut self, out: &mut Vec<Group0Command>) {
        if self.cuts.is_empty() {
            return;
        }
        let born: Vec<(GroupId, GroupId, u16, Option<u8>)> = self
            .cuts
            .iter()
            .filter_map(|(parent, at)| {
                let half = self.all.iter().find(|d| d.start == *at && d.group != *parent)?;
                Some((*parent, half.group, half.core, self.partition_edges.get(at).copied()))
            })
            .collect();
        for (parent, half, now_on, partition) in born {
            self.cuts.remove(&parent);
            // A partition goes to the core of its place in its collection: the halves of a
            // collection are born on several cores at once, and each one picking the least
            // loaded core it saw put two of them on one core and none on another.
            let target = match partition {
                Some(place) => partition_core(place, self.cores),
                None => self.least_loaded_core(),
            };
            // A half born for its core (`SplitRangeTo`) has its move recorded with the split.
            let moving = self.moving_to.contains_key(&half);
            if self.cores > 1 && target != now_on && !moving {
                self.note_asked_move(half, target);
                out.push(Group0Command::RelocateRange { group: half, core: target });
            }
        }
    }

    /// A move of `g` to `core` this core asked for, counted until Group 0 records it.
    pub fn note_asked_move(&mut self, g: GroupId, core: u16) {
        self.asked_moves.insert(g, core);
    }

    /// The core of this node with the fewest ranges, Group 0 counting on core 0, the lowest on a
    /// tie (as Group 0 picks the core of a new range, FR-004). A range that is moving counts on the
    /// core it moves to, so that halves asking at once do not all pick the same one.
    fn least_loaded_core(&self) -> u16 {
        let mut load = vec![0usize; usize::from(self.cores.max(1))];
        load[0] += 1;
        for d in &self.all {
            let core = self.asked_moves.get(&d.group).or(self.moving_to.get(&d.group)).copied();
            if d.replicas.iter().any(|(n, _)| *n == self.me)
                && let Some(l) = load.get_mut(usize::from(core.unwrap_or(d.core)))
            {
                *l += 1;
            }
        }
        // From eight cores, core 0 keeps Group 0 and the device log's writer only.
        let first = usize::from(teseladb_meta::bootstrap::first_data_core(self.cores));
        let best = load
            .iter()
            .enumerate()
            .skip(first)
            .min_by_key(|(c, l)| (**l, *c))
            .map_or(0, |(c, _)| c);
        u16::try_from(best).unwrap_or(0)
    }

    /// The end of a configuration change; `false` if it is not one of this module's.
    pub fn on_done(&mut self, op: OpId) -> bool {
        let Some(g) = self.conf_ops.iter().find(|(_, o)| **o == op).map(|(g, _)| *g) else {
            return false;
        };
        self.conf_ops.remove(&g);
        true
    }
}

/// The size at which a range that starts at `start` splits: its collection's own
/// (`configureCollectionBalancing`, 018 FR-004), else `config.settings`' `chunksize`, else
/// `default`.
fn split_size(
    start: &[u8],
    chunks: &(BTreeMap<(u32, u32), u64>, Option<u64>),
    default: u64,
) -> u64 {
    let word =
        |i: usize| start.get(i..i + 4).and_then(|w| w.try_into().ok()).map(u32::from_be_bytes);
    let own = match (word(1), word(5)) {
        (Some(t), Some(c)) => chunks.0.get(&(t, c)).copied(),
        _ => None,
    };
    own.or(chunks.1).unwrap_or(default)
}

/// Where a split by size cuts `[start, end)` (FR-005), given `cut`, the key that leaves half of
/// its `total` bytes on each side: at the edge of `cut`'s collection that leaves the bytes most
/// even, as told by `below` (the bytes from `start` up to a key). A cut inside a collection puts
/// its documents and their index entries in two ranges, and every write that touches both pays a
/// transaction across them (H-053), so a range cuts inside a collection only when it holds no
/// edge of one.
fn size_cut(
    (start, end): (&[u8], &[u8]),
    cut: Vec<u8>,
    below: impl Fn(&[u8]) -> u64,
    total: u64,
) -> Vec<u8> {
    use teseladb_keys::KeyBuilder;
    use teseladb_keys::space::DATA;
    let word = |i: usize| cut.get(i..i + 4).and_then(|w| w.try_into().ok()).map(u32::from_be_bytes);
    let (Some(&DATA), Some(tenant), Some(collection)) = (cut.first(), word(1), word(5)) else {
        return cut;
    };
    let inside = |k: &[u8]| start < k && (end.is_empty() || k < end);
    let edges = [
        KeyBuilder::collection_start(tenant, collection),
        KeyBuilder::collection_end(tenant, collection),
    ];
    edges
        .iter()
        .map(|k| k.as_bytes().to_vec())
        .filter(|k| inside(k))
        .min_by_key(|k| below(k).saturating_mul(2).abs_diff(total))
        .unwrap_or(cut)
}

/// The first edge of a capped collection of `capped` strictly inside `[start, end)` (an empty
/// `end`: no end), where the range is cut so that the collection has a range of its own
/// (007 FR-009).
/// The keys where the ranges are cut so that every partition of a collection spread over
/// partitions has a range of its own (FR-040): the start of each of its numbers, the first one
/// too. Two collections created one after the other have consecutive numbers, and without the
/// edge of the first partition the last one of a collection shared its range with the first of
/// the next (002 run cal1-t: four such ranges on one core, at 99 % with the others at 37 to
/// 46 %). A collection of one number has no edge. Each edge goes with the place of its
/// partition among its collection's, which says the core its range goes to
/// ([`partition_core`]).
fn partition_edges(
    collections: impl Iterator<Item = (u32, teseladb_keys::partition::Partitions)>,
) -> BTreeMap<Vec<u8>, u8> {
    collections
        .filter(|(_, p)| p.count() > 1)
        .flat_map(|(tenant, p)| {
            p.numbers().zip(0u8..).map(move |(n, place)| {
                (teseladb_keys::KeyBuilder::collection_start(tenant, n).as_bytes().to_vec(), place)
            })
        })
        .collect()
}

/// The core of the range of the partition of place `place` in its collection, on a node of
/// `cores` (FR-040): the cores with data ranges in order, a partition each, and round again
/// for a collection of more partitions than those cores. Every collection's partitions then
/// load the cores alike, whichever core each range was born on.
fn partition_core(place: u8, cores: u16) -> u16 {
    let first = teseladb_meta::bootstrap::first_data_core(cores);
    let with_data = cores.saturating_sub(first).max(1);
    first + u16::from(place) % with_data
}

/// The middle one of the partition edges strictly inside `[start, end)` (D-186): the halves then
/// cut on at once, in rounds that halve what is left.
fn partition_cut(start: &[u8], end: &[u8], edges: &BTreeMap<Vec<u8>, u8>) -> Option<Vec<u8>> {
    use std::ops::Bound::{Excluded, Unbounded};
    let inside: Vec<&Vec<u8>> = edges
        .range::<[u8], _>((Excluded(start), Unbounded))
        .map(|(k, _)| k)
        .take_while(|k| end.is_empty() || k.as_slice() < end)
        .collect();
    inside.get(inside.len() / 2).map(|k| (*k).clone())
}

fn capped_cut(start: &[u8], end: &[u8], capped: &BTreeSet<(u32, u32)>) -> Option<Vec<u8>> {
    use teseladb_keys::KeyBuilder;
    let inside = |k: &[u8]| start < k && (end.is_empty() || k < end);
    capped
        .iter()
        .flat_map(|&(t, c)| [KeyBuilder::collection_start(t, c), KeyBuilder::collection_end(t, c)])
        .map(|k| k.as_bytes().to_vec())
        .filter(|k| inside(k))
        .min()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_lsm::{EntryWrite, Kind, LsmConfig};
    use teseladb_multiraft::{CoreConfig, NodeClock};
    use teseladb_raftlog::{CoreStore, Disk, MemDisk, StorageConfig};

    const ME: NodeId = NodeId(1);
    const G: GroupId = GroupId(1);

    /// A document key of collection `c` of tenant 0.
    fn doc(c: u32, id: &[u8]) -> Vec<u8> {
        let mut k = teseladb_keys::KeyBuilder::collection_start(0, c).as_bytes().to_vec();
        k.extend_from_slice(id);
        k
    }

    #[test]
    fn a_split_by_size_cuts_at_the_edge_of_a_collection_when_the_range_has_one() {
        // H-053: the middle key fell inside a collection, between its documents and their index
        // entries, and every write to the lower part became a transaction across two ranges.
        use teseladb_keys::KeyBuilder;
        let (start, end) = ([1u8], [2u8]);
        let edge = |c: u32| KeyBuilder::collection_start(0, c).as_bytes().to_vec();
        // Collections 1, 2 and 3 of 30, 50 and 20 bytes: the middle falls in collection 2.
        let below = |k: &[u8]| match k {
            k if k <= edge(1).as_slice() => 0,
            k if k <= edge(2).as_slice() => 30,
            k if k <= edge(3).as_slice() => 80,
            _ => 100,
        };
        let cut = size_cut((&start, &end), doc(2, b"m"), below, 100);
        assert_eq!(cut, edge(2), "30 below and 70 above beat 80 and 20");
        // Collections of 10, 60 and 30 bytes: 70 and 30 beat 10 and 90.
        let other = |k: &[u8]| [0, 10, 70, 100][usize::try_from(below(k) / 30).unwrap_or(3).min(3)];
        let cut = size_cut((&start, &end), doc(2, b"m"), other, 100);
        assert_eq!(cut, edge(3), "the more even edge wins");
        // A range inside one collection cuts at the middle key.
        let one = (edge(2), edge(3));
        let cut = size_cut((&one.0, &one.1), doc(2, b"m"), below, 100);
        assert_eq!(cut, doc(2, b"m"));
        // A range open at its end still takes the collection's upper edge.
        let open: (&[u8], &[u8]) = (&start, &[]);
        assert_eq!(size_cut(open, doc(2, b"m"), other, 100), edge(3));
        // A key of another space is cut where it falls.
        let txn = vec![teseladb_keys::space::TXN, 7];
        assert_eq!(size_cut((&[2u8], &[3u8]), txn.clone(), below, 100), txn);
    }

    struct One {
        core: MultiRaftCore<CoreSm>,
        host: RangeHost,
        lsm: Rc<RefCell<Lsm>>,
        disk: MemDisk,
        r: Replicas,
        now: Nanos,
    }

    fn desc(g: u64, start: &[u8], end: &[u8]) -> RangeDesc {
        RangeDesc {
            group: GroupId(g),
            start: start.to_vec(),
            end: end.to_vec(),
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

    #[test]
    fn the_seeded_meta2_copies_replace_group0s_descriptors_and_number_their_blocks() {
        let mut g0 = Group0Sm::default();
        for d in [desc(1, &[1], &[2]), desc(2, &[2], &[4])] {
            g0.insert_range(d);
        }
        g0.split_ids.insert(GroupId(1), GroupId(5));
        g0.merges.insert(GroupId(2), (GroupId(6), 1));
        g0.relocations.insert(GroupId(1), (1, 1));
        g0.last_group = 9;
        g0.meta1 = Some(teseladb_meta::meta2::Meta1 {
            ranges: vec![teseladb_meta::meta2::Meta2Range {
                end: Vec::new(),
                group: GroupId(9),
                replicas: vec![(ME, ReplicaRole::Voter)],
                core: 0,
            }],
            facts: teseladb_meta::meta2::Meta2Cluster::default(),
            seeded: BTreeSet::new(),
        });
        let mut m = Meta2Sm::new(GroupId(9));
        m.start = vec![];
        m.end = vec![];
        let born = GroupId((9 << 32) | 3);
        m.ranges.insert(GroupId(1), desc(1, &[1], &[3]));
        m.ranges.insert(born, desc(born.0, &[3], &[4]));
        m.split_ids.insert(GroupId(1), GroupId((9 << 32) | 4));
        m.merges.insert(GroupId(1), (born, 2));
        m.relocations.insert(born, (1, 2));
        m.last_id = 4;
        let unseeded = Meta2Sm::new(GroupId(9));
        // Before its seed the copy says nothing.
        let r = Ranges::of_all(&g0, &[&unseeded]);
        assert_eq!(r.descs.len(), 2);
        assert!(r.meta2_groups.contains(&GroupId(9)));
        m.seeded = true;
        let r = Ranges::of_all(&g0, &[&m]);
        let groups: Vec<GroupId> = r.descs.iter().map(|d| d.group).collect();
        assert_eq!(groups, vec![GroupId(1), born]);
        assert_eq!(r.splits.get(&GroupId(1)), Some(&GroupId((9 << 32) | 4)));
        assert!(!r.merges.contains_key(&GroupId(2)) && r.relocations.contains_key(&born));
        assert_eq!(r.last_ids.get(&9), Some(&4));
        // A number of the block that the copy no longer has was merged away; a higher one
        // was never given, and the Meta2 range itself is no data range that went.
        let mut replicas = Replicas::new(ME, 0, 1 << 30);
        replicas.set(&r);
        assert!(replicas.merged_away(GroupId((9 << 32) | 2)));
        assert!(!replicas.merged_away(GroupId((9 << 32) | 7)));
        assert!(!replicas.merged_away(GroupId((8 << 32) | 1)), "a block nobody gave");
        assert!(!replicas.merged_away(GroupId(9)) && replicas.merged_away(GroupId(2)));
    }

    impl One {
        fn new() -> One {
            let mut disk = MemDisk::new();
            let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
            let core = MultiRaftCore::new(CoreConfig::new(ME, 0), store, 1);
            let lcfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
            let lsm = Rc::new(RefCell::new(Lsm::recover(&lcfg, &mut disk).unwrap().0));
            let host = RangeHost::new(lsm.clone(), NodeClock::for_node(ME));
            One { core, host, lsm, disk, r: Replicas::new(ME, 0, 4 << 10), now: Nanos::ZERO }
        }

        /// Runs the core, the LSM and the host for `n` ticks of 10 ms.
        fn run(&mut self, n: u32) {
            for _ in 0..n {
                self.now = self.now + Nanos::from_millis(10);
                let now = self.now;
                self.core.on_tick(now, now.0 / 1_000_000);
                while let Some(op) = self.core.poll_io(now) {
                    let done = self.disk.execute(op);
                    self.core.on_io_done(done, now);
                }
                self.lsm.borrow_mut().run_io(&mut self.disk, now);
                let _ = self.core.drain_actions();
                self.host.follow_state(&self.core);
                self.host.poll(&mut self.core, now, now.0 / 1_000_000);
            }
        }

        fn set(&mut self, descs: Vec<RangeDesc>, splits: &[(u64, u64)]) {
            let splits = splits.iter().map(|(a, b)| (GroupId(*a), GroupId(*b))).collect();
            self.r.set(&Ranges { descs, splits, ..Ranges::default() });
        }

        fn lead(&mut self) -> Vec<Group0Command> {
            let lsm = self.lsm.clone();
            self.r.lead(&mut self.core, &mut self.host, &lsm.borrow(), self.now)
        }
    }

    #[test]
    fn every_partition_of_a_spread_collection_has_an_edge_the_first_one_too() {
        // FR-040: two collections created one after the other have consecutive numbers; the
        // edge of the second one's first partition keeps it out of the range of the first
        // one's last.
        use teseladb_keys::KeyBuilder;
        use teseladb_keys::partition::Partitions;
        let edge = |n: u32| KeyBuilder::collection_start(0, n).as_bytes().to_vec();
        let spread = [(0, Partitions::new(10, 2)), (0, Partitions::new(12, 2))];
        assert_eq!(
            partition_edges(spread.into_iter()),
            BTreeMap::from([(edge(10), 0), (edge(11), 1), (edge(12), 0), (edge(13), 1)])
        );
        // A collection of one number is not cut apart.
        assert!(partition_edges([(0, Partitions::single(20))].into_iter()).is_empty());
    }

    #[test]
    fn the_partitions_of_a_collection_go_one_to_each_core_with_data_in_order() {
        // FR-040. A node of eight cores keeps core 0 without data ranges: the seven partitions
        // of a collection go to cores 1 to 7, and an eighth one round again to core 1.
        let cores: Vec<u16> = (0..8).map(|place| partition_core(place, 8)).collect();
        assert_eq!(cores, [1, 2, 3, 4, 5, 6, 7, 1]);
        // A smaller node uses every core.
        let cores: Vec<u16> = (0..5).map(|place| partition_core(place, 4)).collect();
        assert_eq!(cores, [0, 1, 2, 3, 0]);
        assert_eq!(partition_core(3, 1), 0);
    }

    #[test]
    fn a_leader_cuts_its_range_at_each_partition_edge_and_the_new_half_moves() {
        // D-186: every partition of a collection spread over partitions gets a range of its own
        // from the start, without load or size, and the new half goes to its partition's core.
        use teseladb_keys::KeyBuilder;
        use teseladb_keys::partition::Partitions;
        let edge = |n: u32| KeyBuilder::collection_start(0, n).as_bytes().to_vec();
        let edges = partition_edges([(0, Partitions::new(10, 4))].into_iter());
        let mut o = One::new();
        let descs = vec![desc(1, &[1], &[4])];
        o.r.set(&Ranges { descs, partition_edges: edges.clone(), ..Ranges::default() });
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        let mut asked = Vec::new();
        for _ in 0..200 {
            o.run(20);
            asked = o.lead();
            if !asked.is_empty() {
                break;
            }
            o.lsm.borrow_mut().flush();
        }
        assert_eq!(asked, vec![Group0Command::SplitRange { group: G, at: edge(12) }]);
        // The middle edge inside each half, and none inside a partition's own range.
        assert_eq!(partition_cut(&[1], &edge(12), &edges), Some(edge(11)));
        assert_eq!(partition_cut(&edge(12), &[4], &edges), Some(edge(13)));
        assert_eq!(partition_cut(&edge(12), &edge(13), &edges), None);
        assert_eq!(partition_cut(&edge(13), &[], &edges), None);
        // Once Group 0 has the new half, it moves to the core of its partition, the third of
        // its collection: core 2 of the node's four, though core 1 holds nothing.
        o.r.set_cores(4);
        let ranges = Ranges {
            descs: vec![desc(1, &[1], &edge(12)), desc(2, &edge(12), &[4])],
            partition_edges: edges,
            ..Ranges::default()
        };
        o.r.set(&ranges);
        let asked = o.lead();
        assert!(
            asked.contains(&Group0Command::RelocateRange { group: GroupId(2), core: 2 }),
            "{asked:?}"
        );
    }

    #[test]
    fn once_every_node_reads_it_a_cut_names_the_core_its_new_half_is_born_on() {
        // 007 FR-040: the new half of a partition cut is born on its partition's core;
        // while a node of the version before is in the cluster (`split_cores` false) the leader
        // asks the plain cut and moves the half once Group 0 has it (the test above).
        use teseladb_keys::KeyBuilder;
        use teseladb_keys::partition::Partitions;
        let edge = |n: u32| KeyBuilder::collection_start(0, n).as_bytes().to_vec();
        let edges = partition_edges([(0, Partitions::new(10, 4))].into_iter());
        let mut o = One::new();
        o.r.set_cores(4);
        let descs = vec![desc(1, &[1], &[4])];
        let ranges = Ranges {
            descs,
            partition_edges: edges.clone(),
            split_cores: true,
            ..Ranges::default()
        };
        o.r.set(&ranges);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        let mut asked = Vec::new();
        for _ in 0..200 {
            o.run(20);
            asked = o.lead();
            if !asked.is_empty() {
                break;
            }
            o.lsm.borrow_mut().flush();
        }
        let to = Group0Command::SplitRangeTo { group: G, at: edge(12), core: 2 };
        assert_eq!(asked, vec![to]);
        // Group 0 completes it with the half's move recorded: nobody asks for another one.
        let ranges = Ranges {
            descs: vec![desc(1, &[1], &edge(12)), desc(2, &edge(12), &[4])],
            relocations: BTreeMap::from([(GroupId(2), (2, 9))]),
            partition_edges: edges.clone(),
            split_cores: true,
            ..Ranges::default()
        };
        o.r.set(&ranges);
        let asked = o.lead();
        let moves = |a: &Group0Command| matches!(a, Group0Command::RelocateRange { .. });
        assert!(!asked.iter().any(moves), "{asked:?}");
        // A cut whose half stays on this core, core 0, is a plain one: the fifth partition of a
        // collection goes round again to core 0 of four.
        let mut o = One::new();
        o.r.set_cores(4);
        let five = partition_edges([(0, Partitions::new(10, 5))].into_iter());
        let descs = vec![desc(1, &edge(13), &[4])];
        o.r.set(&Ranges { descs, partition_edges: five, split_cores: true, ..Ranges::default() });
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        let mut asked = Vec::new();
        for _ in 0..200 {
            o.run(20);
            asked = o.lead();
            if !asked.is_empty() {
                break;
            }
            o.lsm.borrow_mut().flush();
        }
        assert_eq!(asked, vec![Group0Command::SplitRange { group: G, at: edge(14) }]);
    }

    #[test]
    fn a_core_drops_of_a_range_that_left_only_the_keys_a_collection_may_hold() {
        // The range of the keys after the newest collection moves with every collection made
        // (D-186). Its drop covered every key after it on each core it passed through, and each
        // partition made later that came to one of those cores was refused by the ingestion and
        // cleared first (lane STOR2: 127 of 295 ingestions of `tables_made_in_a_row`).
        use teseladb_keys::KeyBuilder;
        use teseladb_keys::partition::Partitions;
        let edge = |n: u32| KeyBuilder::collection_start(0, n).as_bytes().to_vec();
        let spread = [(0, Partitions::new(10, 2)), (0, Partitions::single(20))];
        let occupied = Occupied::of(spread.into_iter(), &BTreeSet::new());
        let mut r = Replicas::new(ME, 0, 1 << 30);
        r.set(&Ranges { occupied, ..Ranges::default() });
        let local =
            (vec![teseladb_keys::space::DATA - 1, 7], vec![teseladb_keys::space::DATA - 1, 8]);
        let after = |start: Vec<u8>| r.held_of(vec![local.clone(), (start, Vec::new())]);
        // Open to the end: up to the end of the newest collection.
        assert_eq!(after(edge(11)), vec![local.clone(), (edge(11), edge(21))]);
        // Past it: nothing of the data.
        assert_eq!(after(edge(21)), vec![local.clone()]);
        // A closed interval whose end comes first keeps it; one with no collection goes.
        let closed = r.held_of(vec![(edge(5), edge(11)), (edge(13), edge(19))]);
        assert_eq!(closed, vec![(edge(5), edge(11))]);
        // A dropped collection not purged yet may be anywhere: everything goes as asked.
        let occupied = Occupied::of(std::iter::empty(), &BTreeSet::from([30]));
        r.set(&Ranges { occupied, ..Ranges::default() });
        assert_eq!(r.held_of(vec![(edge(21), Vec::new())]), vec![(edge(21), Vec::new())]);
    }

    #[test]
    fn a_range_that_changes_core_neither_asks_for_a_cut_nor_carries_one_out() {
        // From the start of a cut no write past it takes its latches. A range that changed core
        // while it cut held its writes for the whole move: an insert of aggregate.slt gave up
        // after 30 s on a range whose export sat queued for 40 s (lane STOR2). It cuts on its
        // new core.
        use teseladb_keys::KeyBuilder;
        use teseladb_keys::partition::Partitions;
        let edge = |n: u32| KeyBuilder::collection_start(0, n).as_bytes().to_vec();
        let edges = partition_edges([(0, Partitions::new(10, 4))].into_iter());
        let mut o = One::new();
        let descs = vec![desc(1, &[1], &[4])];
        let mut relocations = BTreeMap::new();
        relocations.insert(G, (2u16, 1u64));
        let moving = Ranges {
            descs: descs.clone(),
            partition_edges: edges.clone(),
            relocations,
            ..Ranges::default()
        };
        o.r.set(&moving);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        for _ in 0..100 {
            o.run(20);
            let asked = o.lead();
            let cuts = |a: &Group0Command| matches!(a, Group0Command::SplitRange { .. });
            assert!(!asked.iter().any(cuts), "{asked:?}");
            o.lsm.borrow_mut().flush();
        }
        // A cut Group 0 recorded waits too: its writes go on.
        let mut pending = desc(1, &[1], &[4]);
        pending.pending_split = Some(edge(12));
        let ranges =
            Ranges { descs: vec![pending], splits: BTreeMap::from([(G, GroupId(9))]), ..moving };
        o.r.set(&ranges);
        o.lead();
        assert_eq!(o.host.split_phase(G), None);
        // Once the move ended, it asks.
        o.r.set(&Ranges { descs, partition_edges: edges, ..Ranges::default() });
        let mut asked = Vec::new();
        for _ in 0..200 {
            o.run(20);
            asked = o.lead();
            if !asked.is_empty() {
                break;
            }
            o.lsm.borrow_mut().flush();
        }
        assert_eq!(asked, vec![Group0Command::SplitRange { group: G, at: edge(12) }]);
    }

    #[test]
    fn a_leader_cuts_its_range_at_the_edges_of_a_capped_collection() {
        // 007 FR-009: a capped collection gets a range of its own.
        use teseladb_keys::KeyBuilder;
        const CAPPED: u32 = 7;
        let start = KeyBuilder::collection_start(0, CAPPED).as_bytes().to_vec();
        let end = KeyBuilder::collection_end(0, CAPPED).as_bytes().to_vec();
        let mut o = One::new();
        let capped = BTreeSet::from([(0, CAPPED)]);
        let descs = vec![desc(1, &[1], &[4])];
        o.r.set(&Ranges { descs, capped: capped.clone(), ..Ranges::default() });
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        let mut asked = Vec::new();
        for _ in 0..200 {
            o.run(20);
            asked = o.lead();
            if !asked.is_empty() {
                break;
            }
            o.lsm.borrow_mut().flush();
        }
        assert_eq!(asked, vec![Group0Command::SplitRange { group: G, at: start.clone() }]);
        // The edge inside a range, the first one: a range that starts at the collection is cut
        // at its end, and one that holds the collection alone is not cut.
        assert_eq!(capped_cut(&start, &[4], &capped), Some(end.clone()));
        assert_eq!(capped_cut(&[1], &start, &capped), None);
        assert_eq!(capped_cut(&start, &end, &capped), None);
        assert_eq!(capped_cut(&end, &[], &capped), None);
        assert_eq!(capped_cut(&[1], &[], &capped), Some(start));
    }

    #[test]
    fn a_split_names_the_rule_that_asked_for_it() {
        assert_eq!(SplitRule::of(true, true), SplitRule::Live);
        assert_eq!(SplitRule::of(true, false), SplitRule::Live);
        assert_eq!(SplitRule::of(false, true), SplitRule::Disk);
        assert_eq!(SplitRule::of(false, false), SplitRule::Load);
        let names: Vec<&str> = [
            SplitRule::Capped,
            SplitRule::Live,
            SplitRule::Disk,
            SplitRule::Load,
            SplitRule::Partition,
        ]
        .into_iter()
        .map(SplitRule::name)
        .collect();
        assert_eq!(names, ["capped", "live", "disk", "load", "partition"]);
    }

    #[test]
    fn a_leader_compacts_first_then_asks_to_split_what_grew_and_completes_a_cut() {
        let mut o = One::new();
        // A range of another core, and one of another node, are not this core's.
        let mut elsewhere = desc(5, &[3], &[4]);
        elsewhere.core = 1;
        let mut foreign = desc(6, &[3], &[4]);
        foreign.replicas = vec![(NodeId(2), ReplicaRole::Voter)];
        o.set(vec![desc(1, &[1], &[4]), elsewhere, foreign], &[]);
        assert_eq!(o.r.nodes(G), [ME]);
        assert!(o.r.nodes(GroupId(5)).is_empty());
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(o.r.is_open(G) && !o.r.is_open(GroupId(5)));
        // A range that starts inside an open one waits for its cut.
        o.set(vec![desc(1, &[1], &[4]), desc(2, &[2], &[4])], &[]);
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(!o.r.is_open(GroupId(2)));
        o.set(vec![desc(1, &[1], &[4])], &[]);
        o.run(20);
        // Data past the split size on disk (eight times the live size), written straight to the
        // LSM: the range's live counter does not see it.
        let value = vec![7u8; 300];
        for i in 0..200u32 {
            let k = [&[1u8][..], format!("k{i:04}").as_bytes()].concat();
            let w = [EntryWrite { key: &k, kind: Kind::Put, value: &value }];
            let ts = teseladb_hlc::Hlc { physical: u64::from(i) + 1, logical: 0 };
            lsm.borrow_mut().write_entry(GroupId(90), u64::from(i) + 1, ts, &w).unwrap();
        }
        // Nothing before the log is compacted, which the leader asks for.
        let mut asked = Vec::new();
        for _ in 0..200 {
            asked = o.lead();
            if !asked.is_empty() {
                break;
            }
            o.lsm.borrow_mut().flush();
            o.run(20);
        }
        assert!(o.core.store().group(G).is_some_and(|l| l.snapshot_index > 0));
        assert!(
            matches!(asked.as_slice(), [Group0Command::SplitRange { group: G, .. }]),
            "{asked:?}"
        );
        // The node's log said the cut once, by the bytes on disk (FR-005).
        let Some(Group0Command::SplitRange { at, .. }) = asked.first() else { unreachable!() };
        assert_eq!(o.r.told.get(&G), Some(at));
        // Measured once a second, and asked again only after the pause.
        assert!(o.lead().is_empty());
        // Settling, or with other bounds in Group 0, it is not measured.
        o.run(110);
        let mut settling = desc(1, &[1], &[4]);
        settling.settling = true;
        o.set(vec![settling], &[]);
        // The change already matches the configuration: only `ReplicasSettled` goes.
        let settled = o.lead();
        assert!(
            matches!(settled.as_slice(), [Group0Command::ReplicasSettled { .. }]),
            "{settled:?}"
        );
        // Not again before the pause.
        assert!(o.lead().is_empty());
        o.run(110);
        o.set(vec![desc(1, &[1], &[3])], &[]);
        assert!(o.lead().is_empty());
        // A recorded split without its number waits.
        let mut pending = desc(1, &[1], &[4]);
        pending.pending_split = Some(vec![1, 5]);
        o.set(vec![pending.clone()], &[]);
        assert!(o.lead().is_empty());
        // An end that matches the cut is not the cut (A007-3-1): no split into range 7 was
        // applied, so nothing is completed.
        pending.pending_split = Some(vec![4]);
        o.set(vec![pending.clone()], &[(1, 7)]);
        assert!(o.lead().is_empty());
        // The leader carries the split out; once its cut into range 7 is applied the split is
        // completed, and not again before the pause.
        pending.pending_split = Some(vec![2]);
        o.set(vec![pending], &[(1, 7)]);
        let mut done = Vec::new();
        for _ in 0..50 {
            done = o.lead();
            if !done.is_empty() {
                break;
            }
            o.run(20);
        }
        assert!(
            !done.is_empty()
                && done.iter().all(|c| matches!(
                    c,
                    Group0Command::CompleteSplit { group: G, at, .. } if at.as_slice() == [2]
                )),
            "{done:?}"
        );
        assert!(o.lead().is_empty());
        assert!(!o.r.on_done(OpId(12345)));
    }

    /// After a cut the range's snapshot floor is past its saved snapshot, and its leader neither
    /// splits it nor changes its replicas until a newer one is saved. The core takes that one by
    /// itself, held by the release floor until the memtable is flushed: the leader asks for it, so
    /// that the flush is owed. Before, nobody waited for it, and on a core that applied something
    /// every few hundred milliseconds the memtable never went down (`admin_port`'s
    /// `range_leaders_publish_themselves_and_spread_over_the_nodes`, load 80 on 18 cores).
    #[test]
    fn a_leader_waits_for_the_snapshot_past_its_cut_with_the_flush_owed() {
        let mut o = One::new();
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(20);
        for _ in 0..200 {
            o.lead();
            if o.core.store().group(G).is_some_and(|l| l.snapshot_index > 0) {
                break;
            }
            o.lsm.borrow_mut().flush();
            o.run(20);
        }
        let saved = o.core.store().group(G).map_or(0, |l| l.snapshot_index);
        assert!(saved > 0, "compacted first");
        let mut pending = desc(1, &[1], &[4]);
        pending.pending_split = Some(vec![2]);
        o.set(vec![pending], &[(1, 7)]);
        let mut done = Vec::new();
        for _ in 0..50 {
            done = o.lead();
            if !done.is_empty() {
                break;
            }
            o.run(20);
        }
        assert!(!done.is_empty(), "the cut is applied");
        o.set(vec![desc(1, &[1], &[2])], &[]);
        o.run(20);
        o.lead();
        let floor = o.core.state_machine(G).map_or(0, StateMachine::snapshot_floor);
        assert!(o.core.store().group(G).map_or(0, |l| l.snapshot_index) < floor, "held");
        assert!(o.core.snapshot_awaits_flush(), "the leader waits for it: a flush is owed");
        o.lsm.borrow_mut().flush();
        for _ in 0..50 {
            o.run(20);
            o.lead();
        }
        assert!(o.core.store().group(G).map_or(0, |l| l.snapshot_index) >= floor);
        assert!(!o.core.snapshot_awaits_flush());
    }

    #[test]
    fn a_range_that_serves_a_concentrated_load_splits_inside_it() {
        use teseladb_range::read::ReadConcern;
        let mut o = One::new();
        // 100 operations a second against a threshold of 50.
        o.host.set_load_split_ops(50);
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        // The log is compacted first (the snapshot waits for a flush).
        for _ in 0..50 {
            if o.core.store().group(G).is_some_and(|l| l.snapshot_index > 0) {
                break;
            }
            o.lead();
            o.lsm.borrow_mut().flush();
            o.run(20);
        }
        // Every read lands on `[3, 0..40)`, a small part of `[1, 4)`.
        let mut asked = Vec::new();
        for i in 0..1_500u32 {
            let key = [3, (i % 40) as u8];
            let now = o.now;
            o.host.get(&mut o.core, G, &key, ReadConcern::Local, now, now.0 / 1_000_000);
            o.run(1);
            asked = o.lead();
            if !asked.is_empty() {
                break;
            }
        }
        let [Group0Command::SplitRange { group: G, at }] = asked.as_slice() else {
            panic!("{asked:?}")
        };
        assert!(at.as_slice() > &[3, 8][..] && at.as_slice() < &[3, 32][..], "{at:?}");
        assert!(o.host.load(G) >= 50);
        // FR-040: once Group 0 has the new half, the leader asks to move it to the least loaded
        // core of the node, so that the load that split it is spread (H-015 of the native tests:
        // 16 halves stayed on the core of their parent). With 4 cores, core 0 holding both halves
        // and core 1 another range, the least loaded one is core 2.
        let at = at.clone();
        let mut elsewhere = desc(3, &[4], &[5]);
        elsewhere.core = 1;
        o.r.set_cores(4);
        o.set(vec![desc(1, &[1], &at), desc(2, &at, &[4]), elsewhere], &[]);
        let asked = o.lead();
        assert!(
            asked.contains(&Group0Command::RelocateRange { group: GroupId(2), core: 2 }),
            "{asked:?}"
        );
        // Asked once: the next round does not ask again.
        o.run(1);
        assert!(!o.lead().iter().any(|c| matches!(c, Group0Command::RelocateRange { .. })));
    }

    #[test]
    fn the_least_loaded_core_counts_the_moves_in_flight() {
        // Several halves of splits by load asked for their core at once all chose the same one: the
        // descriptors keep a range on its old core until the move ends (H-015 of the native tests:
        // 10 ranges on 6 cores, 4 of them on one). A range counts on the core it is moving to,
        // whether Group 0 recorded the move or this core just asked for it.
        let mut r = Replicas::new(ME, 0, 1 << 30);
        r.set_cores(4);
        let mut moving = desc(2, &[2], &[3]);
        moving.core = 0;
        let ranges = Ranges {
            descs: vec![desc(1, &[1], &[2]), moving, desc(3, &[3], &[4]), desc(4, &[4], &[5])],
            relocations: BTreeMap::from([(GroupId(2), (2, 7))]),
            ..Ranges::default()
        };
        r.set(&ranges);
        r.note_asked_move(GroupId(3), 3);
        // Core 0: ranges 1 and 4 and Group 0; core 2: range 2 on its way; core 3: range 3 asked;
        // core 1: nothing.
        assert_eq!(r.least_loaded_core(), 1);
    }

    #[test]
    fn the_halves_of_a_split_do_not_go_to_core_0_of_an_eight_core_node() {
        // Core 0 runs the device log's writer: from eight cores it takes no data range.
        let mut r = Replicas::new(ME, 1, 1 << 30);
        r.set_cores(8);
        let descs = (1..=7u64).map(|c| {
            let mut d = desc(c, &[c as u8], &[c as u8 + 1]);
            d.core = c as u16;
            d
        });
        r.set(&Ranges { descs: descs.collect(), ..Ranges::default() });
        // Every core from 1 to 7 holds one range and core 0 only Group 0: core 1 wins.
        assert_eq!(r.least_loaded_core(), 1);
    }

    #[test]
    fn a_range_holds_no_collection_once_its_collections_were_dropped_and_purged() {
        use teseladb_keys::KeyBuilder;
        use teseladb_keys::partition::Partitions;
        let edge = |n: u32| KeyBuilder::collection_start(0, n).as_bytes().to_vec();
        // Collection 10 over three partitions (10 to 12) and collection 20 alone.
        let live = [(0, Partitions::new(10, 3)), (0, Partitions::single(20))];
        let o = Occupied::of(live.into_iter(), &BTreeSet::new());
        // A partition of a live collection, and a range that reaches into one, hold it.
        assert!(!o.vacant(&edge(11), &edge(12)));
        assert!(!o.vacant(&edge(5), &edge(11)));
        assert!(!o.vacant(&edge(13), &edge(21)));
        // The numbers between them, of dropped collections, are no one's.
        assert!(o.vacant(&edge(13), &edge(20)));
        assert!(o.vacant(&edge(3), &edge(10)));
        // The first and last ranges reach other spaces and never are.
        assert!(!o.vacant(&[1], &edge(10)));
        assert!(!o.vacant(&edge(21), &[4]));
        assert!(!o.vacant(&edge(21), &[]));
        // A dropped collection whose documents are still to delete holds its numbers and the next
        // ones its partitions might have taken.
        let o = Occupied::of(live.into_iter(), &BTreeSet::from([14]));
        assert!(!o.vacant(&edge(13), &edge(20)));
        assert!(o.vacant(&edge(3), &edge(10)));
        // Across tenants, its tenant is not known: any such range holds it.
        let other = KeyBuilder::collection_start(1, 2).as_bytes().to_vec();
        assert!(!o.vacant(&edge(100), &other));
        let o = Occupied::of(live.into_iter(), &BTreeSet::new());
        assert!(o.vacant(&edge(100), &other));
    }

    #[test]
    fn a_vacant_range_merges_into_its_neighbour_at_once_and_moves_to_its_core_first() {
        use crate::merges::Merges;
        use teseladb_keys::KeyBuilder;
        use teseladb_keys::partition::Partitions;
        let edge = |n: u32| KeyBuilder::collection_start(0, n).as_bytes().to_vec();
        let mut o = One::new();
        // Range 1 holds the live collection 10; range 2 the numbers of a dropped one.
        let descs = || vec![desc(1, &edge(10), &edge(13)), desc(2, &edge(13), &edge(16))];
        let occupied = Occupied::of([(0, Partitions::single(10))].into_iter(), &BTreeSet::new());
        let ranges = |descs: Vec<RangeDesc>| Ranges {
            descs,
            occupied: occupied.clone(),
            ..Ranges::default()
        };
        o.r.set(&ranges(descs()));
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(50);
        let ask = |o: &mut One, m: &mut Merges| {
            let lsm = o.lsm.clone();
            m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now)
        };
        // Neither cold nor small by the merge size (here none is): the vacant and empty right
        // range goes all the same.
        let mut m = Merges::new(ME, 0, Nanos::from_secs(600));
        let intent = |out: &[Group0Command]| {
            out.contains(&Group0Command::MergeRanges { left: G, right: GroupId(2) })
        };
        assert!(intent(&ask(&mut o, &mut m)));
        // A right range that holds a live collection waits to be cold, as before.
        let live = [(0, Partitions::single(10)), (0, Partitions::single(14))];
        let occupied_too = Occupied::of(live.into_iter(), &BTreeSet::new());
        o.r.set(&Ranges { descs: descs(), occupied: occupied_too, ..Ranges::default() });
        let mut cold = Merges::new(ME, 1, Nanos::from_secs(600));
        assert!(!intent(&ask(&mut o, &mut cold)));
        // On another core than its left neighbour, the vacant range moves to that core first, once
        // per pause, and not while Group 0 moves it.
        let mut far = descs();
        far[0].core = 2;
        o.r.set(&ranges(far.clone()));
        let mut m = Merges::new(ME, 1, Nanos::from_secs(600));
        let out = ask(&mut o, &mut m);
        assert!(
            out.contains(&Group0Command::RelocateRange { group: GroupId(2), core: 2 }),
            "{out:?}"
        );
        assert!(!intent(&out));
        let out = ask(&mut o, &mut m);
        assert!(!out.iter().any(|c| matches!(c, Group0Command::RelocateRange { .. })), "{out:?}");
        let mut moving = ranges(far);
        moving.relocations.insert(GroupId(2), (2, 9));
        o.r.set(&moving);
        o.now = o.now + Nanos::from_secs(1);
        let out = ask(&mut o, &mut m);
        assert!(!out.iter().any(|c| matches!(c, Group0Command::RelocateRange { .. })), "{out:?}");
    }

    /// 026 T192 (C# driver, 30 s timeouts on `drop` and on writes): the vacant ranges the dropped
    /// collections of a run left lay one after the other, each partition on another core. Each one
    /// moved to the core of its left neighbour while that neighbour, vacant too, moved to the core
    /// of its own: range 549 went from core 1 to 0 and back within 20 s, and the exports of those
    /// moves waited up to 17 s behind each other in the cores' storage. A vacant range whose left
    /// neighbour is vacant on another core waits for it to merge into its own left neighbour.
    #[test]
    fn a_vacant_range_waits_for_a_vacant_left_neighbour_on_another_core() {
        use crate::merges::Merges;
        use teseladb_keys::KeyBuilder;
        use teseladb_keys::partition::Partitions;
        let edge = |n: u32| KeyBuilder::collection_start(0, n).as_bytes().to_vec();
        let mut o = One::new();
        let descs = || vec![desc(1, &edge(10), &edge(13)), desc(2, &edge(13), &edge(16))];
        let ranges = |descs: Vec<RangeDesc>, live: u32| Ranges {
            descs,
            occupied: Occupied::of([(0, Partitions::single(live))].into_iter(), &BTreeSet::new()),
            ..Ranges::default()
        };
        o.r.set(&ranges(descs(), 10));
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(50);
        let ask = |o: &mut One| {
            let lsm = o.lsm.clone();
            let mut m = Merges::new(ME, 1, Nanos::from_secs(600));
            m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now)
        };
        let moves = |out: &[Group0Command]| {
            out.iter().any(|c| matches!(c, Group0Command::RelocateRange { group: GroupId(2), .. }))
        };
        let mut far = descs();
        far[0].core = 2;
        // Range 1 holds the live collection 10 on core 2: the vacant range 2 moves there.
        o.r.set(&ranges(far.clone(), 10));
        let out = ask(&mut o);
        assert!(moves(&out), "{out:?}");
        // Range 1 holds only the numbers of dropped collections too (collection 20 lives on): it
        // goes to the core of its own left neighbour first, and range 2 waits.
        o.r.set(&ranges(far, 20));
        let out = ask(&mut o);
        assert!(!moves(&out), "{out:?}");
    }

    #[test]
    fn neighbours_ask_to_merge_only_when_paired_free_small_and_cold() {
        use crate::merges::Merges;
        let mut o = One::new();
        o.set(vec![desc(1, &[1], &[2]), desc(2, &[2], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(50);
        let ask = |o: &mut One, m: &mut Merges| {
            let lsm = o.lsm.clone();
            m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now)
        };
        let intent = |out: &[Group0Command]| {
            out.iter().any(|c| matches!(c, Group0Command::MergeRanges { left: G, .. }))
        };
        // Not cold yet.
        let mut m = Merges::new(ME, 16 << 20, Nanos::from_secs(1));
        assert!(!intent(&ask(&mut o, &mut m)));
        o.run(120);
        // Other replicas, a split in progress, another merge, or a right range not open here.
        let mut other = desc(2, &[2], &[4]);
        other.replicas.push((NodeId(2), ReplicaRole::Voter));
        let mut splitting = desc(2, &[2], &[4]);
        splitting.pending_split = Some(vec![3]);
        for right in [other, splitting] {
            o.set(vec![desc(1, &[1], &[2]), right], &[]);
            assert!(!intent(&ask(&mut o, &mut m)));
        }
        o.set(vec![desc(1, &[1], &[2]), desc(2, &[2], &[4])], &[]);
        o.r.merges.insert(GroupId(2), (GroupId(9), 3));
        assert!(!intent(&ask(&mut o, &mut m)));
        o.r.merges.clear();
        o.r.open.remove(&GroupId(2));
        assert!(!intent(&ask(&mut o, &mut m)));
        o.r.open.insert(GroupId(2));
        // Too big (every range holds more than nothing), or with other bounds in Group 0.
        let mut big = Merges::new(ME, 0, Nanos::from_secs(1));
        assert!(!intent(&ask(&mut o, &mut big)));
        o.set(vec![desc(1, &[1], &[3]), desc(2, &[3], &[4])], &[]);
        assert!(!intent(&ask(&mut o, &mut m)));
        // Paired, free, small and cold (range 2 counts again since it was open again): the left
        // range asks, once per pause.
        o.set(vec![desc(1, &[1], &[2]), desc(2, &[2], &[4])], &[]);
        assert!(!intent(&ask(&mut o, &mut m)));
        o.run(120);
        assert!(intent(&ask(&mut o, &mut m)));
        assert!(!intent(&ask(&mut o, &mut m)));
        // A probe this module did not send is not its own.
        assert!(!m.on_done(OpId(777), None));
    }

    #[test]
    fn a_right_replica_left_in_the_log_by_a_restart_is_retired_too() {
        use crate::merges::Merges;
        let mut o = One::new();
        let right = GroupId(2);
        o.set(vec![desc(1, &[1], &[2]), desc(2, &[2], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(50);
        // The merge on one node: frozen, durable, absorbed.
        o.r.merges.insert(G, (right, 5));
        let mut m = Merges::new(ME, 16 << 20, Nanos::from_secs(1));
        let absorbed = |o: &One| {
            o.core
                .state_machine(G)
                .and_then(CoreSm::range)
                .is_some_and(|sm| sm.absorbed().is_some())
        };
        for _ in 0..300 {
            if absorbed(&o) {
                break;
            }
            let lsm = o.lsm.clone();
            m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now);
            o.run(1);
        }
        assert!(absorbed(&o));
        // The node stops before retiring the right replica: its log is still on disk.
        assert!(o.core.state_machine(right).is_some());
        o.lsm.borrow_mut().flush();
        o.run(20);
        let One { mut disk, .. } = o;
        let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
        let core = MultiRaftCore::new(CoreConfig::new(ME, 0), store, 2);
        let lcfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
        let lsm = Rc::new(RefCell::new(Lsm::recover(&lcfg, &mut disk).unwrap().0));
        let host = RangeHost::new(lsm.clone(), NodeClock::for_node(ME));
        let mut o =
            One { core, host, lsm, disk, r: Replicas::new(ME, 0, 4 << 10), now: Nanos::ZERO };
        assert!(o.core.recovered_groups().contains(&right));
        // Group 0 completed the merge: only the left range is opened.
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let mut m = Merges::new(ME, 16 << 20, Nanos::from_secs(1));
        for _ in 0..50 {
            // As every poll of the data core does: the replicas open once their keys are read.
            let lsm = o.lsm.clone();
            o.r.open(&mut o.core, &mut o.host, &lsm);
            m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now);
            o.run(1);
        }
        assert!(o.r.is_open(G));
        assert!(!o.core.recovered_groups().contains(&right));
        assert!(o.core.state_machine(right).is_none() && o.core.store().group(right).is_none());
    }

    #[test]
    fn a_frozen_replica_of_a_range_group_0_merged_away_is_retired_before_its_neighbour_absorbs_it()
    {
        use crate::merges::Merges;
        let mut o = One::new();
        let right = GroupId(2);
        o.set(vec![desc(1, &[1], &[2]), desc(2, &[2], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(50);
        // The right replica freezes for the merge; this node's left one has not absorbed it (it
        // will get the merge in a snapshot, whose data cannot land over the right one's keys).
        o.r.merges.insert(G, (right, 5));
        let mut m = Merges::new(ME, 16 << 20, Nanos::from_secs(1));
        let frozen = |o: &One| {
            o.core
                .state_machine(right)
                .and_then(CoreSm::range)
                .is_some_and(|sm| sm.frozen_for() == Some(5))
        };
        for _ in 0..300 {
            if frozen(&o) {
                break;
            }
            let lsm = o.lsm.clone();
            m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now);
            o.run(1);
        }
        assert!(frozen(&o));
        let absorbed = o.core.state_machine(G).and_then(CoreSm::range).and_then(RangeSm::absorbed);
        assert_eq!(absorbed, None);
        // A copy of Group 0 that has not seen the right range yet leaves it alone.
        o.r.set(&Ranges { descs: vec![desc(1, &[1], &[4])], last_group: 1, ..Ranges::default() });
        let lsm = o.lsm.clone();
        m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now);
        assert!(o.core.state_machine(right).is_some());
        // Group 0 completed the merge: the right replica goes.
        o.r.set(&Ranges { descs: vec![desc(1, &[1], &[4])], last_group: 2, ..Ranges::default() });
        for _ in 0..50 {
            let lsm = o.lsm.clone();
            m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now);
            o.run(1);
        }
        assert!(o.core.state_machine(right).is_none() && o.core.store().group(right).is_none());
        assert!(!o.r.is_open(right));
    }

    /// A merge whose right range is frozen with its data on disk everywhere, but whose absorption
    /// never lands, ends all the same: the left leader gives it up within a bound, Group 0 aborts
    /// it and the right range thaws (007 FR-009). Once every node had answered ready the leader
    /// only asked for the absorption again, every half second and for good, with the right range
    /// frozen meanwhile: here because the right range's idempotence table cannot be read.
    #[test]
    fn a_merge_ready_everywhere_whose_absorption_never_lands_ends_and_the_right_range_thaws() {
        use crate::merges::{MERGE_ABSORB_LIMIT, Merges};
        let mut o = One::new();
        let right = GroupId(2);
        o.set(vec![desc(1, &[1], &[2]), desc(2, &[2], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(50);
        // A key in the right range's idempotence space that is not a record.
        let (bad, _) = teseladb_range::sm::dedup_interval(right);
        let w = teseladb_lsm::EntryWrite { key: &bad, kind: teseladb_lsm::Kind::Put, value: b"x" };
        let ts = teseladb_hlc::Hlc { physical: 1, logical: 0 };
        o.lsm.borrow_mut().write_entry(GroupId(1000), 1, ts, &[w]).unwrap();
        o.r.merges.insert(G, (right, 5));
        let mut m = Merges::new(ME, 16 << 20, Nanos::from_secs(600));
        let left = |o: &One| {
            let sm = o.core.state_machine(G).and_then(CoreSm::range);
            sm.map_or((None, 0), |sm| (sm.absorbed(), sm.abandoned()))
        };
        let mut asked = Vec::new();
        let ticks = (MERGE_ABSORB_LIMIT.0 / 10_000_000) as u32 * 2;
        for _ in 0..ticks {
            let lsm = o.lsm.clone();
            asked.extend(m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now));
            o.run(1);
            if left(&o).1 >= 5 {
                break;
            }
        }
        assert_eq!(left(&o), (None, 5), "given up, not absorbed");
        let lsm = o.lsm.clone();
        asked.extend(m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now));
        assert!(asked.contains(&Group0Command::AbortMerge { left: G, right }), "{asked:?}");
        // Group 0 aborted it: the right range thaws.
        o.r.merges.clear();
        let frozen = |o: &One| {
            o.core.state_machine(right).and_then(CoreSm::range).and_then(RangeSm::frozen_for)
        };
        for _ in 0..300 {
            if frozen(&o).is_none() {
                break;
            }
            let lsm = o.lsm.clone();
            m.step(&mut o.core, &mut o.host, &mut o.r, &lsm, o.now);
            o.run(1);
        }
        assert_eq!(frozen(&o), None);
    }

    /// After a restart, a range born from a split opens only once its parent has applied the cut
    /// again (007 FR-007, FR-039). A cut that was not flushed is only in the parent's log, and
    /// with it the new range's local keys and the documents the parent left it. Group 0's
    /// descriptor of the parent already ends at the cut, and the new range opened in the same
    /// pass as its parent: with nothing of its own in the LSM it was taken for a new, empty
    /// range, whose counts said exactly no documents, for good (`tests/log_on_thread.rs`: a
    /// `count` of 199 of 400 documents, and 600 of 800).
    #[test]
    fn a_range_cut_from_another_opens_after_a_restart_only_once_its_parent_cut_it_again() {
        let mut o = One::new();
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(20);
        // A snapshot below the cut, as the core takes them: the restart restores it.
        for _ in 0..200 {
            o.lead();
            if o.core.store().group(G).is_some_and(|l| l.snapshot_index > 0) {
                break;
            }
            o.lsm.borrow_mut().flush();
            o.run(20);
        }
        assert!(o.core.store().group(G).is_some_and(|l| l.snapshot_index > 0));
        let mut pending = desc(1, &[1], &[4]);
        pending.pending_split = Some(vec![2]);
        o.set(vec![pending], &[(1, 7)]);
        let mut cut = None;
        for _ in 0..50 {
            cut = o.lead().into_iter().find_map(|c| match c {
                Group0Command::CompleteSplit { at_index, .. } => Some(at_index),
                _ => None,
            });
            if cut.is_some() {
                break;
            }
            o.run(20);
        }
        let cut = cut.expect("the cut is applied");
        // The cut is in the log on disk, not in the LSM's files: the node stops.
        o.run(5);
        let One { mut disk, .. } = o;
        let (store, _) = CoreStore::recover(&StorageConfig::default(), 0, &mut disk).unwrap();
        let core = MultiRaftCore::new(CoreConfig::new(ME, 0), store, 2);
        let lcfg = LsmConfig { dir: "core-00/lsm".into(), ..LsmConfig::default() };
        let lsm = Rc::new(RefCell::new(Lsm::recover(&lcfg, &mut disk).unwrap().0));
        let host = RangeHost::new(lsm.clone(), NodeClock::for_node(ME));
        let mut o =
            One { core, host, lsm, disk, r: Replicas::new(ME, 0, 4 << 10), now: Nanos::ZERO };
        // Group 0 completed the split before the node stopped.
        let mut parent = desc(1, &[1], &[2]);
        parent.generation = 2;
        let born = GroupId(7);
        o.set(vec![parent, desc(born.0, &[2], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(o.r.is_open(G));
        assert!(!o.r.is_open(born), "the new range waits for its parent's cut");
        for _ in 0..200 {
            if o.r.is_open(born) {
                break;
            }
            o.run(1);
            let lsm = o.lsm.clone();
            o.r.open(&mut o.core, &mut o.host, &lsm);
        }
        assert!(o.r.is_open(born));
        let applied = o.core.state_machine(G).map_or(0, StateMachine::applied_index);
        assert!(applied >= cut, "opened at the parent's entry {applied}, before its cut {cut}");
        let new = o.core.state_machine(born).and_then(CoreSm::range).expect("opened");
        assert!(new.from_split(), "with the local keys its parent's cut wrote");
        assert_eq!(new.doc_counts(), None, "its documents are counted again, not taken for none");
    }

    /// 025 drivers' battery (2-12-2026): a node moved a range to another of its cores while the
    /// range's leader on another node cut it. Group 0 gave the new range the core the range moved
    /// to, and that core created its replica before the moved range opened there: with nothing
    /// of its own, it waited for a snapshot that never came (applied index 0), and every request
    /// of that node to the new range, and to the ranges later cut from it, went unanswered until
    /// its deadline (the archive job's `NetworkTimeout` every pass, the clients' finds and
    /// counts). The new range waits until the range it was cut from opens on the core.
    #[test]
    fn a_recorded_cut_does_not_wait_for_a_move_group_0_never_recorded() {
        // 026 T192 (go, r2 of lane e026-dz): range 119 asked to move its half to its partition's
        // core, then Group 0 recorded a cut of it, which refuses any move while it is pending. The
        // move asked stayed counted, the cut waited for it, and the writes past the cut waited
        // 30 s for the cut.
        use teseladb_keys::KeyBuilder;
        let edge = KeyBuilder::collection_start(0, 12).as_bytes().to_vec();
        let mut o = One::new();
        let mut pending = desc(1, &[1], &[4]);
        pending.pending_split = Some(edge);
        let splits = BTreeMap::from([(G, GroupId(9))]);
        o.r.set(&Ranges { descs: vec![pending], splits, ..Ranges::default() });
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.r.note_asked_move(G, 2);
        let mut carried = false;
        for _ in 0..100 {
            o.run(20);
            let asked = o.lead();
            let completes = |a: &Group0Command| matches!(a, Group0Command::CompleteSplit { .. });
            if o.host.split_phase(G).is_some() || asked.iter().any(completes) {
                carried = true;
                break;
            }
        }
        assert!(carried, "the recorded cut waited for a move Group 0 refuses while it is pending");
    }

    #[test]
    fn a_range_cut_from_one_that_moves_to_this_core_waits_until_that_one_opens_here() {
        let mut o = One::new();
        let hosting = Hosting::default();
        o.r.set_hosting(hosting.clone());
        // Another core of the node still holds the range that moves here.
        hosting.add(G, 1);
        let born = GroupId(7);
        o.set(vec![desc(1, &[1], &[2]), desc(born.0, &[2], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(!o.r.is_open(G), "the range that moves is not here yet");
        assert!(!o.r.is_open(born), "the new range waits for the range it was cut from");
        assert!(o.core.state_machine(born).is_none(), "no replica of it was created");
        // The range arrives: the other core no longer holds it.
        hosting.remove(G, 1);
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(o.r.is_open(G));
        for _ in 0..200 {
            if o.r.is_open(born) {
                break;
            }
            o.run(1);
            o.r.open(&mut o.core, &mut o.host, &lsm);
        }
        assert!(o.r.is_open(born), "it opens once the range it was cut from is open here");
    }

    /// 026 drivers' battery (csharp, 6-12-2026): on tdb2 core 1 the halves its replicas cut for
    /// core 0 (ranges 267 and 269) were never exported, while core 0 cleared their keys and waited
    /// for them, and the statistics of those ranges timed out for 45 minutes. A range that waits for
    /// the one it was cut from held up every range after it on the core: the pass stopped there.
    /// Only a range cut from the waiting one waits with it.
    #[test]
    fn a_range_that_waits_for_its_parent_holds_up_no_unrelated_range_of_the_core() {
        let mut o = One::new();
        let hosting = Hosting::default();
        o.r.set_hosting(hosting.clone());
        // Another core of the node still holds the range that moves here.
        hosting.add(G, 1);
        let (born, other) = (GroupId(7), GroupId(9));
        o.set(vec![desc(1, &[1], &[2]), desc(born.0, &[2], &[4]), desc(other.0, &[5], &[6])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(!o.r.is_open(born), "the new range waits for the range it was cut from");
        assert!(o.r.is_open(other), "a range cut from neither opens without waiting for them");
    }

    /// 026 drivers' battery (C#, 7-12-2026): eight ranges imported on tdb2's core 1 waited for
    /// core 0 to let them go, and every step of core 1 read each one's local keys and derived
    /// writes again, up to 1.7 s per step. The core's memtables were not flushed (108 frozen),
    /// every read went through more of them, and the node stopped answering. A range imported
    /// here is read once while its old core holds it, and again once that core let it go.
    #[test]
    fn a_range_imported_here_is_not_read_again_while_its_old_core_holds_it() {
        let mut o = One::new();
        let hosting = Hosting::default();
        o.r.set_hosting(hosting.clone());
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(o.r.is_open(G));
        // The range's state says it moved to this core, as the files of an import carry it.
        let relocate = teseladb_range::command::Command::Relocate { core: 0, intent: 1 }.encode();
        let zero = teseladb_hlc::Hlc { physical: 0, logical: 0 };
        let mut moved = false;
        for _ in 0..300 {
            o.run(1);
            let sm = o.core.state_machine(G).and_then(CoreSm::range).expect("open");
            moved = sm.relocated() == Some((0, 1));
            if moved {
                break;
            }
            if o.core.status(G).is_some_and(|s| s.role == Role::Leader) {
                let payload = relocate.clone();
                let _ = o
                    .core
                    .propose_at(G, zero, o.now, |_| Ok::<_, std::convert::Infallible>(payload));
            }
        }
        assert!(moved, "the range applied its `Relocate`");
        // Its group is in this core's log, its replica is not open here, and core 1 holds it.
        o.r.hold(G);
        o.r.release(G);
        hosting.add(G, 1);
        let started = o.r.openings_started;
        for _ in 0..5 {
            o.run(1);
            o.r.open(&mut o.core, &mut o.host, &lsm);
        }
        assert_eq!(o.r.open_told.get(&G), Some(&"imported, waits for the old core"));
        assert_eq!(o.r.openings_started - started, 1, "its state is read once while it waits");
        // Core 1 let it go: the range is read again, from the LSM as it is now.
        hosting.remove(G, 1);
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert_eq!(o.r.openings_started - started, 2, "read again once the old core let it go");
    }

    /// 025 drivers' battery, run `arc2b` (2-12-2026): tdb1 ran range 28 on core 9 while its leader
    /// on tdb3 cut range 34 from it, and the new range moved to core 10 at once (FR-040). The
    /// leader completed the move in Group 0 as soon as it ran on core 10; tdb1's replica of 28 had
    /// not applied the cut yet, so core 9 never opened 34 and core 10 created it with nothing,
    /// waiting for a snapshot (applied index 0): every request of tdb1 to range 34 waited 30 s.
    /// The core of the descriptor does not create such a replica while the range it was cut from
    /// runs on another core of the node, which takes it with the keys its cut writes.
    #[test]
    fn a_range_cut_on_another_core_of_the_node_is_not_created_empty_on_its_descriptors_core() {
        let mut o = One::new();
        o.r = Replicas::new(ME, 1, 4 << 10);
        let hosting = Hosting::default();
        o.r.set_hosting(hosting.clone());
        // Core 0 runs the range the new one was cut from; Group 0 moved the new one to core 1.
        hosting.add(G, 0);
        let born = GroupId(7);
        let mut moved = desc(born.0, &[2], &[4]);
        moved.core = 1;
        o.set(vec![desc(1, &[1], &[2]), moved], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(!o.r.is_open(born), "core 0 may still cut it and take it");
        assert!(o.core.state_machine(born).is_none(), "no empty replica of it was created");
        // Core 0 took it: the hand-over brings it here later.
        hosting.add(born, 0);
        o.now = o.now + PARENT_CORE_WAIT + Nanos::from_secs(1);
        o.lead();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(o.core.state_machine(born).is_none(), "another core holds it");
        // A core whose replica of the parent never cut it (it installed a snapshot past the cut)
        // takes nothing: once the wait is over the replica is created with nothing.
        hosting.remove(born, 0);
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(o.r.is_open(born), "created after {PARENT_CORE_WAIT:?} with nothing of its own");
        let sm = o.core.state_machine(born).and_then(CoreSm::range).expect("created");
        assert!(sm.needs_snapshot(), "it waits for its leader's snapshot");
        // The node holds it without its data: no search index is built over it (026 FR-035).
        assert!(hosting.holds(born, o.r.core()) && !hosting.holds_data(born));
        o.r.note_data(&o.core);
        assert!(!hosting.holds_data(born), "still waiting");
    }

    /// The other half of the case above: the core whose replica of the parent applies the cut
    /// takes the new range, though Group 0 already gave it another core, and opens it with the
    /// keys the cut wrote; once it applies its `Relocate` it stops and is handed over, since no
    /// move of it is in progress any more.
    #[test]
    fn the_core_that_cut_a_range_takes_it_when_no_core_of_the_node_holds_it() {
        let mut o = One::new();
        let hosting = Hosting::default();
        o.r.set_hosting(hosting.clone());
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(20);
        let mut pending = desc(1, &[1], &[4]);
        pending.pending_split = Some(vec![2]);
        o.set(vec![pending], &[(1, 7)]);
        let mut cut = false;
        for _ in 0..50 {
            cut = o.lead().iter().any(|c| matches!(c, Group0Command::CompleteSplit { .. }));
            if cut {
                break;
            }
            o.run(20);
        }
        assert!(cut, "the cut is applied");
        // Group 0 completed the split and the move of the new range to core 1 of every node.
        let mut parent = desc(1, &[1], &[2]);
        parent.generation = 2;
        let born = GroupId(7);
        let mut moved = desc(born.0, &[2], &[4]);
        moved.core = 1;
        o.set(vec![parent, moved], &[]);
        for _ in 0..200 {
            if o.r.is_open(born) {
                break;
            }
            o.run(1);
            o.r.open(&mut o.core, &mut o.host, &lsm);
        }
        assert!(o.r.is_open(born), "the core that cut it takes it");
        assert!(hosting.holds(born, 0), "and tells the other cores");
        let sm = o.core.state_machine(born).and_then(CoreSm::range).expect("opened");
        assert!(sm.from_split(), "with the keys the cut wrote");
        assert!(!sm.needs_snapshot());
        assert!(hosting.holds_data(born), "its data is here (026 FR-035)");
        // The `Relocate` of the move Group 0 completed: it stops here, to be handed over.
        let relocate = teseladb_range::command::Command::Relocate { core: 1, intent: 1 }.encode();
        let zero = teseladb_hlc::Hlc { physical: 0, logical: 0 };
        let mut halted = false;
        for _ in 0..300 {
            o.run(1);
            let leads = o.core.status(born).is_some_and(|s| s.role == Role::Leader);
            if leads {
                let payload = relocate.clone();
                let _ = o
                    .core
                    .propose_at(born, zero, o.now, |_| Ok::<_, std::convert::Infallible>(payload));
            }
            halted =
                o.core.state_machine(born).and_then(CoreSm::range).is_some_and(RangeSm::halted);
            if halted {
                break;
            }
        }
        assert!(halted, "it does not go on applying for a move that is over");
    }

    /// 026 drivers' battery (rust, r2, tdb3, 7-12-2026): range 163 was born on core 0 for core 1
    /// (007 FR-040), its files handed over, and the leader on another node completed the move in
    /// Group 0 before core 1 of this node had ingested them. Core 0 then no longer counted it as
    /// born for core 1, found its cut's keys in its LSM with no core of the node holding it, took
    /// it and opened it; core 1 imported it at once, and core 0 handed its copy over a second
    /// time to a core that already had the range. A range born here for another core stays that
    /// core's while its hand-over is on its way, whatever Group 0 says of the move.
    #[test]
    fn a_range_born_here_for_another_core_is_not_taken_back_once_its_move_ends_in_group_0() {
        let mut o = One::new();
        let hosting = Hosting::default();
        o.r.set_hosting(hosting.clone());
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(20);
        let mut pending = desc(1, &[1], &[4]);
        pending.pending_split = Some(vec![2]);
        o.set(vec![pending], &[(1, 7)]);
        let mut cut = false;
        for _ in 0..50 {
            cut = o.lead().iter().any(|c| matches!(c, Group0Command::CompleteSplit { .. }));
            if cut {
                break;
            }
            o.run(20);
        }
        assert!(cut, "the cut is applied");
        // Group 0 has the split and the move of its new half to core 1.
        let born = GroupId(7);
        let mut parent = desc(1, &[1], &[2]);
        parent.generation = 2;
        let relocations = BTreeMap::from([(born, (1, 1))]);
        let descs = vec![parent.clone(), desc(born.0, &[2], &[4])];
        o.r.set(&Ranges { descs, relocations, ..Ranges::default() });
        o.r.open(&mut o.core, &mut o.host, &lsm);
        let away = o.r.take_born_away();
        assert_eq!(away.iter().map(|(g, t, _)| (*g, *t)).collect::<Vec<_>>(), vec![(born, 1)]);
        // The move ends in Group 0 before core 1 of this node ingested the files.
        let mut moved = desc(born.0, &[2], &[4]);
        moved.core = 1;
        o.set(vec![parent, moved], &[]);
        for _ in 0..5 {
            o.run(10);
            o.lead();
            o.r.open(&mut o.core, &mut o.host, &lsm);
        }
        assert!(!hosting.holds(born, 0), "core 0 does not take back what it handed to core 1");
        assert!(!o.r.is_open(born));
        // Core 1 imported it: it is core 1's, and core 0 still takes nothing.
        hosting.add(born, 1);
        o.run(10);
        o.lead();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert!(!hosting.holds(born, 0) && !o.r.is_open(born));
    }

    /// 026 lane e026-jk: every `TAKE_EVERY` (100 ms) the core opened in full, local keys and
    /// derived writes, each range of another core that starts where one of its own ends, to learn
    /// whether its own cut wrote it. Once the range of this core applied its end, no later cut of
    /// it writes that range: the answer is read once, and again only if the descriptor changes.
    #[test]
    fn a_range_another_core_holds_is_read_once_to_tell_it_was_not_cut_here() {
        let mut o = One::new();
        let hosting = Hosting::default();
        o.r.set_hosting(hosting.clone());
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(20);
        let mut pending = desc(1, &[1], &[4]);
        pending.pending_split = Some(vec![2]);
        o.set(vec![pending], &[(1, 7)]);
        let mut cut = false;
        for _ in 0..50 {
            cut = o.lead().iter().any(|c| matches!(c, Group0Command::CompleteSplit { .. }));
            if cut {
                break;
            }
            o.run(20);
        }
        assert!(cut, "the cut is applied");
        let sm = o.core.state_machine(G).and_then(CoreSm::range).expect("open");
        assert!(sm.end_applied(), "the range of this core applied its end");
        // Group 0 gives core 1 a range that starts where this core's ends, which no cut of this
        // core wrote, and no core of the node holds yet.
        let mut parent = desc(1, &[1], &[2]);
        parent.generation = 2;
        let mut other = desc(9, &[2], &[4]);
        other.core = 1;
        o.set(vec![parent, other], &[]);
        let reads = o.r.cut_reads.get();
        for _ in 0..20 {
            o.run(10);
            o.lead();
            o.r.open(&mut o.core, &mut o.host, &lsm);
        }
        assert!(!hosting.holds(GroupId(9), 0), "this core did not cut it and does not take it");
        assert_eq!(o.r.cut_reads.get() - reads, 1, "its local keys are read once");
        // Group 0 changes its descriptor: it is read again.
        let mut parent = desc(1, &[1], &[2]);
        parent.generation = 2;
        let mut other = desc(9, &[2], &[4]);
        other.core = 1;
        other.generation = 2;
        o.set(vec![parent, other], &[]);
        o.run(10);
        o.lead();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        assert_eq!(o.r.cut_reads.get() - reads, 2, "read again once its descriptor changed");
    }

    /// A version of `key` with `size` bytes of value.
    struct PutBytes(Vec<u8>, usize);

    impl teseladb_range::host::Mutation for PutBytes {
        fn eval(
            &self,
            _: &[Option<(u8, &[u8])>],
            _: teseladb_hlc::Hlc,
        ) -> Result<teseladb_range::mutate::Outcome, teseladb_range::host::MutationError> {
            let put = teseladb_range::command::Put {
                key: self.0.clone(),
                value_type: 3,
                value: vec![9; self.1],
            };
            Ok(teseladb_range::mutate::Outcome {
                puts: vec![put],
                deletes: Vec::new(),
                change: Vec::new(),
                result: Vec::new(),
            })
        }
    }

    #[test]
    fn a_range_whose_live_bytes_reach_the_split_size_asks_to_split_below_the_disk_size() {
        use teseladb_range::ack::{W, WriteConcern};
        use teseladb_range::host::WriteReq;
        let mut o = One::new();
        o.set(vec![desc(1, &[1], &[4])], &[]);
        let lsm = o.lsm.clone();
        o.r.open(&mut o.core, &mut o.host, &lsm);
        o.run(30);
        // The log is compacted first (the snapshot waits for a flush).
        for _ in 0..50 {
            assert!(o.lead().is_empty());
            if o.core.store().group(G).is_some_and(|l| l.snapshot_index > 0) {
                break;
            }
            o.lsm.borrow_mut().flush();
            o.run(20);
        }
        // 6 KiB of live versions against a split size of 4 KiB: far below 32 KiB on disk.
        for i in 0..12u8 {
            let key = vec![2, i];
            let wc = WriteConcern { w: W::Nodes(1), j: false };
            let m = Box::new(PutBytes(key.clone(), 500));
            let w = WriteReq { g: G, keys: vec![key], m, dedup: None, wc };
            let now = o.now;
            o.host.mutate(&mut o.core, w, now, now.0 / 1_000_000);
            o.run(5);
        }
        let sm = o.core.state_machine(G).and_then(CoreSm::range).unwrap();
        assert!(sm.live_bytes() >= 4 << 10, "{}", sm.live_bytes());
        assert!(o.lsm.borrow().interval_size(&[1], &[4]).bytes < 32 << 10);
        let mut asked = Vec::new();
        for _ in 0..300 {
            asked = o.lead();
            if !asked.is_empty() {
                break;
            }
            o.run(20);
        }
        let [Group0Command::SplitRange { group: G, at }] = asked.as_slice() else {
            panic!("{asked:?}")
        };
        // H-054: the new half moves to the least loaded core too, so that ranges split by size
        // do not keep all their load on the core of their parent.
        let at = at.clone();
        o.r.set_cores(3);
        o.set(vec![desc(1, &[1], &at), desc(2, &at, &[4])], &[]);
        let asked = o.lead();
        assert!(
            asked.contains(&Group0Command::RelocateRange { group: GroupId(2), core: 1 }),
            "{asked:?}"
        );
    }

    #[test]
    fn a_collection_s_chunk_size_is_where_its_ranges_split() {
        // 018 FR-004: `configureCollectionBalancing`'s `chunkSize`, else `config.settings`'
        // `chunksize`, else the node's split size.
        use teseladb_keys::KeyBuilder;
        use teseladb_meta::catalog::{CatalogCommand, Namespace};
        let mut sm = Group0Sm::default();
        let first_node = teseladb_meta::command::NodeAddrs {
            name: b"n1".to_vec(),
            peer_addr: b"n1:7421".to_vec(),
            http_addr: b"n1:8080".to_vec(),
            native_addr: b"n1:27017".to_vec(),
            cores: 1,
        };
        let boot =
            Group0Command::Bootstrap { cluster_id: [9; 16], first_node, cert_fingerprint: [1; 32] };
        sm.apply_command(1, &boot);
        let ns = Namespace { db: "z".into(), coll: "t".into() };
        let options = teseladb_bson::Document::new().with(
            "$shardKey",
            teseladb_bson::Document::new()
                .with("key", teseladb_bson::Document::new().with("a", 1))
                .with(
                    "balancing",
                    teseladb_bson::Document::new().with("maxChunkSizeBytes", 2i64 << 20),
                ),
        );
        let create = CatalogCommand::Create {
            ns,
            uuid: [1; 16],
            options: options.to_bytes().unwrap(),
            if_absent: false,
        };
        sm.apply_command(2, &Group0Command::Catalog(create));
        let r = Ranges::of(&sm);
        let id = sm.catalog.collections.values().next().map(|c| (c.tenant, c.id)).unwrap();
        assert_eq!(r.chunk_bytes, BTreeMap::from([(id, 2 << 20)]));
        assert_eq!(r.chunk_size, None);
        let chunks = (r.chunk_bytes.clone(), Some(8 << 20));
        let inside = KeyBuilder::collection_start(id.0, id.1).as_bytes().to_vec();
        let other = KeyBuilder::collection_start(id.0, id.1 + 1).as_bytes().to_vec();
        assert_eq!(split_size(&inside, &chunks, 64), 2 << 20);
        assert_eq!(split_size(&other, &chunks, 64), 8 << 20);
        assert_eq!(split_size(&[1], &chunks, 64), 8 << 20);
        assert_eq!(split_size(&other, &(BTreeMap::new(), None), 64), 64);
        let mut replicas = Replicas::new(ME, 0, 64);
        let bytes = r.chunk_bytes.clone();
        replicas.set(&Ranges { chunk_size: Some(1), ..r });
        assert_eq!(replicas.chunks, (bytes, Some(1)));
    }

    #[test]
    fn the_cluster_parameters_of_007_reach_the_ranges() {
        let mut sm = Group0Sm::default();
        assert_eq!((Ranges::of(&sm).history_ms, Ranges::of(&sm).load_split_ops), (None, None));
        let mut key = crate::backend::PARAMETER_PREFIX.to_vec();
        key.extend_from_slice(parameters::HISTORY_RETENTION.as_bytes());
        let v = teseladb_bson::Document::new().with("seconds", 60i64);
        sm.settings.insert(key, v.to_bytes().unwrap());
        let mut key = crate::backend::PARAMETER_PREFIX.to_vec();
        key.extend_from_slice(parameters::LOAD_SPLIT_OPS.as_bytes());
        let v = teseladb_bson::Document::new().with("opsPerSecond", 9i64);
        sm.settings.insert(key, v.to_bytes().unwrap());
        let r = Ranges::of(&sm);
        assert_eq!((r.history_ms, r.load_split_ops), (Some(60_000), Some(9)));
    }
}
