//! A statement whose tables are spread over ranges on several cores and nodes (025 FR-039, FR-044, FR-046): the
//! coordinator's half (`lanes/B4`'s `Runner::ranges` and `Runner::run_plan` seam).
//!
//! [`placement`] reads, in the command's backend, where each table of the statement is: the ranges of its documents
//! (each partition of a collection spread over cores, cut by the ranges of the routing table) with the node that
//! leads each. [`run`] makes the plan's operators at the coordinator, except each scan of a table with ranges, which
//! becomes the receiver of an exchange that gathers the leaf fragments of its ranges: each fragment reads its range on
//! its node and core at the statement's mark, applies the scan's filter there when a fragment can carry it (the plan
//! applies it again), and sends the columns the plan reads. The fragments' attempts are followed by
//! [`Coordination`]; the operators are driven here, in the statement's engine thread, which parks on the statement's
//! inbox while every receiver waits for rows. A keyed stage over such leaves (the final half of an aggregation with
//! groups, a hash join: `teseladb_sqlexec::keyed`) runs spread over the cores of the ranges it reads, each partition
//! opened on its node with its own `SqlFragment` frame (`crate::sql_stage`), and the coordinator gathers what the
//! partitions give (T225).
//!
//! `EXPLAIN` shows the stages this cut opens ([`stages`], the same walk with nothing opened), and `EXPLAIN ANALYZE`
//! runs the statement as it runs ([`run_counted`]): the coordinator counts its own operators, and each fragment and
//! partition counts its operators where it runs and tells them in its `SqlEnd`, which [`counters_of`] maps back to
//! their stage (FR-039).

mod held;
mod hub;
mod opening;
mod placement;
mod run;
mod spread;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use teseladb_io::engine::wait;
use teseladb_io::peer::{SqlBatchBody, SqlDestination, SqlEndReason, SqlFragment, SqlFrame};
use teseladb_keys::Hlc;
use teseladb_meta::catalog::Namespace;
use teseladb_raftlog::Disk;
use teseladb_range::read::ReadConcern;
use teseladb_router::read_pref::{Coordinator, ReadPreference};
use teseladb_router::table::RouteEntry;
use teseladb_sql::catalog::TableName;
use teseladb_sql::explain::AnalyzeCounters;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::counters::RemoteCounters;
use teseladb_sqlexec::driver::{Advance, Node, PlanStats, Stepper};
use teseladb_sqlexec::exchange::{CreditFrame, ExchangeReceiver};
use teseladb_sqlexec::fragment::{FragmentSpec, StatementSpec};
use teseladb_sqlexec::fragment_plan::scan_fragment;
use teseladb_sqlexec::join::{BoundsSink, BuildSide, KeyBounds, drops_unmatched_probe_rows};
use teseladb_sqlexec::keyed::{KeyedCut, KeyedInput, StageOp, resolve_stage_local};
use teseladb_sqlexec::leaf::{
    LeafCut, LeafFactory, instantiate_spread, instantiate_spread_counted, scan_operators,
};
use teseladb_sqlexec::operator::{Batch, Inputs, IoRequest, Operator, StatementEnv, Step};
use teseladb_sqlexec::physical_planner::{OperatorSpec, PhysicalPlan, ScanFactory, ScanSpec};
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::spread_stages::{
    LeafStage, SpreadStages, StageFeed, leaf_exchange, stage_exchange,
};
use teseladb_sqlexec::stage::{RangeInfo, StageId, StagedPlan};
use teseladb_sqlplan::common::{Result, SqlError, TableReference};
use teseladb_types::{Bytes, GroupId, NodeId};
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::sql::{SqlJob, TableData};
use teseladb_wire::error::CommandError;

use crate::backend::ServerBackend;
use crate::routes::{NodeTags, SharedRoutes};
use crate::spill::{ShardSpillDisk, SpillDisk, TempStore};
use crate::sql::driver::{Control, StepOptions};
use crate::sql::peers::Watch;
use crate::sql::spill::{self as sql_spill, SqlSpill};
use crate::sql::{mark, metrics, replica};
use crate::sql_exchange::{self, Endpoint, Inbox, batch_from_wire, credit_to_wire};
use crate::sql_filters::DynamicFilter;
use crate::sql_fragments::{Coordination, Verdict};

use hub::{ends_by_first_opening, moved_partitions, replaced_fragments, retryable};
#[cfg(test)]
use placement::counts_rows;
pub use placement::placement;
use placement::{leaf_stage, node_u32};
#[cfg(test)]
use run::deadline_ms;
pub use run::{counters_of, open, run, run_counted, stages};
use spread::this_core;

/// How long the coordinator parks at most while its receivers wait: it looks at the statement's kill and deadline
/// again after it.
const WAIT: Duration = Duration::from_millis(100);

/// A range of a table: its number, the node that leads it and its keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangePlace {
    /// The range's group.
    pub id: u64,
    /// The node that leads it, as the routing table knows it.
    pub node: NodeId,
    /// The core that holds it on every replica.
    pub core: u16,
    /// The first key of the table in it.
    pub start: Vec<u8>,
    /// The key after the table's last in it.
    pub end: Vec<u8>,
    /// The live documents of the table in it, from the counts its leader keeps (007 FR-039); 0 when unknown.
    pub rows: u64,
}

/// A table of a statement and where it is.
#[derive(Debug, Clone)]
struct TablePlace {
    collection: String,
    schema_version: i64,
    ranges: Vec<RangePlace>,
    /// Whether its fragments that only count their rows may answer from the counts of their ranges
    /// ([`statistics_allowed`]).
    statistics: bool,
    /// Whether its collection released windows to the cold tier: its fragments read the files the statement's mark
    /// takes beside their ranges (`FragmentSpec::archive`, 025 FR-064).
    archive: bool,
    /// Whether those fragments that only count their rows, or only take `min` and `max`, may answer the row groups of
    /// the files they take whole from their statistics (025 T240): [`statistics_allowed`], with the collection's
    /// counts aside (the files, not the counts, give the released rows).
    archive_statistics: bool,
}

/// Whether the fragments of a statement over a table may answer a count from the counts of their ranges at the
/// statement's mark (025, `teseladb_sqlexec::statistics`), where each range can give it exactly: the statement reads
/// the leaders under `local` or `majority` at a mark the node took, not one its client gave (a client's mark may be
/// above a commit whose intents are not resolved yet, which the counts leave out and a scan sees), and the counts of
/// the table stand for its documents ([`ServerBackend::counts_stand_for_documents`]), as for `count` without a
/// filter (007 FR-039).
fn statistics_allowed(
    (client_mark, concern, replica): (bool, ReadConcern, Option<bool>),
    counts_stand: impl FnOnce() -> bool,
) -> bool {
    !client_mark
        && replica.is_none()
        && matches!(concern, ReadConcern::Local | ReadConcern::Majority)
        && counts_stand()
}

/// Where the tables of a statement are, who runs it and at which mark its fragments read.
#[derive(Debug, Clone, Default)]
pub struct Placement {
    me: NodeId,
    tables: BTreeMap<TableName, TablePlace>,
    database: String,
    user: Option<(String, String)>,
    mark: Hlc,
    /// With a read preference that reads replicas (T074b): its fragments run on the replicas it picked and read them
    /// at the mark, and whether a range's leader may serve it when the replica cannot.
    replica: Option<bool>,
    /// The node's routing table, where a fragment whose node was lost or whose range's leader moved finds the node
    /// that runs its next attempt.
    routes: SharedRoutes,
    /// With a read preference that reads replicas: the preference and the nodes' tags, which place a fragment's next
    /// attempt on another replica (T074b, FR-055).
    prefer: Option<(ReadPreference, Arc<NodeTags>)>,
    /// Whether every node of the cluster reads chained keyed stages (025 FR-043, protocol 9): only then the cut
    /// opens stages fed by stages.
    stage_chains: bool,
    /// Of a statement that reads the learners of non-voting nodes (025 FR-081): what places a leaf fragment whose
    /// learner's node was lost on another learner of its tags (FR-055).
    learners: Option<LearnerReads>,
    /// The ranges whose route had no leader hint and whose leader this node found it is when it placed their leaves
    /// on replicas (`replica::with_local_leader`): a retry of their leaves knows it too and never lands on this
    /// leader under `secondary` (FR-081).
    led_here: Arc<BTreeSet<GroupId>>,
}

/// What a statement that reads the learners of non-voting nodes (025 FR-081) asked, kept to place a leaf fragment
/// whose learner's node was lost during it on another learner (FR-055), as its placement chose the first.
#[derive(Debug, Clone)]
struct LearnerReads {
    pref: Option<ReadPreference>,
    non_voting: Arc<Vec<NodeId>>,
    tags: Arc<NodeTags>,
}

/// What the coordinator of a statement keeps of its fragments.
struct Hub {
    me: NodeId,
    statement: u128,
    inbox: Inbox,
    coordination: Coordination,
    receivers: BTreeMap<u32, ExchangeReceiver>,
    /// The node of each fragment's attempt, to send its credit to.
    senders: BTreeMap<u32, NodeId>,
    /// The next exchange of the statement.
    next_exchange: u32,
    /// The exchanges that feed keyed stages, with their partitions: a new attempt of one of their fragments gets the
    /// whole credit of each partition from here.
    keyed: BTreeMap<u32, u32>,
    /// The number of the next fragment or partition of the statement.
    next_fragment: u32,
    /// What opens the statement's fragments and partitions, kept to open a keyed cut again.
    opener: Option<Rc<Opener>>,
    /// The keyed cuts it opened, each gathered through one exchange (FR-055: opened again on the partitions left when
    /// a node that runs some of their partitions falls before any of their rows reached the coordinator).
    trees: Vec<StageTree>,
    /// The bytes of credit each sender starts with.
    credit: u32,
    failed: Option<SqlError>,
    starved: bool,
    /// The nodes it sent fragments to, as this node saw them then: a loss of the link to one since runs its fragments
    /// again elsewhere (025 FR-055).
    peers: Watch,
    /// The nodes lost while the statement ran: no attempt goes there again.
    lost: BTreeSet<NodeId>,
    /// The routing table, where a fragment's next attempt finds the node that leads its range.
    routes: SharedRoutes,
    /// The first key of each leaf fragment's range, to look its leader up.
    starts: BTreeMap<u32, Vec<u8>>,
    /// With a read preference that reads replicas: the preference and the nodes' tags.
    prefer: Option<(ReadPreference, Arc<NodeTags>)>,
    /// Of a statement that reads the learners of non-voting nodes: what places a leaf whose learner was lost on
    /// another learner (025 FR-055, FR-081).
    learners: Option<LearnerReads>,
    /// The ranges without a leader hint this node leads, as its placement found ([`Placement`]'s).
    led_here: Arc<BTreeSet<GroupId>>,
    /// The fragments and partitions that ended well, with the counters their `SqlEnd` carried: `None` from a node
    /// that sends none (FR-039).
    ends: BTreeMap<u32, Option<RemoteCounters>>,
    /// Each fragment or partition of a keyed cut opened again, with the one of the cut's first opening it stands for
    /// (`EXPLAIN ANALYZE`, [`ends_by_first_opening`]).
    aliases: BTreeMap<u32, u32>,
    /// The dynamic filters sent to each leaf fragment, by its number, column and bytes: a later attempt of the
    /// fragment gets them again when it opens (025 FR-052).
    filters: BTreeMap<u32, Vec<(String, Bytes)>>,
    /// The hash joins of keyed stages whose partitions send the bounds of their parts of the build side.
    keyed_bounds: Vec<KeyedBounds>,
    /// The credit held back from the fragments of a join's probe side until the join's bounds went to them, with the
    /// node and frame of each grant owed meanwhile (025 FR-052).
    held: held::HeldCredits<(NodeId, SqlFrame)>,
}

/// A hash join of a keyed stage whose unmatched probe rows may be dropped: the coordinator joins the bounds each of
/// its partitions sends of its part of the build side and, once every partition sent them for a column, sends the
/// filter to the fragments of the probe side (025 FR-052).
#[derive(Debug)]
struct KeyedBounds {
    /// The fragment numbers of its partitions.
    partitions: BTreeSet<u32>,
    /// The fragment numbers of the leaf that reads its probe side.
    probe: std::ops::Range<u32>,
    /// By column of the probe side: the partitions that sent their bounds and the union of those bounds.
    heard: BTreeMap<String, (BTreeSet<u32>, DynamicFilter)>,
}

/// What places the next attempt of a fragment: the parts of the coordinator it reads.
struct Retry<'a> {
    me: NodeId,
    routes: &'a SharedRoutes,
    starts: &'a BTreeMap<u32, Vec<u8>>,
    gone: &'a BTreeSet<NodeId>,
    /// The node of each fragment's current attempt, the one that failed or was lost.
    senders: &'a BTreeMap<u32, NodeId>,
    prefer: Option<&'a (ReadPreference, Arc<NodeTags>)>,
    /// Of a statement that reads learners (025 FR-081).
    learners: Option<&'a LearnerReads>,
    /// The ranges without a leader hint this node leads.
    led_here: &'a BTreeSet<GroupId>,
}

/// What opens the fragments and partitions of a statement: its spread while the coordinator builds the plan, then its
/// hub, which opens a keyed cut again (FR-055).
#[derive(Debug)]
struct Opener {
    placement: Placement,
    statement: StatementSpec,
    /// `sqlBatchRows` as the client set it, which every leaf fragment carries (FR-029).
    client_batch_rows: Option<u32>,
    deadline_ms: u64,
    credit: u64,
}

/// A keyed cut the coordinator opened and gathers through one exchange.
#[derive(Debug)]
struct StageTree {
    /// The cut as the planner cut it.
    cut: KeyedCut,
    /// The partitions it runs on now.
    partitions: Vec<(u32, u32)>,
    /// The exchange the coordinator gathers it through now.
    out: u32,
    /// How many times it was opened.
    openings: u8,
    /// Whether the coordinator took a batch of it: what took it cannot take it again, so it is not opened again.
    delivered: bool,
    /// The fragments of its leaves and its partitions, of its current opening.
    members: BTreeSet<u32>,
    /// The fragments and partitions of its first opening, in the order they were opened: those `EXPLAIN ANALYZE`
    /// recorded under its stages.
    first: Vec<u32>,
    /// The fragment numbers of the leaf of each input of its last stage, of its current opening: where a top-k over
    /// it sends its threshold (025 FR-052), looked up each time it sends, so a cut opened again gets it too.
    inputs: Vec<std::ops::Range<u32>>,
}

/// What an opening of a keyed cut opened.
#[derive(Debug, Default)]
struct Opened {
    /// The fragments of its leaves and its partitions.
    members: BTreeSet<u32>,
    /// The fragment numbers of the leaf of each input of its last stage (empty for an input another stage feeds),
    /// which a top-k over it sends its threshold to (025 FR-052).
    inputs: Vec<std::ops::Range<u32>>,
    /// The same, in the order they were opened: an opening of the same cut again opens as many in the same order, so
    /// the n-th of the one stands for the n-th of the other.
    order: Vec<u32>,
}

/// The keyed cuts the coordinators of this node opened again after a node fell.
static CUTS_REOPENED: AtomicU64 = AtomicU64::new(0);

/// The keyed cuts the statements this node coordinated opened again on the partitions left, after a node that ran
/// some of their partitions fell before any of their rows reached the coordinator (FR-055).
pub fn keyed_cuts_reopened() -> u64 {
    CUTS_REOPENED.load(Ordering::Relaxed)
}

/// The rows the coordinators of this node took from their fragments since it started.
static ROWS_GATHERED: AtomicU64 = AtomicU64::new(0);

/// The rows the statements this node coordinated took from their fragments since it started: what crossed their
/// exchanges into the coordinator.
pub fn rows_gathered() -> u64 {
    ROWS_GATHERED.load(Ordering::Relaxed)
}

/// The receiver of the exchange that gathers the fragments of one leaf.
struct Gathered {
    hub: Rc<RefCell<Hub>>,
    exchange: u32,
    schema: teseladb_columns::datatypes::SchemaRef,
    /// The keyed cut it gathers, by its place among the hub's: its exchange is the cut's current one.
    tree: Option<usize>,
}

/// The scans of a spread statement: a table with ranges is read by its fragments, any other by `local`.
struct Spread<'a> {
    local: &'a mut dyn ScanFactory,
    placement: &'a Placement,
    hub: Rc<RefCell<Hub>>,
    /// What opens its fragments and partitions; the hub keeps it too.
    opener: Rc<Opener>,
    batch_rows: u32,
    /// With `Some`, the leaves and keyed stages it opens are recorded, for `EXPLAIN ANALYZE` (FR-039).
    stages: Option<SpreadStages>,
    /// The fragment numbers of the leaf it gathered last, which a hash join over it sends its dynamic filters to.
    last_leaves: Option<std::ops::Range<u32>>,
    /// The keyed cut it opened last, by its place among the hub's: a top-k over it sends its threshold to the leaf
    /// fragments of its last stage's inputs, as they are when it sends (025 FR-052).
    last_tree: Option<usize>,
}

/// The dynamic filters the coordinators of this node sent to leaf fragments since it started, one per fragment.
static FILTERS_SENT: AtomicU64 = AtomicU64::new(0);

/// The dynamic filters (the bounds of a hash join's build side) the statements this node coordinated sent to the
/// leaf fragments of their probe sides, one per fragment (025 FR-052).
pub fn filters_sent() -> u64 {
    FILTERS_SENT.load(Ordering::Relaxed)
}

/// The keyed stages the coordinators of this node spread since it started.
static KEYED_STAGES: AtomicU64 = AtomicU64::new(0);

/// The keyed stages (final aggregations, hash joins) the statements this node coordinated ran on the cores and nodes
/// of their ranges instead of at the coordinator.
pub fn keyed_stages() -> u64 {
    KEYED_STAGES.load(Ordering::Relaxed)
}

/// How long a counted run waits at most, after its last row, for the `SqlEnd` of its fragments and partitions with
/// their counters: they send it right after their last batch.
const ENDS_WAIT: Duration = Duration::from_secs(2);

/// What a counted run keeps to map what its stages did back to them.
struct Counting {
    /// What each operator of the coordinator did.
    stats: Rc<PlanStats>,
    /// The leaves and keyed stages it opened, with the numbers of their fragments.
    stages: SpreadStages,
}

/// The leaves of a plan as [`Spread`] would open them, recorded instead: each opens nothing and gives no rows.
struct Planned<'a> {
    placement: &'a Placement,
    batch_rows: u32,
    stages: SpreadStages,
    next_fragment: u32,
    next_exchange: u32,
}

/// A plan spread over ranges, running at its coordinator: its operators, the exchanges that gather its fragments and
/// the statement's spill store, driven a batch at a time in the statement's engine thread. A cursor keeps it between
/// two of its asks (FR-025, FR-038): the fragments wait meanwhile for the credit its receivers give as they read.
/// Dropped before its end, it ends its fragments as cancelled and removes its spill files.
pub struct SpreadRun {
    root: Node,
    env: Rc<StatementEnv>,
    hub: Rc<RefCell<Hub>>,
    statement: u128,
    stepper: Stepper,
    spill: SqlSpill,
    disk: Option<Box<dyn Disk>>,
    ended: bool,
    /// With `Some`, it counts what its operators do ([`run_counted`]).
    counting: Option<Counting>,
}

/// How a spread plan is opened ([`open_in`]).
struct Opening<'a> {
    /// The statement's kill and deadline.
    control: &'a Control,
    /// The node's temporary store; `None`, its operators spill to memory.
    temp: Option<Arc<TempStore>>,
    /// Where its tables are.
    placement: &'a Placement,
    /// The statement's seed and the bytes of credit of its exchanges.
    sizes: (u64, u64),
    /// Whether it is an `EXPLAIN ANALYZE` ([`run_counted`]): the coordinator counts its operators and its fragments and
    /// partitions are told to count theirs.
    counted: bool,
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_cut_opened_again_moves_the_partitions_of_the_nodes_lost_to_those_left_in_turn() {
        let partitions = [(1, 0), (2, 0), (2, 1), (3, 0), (3, 1)];
        let lost = BTreeSet::from([NodeId(3)]);
        assert_eq!(
            moved_partitions(&partitions, &lost),
            Some(vec![(1, 0), (2, 0), (2, 1), (1, 0), (2, 0)]),
            "as many partitions, none on node 3"
        );
        assert_eq!(moved_partitions(&partitions, &BTreeSet::new()), Some(partitions.to_vec()));
        let all = BTreeSet::from([NodeId(1), NodeId(2), NodeId(3)]);
        assert_eq!(moved_partitions(&partitions, &all), None, "no partition is left");
    }

    #[test]
    fn explain_analyze_counts_a_reopened_cut_under_the_fragments_of_its_first_opening() {
        // Fragments 3 and 4 were a cut's first opening, which `EXPLAIN ANALYZE` recorded; 9 and 10 the opening that
        // finished. Fragment 1, of a leaf outside the cut, keeps its number.
        let counted = |rows: u64| {
            let mut counters = RemoteCounters::default();
            counters.held(rows);
            Some(counters)
        };
        let ends = BTreeMap::from([(1, counted(1)), (9, counted(9)), (10, None)]);
        let aliases = BTreeMap::from([(9, 3), (10, 4)]);
        let by_first = ends_by_first_opening(&ends, &aliases);
        assert_eq!(by_first, BTreeMap::from([(1, counted(1)), (3, counted(9)), (4, None)]));
    }

    #[test]
    fn the_leaves_of_a_cut_opened_again_replace_those_of_the_same_input_and_range_in_order() {
        // Input 0 a leaf of three ranges, input 1 fed by another stage (no leaf), input 2 a leaf of two ranges.
        let old = [10..13, 0..0, 20..22];
        let new = [40..43, 0..0, 50..52];
        assert_eq!(
            replaced_fragments(&old, &new),
            vec![(10, 40), (11, 41), (12, 42), (20, 50), (21, 51)],
            "fragment k of each input by fragment k of the same input"
        );
        assert!(replaced_fragments(&old, &[]).is_empty(), "nothing opened again");
    }

    #[test]
    fn only_a_statement_over_several_tables_asks_its_ranges_for_their_rows() {
        assert!(!counts_rows(0));
        assert!(!counts_rows(1));
        assert!(counts_rows(2));
    }

    #[test]
    fn a_count_answers_from_the_counts_of_the_ranges_only_at_a_mark_the_node_took_on_the_leaders() {
        let stand = || true;
        assert!(statistics_allowed((false, ReadConcern::Local, None), stand));
        assert!(statistics_allowed((false, ReadConcern::Majority, None), stand));
        // The client's mark (`afterClusterTime`, `atClusterTime`, `snapshot`) may be above a commit whose intents
        // are not resolved: the fragments read.
        assert!(!statistics_allowed((true, ReadConcern::Local, None), stand));
        assert!(!statistics_allowed((false, ReadConcern::Linearizable, None), stand));
        assert!(!statistics_allowed((false, ReadConcern::Available, None), stand));
        assert!(!statistics_allowed((false, ReadConcern::Local, Some(true)), stand));
        // A released window or a transaction of this node not resolved yet.
        assert!(!statistics_allowed((false, ReadConcern::Local, None), || false));
    }

    #[test]
    fn the_planner_reads_the_rows_a_range_counted() {
        let place = Placement {
            database: "db".into(),
            tables: BTreeMap::from([(
                TableName::resolve(&["t"], "db").expect("a name"),
                TablePlace {
                    collection: "db.t".into(),
                    schema_version: 0,
                    ranges: vec![RangePlace {
                        id: 7,
                        node: NodeId(2),
                        core: 0,
                        start: Vec::new(),
                        end: Vec::new(),
                        rows: 1_234,
                    }],
                    statistics: false,
                    archive: false,
                    archive_statistics: false,
                },
            )]),
            ..Placement::default()
        };
        let ranges = place.ranges(&TableReference::bare("t"));
        assert_eq!(ranges, vec![RangeInfo { id: 7, node: 2, rows: 1_234 }]);
    }

    fn range(id: u64, node: u64, core: u16, start: &[u8]) -> RangePlace {
        RangePlace { id, node: NodeId(node), core, start: start.to_vec(), end: Vec::new(), rows: 0 }
    }

    fn table(collection: &str, ranges: Vec<RangePlace>, archive: bool) -> TablePlace {
        TablePlace {
            collection: collection.into(),
            schema_version: 3,
            ranges,
            statistics: true,
            archive,
            archive_statistics: false,
        }
    }

    fn placement_of(tables: Vec<(&str, TablePlace)>) -> Placement {
        Placement {
            database: "db".into(),
            tables: tables
                .into_iter()
                .map(|(name, place)| (TableName::resolve(&[name], "db").expect("a name"), place))
                .collect(),
            ..Placement::default()
        }
    }

    #[test]
    fn a_table_the_statement_does_not_place_has_no_ranges_and_no_place() {
        let place = placement_of(vec![("t", table("db.t", vec![range(1, 1, 0, b"a")], false))]);
        assert!(place.ranges(&TableReference::bare("other")).is_empty());
        assert!(place.place_of(&TableReference::bare("other")).is_none());
        assert!(place.place_of(&TableReference::bare("t")).is_some());
    }

    #[test]
    fn a_table_without_ranges_is_read_by_the_coordinator() {
        let place = placement_of(vec![("t", table("db.t", Vec::new(), false))]);
        assert!(place.place_of(&TableReference::bare("t")).is_none());
        assert!(place.ranges(&TableReference::bare("t")).is_empty());
    }

    #[test]
    fn only_a_table_whose_collection_released_windows_reads_the_archive() {
        let place = placement_of(vec![
            ("t", table("db.t", vec![range(1, 1, 0, b"a")], true)),
            ("u", table("db.u", vec![range(2, 1, 0, b"b")], false)),
        ]);
        let archived_name = TableName::resolve(&["t"], "db").expect("a name").collection;
        let plain_name = TableName::resolve(&["u"], "db").expect("a name").collection;
        assert!(place.archived(&archived_name));
        assert!(!place.archived(&plain_name));
        assert!(!place.archived("nothing"));
    }

    #[test]
    fn each_range_a_statement_reads_gives_its_key_once() {
        let place = placement_of(vec![
            ("t", table("db.t", vec![range(7, 1, 0, b"k7"), range(8, 2, 0, b"k8")], false)),
            ("u", table("db.u", vec![range(7, 1, 0, b"k7")], false)),
        ]);
        let mut keys = place.range_keys();
        keys.sort();
        assert_eq!(keys, vec![b"k7".to_vec(), b"k8".to_vec()]);
        assert!(Placement::default().range_keys().is_empty());
    }

    #[test]
    fn a_node_number_past_32_bits_saturates() {
        assert_eq!(node_u32(NodeId(5)), 5);
        assert_eq!(node_u32(NodeId(u64::MAX)), u32::MAX);
    }

    #[test]
    fn a_leaf_stage_shows_its_ranges_without_their_counts() {
        let place = table("db.t", vec![range(1, 4, 0, b"a"), range(2, 5, 1, b"m")], false);
        let stage = leaf_stage(&place, Vec::new(), 10, 3);
        assert_eq!(
            stage.ranges,
            vec![RangeInfo { id: 1, node: 4, rows: 0 }, RangeInfo { id: 2, node: 5, rows: 0 }]
        );
        assert_eq!((stage.first_fragment, stage.exchange), (10, 3));
        assert!(stage.statistics);
        assert_eq!(stage.collection, "db.t");
    }

    #[test]
    fn the_error_after_the_retries_is_one_the_client_may_run_again() {
        let error = retryable("three attempts".into());
        let coded = teseladb_sqlexec::error::coded_of(&error).expect("coded");
        assert!(coded.retryable);
        assert_eq!(
            (coded.code, coded.name),
            (teseladb_sqlexec::error::INTERNAL_ERROR, "RetryableError")
        );
        assert_eq!(coded.message, "three attempts");
    }

    #[test]
    fn partitions_of_several_lost_nodes_move_to_those_left_in_turn_from_the_first() {
        let partitions = [(5, 0), (1, 0), (5, 1), (6, 0), (2, 3)];
        let lost = BTreeSet::from([NodeId(5), NodeId(6)]);
        assert_eq!(
            moved_partitions(&partitions, &lost),
            Some(vec![(1, 0), (1, 0), (2, 3), (1, 0), (2, 3)])
        );
        assert_eq!(moved_partitions(&[], &lost), None, "no partition at all");
    }

    #[test]
    fn a_statement_without_a_deadline_never_ends_by_time_on_its_fragments() {
        assert_eq!(deadline_ms(&Control::new(None)), u64::MAX);
        let before = crate::clock::wall_ms();
        let soon = deadline_ms(&Control::new(Some(Instant::now() + Duration::from_secs(10))));
        let after = crate::clock::wall_ms();
        assert!(soon >= before + 9_000 && soon <= after + 10_000, "{before} {soon} {after}");
        let past = deadline_ms(&Control::new(Some(Instant::now())));
        assert!(past <= crate::clock::wall_ms(), "a passed deadline is now");
    }
}
