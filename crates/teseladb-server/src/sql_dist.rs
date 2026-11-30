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
}

/// What a statement that reads the learners of non-voting nodes (025 FR-081) asked, kept to place a leaf fragment
/// whose learner's node was lost during it on another learner (FR-055), as its placement chose the first.
#[derive(Debug, Clone)]
struct LearnerReads {
    pref: Option<ReadPreference>,
    non_voting: Arc<Vec<NodeId>>,
    tags: Arc<NodeTags>,
}

impl LearnerReads {
    /// The learner of range `e` (its learners `learners`) that `usable` lets run a leaf fragment of a statement its
    /// coordinator `me` runs; `None` when none is left.
    fn node_for(
        &self,
        me: NodeId,
        (e, learners): (&RouteEntry, &[NodeId]),
        usable: impl Fn(NodeId) -> bool,
    ) -> Option<NodeId> {
        let own = self.tags.get(&me).map_or(&[][..], Vec::as_slice);
        let ask = replica::LearnerAsk {
            here: Coordinator { node: me, non_voting: self.non_voting.contains(&me), tags: own },
            pref: self.pref.as_ref(),
            linearizable: false,
            non_voting: self.non_voting.as_slice(),
            tags: &self.tags,
        };
        replica::learner_left(&ask, e, learners, usable)
    }
}

impl Placement {
    /// The ranges of `table`, as the statement names it, as the physical planner takes them.
    pub fn ranges(&self, table: &TableReference) -> Vec<RangeInfo> {
        let Some(place) = table_of(table, &self.database).and_then(|name| self.tables.get(&name))
        else {
            return Vec::new();
        };
        place
            .ranges
            .iter()
            .map(|range| RangeInfo { id: range.id, node: node_u32(range.node), rows: range.rows })
            .collect()
    }

    /// Whether the fragments over table `table` (by its name, as a leaf stage gives it) read the files of the windows
    /// its collection released beside their ranges (025 FR-064), which `EXPLAIN` shows.
    #[must_use]
    pub fn archived(&self, table: &str) -> bool {
        self.tables.iter().any(|(name, place)| place.archive && name.collection == table)
    }

    /// The one mark the statement reads every range at.
    #[must_use]
    pub fn mark(&self) -> Hlc {
        self.mark
    }

    /// A key of each range the statement reads, once per range: what an open cursor asks for the ranges' GC
    /// thresholds (FR-023).
    #[must_use]
    pub fn range_keys(&self) -> Vec<Vec<u8>> {
        let mut seen = BTreeSet::new();
        self.tables
            .values()
            .flat_map(|table| &table.ranges)
            .filter(|range| seen.insert(range.id))
            .map(|range| range.start.clone())
            .collect()
    }

    /// Whether `plan` reads a table with ranges.
    pub fn spreads(&self, plan: &PhysicalPlan) -> bool {
        matches!(&plan.op, OperatorSpec::Scan(scan) if !scan.ranges.is_empty())
            || plan.inputs.iter().any(|input| self.spreads(input))
    }

    /// Where `table`, as the statement names it, is, when fragments read its ranges.
    fn place_of(&self, table: &TableReference) -> Option<&TablePlace> {
        table_of(table, &self.database)
            .and_then(|name| self.tables.get(&name))
            .filter(|place| !place.ranges.is_empty())
    }

    /// The cores of the nodes that hold the ranges of `scans`: a keyed stage runs where its rows already are. One
    /// core alone runs nothing spread: the coordinator keeps the stage.
    fn partitions_of(&self, scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        let mut all = BTreeSet::new();
        for scan in scans {
            let Some(place) = self.place_of(&scan.table) else { return Vec::new() };
            all.extend(
                place.ranges.iter().map(|range| (node_u32(range.node), u32::from(range.core))),
            );
        }
        if all.len() < 2 {
            return Vec::new();
        }
        all.into_iter().collect()
    }

    /// Where `spec`'s table is and the fragment that reads each of its ranges when the coordinator's scan seam reads
    /// it through fragments; `None` when the coordinator reads it (no ranges, or a column whose type cannot travel).
    fn seam_fragment(
        &self,
        spec: &ScanSpec,
        batch_rows: u32,
    ) -> Option<(&TablePlace, FragmentSpec)> {
        let place = self.place_of(&spec.table)?;
        let fragment =
            scan_fragment(spec, &place.collection, place.schema_version, batch_rows).ok()?;
        Some((place, fragment))
    }
}

/// The leaf of `place`'s ranges as `EXPLAIN` shows it: its fragments, numbered from `first`, run `operators` and
/// send through `exchange`.
fn leaf_stage(
    place: &TablePlace,
    operators: Vec<OperatorSpec>,
    first: u32,
    exchange: u32,
) -> LeafStage {
    LeafStage {
        collection: place.collection.clone(),
        ranges: place
            .ranges
            .iter()
            .map(|range| RangeInfo { id: range.id, node: node_u32(range.node), rows: 0 })
            .collect(),
        operators,
        first_fragment: first,
        exchange,
        // As `Hub::open_leaves` lets them.
        statistics: place.statistics,
    }
}

fn node_u32(node: NodeId) -> u32 {
    u32::try_from(node.0).unwrap_or(u32::MAX)
}

fn table_of(reference: &TableReference, database: &str) -> Option<TableName> {
    let parts: Vec<&str> = match reference.schema() {
        Some(schema) => vec![schema, reference.table()],
        None => vec![reference.table()],
    };
    TableName::resolve(&parts, database)
}

/// The ranges of the keys `[start, end)` as `backend`'s routing table cuts them, each on its leader, or, with a read
/// preference that reads replicas (T074b), on the replica the preference picks. A statement that came to a non-voting
/// node or whose preference names tags (`learners`, 025 FR-081) reads, before any of those, the learner replica of a
/// non-voting node of the tags where the range has one. `prefer` is [`replica::replica_preference`]'s.
fn ranges_of(
    backend: &ServerBackend,
    (me, learners, prefer): (NodeId, Option<&replica::LearnerAsk<'_>>, Option<&ReadPreference>),
    start: &[u8],
    end: &[u8],
) -> Vec<RangePlace> {
    let mut out = Vec::new();
    let mut from = start.to_vec();
    let tags = prefer.map(|_| backend.node_tags());
    while from.as_slice() < end {
        let Some(entry) = backend.routes().lookup(&from) else { break };
        let stop = if entry.end.is_empty() || entry.end.as_slice() > end {
            end.to_vec()
        } else {
            entry.end.clone()
        };
        let leader = entry.leader_hint.or_else(|| entry.voters.first().copied()).unwrap_or(me);
        let learner = learners.and_then(|ask| {
            replica::learner_node(ask, &entry, &backend.routes().learners(entry.group))
        });
        let node = match (learner, prefer, &tags) {
            (Some(learner), _, _) => learner,
            (None, Some(pref), Some(tags)) => {
                replica::replica_node(pref, &entry, me, tags).unwrap_or(leader)
            }
            _ => leader,
        };
        out.push(RangePlace {
            id: entry.group.0,
            node,
            core: entry.core,
            start: from.clone(),
            end: stop.clone(),
            rows: 0,
        });
        if stop.as_slice() <= from.as_slice() {
            break;
        }
        from = stop;
    }
    out
}

/// Whether a statement over `tables` tables asks each range for its rows: the physical planner chooses the side of a
/// join that builds with them (010 FR-029), as the original's join selection does with the statistics of its files.
/// A statement over one table has no join between different tables, and does not pay the requests.
fn counts_rows(tables: usize) -> bool {
    tables > 1
}

/// The live documents of collection `coll` (tenant and number) in `range`, from the counts its leader keeps; 0, which
/// the planner reads as unknown, when the range cannot say them.
fn range_rows(backend: &mut ServerBackend, coll: (u32, u32), range: &RangePlace) -> u64 {
    match backend.doc_tally(coll, (range.start.as_slice(), range.end.as_slice())) {
        Ok(Some((rows, _, _))) => rows,
        Ok(None) => 0,
        // Only the plan's estimate is lost: the statement reads the range all the same.
        Err(e) => {
            crate::log::defer_failure(
                crate::log::Level::Debug,
                "The documents of a range could not be counted for a SQL plan",
                &e.errmsg,
            );
            0
        }
    }
}

/// Where the tables of `job` are, read with `backend` (the command's), with the mark its reads are at.
///
/// # Errors
///
/// What a range's leader answered when a `linearizable` statement asked it for its mark (a leadership it could not
/// confirm within the statement's time).
pub fn placement(backend: &mut ServerBackend, job: &SqlJob) -> Result<Placement, CommandError> {
    let me = backend.node_id();
    // A statement that came to a non-voting node, or whose preference names tags, reads the learners of the
    // non-voting nodes of those tags (025 FR-081).
    let non_voting = backend.routes().non_voting();
    let all_tags = backend.node_tags();
    let pref = backend.read_preference().cloned();
    let own_tags = all_tags.get(&me).cloned().unwrap_or_default();
    let linearizable = matches!(job.concern, ReadConcern::Linearizable);
    let ask = replica::LearnerAsk {
        here: Coordinator { node: me, non_voting: non_voting.contains(&me), tags: &own_tags },
        pref: pref.as_ref(),
        linearizable,
        non_voting: non_voting.as_slice(),
        tags: &all_tags,
    };
    let learners = ask.applies().then_some(&ask);
    // Kept to place a leaf whose learner is lost during the statement on another learner (FR-055).
    let learner_reads = learners.map(|_| LearnerReads {
        pref: pref.clone(),
        non_voting: Arc::clone(&non_voting),
        tags: Arc::clone(&all_tags),
    });
    // `linearizable` reads the leaders whatever the preference (FR-081).
    let prefer = replica::replica_preference(pref.as_ref(), linearizable);
    let mut tables = BTreeMap::new();
    for table in &job.tables {
        // The measurements of a time series were read and unpacked by the command: no fragment reads its buckets.
        if matches!(table.data, TableData::Documents(_)) {
            continue;
        }
        let ns = Namespace { db: table.name.database.clone(), coll: table.name.collection.clone() };
        let Ok(Some(entry)) = backend.collection(&ns) else { continue };
        let (start, end) = teseladb_wire::commands::query::documents_of(&entry);
        let asked = (backend.read_mark().is_some(), job.concern, replica::reads_replicas(prefer));
        let statistics = statistics_allowed(asked, || {
            backend.counts_stand_for_documents(entry.id, (start.as_slice(), end.as_slice()))
        });
        let archive = backend.has_released(entry.id);
        let archive_statistics = archive
            && statistics_allowed(asked, || {
                backend.archive_statistics_stand(entry.id, (start.as_slice(), end.as_slice()))
            });
        let spans = teseladb_wire::commands::partition_spans(backend, &start, &end)
            .unwrap_or_else(|| vec![(start, end)]);
        let mut ranges: Vec<RangePlace> = spans
            .iter()
            .flat_map(|(start, end)| ranges_of(backend, (me, learners, prefer), start, end))
            .collect();
        if counts_rows(job.tables.len()) {
            for range in &mut ranges {
                range.rows = range_rows(backend, (entry.tenant, entry.id), range);
            }
        }
        let schema_version =
            table.schema.as_ref().map_or(0, |kept| i64::try_from(kept.version).unwrap_or(i64::MAX));
        let collection = table.name.namespace();
        tables.insert(
            table.name.clone(),
            TablePlace {
                collection,
                schema_version,
                ranges,
                statistics,
                archive,
                archive_statistics,
            },
        );
    }
    let nodes = tables.values().flat_map(|table| table.ranges.iter().map(|range| range.node));
    let replica =
        replica::replicas_read(nodes, non_voting.as_slice(), replica::reads_replicas(prefer));
    // Fragments on replicas or learners read no view of a leader: they read their rows.
    if replica.is_some() {
        for table in tables.values_mut() {
            table.statistics = false;
        }
    }
    let mark = match replica {
        // On replicas: the client's mark, or one the leaders closed (T074b, FR-081).
        Some(_) => {
            let command = backend.read_mark();
            let now = backend.cluster_mark();
            let mark = replica::replica_statement_mark(command, job.after_cluster_time, now);
            // A `snapshot` read answers the mark it read at as its cursor's `atClusterTime`.
            if let Some(given) = command.filter(|given| given.at != mark) {
                backend.set_read_mark(Some(teseladb_txn::causal::ReadMark { at: mark, ..given }));
            }
            mark
        }
        None => statement_mark(backend, job.concern, &tables)?,
    };
    Ok(Placement {
        me,
        tables,
        database: job.database.clone(),
        user: job.user.as_ref().map(|user| (user.user.clone(), user.db.clone())),
        mark,
        replica,
        routes: backend.routes().clone(),
        prefer: pref.filter(|_| replica.is_some()).map(|p| (p, Arc::clone(&all_tags))),
        stage_chains: backend.routes().stage_chains(),
        learners: learner_reads,
    })
}

/// The one mark every fragment of a statement reads its range at (FR-023, T075): the command's when its read concern
/// gives one (`afterClusterTime`, `atClusterTime`, `snapshot`). Else, under `local`, `majority` or `available`, when
/// this node leads every range the statement reads and their views can serve it, the lowest closed mark of those
/// views ([`mark::closed_statement_mark`]): every write answered in them and every commit of this session is at or
/// below it, and the fragments read their pieces from the views on their own threads. Else the node's clock now,
/// which has seen the cluster time the client sent and every commit of this node, as an aggregation over several
/// ranges would read. Under `linearizable`, the highest mark the leaders of its ranges give once each confirmed its
/// leadership as a `linearizable` read of the router does (ReadIndex, [`ServerBackend::linearizable_mark`]): every
/// write confirmed before the statement began is at or below it, even from a leader whose clock is ahead of this one.
fn statement_mark(
    backend: &mut ServerBackend,
    concern: ReadConcern,
    tables: &BTreeMap<TableName, TablePlace>,
) -> Result<Hlc, CommandError> {
    if let Some(mark) = backend.read_mark() {
        return Ok(mark.at);
    }
    if concern == ReadConcern::Linearizable {
        let mut seen = BTreeSet::new();
        let keys: Vec<Vec<u8>> = tables
            .values()
            .flat_map(|table| &table.ranges)
            .filter(|range| seen.insert(range.id))
            .map(|range| range.start.clone())
            .collect();
        return backend.linearizable_mark(&keys);
    }
    let now = backend.cluster_mark();
    if !matches!(concern, ReadConcern::Local | ReadConcern::Majority | ReadConcern::Available) {
        return Ok(now);
    }
    let me = backend.node_id();
    let ranges: Option<Vec<(GroupId, usize)>> = tables
        .values()
        .flat_map(|table| &table.ranges)
        .map(|range| (range.node == me).then_some((GroupId(range.id), usize::from(range.core))))
        .collect();
    let views = ranges.and_then(|ranges| backend.statement_view_marks(&ranges));
    let committed = backend.last_commit().unwrap_or(Hlc { physical: 0, logical: 0 });
    let chosen = mark::closed_statement_mark(now, committed, views);
    if chosen != now {
        mark::count_closed_mark();
    }
    Ok(chosen)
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
}

impl Retry<'_> {
    /// The node that runs the next attempt of `fragment`. Of a statement that reads the learners of non-voting nodes
    /// (FR-081): another learner of its tags, when one is left. Of a statement that reads replicas (T074b): another
    /// replica its preference picks, the leader only under `secondaryPreferred` or `nearest` when no replica is left
    /// ([`replica::retry_replica`]). Else its range's leader as the routing table knows it, or another of its
    /// voters. Never a node lost during the statement.
    fn node_for(&self, fragment: u32) -> Option<NodeId> {
        let entry = self.routes.lookup(self.starts.get(&fragment)?)?;
        let failed = self.senders.get(&fragment).copied().unwrap_or(NodeId(0));
        // Of a statement that reads learners: another learner of its tags, not the one that failed or a lost one.
        if let Some(reads) = self.learners {
            let learners = self.routes.learners(entry.group);
            let usable = |node: NodeId| node != failed && !self.gone.contains(&node);
            if let Some(node) = reads.node_for(self.me, (&entry, &learners), usable) {
                return Some(node);
            }
        }
        if let Some((pref, tags)) = self.prefer {
            return replica::retry_replica(pref, &entry, (self.me, tags), self.gone, failed);
        }
        // The choice is the simulator's too (`teseladb_sqlexec::attempt_node`).
        teseladb_sqlexec::attempt_node::next_attempt_node(
            entry.leader_hint,
            &entry.voters,
            self.gone,
        )
    }
}

impl Hub {
    /// A new exchange of the statement.
    fn exchange(&mut self) -> u32 {
        let exchange = self.next_exchange;
        self.next_exchange += 1;
        exchange
    }

    fn send(&self, to: NodeId, frame: SqlFrame) {
        sql_exchange::send(self.me, to, frame);
    }

    /// Sends `filter` to the leaf fragments `fragments` that still read, and keeps it for their later attempts (025
    /// FR-052). A filter that keeps every row is not sent.
    fn send_filter(&mut self, fragments: std::ops::Range<u32>, filter: &DynamicFilter) {
        if filter.low.is_none() && filter.high.is_none() && filter.values.is_none() {
            return;
        }
        let Ok(bytes) = filter.encode() else { return };
        for fragment in fragments {
            // A fragment that ended has nothing left to read.
            if self.ends.contains_key(&fragment) {
                continue;
            }
            let kept = self.filters.entry(fragment).or_default();
            // A top-k's threshold that tightened replaces, for a later attempt, the one sent before.
            kept.retain(|(column, older)| {
                !DynamicFilter::decode(column, older).is_ok_and(|older| filter.supersedes(&older))
            });
            kept.push((filter.column.clone(), bytes.clone()));
            if let Some(&node) = self.senders.get(&fragment) {
                self.send(node, self.filter_frame(fragment, &filter.column, bytes.clone()));
            }
            FILTERS_SENT.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn filter_frame(&self, fragment: u32, column: &str, filter: Bytes) -> SqlFrame {
        SqlFrame::Filter { statement: self.statement, fragment, column: column.to_owned(), filter }
    }

    /// Takes the bounds a partition of a keyed stage sent of its part of the build side (`bytes`, on `column`): once
    /// every partition of its join sent them, their union goes to the fragments of the join's probe side.
    fn take_bounds(&mut self, column: &str, bytes: &[u8]) {
        let Some(part) = DynamicFilter::part_of(bytes) else { return };
        let Ok(filter) = DynamicFilter::decode(column, bytes) else { return };
        let Some(join) = self.keyed_bounds.iter_mut().find(|join| join.partitions.contains(&part))
        else {
            return;
        };
        let (parts, joined) = join
            .heard
            .entry(column.to_owned())
            .or_insert_with(|| (BTreeSet::new(), filter.clone()));
        if parts.insert(part) && parts.len() > 1 {
            *joined = joined.union(&filter);
        }
        if *parts != join.partitions {
            return;
        }
        let (joined, probe) = (joined.clone(), join.probe.clone());
        self.send_filter(probe, &joined);
    }

    fn fail(&mut self, error: SqlError) {
        if self.failed.is_none() {
            self.failed = Some(error);
        }
    }

    /// The credits receiver `exchange` gives back, to their senders.
    fn credits(&mut self, exchange: u32) {
        let Some(receiver) = self.receivers.get_mut(&exchange) else { return };
        for credit in receiver.credits() {
            if let Some(&node) = self.senders.get(&credit.sender) {
                sql_exchange::send(self.me, node, credit_to_wire(self.statement, 0, credit));
            }
        }
    }

    /// Sends what the coordination of the fragments asks for; a new attempt gets the whole credit of its receiver.
    fn carry(&mut self, out: Vec<(NodeId, SqlFrame)>) {
        for (to, frame) in out {
            if let SqlFrame::Fragment(fragment) = &frame {
                let (exchange, id, attempt) =
                    (fragment.exchange, fragment.fragment, fragment.attempt);
                self.senders.insert(id, to);
                self.peers.watch(to);
                let next =
                    self.receivers.get_mut(&exchange).map(|receiver| receiver.next_attempt(id));
                self.send(to, frame);
                if let Some(credit) = next {
                    self.send(to, credit_to_wire(self.statement, 0, credit));
                }
                // A fragment that feeds a keyed stage: each partition's first credit of the new attempt.
                if let Some(&partitions) = self.keyed.get(&exchange) {
                    for partition in 0..partitions {
                        let grant =
                            CreditFrame { exchange, sender: id, attempt, bytes: self.credit };
                        self.send(to, credit_to_wire(self.statement, partition, grant));
                    }
                }
                // The dynamic filters the earlier attempts had (025 FR-052).
                for (column, filter) in self.filters.get(&id).cloned().unwrap_or_default() {
                    self.send(to, self.filter_frame(id, &column, filter));
                }
                continue;
            }
            self.send(to, frame);
        }
    }

    fn take(&mut self, from: NodeId, frame: SqlFrame) {
        let rows =
            matches!(&frame, SqlFrame::Batch(batch) if matches!(batch.body, SqlBatchBody::Rows(_)));
        if rows {
            let SqlFrame::Batch(batch) = frame else { return };
            let Some((_, _, frame)) = batch_from_wire(batch) else { return };
            let exchange = frame.exchange;
            let received = match self.receivers.get_mut(&exchange) {
                Some(receiver) => receiver.receive(frame),
                None => Ok(()),
            };
            if let Err(error) = received {
                self.fail(error);
            }
            // The receiver owes the bytes back once it holds them, whole chunk or not: a piece larger than the
            // credit would wait forever otherwise.
            self.credits(exchange);
            return;
        }
        if let SqlFrame::Filter {
            fragment: crate::sql_filters::TO_COORDINATOR,
            column,
            filter,
            ..
        } = &frame
        {
            self.take_bounds(column, filter);
            return;
        }
        if let SqlFrame::End {
            fragment: Some(fragment), reason: SqlEndReason::Done, counters, ..
        } = &frame
            && self.coordination.is_current_end(from, *fragment)
        {
            // What it counted, for `EXPLAIN ANALYZE`; empty counters (an older node) are none. Only the end of the
            // attempt that runs now: one replaced may end well too, and its fragment, which still reads, must keep
            // getting its dynamic filters and count only once.
            self.ends.insert(*fragment, RemoteCounters::decode(counters));
        }
        // A retryable error runs the fragment again on its range's leader, which may have moved, or on another
        // replica of a statement that reads replicas.
        // Field by field: the coordination is borrowed apart, mutably.
        let retry = Retry {
            me: self.me,
            routes: &self.routes,
            starts: &self.starts,
            gone: &self.lost,
            senders: &self.senders,
            prefer: self.prefer.as_ref(),
            learners: self.learners.as_ref(),
        };
        let leader_of = |fragment: u32| retry.node_for(fragment);
        let out = self.coordination.on_frame(from, &frame, &leader_of);
        self.carry(out);
        self.verdict();
    }

    /// The first failure of the fragments, if they failed, as the statement's.
    fn verdict(&mut self) {
        if let Verdict::Failed(error) = self.coordination.verdict() {
            self.fail(SqlError::External(Box::new(error)));
        }
    }

    /// The nodes it sent fragments to whose link this node lost since: their fragments run again on another node of
    /// their ranges, or the statement fails with a retryable error (a stage other than a leaf ran there, or no other
    /// node can run one), which frees its place, its memory and its files (025 FR-025, FR-055).
    fn check_peers(&mut self) {
        let lost = self.peers.take_lost();
        if lost.is_empty() {
            return;
        }
        self.lost.extend(lost.iter().copied());
        // A keyed cut with a partition there opens again on the partitions left, when it can; else the node's fall
        // ends the statement as before.
        self.reopen_trees();
        for node in lost {
            let retry = Retry {
                me: self.me,
                routes: &self.routes,
                starts: &self.starts,
                gone: &self.lost,
                senders: &self.senders,
                prefer: self.prefer.as_ref(),
                learners: self.learners.as_ref(),
            };
            let leader_of = |fragment: u32| retry.node_for(fragment);
            let out = self.coordination.node_down(node, &leader_of);
            self.carry(out);
        }
        self.verdict();
    }

    /// Takes every frame that came, after the losses of the links to its fragments' nodes.
    fn pump(&mut self) {
        self.check_peers();
        while let Some((from, frame)) = self.inbox.try_recv() {
            self.take(from, frame);
        }
        // Frames were dropped: the statement cannot be answered whole, and ends.
        if self.inbox.overflowed() {
            self.fail(sql_exchange::mailbox_overflow());
        }
    }

    /// Parks until a frame comes or `WAIT` passes.
    fn wait(&mut self) {
        if let Some((from, frame)) = self.inbox.recv_until(Instant::now() + WAIT) {
            self.take(from, frame);
        }
        self.pump();
    }

    /// Ends every fragment still running.
    fn end(&mut self, reason: SqlEndReason) {
        let out = self.coordination.kill(reason);
        for (to, frame) in out {
            self.send(to, frame);
        }
    }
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

impl Opener {
    /// The fragment frame `id` of statement `statement`, of `spec` bytes, sending through `exchange` to `outputs`.
    fn frame(
        &self,
        (statement, id): (u128, u32),
        spec: Vec<u8>,
        (exchange, outputs): (u32, &[SqlDestination]),
    ) -> SqlFragment {
        let (user, auth_db) = self.placement.user.clone().unwrap_or_default();
        SqlFragment {
            statement,
            fragment: id,
            attempt: 1,
            mark: self.placement.mark,
            deadline_ms: self.deadline_ms,
            user,
            auth_db,
            tenant: 0,
            spec: Bytes::from_vec(spec),
            pieces: Vec::new(),
            exchange,
            outputs: outputs.to_vec(),
        }
    }

    /// The bytes of the first credit of every sender.
    fn bytes(&self) -> u32 {
        u32::try_from(self.credit).unwrap_or(u32::MAX)
    }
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

/// The fragments of the leaves of a keyed cut's last stage opened again, as pairs (old, new): fragment `k` of input
/// `i` of `old` with fragment `k` of input `i` of `new`, which replaces it. A leaf reads the same ranges in every
/// opening, so the dynamic filters the old one had hold for the new one.
fn replaced_fragments(
    old: &[std::ops::Range<u32>],
    new: &[std::ops::Range<u32>],
) -> Vec<(u32, u32)> {
    old.iter().zip(new).flat_map(|(old, new)| old.clone().zip(new.clone())).collect()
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

/// `ends`, the counters the fragments and partitions of a statement sent, by the numbers `EXPLAIN ANALYZE` knows
/// them by: a fragment of a keyed cut opened again (FR-055) counts as the fragment of the first opening it stands
/// for (`aliases`), so its stage shows what the opening that finished counted.
fn ends_by_first_opening(
    ends: &BTreeMap<u32, Option<RemoteCounters>>,
    aliases: &BTreeMap<u32, u32>,
) -> BTreeMap<u32, Option<RemoteCounters>> {
    ends.iter()
        .map(|(fragment, counters)| {
            (aliases.get(fragment).copied().unwrap_or(*fragment), counters.clone())
        })
        .collect()
}

/// `partitions` with each one on a node of `lost` moved to a partition left, in turn: as many partitions as before,
/// so the cut keeps its shape and every sender hashes over as many destinations. `None` when none is left.
fn moved_partitions(partitions: &[(u32, u32)], lost: &BTreeSet<NodeId>) -> Option<Vec<(u32, u32)>> {
    let gone = |node: u32| lost.contains(&NodeId(u64::from(node)));
    let left: Vec<(u32, u32)> =
        partitions.iter().copied().filter(|&(node, _)| !gone(node)).collect();
    if left.is_empty() {
        return None;
    }
    let mut next = 0;
    Some(
        partitions
            .iter()
            .map(|&partition| {
                if !gone(partition.0) {
                    return partition;
                }
                let moved = left[next % left.len()];
                next += 1;
                moved
            })
            .collect(),
    )
}

/// The keyed cuts the coordinators of this node opened again after a node fell.
static CUTS_REOPENED: AtomicU64 = AtomicU64::new(0);

/// The keyed cuts the statements this node coordinated opened again on the partitions left, after a node that ran
/// some of their partitions fell before any of their rows reached the coordinator (FR-055).
pub fn keyed_cuts_reopened() -> u64 {
    CUTS_REOPENED.load(Ordering::Relaxed)
}

/// An error that lets the client run the statement again.
fn retryable(message: String) -> SqlError {
    SqlError::External(Box::new(teseladb_sqlexec::error::CodedError {
        code: teseladb_sqlexec::error::INTERNAL_ERROR,
        name: "RetryableError",
        message,
        retryable: true,
    }))
}

impl Hub {
    /// Numbers `count` fragments or partitions: the number of the first.
    fn reserve(&mut self, count: u32) -> u32 {
        let first = self.next_fragment;
        self.next_fragment = self.next_fragment.saturating_add(count);
        first
    }

    /// A new exchange that gathers at the coordinator what `senders` senders numbered from `first` send, batches of
    /// `schema`, each sender with `credit` bytes first: its receiver listens.
    fn gather_into(
        &mut self,
        (senders, first): (u32, u32),
        schema: &teseladb_columns::datatypes::SchemaRef,
        credit: u64,
    ) -> Result<u32> {
        let exchange = self.exchange();
        // The fragments are numbered across the statement's exchanges.
        let receiver = ExchangeReceiver::try_new(exchange, senders, credit, Rc::clone(schema))?
            .with_first_sender(first);
        self.receivers.insert(exchange, receiver);
        let statement = self.statement;
        self.inbox.listen(Endpoint::Receiver { statement, exchange, partition: 0 });
        Ok(exchange)
    }

    /// The node that runs a fragment of `range`: the one placed, or, when that one was lost during the statement,
    /// another learner of the statement's tags when it reads learners (FR-081), else its range's leader as the routing
    /// table knows it now, or another of its voters (FR-055).
    fn range_node(&self, range: &RangePlace) -> Option<NodeId> {
        if !self.lost.contains(&range.node) {
            return Some(range.node);
        }
        let entry = self.routes.lookup(&range.start)?;
        // Of a statement that reads learners: another learner of its tags before the leader (FR-081).
        if let Some(reads) = &self.learners {
            let learners = self.routes.learners(entry.group);
            let usable = |node: NodeId| !self.lost.contains(&node);
            if let Some(node) = reads.node_for(self.me, (&entry, &learners), usable) {
                return Some(node);
            }
        }
        teseladb_sqlexec::attempt_node::next_attempt_node(
            entry.leader_hint,
            &entry.voters,
            &self.lost,
        )
    }

    /// Opens one fragment of `fragment` per range of `place`, numbered from `first`, sending through `exchange` to
    /// `outputs`; each gets the whole credit of every partition.
    fn open_leaves(
        &mut self,
        opener: &Opener,
        place: &TablePlace,
        mut fragment: FragmentSpec,
        (exchange, first): (u32, u32),
        outputs: &[SqlDestination],
    ) -> Result<()> {
        fragment.statement = opener.statement.clone();
        fragment.client_batch_rows = opener.client_batch_rows;
        // A collection with released windows: each fragment reads the files the statement's mark takes beside its
        // range (025 FR-064).
        fragment.archive = place.archive;
        // A fragment that only counts its rows, or only takes `min` and `max` of columns, may send the count of its
        // range or the bounds of its blocks where they are exact; with the archive, the statistics of the row groups
        // of the files it takes whole (025 T240).
        fragment.statistics = match fragment.archive {
            false => {
                place.statistics
                    && (teseladb_sqlexec::statistics::counts_only(&fragment)
                        || teseladb_sqlexec::statistics::bounds_only(&fragment).is_some())
            }
            true => {
                place.archive_statistics
                    && teseladb_sqlexec::statistics::archive_shape(&fragment).is_some()
            }
        };
        // A probe side of a join with a broadcast build side sends to the partition on its own core.
        let local = fragment.clone();
        let places: Vec<(u32, u32)> =
            outputs.iter().map(|output| (node_u32(output.node), u32::from(output.core))).collect();
        for (index, range) in place.ranges.iter().enumerate() {
            let id = first.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
            let node = self.range_node(range).ok_or_else(|| {
                retryable(format!("no node left runs the range of fragment {id}"))
            })?;
            fragment.scan.start.clone_from(&range.start);
            fragment.scan.end.clone_from(&range.end);
            fragment.out.kind = teseladb_sqlexec::keyed::resolve_local(
                &local,
                &places,
                (node_u32(node), u32::from(range.core)),
            );
            let frame = opener.frame((self.statement, id), fragment.encode()?, (exchange, outputs));
            let (node, wire) = self.coordination.open(node, frame);
            self.senders.insert(id, node);
            self.peers.watch(node);
            self.starts.insert(id, range.start.clone());
            self.send(node, wire);
            for partition in 0..outputs.len() {
                let grant = CreditFrame { exchange, sender: id, attempt: 1, bytes: opener.bytes() };
                let partition = u32::try_from(partition).unwrap_or(u32::MAX);
                self.send(node, credit_to_wire(self.statement, partition, grant));
            }
        }
        Ok(())
    }

    /// Opens the keyed stage `cut` on its partitions, sending through `out` to `outputs`, after the stages that feed
    /// it (each on the same partitions, sending to this one) and with the fragments of its leaves: the number of its
    /// first partition, how many it has and, when `stages` records them, its number there. What it opens goes to
    /// `opened`.
    fn open_tree(
        &mut self,
        opener: &Opener,
        cut: &KeyedCut,
        (out, outputs): (u32, &[SqlDestination]),
        stages: &mut Option<SpreadStages>,
        opened: &mut Opened,
    ) -> Result<(u32, u32, Option<StageId>)> {
        let destinations: Vec<SqlDestination> = cut
            .partitions
            .iter()
            .map(|&(node, core)| SqlDestination {
                node: NodeId(u64::from(node)),
                core: u16::try_from(core).unwrap_or(0),
            })
            .collect();
        let partitions = u32::try_from(destinations.len()).unwrap_or(u32::MAX);
        let mut stage = cut.stage.clone();
        stage.credit = opener.credit;
        // The partitions see the statement as its leaves do (FR-040), and count when it is an `EXPLAIN ANALYZE`
        // (FR-039): `StageSpec::statement` is its first input's.
        stage.set_statement(&opener.statement, opener.client_batch_rows);
        stage.out.destinations =
            outputs.iter().map(|output| (node_u32(output.node), u32::from(output.core))).collect();
        let mut feeds = Vec::new();
        let mut leaves = Vec::new();
        for (index, input) in cut.inputs.iter().enumerate() {
            let exchange = self.exchange();
            let (first, senders) = match input {
                KeyedInput::Leaf(leaf) => {
                    let place = opener.placement.place_of(&leaf.scan.table).ok_or_else(|| {
                        SqlError::Internal(format!("no ranges of {}", leaf.scan.table))
                    })?;
                    let senders = u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
                    let first = self.reserve(senders);
                    self.keyed.insert(exchange, partitions);
                    let shown = leaf_stage(place, leaf.operators.clone(), first, exchange);
                    feeds.push((StageFeed::Leaf(shown), leaf_exchange(leaf)));
                    leaves.push((leaf, place, exchange, first));
                    (first, senders)
                }
                KeyedInput::Stage(below) => {
                    let (first, senders, id) =
                        self.open_tree(opener, below, (exchange, &destinations), stages, opened)?;
                    if let Some(id) = id {
                        feeds.push((StageFeed::Stage(id), stage_exchange(below)));
                    }
                    (first, senders)
                }
            };
            let item = stage
                .inputs
                .get_mut(index)
                .ok_or_else(|| SqlError::Internal("a keyed stage without its input".into()))?;
            item.exchange = exchange;
            item.first_sender = first;
            item.senders = senders;
        }
        let first_partition = self.reserve(partitions);
        // A hash join that drops unmatched probe rows over a probe side a leaf reads: its partitions send the bounds
        // of their build sides here, which go to that leaf's fragments once every partition sent them (025 FR-052).
        if let StageOp::HashJoin { kind, build, null_equal, null_aware, .. } = &stage.op
            && drops_unmatched_probe_rows(*kind, *build, *null_equal, *null_aware)
        {
            let probe = usize::from(*build == BuildSide::Left);
            if let (Some(KeyedInput::Leaf(_)), Some(input)) =
                (cut.inputs.get(probe), stage.inputs.get(probe))
            {
                self.keyed_bounds.push(KeyedBounds {
                    partitions: (first_partition..first_partition + partitions).collect(),
                    probe: input.first_sender..input.first_sender + input.senders,
                    heard: BTreeMap::new(),
                });
            }
        }
        // The leaf fragments of each input, where a top-k over this stage sends its threshold; none for an input
        // another stage feeds. The outermost stage of a cut is opened last, so its inputs are what stays.
        opened.inputs = cut
            .inputs
            .iter()
            .zip(&stage.inputs)
            .map(|(kind, input)| match kind {
                KeyedInput::Leaf(_) => input.first_sender..input.first_sender + input.senders,
                KeyedInput::Stage(_) => 0..0,
            })
            .collect();
        for (place, destination) in destinations.iter().enumerate() {
            let partition = u32::try_from(place).unwrap_or(u32::MAX);
            let mut spec = stage.clone();
            spec.partition = partition;
            spec.core = u32::from(destination.core);
            // A local exchange goes to the partition of the same place of the next stage, on the same core.
            spec.out.kind = resolve_stage_local(&stage.out, partition);
            let id = first_partition + partition;
            let frame = opener.frame((self.statement, id), spec.encode()?, (out, outputs));
            let (node, wire) = self.coordination.open_stage(destination.node, frame);
            self.senders.insert(id, node);
            self.peers.watch(node);
            self.send(node, wire);
            // Its first credit from every destination it sends to.
            for to in 0..outputs.len() {
                let grant =
                    CreditFrame { exchange: out, sender: id, attempt: 1, bytes: opener.bytes() };
                let to = u32::try_from(to).unwrap_or(u32::MAX);
                self.send(node, credit_to_wire(self.statement, to, grant));
            }
            opened.members.insert(id);
            opened.order.push(id);
        }
        for (leaf, place, exchange, first) in leaves {
            self.open_leaves(opener, place, leaf.spec.clone(), (exchange, first), &destinations)?;
            let count = u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
            opened.members.extend(first..first.saturating_add(count));
            opened.order.extend(first..first.saturating_add(count));
        }
        let id = stages.as_mut().map(|stages| {
            stages.keyed(
                feeds,
                cut.partitions.clone(),
                (cut.operator.clone(), first_partition, out),
            )
        });
        Ok((first_partition, partitions, id))
    }

    /// Opens the keyed cut `cut` and the exchange that gathers what its last stage gives at the coordinator: that
    /// exchange, and what it opened.
    fn open_cut(
        &mut self,
        opener: &Opener,
        cut: &KeyedCut,
        stages: &mut Option<SpreadStages>,
    ) -> Result<(u32, Opened)> {
        let out = self.exchange();
        let statement = self.statement;
        self.inbox.listen(Endpoint::Receiver { statement, exchange: out, partition: 0 });
        let here = [SqlDestination { node: self.me, core: this_core() }];
        let mut opened = Opened::default();
        let (first, count, _) = self.open_tree(opener, cut, (out, &here), stages, &mut opened)?;
        let receiver =
            ExchangeReceiver::try_new(out, count, opener.credit, Rc::clone(&cut.schema))?
                .with_first_sender(first);
        self.receivers.insert(out, receiver);
        Ok((out, opened))
    }

    /// Opens again, on the partitions left, every keyed cut with a partition on a node lost, when none of its rows
    /// reached the coordinator yet and it was opened fewer than three times (FR-055): its old fragments and
    /// partitions end where they still run and are followed no more, and the coordinator gathers the new opening
    /// through a new exchange, so nothing of the old one counts. Any other cut is left as it is: the node's fall ends
    /// the statement with a retryable error. Not under a read preference that reads replicas.
    fn reopen_trees(&mut self) {
        let Some(opener) = self.opener.clone() else { return };
        if self.prefer.is_some() {
            return;
        }
        let on_lost: BTreeSet<u32> =
            self.lost.iter().flat_map(|&node| self.coordination.stages_on(node)).collect();
        for index in 0..self.trees.len() {
            let Some(tree) = self.trees.get(index) else { continue };
            if tree.members.is_disjoint(&on_lost)
                || tree.delivered
                || tree.openings >= crate::sql_fragments::MAX_ATTEMPTS
            {
                continue;
            }
            let Some(partitions) = moved_partitions(&tree.partitions, &self.lost) else { continue };
            let (members, old_out) = (tree.members.clone(), tree.out);
            let old_inputs = tree.inputs.clone();
            let cut = tree.cut.on_partitions(&partitions);
            for &fragment in &members {
                if let Some(&node) = self.senders.get(&fragment)
                    && !self.lost.contains(&node)
                {
                    let end = SqlFrame::End {
                        statement: self.statement,
                        fragment: Some(fragment),
                        reason: SqlEndReason::Cancelled,
                        counters: Bytes::default(),
                    };
                    self.send(node, end);
                }
            }
            self.coordination.abandon(&members);
            self.receivers.remove(&old_out);
            // What the abandoned opening counted goes: `EXPLAIN ANALYZE` shows the opening that finishes.
            self.ends.retain(|fragment, _| !members.contains(fragment));
            match self.open_cut(&opener, &cut, &mut None) {
                Ok((out, opened)) => {
                    // The dynamic filters the old leaves had go to those that replace them (025 FR-052).
                    self.carry_filters(&replaced_fragments(&old_inputs, &opened.inputs));
                    if let Some(tree) = self.trees.get_mut(index) {
                        // Each new fragment counts as the one of the first opening it stands for.
                        for (&new, &first) in opened.order.iter().zip(&tree.first) {
                            self.aliases.insert(new, first);
                        }
                        tree.out = out;
                        tree.partitions = partitions;
                        tree.openings = tree.openings.saturating_add(1);
                        tree.members = opened.members;
                        // A top-k over the cut sends its threshold to the new leaves from now on.
                        tree.inputs = opened.inputs;
                    }
                    CUTS_REOPENED.fetch_add(1, Ordering::Relaxed);
                    metrics::fragment_retried();
                }
                Err(error) => self.fail(error),
            }
        }
    }

    /// Gives the new fragment of each pair of `replaced` (old, new) the dynamic filters kept for the old one, and
    /// sends them to it: they hold for it, which reads the same range at the same mark.
    fn carry_filters(&mut self, replaced: &[(u32, u32)]) {
        for &(old, new) in replaced {
            let Some(kept) = self.filters.get(&old).cloned() else { continue };
            if let Some(&node) = self.senders.get(&new) {
                for (column, filter) in &kept {
                    self.send(node, self.filter_frame(new, column, filter.clone()));
                }
            }
            self.filters.entry(new).or_default().extend(kept);
        }
    }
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

impl std::fmt::Debug for Gathered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gathered").field("exchange", &self.exchange).finish_non_exhaustive()
    }
}

impl Operator for Gathered {
    fn step(&mut self, budget: &mut Budget, _input: &mut Inputs, _env: &StatementEnv) -> Step {
        let mut hub = self.hub.borrow_mut();
        hub.pump();
        // The first failure ends the statement: the driver stops at it.
        if let Some(error) = hub.failed.take() {
            return Step::Failed(error);
        }
        // A keyed cut opened again gathers through its new exchange.
        let exchange = match self.tree.and_then(|tree| hub.trees.get(tree)) {
            Some(tree) => tree.out,
            None => self.exchange,
        };
        let Some(receiver) = hub.receivers.get_mut(&exchange) else {
            return Step::Failed(SqlError::Internal(format!("no receiver of exchange {exchange}")));
        };
        if let Some(batch) = receiver.take_batch() {
            budget.charge_units(1);
            ROWS_GATHERED.fetch_add(batch.num_rows() as u64, Ordering::Relaxed);
            hub.credits(exchange);
            // What takes this batch cannot take it again: the cut is not opened again.
            if let Some(tree) = self.tree.and_then(|tree| hub.trees.get_mut(tree)) {
                tree.delivered = true;
            }
            return Step::Output(batch);
        }
        if receiver.is_finished() {
            return Step::Done;
        }
        hub.starved = true;
        Step::Yield
    }

    fn schema(&self) -> teseladb_columns::datatypes::SchemaRef {
        Rc::clone(&self.schema)
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "Gather"
    }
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

impl Spread<'_> {
    fn place_of(&self, table: &TableReference) -> Option<&TablePlace> {
        self.placement.place_of(table)
    }

    fn fragments(&mut self, spec: &ScanSpec) -> Result<Option<Box<dyn Operator>>> {
        // A column whose type cannot travel, or no ranges: the table is read here.
        let placement = self.placement;
        let Some((place, fragment)) = placement.seam_fragment(spec, self.batch_rows) else {
            return Ok(None);
        };
        let operators = scan_operators(spec, &fragment);
        self.open(place, fragment, Rc::clone(&spec.schema), operators).map(Some)
    }

    /// Opens a fragment of `fragment` on each range of `place`, and the receiver at the coordinator of what they send,
    /// batches of `schema`; each fragment runs `operators`, as `EXPLAIN` shows them.
    fn open(
        &mut self,
        place: &TablePlace,
        fragment: teseladb_sqlexec::fragment::FragmentSpec,
        schema: teseladb_columns::datatypes::SchemaRef,
        operators: Vec<OperatorSpec>,
    ) -> Result<Box<dyn Operator>> {
        let senders = u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
        let (first, exchange) = {
            let mut hub = self.hub.borrow_mut();
            let first = hub.reserve(senders);
            let exchange = hub.gather_into((senders, first), &schema, self.opener.credit)?;
            let here = [SqlDestination { node: hub.me, core: this_core() }];
            hub.open_leaves(&self.opener, place, fragment, (exchange, first), &here)?;
            (first, exchange)
        };
        self.last_leaves = Some(first..first.saturating_add(senders));
        if let Some(stages) = &mut self.stages {
            stages.leaf(leaf_stage(place, operators, first, exchange));
        }
        Ok(Box::new(Gathered { hub: Rc::clone(&self.hub), exchange, schema, tree: None }))
    }
}

/// What sends the bounds an operator of the coordinator gives (a join's build side, a top-k's threshold) to the leaf
/// fragments `fragments` that still read, as dynamic filters on the columns the bounds name (025 FR-052).
fn filters_to(hub: &Rc<RefCell<Hub>>, fragments: std::ops::Range<u32>) -> BoundsSink {
    let hub = Rc::clone(hub);
    BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        // The operator runs in the statement's driver, never inside a step of a receiver that holds the hub.
        let Ok(mut hub) = hub.try_borrow_mut() else { return };
        for filter in bounds.iter().filter_map(DynamicFilter::of_bounds) {
            hub.send_filter(fragments.clone(), &filter);
        }
    }))
}

/// [`filters_to`] the leaf fragments of input `input` of the last stage of the hub's keyed cut `tree`, those of its
/// opening when the bounds come: a cut opened again after a node fell (FR-055) gets them in its new leaves.
fn tree_filters_to(hub: &Rc<RefCell<Hub>>, (tree, input): (usize, usize)) -> BoundsSink {
    let hub = Rc::clone(hub);
    BoundsSink(Rc::new(move |bounds: &[KeyBounds]| {
        let Ok(mut hub) = hub.try_borrow_mut() else { return };
        let Some(fragments) = hub.trees.get(tree).and_then(|t| t.inputs.get(input)).cloned() else {
            return;
        };
        for filter in bounds.iter().filter_map(DynamicFilter::of_bounds) {
            hub.send_filter(fragments.clone(), &filter);
        }
    }))
}

/// The core of this node the coordinator runs on.
fn this_core() -> u16 {
    u16::try_from(wait::this_shard().unwrap_or(0)).unwrap_or(0)
}

impl LeafFactory for Spread<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        self.place_of(&scan.table).map(|place| (place.collection.clone(), place.schema_version))
    }

    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>> {
        let place = self
            .place_of(&cut.scan.table)
            .cloned()
            .ok_or_else(|| SqlError::Internal(format!("no ranges of {}", cut.scan.table)))?;
        self.open(&place, cut.spec.clone(), Rc::clone(&cut.schema), cut.operators.clone())
    }

    /// The cores of the nodes that hold the ranges of `scans` ([`Placement::partitions_of`]).
    fn partitions(&self, scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        self.placement.partitions_of(scans)
    }

    /// Sends the bounds a hash join over the last leaf gathered here takes of its build side to that leaf's
    /// fragments, as dynamic filters (025 FR-052).
    fn last_gather_filters(&mut self) -> Option<BoundsSink> {
        let fragments = self.last_leaves.clone()?;
        Some(filters_to(&self.hub, fragments))
    }

    /// Sends the threshold a top-k over the keyed stage opened last takes to the fragments of that stage's input
    /// `input`, as dynamic filters (025 FR-052).
    fn last_keyed_filters(&mut self, input: usize) -> Option<BoundsSink> {
        let tree = self.last_tree?;
        let known = self.hub.borrow().trees.get(tree).is_some_and(|t| input < t.inputs.len());
        known.then(|| tree_filters_to(&self.hub, (tree, input)))
    }

    /// Whether every node reads chained keyed stages (025 FR-043, protocol 9).
    fn stage_chains(&self) -> bool {
        self.placement.stage_chains
    }

    /// Opens the partitions of `cut` on their nodes and cores, after the stages that feed it (each on the same
    /// partitions, sending to it), with the fragments of every leaf under them, which send to their stage as its spec
    /// says; the partitions of `cut` send to the coordinator, which gathers. The hub keeps the cut, to open it again
    /// on the partitions left when a node that runs some of them falls before any of its rows reached the coordinator.
    fn gather_keyed(&mut self, cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        let opener = Rc::clone(&self.opener);
        let tree = {
            let mut hub = self.hub.borrow_mut();
            let (out, opened) = hub.open_cut(&opener, cut, &mut self.stages)?;
            hub.trees.push(StageTree {
                cut: cut.clone(),
                partitions: cut.partitions.clone(),
                out,
                openings: 1,
                delivered: false,
                members: opened.members,
                first: opened.order,
                // A top-k over the cut sends its threshold to the leaf fragments of the cut's last stage (025 FR-052).
                inputs: opened.inputs,
            });
            hub.trees.len() - 1
        };
        self.last_tree = Some(tree);
        KEYED_STAGES.fetch_add(u64::try_from(cut.stages().len()).unwrap_or(1), Ordering::Relaxed);
        Ok(Box::new(Gathered {
            hub: Rc::clone(&self.hub),
            exchange: 0,
            schema: Rc::clone(&cut.schema),
            tree: Some(tree),
        }))
    }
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

impl ScanFactory for Spread<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        if spec.ranges.is_empty() {
            return self.local.scan(spec);
        }
        match self.fragments(spec)? {
            Some(gathered) => Ok(gathered),
            None => self.local.scan(spec),
        }
    }
}

/// The wall-clock milliseconds of `control`'s deadline, as fragments look at it; none: never.
fn deadline_ms(control: &Control) -> u64 {
    control.deadline().map_or(u64::MAX, |deadline| {
        let left = deadline.saturating_duration_since(Instant::now());
        crate::clock::wall_ms().saturating_add(u64::try_from(left.as_millis()).unwrap_or(u64::MAX))
    })
}

/// Every batch of `plan`, its scans of tables with ranges read by fragments on the nodes and cores of their ranges,
/// the rest made with `scans` and driven here, in the statement's engine thread.
///
/// # Errors
///
/// The error an operator or a fragment failed with; the statement's kill or deadline.
pub fn run(
    plan: &PhysicalPlan,
    scans: &mut dyn ScanFactory,
    env: &Rc<StatementEnv>,
    (control, options, temp): (&Control, StepOptions, Option<Arc<TempStore>>),
    placement: &Placement,
    sizes: (u64, u64),
) -> Result<Vec<Batch>> {
    let mut run = open(plan, scans, env, (control, temp), placement, sizes)?;
    let answer = run.all(control, options);
    run.finish(answer.as_ref().err());
    answer
}

/// How long a counted run waits at most, after its last row, for the `SqlEnd` of its fragments and partitions with
/// their counters: they send it right after their last batch.
const ENDS_WAIT: Duration = Duration::from_secs(2);

/// [`run`] for `EXPLAIN ANALYZE` (FR-039): the same cut and the same fragments, every batch, and what each operator of
/// [`stages`] did: the coordinator's as it counted them, each leaf's and keyed stage's as their fragments and
/// partitions counted them where they ran and told it in their `SqlEnd`. A fragment of a node that sends no counters
/// (an older one) adds nothing.
///
/// # Errors
///
/// The error an operator or a fragment failed with; the statement's kill or deadline.
pub fn run_counted(
    plan: &PhysicalPlan,
    scans: &mut dyn ScanFactory,
    env: &Rc<StatementEnv>,
    (control, options, temp): (&Control, StepOptions, Option<Arc<TempStore>>),
    placement: &Placement,
    sizes: (u64, u64),
) -> Result<(Vec<Batch>, AnalyzeCounters)> {
    let opening = Opening { control, temp, placement, sizes, counted: true };
    let mut run = open_in(plan, scans, env, opening)?;
    let answer = run.all(control, options);
    if answer.is_ok() {
        run.wait_for_ends(control);
    }
    let counters = run.counters();
    run.finish(answer.as_ref().err());
    answer.map(|batches| (batches, counters))
}

/// What a counted run keeps to map what its stages did back to them.
struct Counting {
    /// What each operator of the coordinator did.
    stats: Rc<PlanStats>,
    /// The leaves and keyed stages it opened, with the numbers of their fragments.
    stages: SpreadStages,
}

/// What `EXPLAIN ANALYZE` shows of a spread run: each operator of the coordinator's stage (`stages`' last) as
/// `coordinator` counted it, with the coordinator's `coordinator_peak` of memory; each operator of a leaf or keyed
/// stage summed over the counters its fragments or partitions sent (`ends`, by their number), with the highest peak
/// of memory among them. A fragment that ended without counters (an older node) adds nothing.
pub fn counters_of(
    stages: &SpreadStages,
    coordinator: &PlanStats,
    ends: &BTreeMap<u32, Option<RemoteCounters>>,
    coordinator_peak: u64,
) -> AnalyzeCounters {
    let mut counters = AnalyzeCounters::default();
    let at = stages.coordinator();
    for (number, done) in coordinator.all().iter().enumerate() {
        counters.record(at, number, done);
    }
    counters.record_peak(at, coordinator_peak);
    for (stage, numbers) in stages.fragments() {
        for fragment in numbers {
            let Some(Some(remote)) = ends.get(&fragment) else { continue };
            for (number, done) in remote.operators.iter().enumerate() {
                counters.record(stage, number, done);
            }
            counters.record_peak(stage, remote.memory_peak);
        }
    }
    counters
}

/// The stages `plan` runs in when its tables are spread over the ranges of `placement`, as `EXPLAIN` shows them
/// (FR-039): the leaves and keyed stages [`run`] would open, by the same cut ([`instantiate_spread_counted`] with the
/// same decisions of where each table is), and the coordinator's operators. Nothing is opened nor sent.
///
/// # Errors
///
/// What building the plan's operators fails with.
pub fn stages(plan: &PhysicalPlan, placement: &Placement, batch_rows: u32) -> Result<StagedPlan> {
    let mut planned = Planned {
        placement,
        batch_rows,
        stages: SpreadStages::default(),
        next_fragment: 0,
        next_exchange: 0,
    };
    let counted = instantiate_spread_counted(plan, &mut planned, batch_rows)?;
    Ok(planned.stages.plan(counted.operators))
}

/// The leaves of a plan as [`Spread`] would open them, recorded instead: each opens nothing and gives no rows.
struct Planned<'a> {
    placement: &'a Placement,
    batch_rows: u32,
    stages: SpreadStages,
    next_fragment: u32,
    next_exchange: u32,
}

/// An operator of `schema` that gives no rows: what [`Planned`] builds where [`Spread`] would read.
fn nothing(schema: &teseladb_columns::datatypes::SchemaRef) -> Box<dyn Operator> {
    Box::new(BatchSource::new(Rc::clone(schema), Vec::new()))
}

impl Planned<'_> {
    /// A new exchange, numbered as the hub numbers them.
    fn exchange(&mut self) -> u32 {
        let exchange = self.next_exchange;
        self.next_exchange += 1;
        exchange
    }

    /// Records the leaf of `place` whose fragments run `operators`, as [`Spread::open`] opens it.
    fn leaf(&mut self, place: &TablePlace, operators: Vec<OperatorSpec>) {
        let first = self.next_fragment;
        let exchange = self.exchange();
        self.next_fragment += u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
        self.stages.leaf(leaf_stage(place, operators, first, exchange));
    }
}

impl ScanFactory for Planned<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> Result<Box<dyn Operator>> {
        if !spec.ranges.is_empty() {
            let placement = self.placement;
            if let Some((place, fragment)) = placement.seam_fragment(spec, self.batch_rows) {
                self.leaf(place, scan_operators(spec, &fragment));
            }
        }
        Ok(nothing(&spec.schema))
    }
}

impl LeafFactory for Planned<'_> {
    fn place(&self, scan: &ScanSpec) -> Option<(String, i64)> {
        self.placement
            .place_of(&scan.table)
            .map(|place| (place.collection.clone(), place.schema_version))
    }

    fn gather(&mut self, cut: &LeafCut) -> Result<Box<dyn Operator>> {
        let placement = self.placement;
        let place = placement
            .place_of(&cut.scan.table)
            .ok_or_else(|| SqlError::Internal(format!("no ranges of {}", cut.scan.table)))?;
        self.leaf(place, cut.operators.clone());
        Ok(nothing(&cut.schema))
    }

    fn partitions(&self, scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        self.placement.partitions_of(scans)
    }

    fn stage_chains(&self) -> bool {
        self.placement.stage_chains
    }

    fn gather_keyed(&mut self, cut: &KeyedCut) -> Result<Box<dyn Operator>> {
        let out = self.exchange();
        self.keyed(cut, out)?;
        Ok(nothing(&cut.schema))
    }
}

impl Planned<'_> {
    /// Records the keyed stage `cut`, sending through `out`, after what feeds it, numbered as [`Hub::open_tree`]
    /// numbers them: its number.
    fn keyed(&mut self, cut: &KeyedCut, out: u32) -> Result<StageId> {
        let placement = self.placement;
        let mut feeds = Vec::new();
        for input in &cut.inputs {
            let exchange = self.exchange();
            match input {
                KeyedInput::Leaf(leaf) => {
                    let place = placement.place_of(&leaf.scan.table).ok_or_else(|| {
                        SqlError::Internal(format!("no ranges of {}", leaf.scan.table))
                    })?;
                    let first = self.next_fragment;
                    self.next_fragment += u32::try_from(place.ranges.len()).unwrap_or(u32::MAX);
                    let shown = leaf_stage(place, leaf.operators.clone(), first, exchange);
                    feeds.push((StageFeed::Leaf(shown), leaf_exchange(leaf)));
                }
                KeyedInput::Stage(below) => {
                    let id = self.keyed(below, exchange)?;
                    feeds.push((StageFeed::Stage(id), stage_exchange(below)));
                }
            }
        }
        let first = self.next_fragment;
        self.next_fragment += u32::try_from(cut.partitions.len()).unwrap_or(u32::MAX);
        Ok(self.stages.keyed(feeds, cut.partitions.clone(), (cut.operator.clone(), first, out)))
    }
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

impl std::fmt::Debug for SpreadRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpreadRun").field("statement", &self.statement).finish_non_exhaustive()
    }
}

/// Opens `plan` at this coordinator ([`run`]'s first half): its leaf fragments started on the nodes and cores of
/// their ranges, the rest of its operators made with `scans`, nothing driven yet.
///
/// # Errors
///
/// The error of the plan's operators or of the temporary store; the fragments started are then ended.
pub fn open(
    plan: &PhysicalPlan,
    scans: &mut dyn ScanFactory,
    env: &Rc<StatementEnv>,
    (control, temp): (&Control, Option<Arc<TempStore>>),
    placement: &Placement,
    sizes: (u64, u64),
) -> Result<SpreadRun> {
    let opening = Opening { control, temp, placement, sizes, counted: false };
    open_in(plan, scans, env, opening)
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

/// [`open`], as `opening` says.
fn open_in(
    plan: &PhysicalPlan,
    scans: &mut dyn ScanFactory,
    env: &Rc<StatementEnv>,
    opening: Opening<'_>,
) -> Result<SpreadRun> {
    let Opening { control, temp, placement, sizes: (seed, credit), counted } = opening;
    // The coordinator's node in the id: the nodes accept the end of the whole statement only from it.
    let statement = sql_exchange::statement_id(placement.me, seed);
    let mut inbox = Inbox::open().map_err(|e| SqlError::Internal(e.to_string()))?;
    inbox.listen(Endpoint::Coordinator { statement });
    let opener = Rc::new(Opener {
        placement: placement.clone(),
        statement: StatementSpec {
            now_micros: env.now_micros(),
            seed: env.seed(),
            zone: env.time_zone().map(str::to_owned),
            replica: placement.replica,
            analyze: counted,
        },
        client_batch_rows: env
            .client_batch_rows
            .map(|rows| u32::try_from(rows).unwrap_or(u32::MAX)),
        deadline_ms: deadline_ms(control),
        credit,
    });
    let hub = Rc::new(RefCell::new(Hub {
        me: placement.me,
        statement,
        inbox,
        coordination: Coordination::new(statement),
        receivers: BTreeMap::new(),
        senders: BTreeMap::new(),
        next_exchange: 0,
        keyed: BTreeMap::new(),
        next_fragment: 0,
        opener: Some(Rc::clone(&opener)),
        trees: Vec::new(),
        credit: u32::try_from(credit).unwrap_or(u32::MAX),
        failed: None,
        starved: false,
        peers: Watch::default(),
        lost: BTreeSet::new(),
        routes: placement.routes.clone(),
        starts: BTreeMap::new(),
        prefer: placement.prefer.clone(),
        ends: BTreeMap::new(),
        filters: BTreeMap::new(),
        keyed_bounds: Vec::new(),
        learners: placement.learners.clone(),
        aliases: BTreeMap::new(),
    }));
    let mut spread = Spread {
        local: scans,
        placement,
        hub: Rc::clone(&hub),
        opener,
        batch_rows: u32::try_from(env.batch_rows).unwrap_or(u32::MAX),
        stages: counted.then(SpreadStages::default),
        last_leaves: None,
        last_tree: None,
    };
    let batch_rows = spread.batch_rows;
    let built = if counted {
        instantiate_spread_counted(plan, &mut spread, batch_rows)
            .map(|built| (built.root, Some(built.stats)))
    } else {
        instantiate_spread(plan, &mut spread, batch_rows).map(|root| (root, None))
    };
    let recorded = spread.stages.take();
    let opened = built.and_then(|(root, stats)| {
        // The statement's store opens here, in its engine thread, which may wait for the shard's executor.
        let disk: Option<Box<dyn Disk>> = match &temp {
            Some(t) => {
                Some(ShardSpillDisk::new(t.root().to_path_buf()).disk().map_err(|e| {
                    SqlError::Internal(format!("the temporary store: {}", e.message))
                })?)
            }
            None => None,
        };
        Ok((root, stats, disk))
    });
    let (root, stats, disk) = match opened {
        Ok(parts) => parts,
        Err(error) => {
            hub.borrow_mut().end(end_reason(Some(&error)));
            sql_exchange::forget(statement);
            return Err(error);
        }
    };
    Ok(SpreadRun {
        root,
        env: Rc::clone(env),
        hub,
        statement,
        stepper: Stepper::new(),
        spill: SqlSpill::new(temp),
        disk,
        ended: false,
        counting: stats.zip(recorded).map(|(stats, stages)| Counting { stats, stages }),
    })
}

/// How the fragments of a statement learn its end: done, or failed with `error`.
fn end_reason(error: Option<&SqlError>) -> SqlEndReason {
    match error {
        None => SqlEndReason::Done,
        Some(error) => SqlEndReason::Error {
            code: teseladb_sqlexec::error::code_of(error)
                .unwrap_or(teseladb_sqlexec::error::INTERNAL_ERROR),
            message: error.to_string(),
        },
    }
}

impl SpreadRun {
    /// The schema of its result.
    #[must_use]
    pub fn schema(&self) -> teseladb_columns::datatypes::SchemaRef {
        self.root.op().schema()
    }

    /// Every batch it gives, to its end ([`SpreadRun::next_batch`] until `None`).
    fn all(&mut self, control: &Control, options: StepOptions) -> Result<Vec<Batch>> {
        let mut out = Vec::new();
        while let Some(batch) = self.next_batch(control, options)? {
            out.push(batch);
        }
        Ok(out)
    }

    /// Waits, at most [`ENDS_WAIT`] and while the statement lives, until every fragment and partition it opened told
    /// its end: their counters come in it.
    fn wait_for_ends(&mut self, control: &Control) {
        let until = Instant::now() + ENDS_WAIT;
        loop {
            // Every fragment and partition it still follows ended: those of an abandoned opening of a keyed cut are
            // followed no more and never send their end (FR-055).
            let ended = !matches!(self.hub.borrow().coordination.verdict(), Verdict::Running);
            if ended || Instant::now() >= until || control.check().is_err() {
                return;
            }
            self.hub.borrow_mut().wait();
        }
    }

    /// What `EXPLAIN ANALYZE` shows of it ([`counters_of`]); nothing when it did not count.
    fn counters(&self) -> AnalyzeCounters {
        let Some(counting) = &self.counting else { return AnalyzeCounters::default() };
        let hub = self.hub.borrow();
        let peak = u64::try_from(self.env.memory.peak()).unwrap_or(u64::MAX);
        // A keyed cut opened again counts under its stages as the opening that finished counted.
        let ends = ends_by_first_opening(&hub.ends, &hub.aliases);
        counters_of(&counting.stages, &counting.stats, &ends, peak)
    }

    /// Drives the plan in this engine thread until its root gives a batch (`Some`) or ends (`None`), parking on the
    /// statement's inbox while its receivers wait. Its operators spill to the node's temporary store through the
    /// shard's executor, which the thread waits for parked (FR-035).
    ///
    /// # Errors
    ///
    /// The error an operator or a fragment failed with; the statement's kill or deadline.
    pub fn next_batch(&mut self, control: &Control, options: StepOptions) -> Result<Option<Batch>> {
        loop {
            control.check()?;
            let mut budget = Budget::new(options.units());
            let operator = self.stepper.operator(&self.root);
            let start = Instant::now();
            let (spill, disk) = (&mut self.spill, &mut self.disk);
            let advanced =
                self.stepper.advance(&mut self.root, &self.env, &mut budget, &mut |request| {
                    if let IoRequest::SpillWrite { chunk, .. } = &request {
                        metrics::spilled(operator, chunk.len() as u64);
                    }
                    sql_spill::execute_in(&mut *spill, disk.as_deref_mut(), request)
                })?;
            let elapsed = start.elapsed();
            if self.counting.is_some() {
                // The step's time goes to the operator that took it, under `EXPLAIN ANALYZE` (FR-039).
                let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
                self.stepper.charge(&self.root, micros);
            }
            metrics::step(operator, elapsed, options.budget);
            let given = match advanced {
                Advance::Batch(batch) => Some(batch),
                Advance::Done => return Ok(None),
                Advance::Stepped(_) => None,
            };
            let starved = std::mem::replace(&mut self.hub.borrow_mut().starved, false);
            if starved {
                self.hub.borrow_mut().wait();
            } else {
                wait::yield_if_asked();
            }
            if let Some(batch) = given {
                return Ok(Some(batch));
            }
        }
    }

    /// Ends the statement: its fragments learn it ended well, or failed with `error`, and its spill files go.
    pub fn finish(mut self, error: Option<&SqlError>) {
        self.end(end_reason(error));
    }

    fn end(&mut self, reason: SqlEndReason) {
        if std::mem::replace(&mut self.ended, true) {
            return;
        }
        self.hub.borrow_mut().end(reason);
        sql_exchange::forget(self.statement);
        match self.disk.as_mut() {
            Some(disk) => sql_spill::clear(&mut self.spill, &mut **disk),
            None => drop(self.spill.clear()),
        }
    }
}

impl Drop for SpreadRun {
    fn drop(&mut self) {
        // A cursor that let it go before its end: killed, timed out or failed.
        self.end(SqlEndReason::Cancelled);
    }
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
}
