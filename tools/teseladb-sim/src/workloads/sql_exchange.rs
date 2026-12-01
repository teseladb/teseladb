//! The `sql-exchange` workload (025 FR-044, FR-046, FR-052, FR-088, SC-013, T115): statements spread over the
//! ranges of a collection, their leaf fragments and keyed stages sending their batches through the exchange
//! (`teseladb_sqlexec::exchange`'s senders and receivers, with their credit and attempts) over the simulator's
//! network, with its losses and partitions, and with nodes that die in the middle of an attempt.
//!
//! Every frame and every credit travels with the network's latency, and the senders of an exchange run at the same
//! time. A line (one attempt of one sender to one partition, and its credit back) keeps its order, as the one
//! connection it runs on does; frames of different lines overtake each other. An attempt dies when one of its frames
//! or credits is lost (the connection breaks) or when its node dies at a drawn frame. What it sent before is still on
//! the wire and arrives later, also after its next attempt started. The coordinator notices the death after a drawn
//! delay and runs the fragment again on the next node, and the receivers learn it as the node does:
//!
//! - a gather to the coordinator (`sql_dist`): the coordinator's receiver ends the old attempts and grants the new
//!   one (`ExchangeReceiver::next_attempt`), and that grant travels to the new attempt's node;
//! - the partitions of a keyed stage (`sql_stage`): the coordinator grants each partition's first credit with the
//!   fragment, and each partition ends the older attempts of a sender when the first frame of a newer one reaches it.
//!
//! The statement must give the rows one core gives (`sql_equivalence`), or end with a retryable error after its
//! attempts; a receiver that refuses a frame, a grant for another attempt than the coordinator runs, or an exchange
//! that stalls, is a violation. The network's duplicates are not carried: a connection does not deliver a frame
//! twice, and a copy over a new connection is a frame of an attempt that ended, which the late frames already cover.
//!
//! It catches the variants of the exchange: a sender that loses a batch (`sql_exchange_loses_batch`: the receiver
//! sees a frame out of order), a receiver that ignores the credit it owes (`sql_receiver_ignores_credit`: the
//! senders stall) and a chunk applied twice after a retry (`sql_chunk_applied_twice`: rows twice).
//!
//! The mechanisms added since (lanes R3, R7 and EX) run here too:
//!
//! - liveness (025 FR-025, FR-055): a node that dies hangs with its sockets open, and every attempt on it dies with
//!   it; the coordinator hears of the loss once and places each next attempt with the node's own choice
//!   (`teseladb_sqlexec::attempt_node::next_attempt_node`) over a routing table that may still name the dead node as
//!   the range's leader. An attempt sent to a node the exchange lost would never answer: the exchange stalls. A node
//!   that runs a partition of the exchange, and the coordinator's, do not die (a partition's node lost fails the
//!   statement retryably in the node, `Coordination::node_down`); there the attempt's own thread fails instead.
//!   Variant `sql_retry_on_lost_node`.
//! - joins with a small build side (lane R7): a second table, `d`, small enough to go whole to every partition
//!   (`Partitioning::Broadcast`) while each probe fragment sends its rows to the partition on its own core
//!   (`keyed::resolve_local`, `Partitioning::To`). Variant `sql_broadcast_to_one_partition`.
//! - top-k aggregations whose partial halves keep only their candidates (lane R7), from the `sql` workload's family
//!   of groups ordered by their `max` under a limit. Variant `sql_partial_topk_drops_candidate`.
//! - `EXPLAIN ANALYZE` (FR-039): some statements count their coordinator's, fragments' and partitions' operators as
//!   the node does under it; the rows must not change, and each counted fragment's top operator must count the rows
//!   it gave. Variant `sql_analyze_changes_rows`.
//! - the remote side of liveness (FR-025): now and then the coordinator's node is lost in the middle of an exchange
//!   and hangs; each other live node notices it within `NOTICE_MICROS` and its fragments and partitions end as the
//!   node decides (`teseladb_sqlexec::remote_end`), letting go of their senders, credit, frames and batches. Once
//!   nothing travels any more (every notice came), whatever a live node still holds of the statement is a leak for
//!   the checker `sql_resources`; the statement itself has no answer to check. Variant
//!   `sql_fragment_outlives_coordinator`.
//! - chained keyed stages (lane STG, 025 FR-043, protocol 9): in most turns the cluster reads them
//!   (`LeafFactory::stage_chains`) and some statements are an aggregation over a join, a join over an aggregation
//!   or `NOT IN` against a small table whose groups are sometimes null; the partitions of a stage that feeds another
//!   send to it through the network as leaves do (by hash, to the partition of their own place, or everywhere), and
//!   the build side of `NOT IN` sends its null keys and a row of each batch to every partition. The other turns cut
//!   as a cluster with a node of the build before. Variant `sql_chained_stage_loses_partition`.
//!
//! Lane SIM1 added:
//!
//! - the protocol gates (025 FR-043, FR-056): each turn's cluster may hold a node of the build before that just
//!   joined (it speaks protocol 7 or 8 and may not have recorded it yet) and a node of this build that just started
//!   (nothing recorded yet). The gates are the node's rule (`teseladb_sqlexec::gates`): a statement is refused unless
//!   every node recorded the SQL frames, and the cut is the build before's unless every node recorded chained stages.
//!   A fragment or partition sent to a node that does not read it is a violation. Variant
//!   `sql_gate_counts_unrecorded_nodes`.
//! - chunk ends only where rows went (FR-046): a partition that gets the end of a chunk of an attempt it got no row of
//!   is a violation, and one that misses the end of a chunk it got rows of stays short of them. Variant
//!   `sql_chunk_end_skipped`.
//! - cuts of keyed stages opened top-down (`keyed::opening::opening_order`, the coordinator's): each cut, numbered as
//!   the coordinator numbers it, is opened against the nodes' routers, and a sender's first frame that reaches its
//!   node before its receiver listens is a violation. Some cuts are opened again (FR-055) without a node of their
//!   partitions that fell before any row reached the coordinator: its partitions move in turn to those left
//!   (`keyed::opening::moved_partitions`), with stage-to-stage exchanges, and nothing more runs on it. Variant
//!   `sql_open_bottom_up`.
//! - a share of hash joins under tiny limits (module `join_spill`).

mod join_spill;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef};
use teseladb_columns::record_batch::{RecordBatch, RecordBatchOptions};
use teseladb_raftlog::Completions;
use teseladb_sqlexec::attempt_node::next_attempt_node;
use teseladb_sqlexec::driver::{Driver, Node, PlanStats};
use teseladb_sqlexec::exchange::{
    BatchFrame, CreditFrame, ExchangeReceiver, ExchangeSender, Partitioning,
};
use teseladb_sqlexec::fragment::{ExprSpec, FragmentSpec, OutKind, OutSpec};
use teseladb_sqlexec::fragment_expr::node_functions;
use teseladb_sqlexec::fragment_plan::{fragment_operators, read_schema};
use teseladb_sqlexec::gates::every_node_at_least;
use teseladb_sqlexec::keyed::opening::{Feed, OpenStep, Shape, moved_partitions, opening_order};
use teseladb_sqlexec::keyed::{
    KeyedCut, KeyedInput, input_schema, resolve_local, resolve_stage_local, stage_operators,
};
use teseladb_sqlexec::leaf::{
    LeafCut, LeafFactory, instantiate_spread, instantiate_spread_counted,
};
use teseladb_sqlexec::memory::{MemoryCatalogue, Scans};
use teseladb_sqlexec::operator::{Operator, StatementEnv};
use teseladb_sqlexec::physical_planner::{ScanFactory, ScanSpec};
use teseladb_sqlexec::remote_end::ends_without_coordinator;
use teseladb_sqlexec::source::BatchSource;
use teseladb_sqlexec::stage::RangeInfo;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result as SqlResult, SqlError};
use teseladb_types::Nanos;

use crate::checkers::Violation;
use crate::checkers::sql_equivalence::{CHECKER, compare, sql_rows};
use crate::checkers::sql_resources::{self, Held};
use crate::workloads::Workload;
use crate::workloads::sql::{batch, documents, ranges, schema, statement};
use crate::world::{Event, World};

/// Clients drawing statements.
const CLIENTS: u32 = 3;
/// Attempts of a sender before its statement ends with a retryable error (`sql_fragments::MAX_ATTEMPTS`).
const MAX_ATTEMPTS: u8 = 3;
/// The credit of every receiver, small so that senders wait for it.
const CREDIT: u64 = 512;
/// The chance that the node of an attempt dies while it sends.
const DEATH: f64 = 0.25;
/// The most the coordinator takes to notice that an attempt died, in microseconds: about the network's usual
/// latency, so that the late frames of the dead attempt land before and after its next attempt starts.
const NOTICE_MICROS: u64 = 1_000;
/// The seed of the statement's hash partitions.
const SEED: u64 = 0x5157_0115;
/// The instant of the statements, in microseconds since 1970.
const EPOCH_MICROS: i64 = 1_700_000_000_000_000;
/// The chance that the routing table still names the node of the attempt that failed as its range's leader.
const STALE_ROUTE: f64 = 0.5;
/// The share of statements that join the collection with the small table `d`.
const JOINS: f64 = 0.35;
/// The share of statements counted as under `EXPLAIN ANALYZE`.
const ANALYZE: f64 = 0.3;
/// The chance that the coordinator's node is lost during an exchange.
const COORDINATOR_LOSS: f64 = 0.04;
/// How long after an exchange starts its coordinator's node may be lost, in microseconds.
const LOSS_MICROS: u64 = 3_000;
/// Rows of the small table `d` at most.
const MAX_SMALL_ROWS: u64 = 6;
/// The join of the collection with the small table: `d` is the build side, small enough to be broadcast.
const JOIN: &str = "SELECT _id, n, dw FROM c JOIN d ON g = dg ORDER BY _id, dw";
/// The share of turns whose cluster reads chained keyed stages (protocol 9, `LeafFactory::stage_chains`); the others
/// cut as a cluster with a node of the build before does.
const CHAINS: f64 = 0.7;
/// The share of statements drawn from [`CHAINED`].
const CHAINED_SHARE: f64 = 0.35;
/// The chance that a row of `d` has no group: the build side of `NOT IN` then holds a null key.
const NULL_GROUP: f64 = 0.15;
/// The share of client turns that run a hash join under a tiny limit ([`join_spill`]) instead of a statement.
const JOIN_SPILL: f64 = 0.12;
/// The protocols of the SQL frames and of chained keyed stages (`teseladb_io::peer`).
const SQL_FRAMES: u16 = 8;
const STAGE_CHAINS: u16 = 9;
/// The chance that a node of the build before just joined the turn's cluster (protocol 7 or 8), and that a node of
/// this build just started; either may not have recorded its versions in Group 0 yet.
const OLD_JOINED: f64 = 0.15;
const JUST_STARTED: f64 = 0.2;
/// The chance that a node running partitions of a keyed cut falls before any row of the cut reached the coordinator,
/// which then opens the whole cut again on the partitions left (FR-055).
const REOPEN: f64 = 0.25;
/// Statements whose plan has keyed stages fed by keyed stages when the cluster reads them (025 FR-043): an
/// aggregation over a join, a join over an aggregation, and `NOT IN` (a null-aware anti join spread by key, its build
/// side's null keys sent to every partition).
const CHAINED: [&str; 3] = [
    "SELECT g, count(*) AS k, sum(dw) AS s FROM c JOIN d ON g = dg GROUP BY g ORDER BY g",
    "SELECT t.g, t.k, dw FROM (SELECT g, count(*) AS k FROM c GROUP BY g) AS t JOIN d ON t.g = dg \
     ORDER BY t.g, dw",
    "SELECT _id FROM c WHERE g NOT IN (SELECT dg FROM d) ORDER BY _id",
];

/// How an exchange ended when it did not give its rows.
#[derive(Debug, Clone)]
enum Outcome {
    /// A sender used its attempts: the statement ends with a retryable error, which is right under faults.
    Retryable,
    /// The exchange broke: a receiver refused a frame, or it stalled.
    Broken(String),
    /// The coordinator's node was lost and every live node let go of what the statement held there: the statement
    /// has no answer to check, which is right.
    Orphaned,
    /// The coordinator's node was lost and a live node still holds part of the statement once the bound passed
    /// (`sql_resources`).
    Leaked(String),
}

/// The `sql-exchange` workload.
#[derive(Debug, Default)]
pub struct SqlExchange {
    /// The nodes of the simulated cluster, which the fragments and the partitions run on.
    nodes: u32,
    /// Statements whose rows were checked.
    checked: u64,
    /// Statements that ended retryably.
    retried_out: u64,
    /// Statements whose coordinator's node was lost, with nothing left of them on the live nodes.
    orphaned: u64,
    /// What the exchanges went through, over every statement.
    seen: Seen,
    /// Hash joins run under a tiny limit against the same join without one ([`join_spill`]), and those that spilled.
    joins_checked: u64,
    joins_spilled: u64,
    /// Statements refused because a node did not record that it reads the SQL frames.
    refused: u64,
    /// The first violation.
    failed: Option<Violation>,
}

impl SqlExchange {
    /// A new workload (it runs no cluster: the exchange runs over the simulated network between drawn nodes).
    pub fn boxed(nodes: u32, _cores: u16) -> Box<dyn Workload> {
        Box::new(SqlExchange { nodes: nodes.max(1), ..SqlExchange::default() })
    }

    fn fail(&mut self, detail: String) {
        self.fail_by(CHECKER, detail);
    }

    fn fail_by(&mut self, checker: &'static str, detail: String) {
        if self.failed.is_none() {
            self.failed = Some(Violation::safety(checker, detail));
        }
    }

    fn next_turn(w: &mut World, client: u32) {
        let at = w.now() + Nanos::from_millis(w.rng.range(20, 80));
        w.schedule(at, Event::Client { client });
    }

    /// One turn: a statement spread over the network against the same statement on one core.
    fn turn(&mut self, w: &mut World) {
        let nodes = self.nodes.max(1);
        let docs = documents(w);
        let cuts = ranges(w, docs.len());
        let small = small_rows(w);
        let small_cuts = ranges(w, small.len());
        let sql = if w.rng.chance(CHAINED_SHARE) {
            CHAINED[w.rng.range(0, CHAINED.len() as u64) as usize].to_owned()
        } else if w.rng.chance(JOINS) {
            JOIN.to_owned()
        } else {
            statement(w).sql
        };
        // The gates read what each node recorded in Group 0 (`teseladb_sqlexec::gates`, the node's own rule); a turn
        // whose cluster does not read the SQL frames refuses the statement, and one whose cluster does not read
        // chained stages cuts as a cluster with a node of the build before.
        let versions = Versions::draw(w, nodes);
        if !every_node_at_least(versions.recorded.iter().copied(), SQL_FRAMES) {
            self.refused += 1;
            return;
        }
        let chains = w.rng.chance(CHAINS)
            && every_node_at_least(versions.recorded.iter().copied(), STAGE_CHAINS);
        let analyze = w.rng.chance(ANALYZE);
        let partitions = w.rng.range(2, 5) as u32;
        let chunk_rows = w.rng.range(1, 4) as usize;
        let now = EPOCH_MICROS + (w.now().as_nanos() / 1_000) as i64;
        let (parts, infos) = match table_ranges(&docs, &cuts, nodes, 1, batch) {
            Ok(table) => table,
            Err(error) => return self.fail(error),
        };
        let (small_parts, small_infos) =
            match table_ranges(&small, &small_cuts, nodes, 101, small_batch) {
                Ok(table) => table,
                Err(error) => return self.fail(error),
            };
        let catalogue = MemoryCatalogue::new()
            .with_table("c", schema(), parts.clone(), infos)
            .with_table("d", small_schema(), small_parts.clone(), small_infos);
        let env = StatementEnv::new(now, 7, MemoryAccount::new(1 << 30));
        let want = match catalogue.run_in(&sql, None, &env) {
            Ok((batches, _)) => sql_rows(&batches),
            Err(error) => Err(format!("{sql}: {error}")),
        };
        let want = match want {
            Ok(want) => want,
            Err(error) => return self.fail(error),
        };
        let plan = match catalogue.physical(&sql) {
            Ok(plan) => plan,
            Err(error) => return self.fail(format!("{sql}: {error}")),
        };
        let mut spread = Spread {
            w,
            catalogue: &catalogue,
            tables: BTreeMap::from([("c".to_owned(), parts), ("d".to_owned(), small_parts)]),
            partitions: (0..partitions).map(|p| (p % nodes, p)).collect(),
            nodes,
            chunk_rows,
            now,
            analyze,
            chains,
            old: versions.old,
            lost_node: None,
            next_exchange: 0,
            next_sender: 0,
            outcome: None,
            seen: Seen::default(),
        };
        // Under `EXPLAIN ANALYZE` the coordinator counts its operators as the node does.
        let got = if analyze {
            spread.seen.counted += 1;
            instantiate_spread_counted(&plan, &mut spread, 1024).and_then(|counted| {
                let mut root = counted.root;
                Driver::with_units(&env, 97).run(&mut root)
            })
        } else {
            instantiate_spread(&plan, &mut spread, 1024)
                .and_then(|mut root| Driver::with_units(&env, 97).run(&mut root))
        };
        self.seen.add(&spread.seen);
        match (spread.outcome.take(), got) {
            (Some(Outcome::Retryable), _) => self.retried_out += 1,
            (Some(Outcome::Orphaned), _) => self.orphaned += 1,
            (Some(Outcome::Leaked(detail)), _) => {
                self.fail_by(sql_resources::CHECKER, format!("{sql}: {detail}"));
            }
            (Some(Outcome::Broken(detail)), _) => self.fail(format!("{sql}: {detail}")),
            (None, Err(error)) => self.fail(format!("{sql}: {error}")),
            (None, Ok(batches)) => {
                self.checked += 1;
                match sql_rows(&batches) {
                    Ok(got) => {
                        if let Err(detail) = compare(&sql, &got, &want) {
                            self.fail(detail);
                        }
                    }
                    Err(error) => self.fail(error),
                }
            }
        }
    }
}

/// What the nodes of a turn's cluster speak and what they recorded of it in Group 0.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Versions {
    /// The protocol each node recorded, `None` for one that recorded nothing yet.
    recorded: Vec<Option<u16>>,
    /// A node of the build before that joined, and the protocol it really speaks.
    old: Option<(u32, u16)>,
}

impl Versions {
    /// The cluster of `nodes` nodes of a turn: every node of this build recorded its protocol, but now and then a
    /// node of the build before just joined (it may have recorded its own protocol or nothing yet) and a node of this
    /// build just started (nothing recorded yet). The coordinator's node is of this build.
    fn draw(w: &mut World, nodes: u32) -> Versions {
        let count = nodes.max(1) as usize;
        let mut recorded = vec![Some(STAGE_CHAINS); count];
        let mut old = None;
        if count > 1 && w.rng.chance(OLD_JOINED) {
            let node = 1 + w.rng.below(count - 1);
            let real = if w.rng.chance(0.5) { SQL_FRAMES } else { SQL_FRAMES - 1 };
            recorded[node] = w.rng.chance(0.5).then_some(real);
            old = Some((node as u32, real));
        }
        if w.rng.chance(JUST_STARTED) {
            let node = w.rng.below(count);
            if old.is_none_or(|(o, _)| o as usize != node) {
                recorded[node] = None;
            }
        }
        Versions { recorded, old }
    }
}

/// The rows of the small table `d`: a group of the collection (or one it lacks, or none) and a weight.
fn small_rows(w: &mut World) -> Vec<(Option<String>, i64)> {
    let rows = w.rng.range(1, MAX_SMALL_ROWS + 1);
    (0..rows)
        .map(|_| {
            let group = ["a", "b", "c", "z"][w.rng.range(0, 4) as usize];
            let group = (!w.rng.chance(NULL_GROUP)).then(|| group.to_owned());
            (group, w.rng.range(0, 50) as i64)
        })
        .collect()
}

/// The schema of the small table `d`; its names differ from the collection's, as a keyed join needs.
fn small_schema() -> SchemaRef {
    Rc::new(Schema::new(vec![
        Field::new("dg", DataType::Utf8, true),
        Field::new("dw", DataType::Int64, true),
    ]))
}

/// The rows `rows` of `d` as a batch of [`small_schema`].
fn small_batch(rows: &[(Option<String>, i64)]) -> Result<RecordBatch, String> {
    let columns: Vec<ArrayRef> = vec![
        Rc::new(StringArray::from_iter(rows.iter().map(|(group, _)| group.clone()))),
        Rc::new(Int64Array::from_iter_values(rows.iter().map(|(_, weight)| *weight))),
    ];
    RecordBatch::try_new(small_schema(), columns).map_err(|error| format!("a batch of d: {error}"))
}

/// The ranges of a table of `rows` cut at `cuts`, as batches made by `batch`, and their statistics: range `i` is
/// numbered `first + i` and led by node `i` modulo `nodes`.
fn table_ranges<T>(
    rows: &[T],
    cuts: &[usize],
    nodes: u32,
    first: u64,
    batch: impl Fn(&[T]) -> Result<RecordBatch, String>,
) -> Result<(Vec<RecordBatch>, Vec<RangeInfo>), String> {
    let mut parts = Vec::with_capacity(cuts.len());
    let mut infos = Vec::with_capacity(cuts.len());
    let mut from = 0;
    for (index, &to) in cuts.iter().enumerate() {
        let range = &rows[from..to.max(from)];
        parts.push(batch(range)?);
        // The rows of each range, as the leaders count them: the planner chooses the build side with them.
        infos.push(RangeInfo {
            id: first + index as u64,
            node: index as u32 % nodes,
            rows: range.len() as u64,
        });
        from = to.max(from);
    }
    Ok((parts, infos))
}

/// The statement's leaves and keyed stages, their batches carried by the exchange over the simulated network.
struct Spread<'a> {
    w: &'a mut World,
    catalogue: &'a MemoryCatalogue,
    /// The rows of each range of each table, with every column of the table.
    tables: BTreeMap<String, Vec<RecordBatch>>,
    partitions: Vec<(u32, u32)>,
    /// The rows of each chunk a sender sends.
    chunk_rows: usize,
    now: i64,
    /// The statement counts its operators, as under `EXPLAIN ANALYZE`.
    analyze: bool,
    /// Every node of the turn's cluster reads chained keyed stages.
    chains: bool,
    /// A node of the build before in the turn's cluster, and the protocol it speaks: it must never be sent what it
    /// does not read.
    old: Option<(u32, u16)>,
    /// The node a keyed cut was opened again without (it fell): nothing more runs there.
    lost_node: Option<u32>,
    next_exchange: u32,
    next_sender: u32,
    outcome: Option<Outcome>,
    nodes: u32,
    /// What this statement's exchanges went through.
    seen: Seen,
}

/// What the exchanges went through: the faults the workload must reach for its check to mean something.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Seen {
    /// Attempts run again after one died.
    retries: u64,
    /// Frames that reached their partition after their sender's next attempt started.
    late_frames: u64,
    /// Frames that reached their partition before a frame sent earlier on another line.
    overtaken: u64,
    /// Nodes that died (and hung) in the middle of an exchange.
    deaths: u64,
    /// Next attempts placed while the routing table still named a lost node as the range's leader.
    stale_routes: u64,
    /// Exchanges whose senders broadcast a build side.
    broadcasts: u64,
    /// Exchanges whose senders sent every row to the partition on their own core.
    locals: u64,
    /// Statements, fragments and partitions counted as under `EXPLAIN ANALYZE`.
    counted: u64,
    /// Exchanges whose coordinator's node was lost.
    coordinators_lost: u64,
    /// Fragments and partitions that ended on a live node because it lost their coordinator's.
    ended_remotely: u64,
    /// Exchanges whose senders were the partitions of a keyed stage feeding another.
    chained: u64,
    /// Exchanges whose senders sent the build side of `NOT IN` by key, null keys to every partition.
    null_aware: u64,
    /// Chunk-end marks that reached a partition, each after rows of its chunk there.
    chunk_marks: u64,
    /// Cuts of keyed stages whose opening order was checked, and cuts opened again without a fallen node.
    openings: u64,
    reopened: u64,
}

impl Seen {
    fn add(&mut self, other: &Seen) {
        self.chunk_marks += other.chunk_marks;
        self.openings += other.openings;
        self.reopened += other.reopened;
        self.retries += other.retries;
        self.late_frames += other.late_frames;
        self.overtaken += other.overtaken;
        self.deaths += other.deaths;
        self.stale_routes += other.stale_routes;
        self.broadcasts += other.broadcasts;
        self.locals += other.locals;
        self.counted += other.counted;
        self.coordinators_lost += other.coordinators_lost;
        self.ended_remotely += other.ended_remotely;
        self.chained += other.chained;
        self.null_aware += other.null_aware;
    }
}

/// What the exchange carries on the simulated network, and the coordinator's own timer.
#[derive(Debug)]
enum Wire {
    /// A batch frame of an attempt of a sender, to its partition, with the order it was sent in.
    Batch { partition: usize, frame: BatchFrame, sent: u64 },
    /// Credit of a partition, back to an attempt of a sender.
    Credit { partition: usize, credit: CreditFrame },
    /// The coordinator noticed that the attempt of the sender at `index` died and runs it again.
    Retry { index: usize },
    /// The coordinator's node is lost: it hangs with its connections open.
    CoordinatorLost,
    /// Node `node` noticed that it lost the coordinator's node (a link that broke, or a peer that fell silent).
    Noticed { node: u32 },
}

/// How the receivers of an exchange learn that a sender runs again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retries {
    /// A gather to the coordinator: its receiver ends the old attempts and grants the new one.
    Coordinator,
    /// The partitions of a keyed stage: each ends the older attempts of a sender at the first frame of a newer one.
    Partitions,
}

/// One sender of an exchange and its running attempt.
struct Running {
    /// The sender's number in the statement.
    sender: u32,
    /// The attempt that runs, from 1 (0 before the first).
    attempt: u8,
    /// The node the attempt runs on.
    node: u32,
    /// The attempt's sender; `None` while the attempt is dead and once it sent everything.
    out: Option<ExchangeSender>,
    /// The next chunk the attempt takes.
    next_chunk: usize,
    /// The attempt took every chunk and marked its end.
    finished: bool,
    /// The frame before which the attempt's node dies, if it dies.
    dies_at: Option<u64>,
    /// The frames the attempt sent.
    sent: u64,
    /// The attempt sent every frame.
    done: bool,
}

/// One exchange while its frames travel: its receivers, what is on the wire and its senders' attempts.
struct Flow {
    exchange: u32,
    first: u32,
    /// How each sender sends, by its index.
    kinds: Vec<Partitioning>,
    /// The nodes the exchange lost: no next attempt goes there (a lost node's attempt never answers).
    lost: BTreeSet<u32>,
    /// The coordinator's node was lost: it hangs, its receivers take nothing more and it runs no next attempt.
    coordinator_lost: bool,
    /// The partitions whose node noticed the coordinator's loss and let go of them: what reaches them is dropped.
    released: BTreeSet<usize>,
    /// The nodes that died and hang: an attempt sent there never runs and nothing tells the coordinator.
    dead: BTreeSet<u32>,
    schema: SchemaRef,
    retries: Retries,
    receivers: Vec<ExchangeReceiver>,
    /// What travels, by arrival instant and then by the order it was put on the wire.
    wire: BTreeMap<(Nanos, u64), Wire>,
    /// Messages put on the wire so far.
    order: u64,
    /// The instant of the message being handled.
    clock: Nanos,
    /// The arrival of the last message of each line (sender, attempt, partition, whether it is credit): a line runs
    /// on one connection and keeps its order.
    lines: BTreeMap<(u32, u8, usize, bool), Nanos>,
    /// The newest attempt of each sender each partition saw (`Retries::Partitions`), by (partition, sender).
    newest: BTreeMap<(usize, u32), u8>,
    /// The order of the last batch frame that reached each partition.
    last_arrival: BTreeMap<usize, u64>,
    /// The chunks of each attempt of each sender a partition got rows of, by (sender, attempt, partition, chunk).
    rows_of: BTreeSet<(u32, u8, usize, u32)>,
    runs: Vec<Running>,
}

impl Flow {
    /// The index of `sender` among the exchange's senders.
    fn index(&self, sender: u32) -> Option<usize> {
        let index = sender.checked_sub(self.first)? as usize;
        (index < self.runs.len()).then_some(index)
    }

    /// Puts `wire` on the wire at `at`.
    fn put(&mut self, at: Nanos, wire: Wire) {
        self.order += 1;
        self.wire.insert((at, self.order), wire);
    }
}

/// `batch` with `schema`, as a receiver decodes it.
fn with_schema(batch: &RecordBatch, schema: &SchemaRef) -> SqlResult<RecordBatch> {
    let options = RecordBatchOptions::new().with_row_count(Some(batch.num_rows()));
    Ok(RecordBatch::try_new_with_options(Rc::clone(schema), batch.columns().to_vec(), &options)?)
}

/// Whether the top operator of a tree counted with `Node::counted(stats, 0)` counted the rows the tree gave: the
/// counters of `EXPLAIN ANALYZE` (FR-039).
fn check_counted(stats: &PlanStats, given: &[RecordBatch], what: &str) -> SqlResult<()> {
    let rows: usize = given.iter().map(RecordBatch::num_rows).sum();
    let counted = stats.get(0).rows;
    if counted == rows as u64 {
        return Ok(());
    }
    Err(SqlError::Execution(format!("{what} gave {rows} rows and its counters say {counted}")))
}

/// The places in `schema` of the hash keys `keys`, each a column.
fn key_columns(keys: &[ExprSpec], schema: &SchemaRef) -> SqlResult<Vec<usize>> {
    keys.iter()
        .map(|key| match key {
            ExprSpec::Column(name) => Ok(schema.index_of(name)?),
            _ => Err(SqlError::Plan("a key that is not a column".into())),
        })
        .collect()
}

/// How partition `partition` of a keyed stage that sends with `out` batches of `schema` sends them to the next stage:
/// a local exchange to the partition of its own place, as the coordinator resolves it (`keyed::resolve_stage_local`).
fn stage_partitioning(
    out: &OutSpec,
    partition: usize,
    schema: &SchemaRef,
) -> SqlResult<Partitioning> {
    let place = u32::try_from(partition).unwrap_or(u32::MAX);
    Ok(match resolve_stage_local(out, place) {
        OutKind::Hash => Partitioning::Hash { keys: key_columns(&out.keys, schema)? },
        OutKind::HashNullAware => {
            Partitioning::HashNullAware { keys: key_columns(&out.keys, schema)? }
        }
        OutKind::Broadcast => Partitioning::Broadcast,
        OutKind::Local(to) => Partitioning::To { partition: usize::try_from(to).unwrap_or(0) },
        OutKind::Gather => {
            return Err(SqlError::Plan("a stage feeding another gathers".into()));
        }
    })
}

/// `batches` cut into chunks of at most `rows` rows each.
fn chunks(batches: &[RecordBatch], rows: usize) -> Vec<RecordBatch> {
    let mut out = Vec::new();
    for batch in batches {
        let mut offset = 0;
        while offset < batch.num_rows() {
            let len = rows.min(batch.num_rows() - offset);
            out.push(batch.slice(offset, len));
            offset += len;
        }
    }
    out
}

impl Spread<'_> {
    fn env(&self) -> StatementEnv {
        StatementEnv::new(self.now, 7, MemoryAccount::new(1 << 30))
    }

    /// What each fragment of `leaf` gives over its range of the leaf's table, in chunks with the leaf's schema. Under
    /// `EXPLAIN ANALYZE` each fragment counts its operators, and its top one must count the rows it gave.
    fn leaf_outputs(&mut self, leaf: &LeafCut) -> SqlResult<Vec<Vec<RecordBatch>>> {
        let schema = &leaf.schema;
        let spec = FragmentSpec::decode(&leaf.spec.encode()?)?;
        let read = read_schema(&spec)?;
        let config = Rc::new(ConfigOptions::default());
        let table = leaf.scan.table.table();
        let ranges = self
            .tables
            .get(table)
            .ok_or_else(|| SqlError::Plan(format!("a fragment reads a table {table} not drawn")))?;
        let mut out = Vec::with_capacity(ranges.len());
        let mut counted = 0;
        for range in ranges {
            let columns = read
                .fields()
                .iter()
                .map(|field| {
                    range.column_by_name(field.name()).cloned().ok_or_else(|| {
                        SqlError::Plan(format!(
                            "a fragment reads a column {} the table lacks",
                            field.name()
                        ))
                    })
                })
                .collect::<SqlResult<Vec<_>>>()?;
            let options = RecordBatchOptions::new().with_row_count(Some(range.num_rows()));
            let input = RecordBatch::try_new_with_options(Rc::clone(&read), columns, &options)?;
            let reader = Node::leaf(Box::new(BatchSource::new(Rc::clone(&read), vec![input])));
            let (root, _) = fragment_operators(&spec, reader, &node_functions(), &config)?;
            let stats = Rc::new(PlanStats::default());
            let mut root = if self.analyze { root.counted(&stats, 0) } else { root };
            let given = Driver::with_units(&self.env(), 97).run(&mut root)?;
            if self.analyze {
                counted += 1;
                check_counted(&stats, &given, "a fragment")?;
            }
            let given = given
                .iter()
                .map(|batch| with_schema(batch, schema))
                .collect::<SqlResult<Vec<_>>>()?;
            out.push(chunks(&given, self.chunk_rows));
        }
        self.seen.counted += counted;
        Ok(out)
    }

    /// Runs every partition of the keyed stage `cut` over what its inputs bring through the exchange over the
    /// simulated network: the fragments of its leaves, and the partitions of the stages that feed it (run first, each
    /// sending as its spec's `out` says, a local exchange to the partition of its own place). What each partition
    /// gives, in chunks, with the schema it gives.
    fn run_stage(&mut self, cut: &KeyedCut) -> SqlResult<(Vec<Vec<RecordBatch>>, SchemaRef)> {
        // A partition's specification goes to its node: one of the build before reads stages over leaves that send to
        // the coordinator (protocol 8), never a chained one (protocol 9, `CHAINED_SPEC_VERSION`).
        if let Some((old, real)) = self.old
            && cut.partitions.iter().any(|&(node, _)| node == old)
        {
            let chained = cut.inputs.iter().any(|input| matches!(input, KeyedInput::Stage(_)))
                || cut.stage.out.kind != OutKind::Gather
                || !cut.stage.post.is_empty();
            if real < SQL_FRAMES || (chained && real < STAGE_CHAINS) {
                return self.fail_with(Outcome::Broken(format!(
                    "a keyed stage (chained: {chained}) was opened on node {old}, which speaks protocol {real}"
                )));
            }
        }
        let partitions = cut.partitions.len();
        let mut stage = cut.stage.clone();
        let functions = node_functions();
        let config = Rc::new(ConfigOptions::default());
        let mut received: Vec<(Vec<Vec<RecordBatch>>, SchemaRef)> = Vec::new();
        for (index, input) in cut.inputs.iter().enumerate() {
            let schema = input_schema(&stage.inputs[index], &functions, &config)?;
            let (outputs, kinds, sent) = match input {
                KeyedInput::Leaf(leaf) => {
                    let outputs = self.leaf_outputs(leaf)?;
                    let kinds = self.senders_of(leaf, &cut.partitions, outputs.len())?;
                    (outputs, kinds, Rc::clone(&leaf.schema))
                }
                KeyedInput::Stage(below) => {
                    let (outputs, given) = self.run_stage(below)?;
                    self.seen.chained += 1;
                    if below.stage.out.kind == OutKind::HashNullAware {
                        self.seen.null_aware += 1;
                    }
                    let kinds = (0..outputs.len())
                        .map(|partition| stage_partitioning(&below.stage.out, partition, &given))
                        .collect::<SqlResult<Vec<_>>>()?;
                    (outputs, kinds, given)
                }
            };
            let (parts, first, senders) =
                match self.exchange(&outputs, kinds, Retries::Partitions, partitions, &sent) {
                    Ok(done) => done,
                    Err(outcome) => return self.fail_with(outcome),
                };
            if let Some(item) = stage.inputs.get_mut(index) {
                item.exchange = self.next_exchange - 1;
                item.first_sender = first;
                item.senders = senders;
            }
            received.push((parts, schema));
        }
        let mut given = Vec::with_capacity(partitions);
        let mut schema = Rc::clone(&cut.schema);
        for partition in 0..partitions {
            stage.partition = partition as u32;
            // As the coordinator opens it: a local exchange to the partition of its own place.
            stage.out.kind = resolve_stage_local(&cut.stage.out, partition as u32);
            let inputs = received
                .iter_mut()
                .map(|(parts, of)| {
                    let batches = std::mem::take(&mut parts[partition]);
                    let batches = batches
                        .iter()
                        .map(|batch| with_schema(batch, of))
                        .collect::<SqlResult<Vec<_>>>()?;
                    Ok(Node::leaf(Box::new(BatchSource::new(Rc::clone(of), batches))))
                })
                .collect::<SqlResult<Vec<_>>>()?;
            let (root, gives) = stage_operators(&stage, inputs, &functions, &config)?;
            schema = gives;
            // Under `EXPLAIN ANALYZE` a partition counts its operator, as `sql_stage` does.
            let stats = Rc::new(PlanStats::default());
            let mut root = if self.analyze { root.counted(&stats, 0) } else { root };
            let out = Driver::with_units(&self.env(), 97).run(&mut root)?;
            if self.analyze {
                self.seen.counted += 1;
                check_counted(&stats, &out, "a partition")?;
            }
            given.push(chunks(&out, self.chunk_rows));
        }
        Ok((given, schema))
    }

    /// The node partition `partition` runs on; partition 0 of a gather is the coordinator.
    fn partition_node(&self, partition: usize) -> u32 {
        self.partitions.get(partition).map_or(0, |&(node, _)| node)
    }

    /// The batches each of `partitions` partitions receives of `outputs` (one list of chunks per sender), each sender
    /// sending as its `kinds` says, batches of `schema`, its receivers learning of retries as `retries` says; with the
    /// number of the exchange and of its first sender. The senders run at the same time and every frame and credit
    /// travels the simulated network.
    fn exchange(
        &mut self,
        outputs: &[Vec<RecordBatch>],
        kinds: Vec<Partitioning>,
        retries: Retries,
        partitions: usize,
        schema: &SchemaRef,
    ) -> Result<(Vec<Vec<RecordBatch>>, u32, u32), Outcome> {
        let exchange = self.next_exchange;
        self.next_exchange += 1;
        let first = self.next_sender;
        let senders = outputs.len() as u32;
        self.next_sender += senders;
        let broken = |error: SqlError| Outcome::Broken(error.to_string());
        let receivers = (0..partitions)
            .map(|_| {
                ExchangeReceiver::try_new(exchange, senders, CREDIT, Rc::clone(schema))
                    .map(|receiver| receiver.with_first_sender(first))
            })
            .collect::<SqlResult<Vec<_>>>()
            .map_err(broken)?;
        if kinds.len() != outputs.len() {
            return Err(Outcome::Broken(format!(
                "exchange {exchange} has {} senders and {} ways to send",
                outputs.len(),
                kinds.len()
            )));
        }
        let runs = (0..senders)
            .map(|index| Running {
                sender: first + index,
                attempt: 0,
                node: self.first_node(index),
                out: None,
                next_chunk: 0,
                finished: false,
                dies_at: None,
                sent: 0,
                done: false,
            })
            .collect();
        // A node a cut was opened again without fell before this exchange: the statement lost it.
        let fallen: BTreeSet<u32> = self.lost_node.into_iter().collect();
        let mut flow = Flow {
            exchange,
            first,
            kinds,
            lost: fallen.clone(),
            dead: fallen,
            coordinator_lost: false,
            released: BTreeSet::new(),
            schema: Rc::clone(schema),
            retries,
            receivers,
            wire: BTreeMap::new(),
            order: 0,
            clock: self.w.now(),
            lines: BTreeMap::new(),
            newest: BTreeMap::new(),
            last_arrival: BTreeMap::new(),
            rows_of: BTreeSet::new(),
            runs,
        };
        if self.w.rng.chance(COORDINATOR_LOSS) {
            let at = flow.clock + Nanos::from_micros(self.w.rng.range(0, LOSS_MICROS));
            flow.put(at, Wire::CoordinatorLost);
        }
        for (index, chunks) in outputs.iter().enumerate() {
            self.start(&mut flow, index, chunks.len())?;
        }
        loop {
            for (index, chunks) in outputs.iter().enumerate() {
                self.pump(&mut flow, index, chunks)?;
            }
            let Some(((at, _), wire)) = flow.wire.pop_first() else { break };
            flow.clock = at;
            match wire {
                Wire::Batch { partition, frame, sent } => {
                    self.deliver(&mut flow, partition, frame, sent)?;
                }
                Wire::Credit { partition, credit } => grant(&mut flow, partition, credit),
                Wire::Retry { index } if !flow.coordinator_lost => {
                    let chunks = outputs.get(index).map_or(0, Vec::len);
                    self.start(&mut flow, index, chunks)?;
                }
                // A coordinator that hangs runs no next attempt.
                Wire::Retry { .. } => {}
                Wire::CoordinatorLost => self.lose_coordinator(&mut flow),
                Wire::Noticed { node } => self.notice(&mut flow, node),
            }
        }
        // Every live node noticed the loss (within `NOTICE_MICROS` of it) and nothing travels any more: what the
        // statement still holds on a live node is a leak (`sql_resources`).
        if flow.coordinator_lost {
            return Err(match sql_resources::check(&self.held_after_loss(&flow)) {
                Ok(()) => Outcome::Orphaned,
                Err(detail) => Outcome::Leaked(format!("exchange {exchange}: {detail}")),
            });
        }
        // Nothing travels and nothing waits for the coordinator: a sender that did not send everything waits for
        // credit that never comes.
        if let Some(run) = flow.runs.iter().find(|run| !run.done) {
            return Err(Outcome::Broken(format!(
                "sender {} (attempt {}) of exchange {exchange} stalled without credit",
                run.sender, run.attempt
            )));
        }
        let mut out = Vec::with_capacity(partitions);
        for (partition, receiver) in flow.receivers.iter_mut().enumerate() {
            let batches: Vec<RecordBatch> = std::iter::from_fn(|| receiver.take_batch()).collect();
            if !receiver.is_finished() {
                return Err(Outcome::Broken(format!(
                    "partition {partition} of exchange {exchange} did not hear the end of every sender"
                )));
            }
            out.push(batches);
        }
        Ok((out, first, senders))
    }

    /// The coordinator runs the sender at `index` (its next attempt after the first on the node the node's own choice
    /// gives, `next_attempt_node`), which sends `chunks` chunks; a sender past its attempts, or with no node left,
    /// ends the statement retryably. An attempt sent to a node that died hangs there: nothing runs it and nothing
    /// tells the coordinator, which heard of the loss once.
    fn start(&mut self, flow: &mut Flow, index: usize, chunks: usize) -> Result<(), Outcome> {
        let broken = |error: SqlError| Outcome::Broken(error.to_string());
        let partitions = flow.receivers.len();
        let partitioning = flow.kinds[index].clone();
        let nodes = self.nodes;
        if flow.runs[index].attempt >= MAX_ATTEMPTS {
            return Err(Outcome::Retryable);
        }
        if flow.runs[index].attempt >= 1 {
            // The routing table may still name the node of the attempt that failed as the range's leader.
            let failed = flow.runs[index].node;
            let stale = self.w.rng.chance(STALE_ROUTE);
            let leader = if stale { failed } else { (failed + 1) % nodes };
            if stale && flow.lost.contains(&failed) {
                self.seen.stale_routes += 1;
            }
            let voters: Vec<u32> = (0..nodes).collect();
            let Some(node) = next_attempt_node(Some(leader), &voters, &flow.lost) else {
                return Err(Outcome::Retryable);
            };
            flow.runs[index].node = node;
            self.seen.retries += 1;
        }
        // The fragment's frame goes to its node: one of the build before must read the SQL frames.
        if let Some((old, real)) = self.old
            && old == flow.runs[index].node
            && real < SQL_FRAMES
        {
            return Err(Outcome::Broken(format!(
                "sender {} of exchange {} sent to node {old}, which speaks protocol {real} and does not read the \
                 SQL frames",
                flow.runs[index].sender, flow.exchange
            )));
        }
        let run = &mut flow.runs[index];
        run.attempt += 1;
        let mut out = ExchangeSender::try_new(
            flow.exchange,
            run.sender,
            run.attempt,
            partitioning,
            partitions,
            Rc::clone(&flow.schema),
            SEED,
        )
        .map_err(broken)?;
        run.next_chunk = 0;
        run.finished = false;
        run.sent = 0;
        run.done = false;
        run.dies_at = self.w.rng.chance(DEATH).then(|| self.w.rng.range(0, 2 * chunks as u64 + 2));
        let (sender, attempt, node) = (run.sender, run.attempt, run.node);
        if flow.dead.contains(&node) {
            // The node hangs with its connections open: the attempt never runs and its sender waits for good.
            flow.runs[index].out = None;
            return Ok(());
        }
        if attempt == 1 || flow.retries == Retries::Partitions {
            // The first credit of every partition travels with the fragment.
            for partition in 0..partitions {
                out.grant(partition, CREDIT);
            }
            flow.runs[index].out = Some(out);
            return Ok(());
        }
        flow.runs[index].out = Some(out);
        // The coordinator's receiver ends the old attempts and grants the new one, as `sql_dist::carry` does.
        for partition in 0..partitions {
            let grant = flow.receivers[partition].next_attempt(sender);
            if grant.attempt != attempt {
                return Err(Outcome::Broken(format!(
                    "the coordinator runs attempt {attempt} of sender {sender} of exchange {} and its receiver \
                     granted attempt {}",
                    flow.exchange, grant.attempt
                )));
            }
            let from = self.partition_node(partition);
            let line = (sender, attempt, partition, true);
            if !self.carry(flow, from, node, line, Wire::Credit { partition, credit: grant }) {
                self.die(flow, index);
                return Ok(());
            }
        }
        Ok(())
    }

    /// Sends what the credit of the attempt of the sender at `index` lets it send, taking its chunks as it wants
    /// them; the attempt dies at its drawn frame or at the first frame the network loses.
    fn pump(
        &mut self,
        flow: &mut Flow,
        index: usize,
        chunks: &[RecordBatch],
    ) -> Result<(), Outcome> {
        let broken = |error: SqlError| Outcome::Broken(error.to_string());
        loop {
            let run = &mut flow.runs[index];
            if run.done {
                return Ok(());
            }
            // A dead attempt waits for the coordinator to run the next.
            let Some(out) = run.out.as_mut() else { return Ok(()) };
            while !run.finished && out.wants_chunks() {
                match chunks.get(run.next_chunk) {
                    Some(chunk) => {
                        let number = run.next_chunk as u32;
                        out.push(number, chunk).map_err(broken)?;
                        out.end_chunk(number);
                        run.next_chunk += 1;
                    }
                    None => {
                        out.finish();
                        run.finished = true;
                    }
                }
            }
            let Some((partition, frame)) = out.next_frame() else {
                if run.finished && out.waiting_frames() == 0 {
                    run.done = true;
                    run.out = None;
                }
                return Ok(());
            };
            if run.dies_at == Some(run.sent) {
                // Its node dies: what it sent is on the wire, this frame and the rest never leave.
                let node = run.node;
                self.node_dies(flow, index, node);
                return Ok(());
            }
            run.sent += 1;
            let (sender, attempt, from) = (run.sender, run.attempt, run.node);
            let sent = flow.order + 1;
            let to = self.partition_node(partition);
            let line = (sender, attempt, partition, false);
            if !self.carry(flow, from, to, line, Wire::Batch { partition, frame, sent }) {
                // Lost on the way: the connection breaks and the attempt with it. A broken link of the coordinator's
                // node counts as a loss of the peer (`sql::peers`): no next attempt goes there.
                link_lost(flow, from, to);
                self.die(flow, index);
                return Ok(());
            }
        }
    }

    /// Puts `wire` on the line `line` from node `from` to node `to`: `false` if the network loses it. Between the
    /// cores of one node nothing is lost and nothing waits.
    fn carry(
        &mut self,
        flow: &mut Flow,
        from: u32,
        to: u32,
        line: (u32, u8, usize, bool),
        wire: Wire,
    ) -> bool {
        let at = if from == to {
            flow.clock
        } else {
            let World { net, rng, .. } = &mut *self.w;
            match net.send(from, to, 0, flow.clock, rng) {
                Some(flight) => flight.at,
                None => return false,
            }
        };
        // One line is one connection: what it carries arrives in the order it was sent.
        let last = flow.lines.entry(line).or_insert(Nanos::ZERO);
        let at = at.max(*last);
        *last = at;
        flow.put(at, wire);
        true
    }

    /// The coordinator's node is lost and hangs: what ran there stops with it, and each other live node notices the
    /// loss within `NOTICE_MICROS`.
    fn lose_coordinator(&mut self, flow: &mut Flow) {
        flow.coordinator_lost = true;
        self.seen.coordinators_lost += 1;
        for run in flow.runs.iter_mut().filter(|run| run.node == 0) {
            run.out = None;
            run.done = true;
        }
        for node in 1..self.nodes {
            if flow.dead.contains(&node) {
                continue;
            }
            let at = flow.clock + Nanos::from_micros(self.w.rng.range(0, NOTICE_MICROS));
            flow.put(at, Wire::Noticed { node });
        }
    }

    /// Node `node` noticed the loss of the coordinator's node: its fragments and partitions of the statement end and
    /// let go of their senders, credit, frames and batches, as the node decides (`remote_end`); a partition that let
    /// go drops what still reaches it, as a node that forgot the statement does.
    fn notice(&mut self, flow: &mut Flow, node: u32) {
        if !ends_without_coordinator(false) {
            return;
        }
        for run in flow.runs.iter_mut().filter(|run| run.node == node && run.out.is_some()) {
            run.out = None;
            run.done = true;
            self.seen.ended_remotely += 1;
        }
        for partition in 0..flow.receivers.len() {
            if self.partition_node(partition) == node && flow.released.insert(partition) {
                let receiver = &mut flow.receivers[partition];
                while receiver.take_batch().is_some() {}
                self.seen.ended_remotely += 1;
            }
        }
    }

    /// What the statement still holds on the live nodes other than the coordinator's.
    fn held_after_loss(&self, flow: &Flow) -> Vec<Held> {
        let live = |node: u32| node != 0 && !flow.dead.contains(&node);
        let mut held = Vec::new();
        for run in &flow.runs {
            if let Some(out) = run.out.as_ref().filter(|_| live(run.node)) {
                held.push(Held::Sender {
                    sender: run.sender,
                    node: run.node,
                    waiting: out.waiting_frames(),
                });
            }
        }
        for partition in 0..flow.receivers.len() {
            let node = self.partition_node(partition);
            if live(node) && !flow.released.contains(&partition) {
                held.push(Held::Partition { partition, node });
            }
        }
        held
    }

    /// The node `node` of the attempt of the sender at `index` dies at a frame. A node that runs a partition of the
    /// exchange, or the coordinator's, lives on: only the attempt's thread fails. Any other dies and hangs: the
    /// exchange lost it, and every attempt that runs on it dies with it.
    fn node_dies(&mut self, flow: &mut Flow, index: usize, node: u32) {
        let runs_partition = (0..flow.receivers.len()).any(|p| self.partition_node(p) == node);
        if node == 0 || runs_partition {
            self.die(flow, index);
            return;
        }
        flow.lost.insert(node);
        flow.dead.insert(node);
        self.seen.deaths += 1;
        let on_it: Vec<usize> = flow
            .runs
            .iter()
            .enumerate()
            .filter(|(_, run)| run.node == node && run.out.is_some())
            .map(|(at, _)| at)
            .collect();
        for at in on_it {
            self.die(flow, at);
        }
    }

    /// The attempt of the sender at `index` died: the coordinator notices it after a drawn delay and runs it again.
    fn die(&mut self, flow: &mut Flow, index: usize) {
        flow.runs[index].out = None;
        let notice = Nanos::from_micros(self.w.rng.range(0, NOTICE_MICROS));
        let at = flow.clock + notice;
        flow.put(at, Wire::Retry { index });
    }

    /// A batch frame reaches its partition, which gives back the credit it owes to the attempts that run.
    fn deliver(
        &mut self,
        flow: &mut Flow,
        partition: usize,
        frame: BatchFrame,
        sent: u64,
    ) -> Result<(), Outcome> {
        let to = self.partition_node(partition);
        if flow.released.contains(&partition) || (flow.coordinator_lost && to == 0) {
            // A node that forgot the statement drops its frames, and the coordinator's node hangs: no credit back.
            return Ok(());
        }
        let sender = frame.sender;
        // A chunk's end goes only where rows of the chunk went (FR-046): its line brings the rows before it.
        let chunk = (sender, frame.attempt, partition, frame.chunk);
        if !frame.bytes.is_empty() {
            flow.rows_of.insert(chunk);
        } else if frame.last_of_chunk && !frame.last_of_sender {
            if !flow.rows_of.contains(&chunk) {
                return Err(Outcome::Broken(format!(
                    "partition {partition} of exchange {} got the end of chunk {} of sender {sender} (attempt {}) \
                     without any of its rows",
                    flow.exchange, frame.chunk, frame.attempt
                )));
            }
            self.seen.chunk_marks += 1;
        }
        if let Some(index) = flow.index(sender)
            && frame.attempt < flow.runs[index].attempt
        {
            self.seen.late_frames += 1;
        }
        let last = flow.last_arrival.entry(partition).or_insert(0);
        if sent < *last {
            self.seen.overtaken += 1;
        }
        *last = (*last).max(sent);
        if flow.retries == Retries::Partitions {
            // As `sql_stage` does: the first frame of a newer attempt ends the older ones at this partition.
            let newest = *flow.newest.entry((partition, sender)).or_insert(frame.attempt);
            if frame.attempt > newest {
                for old in newest..frame.attempt {
                    flow.receivers[partition].end_attempt(sender, old);
                }
                flow.newest.insert((partition, sender), frame.attempt);
            }
        }
        let receiver = &mut flow.receivers[partition];
        receiver.receive(frame).map_err(|error| Outcome::Broken(error.to_string()))?;
        let credits = receiver.credits();
        let from = self.partition_node(partition);
        for credit in credits {
            let Some(index) = flow.index(credit.sender) else { continue };
            let run = &flow.runs[index];
            // Credit for an attempt that was replaced finds no one to take it.
            if credit.attempt != run.attempt {
                continue;
            }
            let (to, waits) = (run.node, run.out.is_some());
            let line = (credit.sender, credit.attempt, partition, true);
            if !self.carry(flow, from, to, line, Wire::Credit { partition, credit }) && waits {
                // The connection back breaks: the attempt it was for dies with it.
                link_lost(flow, from, to);
                self.die(flow, index);
            }
        }
        Ok(())
    }

    /// How each of the `senders` fragments of `leaf`, a leaf of a keyed stage over `partitions`, sends: by the hash of
    /// its keys, its build side to every partition, or every row to the partition on its own core
    /// (`keyed::resolve_local`, as the coordinator resolves it when it opens the fragment). Fragment `i` runs on the
    /// core of partition `i` modulo the partitions, as a range of a node runs on a core that also runs a partition.
    fn senders_of(
        &mut self,
        leaf: &LeafCut,
        partitions: &[(u32, u32)],
        senders: usize,
    ) -> SqlResult<Vec<Partitioning>> {
        let base = match &leaf.spec.out.kind {
            OutKind::Hash | OutKind::HashNullAware => {
                let keys = key_columns(&leaf.spec.out.keys, &leaf.schema)?;
                if leaf.spec.out.kind == OutKind::HashNullAware {
                    self.seen.null_aware += 1;
                    Partitioning::HashNullAware { keys }
                } else {
                    Partitioning::Hash { keys }
                }
            }
            OutKind::Broadcast => {
                self.seen.broadcasts += 1;
                Partitioning::Broadcast
            }
            // Resolved for each fragment below.
            OutKind::Local(_) => {
                self.seen.locals += 1;
                Partitioning::To { partition: 0 }
            }
            OutKind::Gather => {
                return Err(SqlError::Plan("a leaf of a keyed stage gathers".into()));
            }
        };
        if partitions.is_empty() {
            return Err(SqlError::Plan("a keyed stage without partitions".into()));
        }
        Ok((0..senders)
            .map(|index| {
                let here = partitions[index % partitions.len()];
                match resolve_local(&leaf.spec, partitions, here) {
                    OutKind::Local(partition) => {
                        Partitioning::To { partition: usize::try_from(partition).unwrap_or(0) }
                    }
                    _ => base.clone(),
                }
            })
            .collect())
    }

    fn fail_with<T>(&mut self, outcome: Outcome) -> SqlResult<T> {
        let detail = format!("{outcome:?}");
        self.outcome.get_or_insert(outcome);
        Err(SqlError::Execution(detail))
    }
}

/// The network lost a message between nodes `from` and `to`: a link of the coordinator's node (0) to a peer broke,
/// which counts as a loss of that peer for the statement (025 FR-025, `sql::peers`); links between two other nodes
/// are not the coordinator's.
fn link_lost(flow: &mut Flow, from: u32, to: u32) {
    match (from, to) {
        (0, peer) | (peer, 0) if peer != 0 => {
            flow.lost.insert(peer);
        }
        _ => {}
    }
}

/// Credit reaches the attempt it is for, if that attempt still runs.
fn grant(flow: &mut Flow, partition: usize, credit: CreditFrame) {
    let Some(index) = flow.index(credit.sender) else { return };
    let run = &mut flow.runs[index];
    if run.attempt == credit.attempt
        && let Some(out) = run.out.as_mut()
    {
        out.grant(partition, u64::from(credit.bytes));
    }
}

impl ScanFactory for Spread<'_> {
    fn scan(&mut self, spec: &ScanSpec) -> SqlResult<Box<dyn Operator>> {
        Scans(self.catalogue).scan(spec)
    }
}

impl LeafFactory for Spread<'_> {
    fn place(&self, _scan: &ScanSpec) -> Option<(String, i64)> {
        Some(("sim.c".to_owned(), 0))
    }

    fn gather(&mut self, cut: &LeafCut) -> SqlResult<Box<dyn Operator>> {
        let outputs = self.leaf_outputs(cut)?;
        let kinds = vec![Partitioning::Gather; outputs.len()];
        match self.exchange(&outputs, kinds, Retries::Coordinator, 1, &cut.schema) {
            Ok((mut parts, _, _)) => {
                Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), parts.remove(0))))
            }
            Err(outcome) => self.fail_with(outcome),
        }
    }

    fn partitions(&self, _scans: &[&ScanSpec]) -> Vec<(u32, u32)> {
        self.partitions.clone()
    }

    fn stage_chains(&self) -> bool {
        self.chains
    }

    fn gather_keyed(&mut self, cut: &KeyedCut) -> SqlResult<Box<dyn Operator>> {
        if let Err(detail) = self.check_opening(cut) {
            return self.fail_with(Outcome::Broken(detail));
        }
        // A node of the cut's partitions falls before any of its rows reached the coordinator: the cut opens again,
        // with fresh numbers, on the partitions left; nothing of the first opening counts.
        let reopened = match self.w.rng.chance(REOPEN) {
            true => self.reopen_cut(cut),
            false => None,
        };
        let Some((moved, lost)) = reopened else { return self.gather_cut(cut) };
        self.seen.reopened += 1;
        if let Err(detail) = self.check_opening(&moved) {
            return self.fail_with(Outcome::Broken(detail));
        }
        let partitions = std::mem::replace(&mut self.partitions, moved.partitions.clone());
        self.lost_node = Some(lost);
        let gathered = self.gather_cut(&moved);
        self.partitions = partitions;
        self.lost_node = None;
        gathered
    }
}

impl Spread<'_> {
    /// Runs the keyed cut `cut` and gathers what its last stage gives at the coordinator.
    fn gather_cut(&mut self, cut: &KeyedCut) -> SqlResult<Box<dyn Operator>> {
        let (given, _) = self.run_stage(cut)?;
        let given: Vec<Vec<RecordBatch>> = given
            .iter()
            .map(|chunks| {
                chunks
                    .iter()
                    .map(|batch| with_schema(batch, &cut.schema))
                    .collect::<SqlResult<Vec<_>>>()
            })
            .collect::<SqlResult<Vec<_>>>()?;
        let kinds = vec![Partitioning::Gather; given.len()];
        match self.exchange(&given, kinds, Retries::Coordinator, 1, &cut.schema) {
            Ok((mut parts, _, _)) => {
                Ok(Box::new(BatchSource::new(Rc::clone(&cut.schema), parts.remove(0))))
            }
            Err(outcome) => self.fail_with(outcome),
        }
    }

    /// The node the first attempt of the sender at `index` runs on: its range's, or, when that node fell, another
    /// (the range's leader now).
    fn first_node(&self, index: u32) -> u32 {
        let nodes = self.nodes.max(1);
        let node = index % nodes;
        match self.lost_node {
            Some(lost) if lost == node && nodes > 1 => (node + 1) % nodes,
            _ => node,
        }
    }

    /// `cut` opened again without a node of its partitions other than the coordinator's, which fell: its partitions
    /// there moved in turn to those left (`keyed::opening::moved_partitions`, the coordinator's own), and that node.
    fn reopen_cut(&mut self, cut: &KeyedCut) -> Option<(KeyedCut, u32)> {
        let candidates: BTreeSet<u32> =
            cut.partitions.iter().map(|&(node, _)| node).filter(|&node| node != 0).collect();
        let candidates: Vec<u32> = candidates.into_iter().collect();
        if candidates.is_empty() {
            return None;
        }
        let lost = candidates[self.w.rng.below(candidates.len())];
        let moved = moved_partitions(&cut.partitions, |node| node == lost)?;
        Some((cut.on_partitions(&moved), lost))
    }

    /// The numbers of the keyed stage `cut`, sending through `out`, as the coordinator gives them
    /// (`Hub::number`): an exchange for each input in turn (a stage below numbered first), the fragments of each leaf
    /// (one per range of its table), then its partitions.
    fn shape_of(&self, cut: &KeyedCut, out: u32, next: &mut (u32, u32)) -> Shape {
        let partitions = u32::try_from(cut.partitions.len()).unwrap_or(u32::MAX);
        let mut inputs = Vec::with_capacity(cut.inputs.len());
        for input in &cut.inputs {
            let exchange = next.0;
            next.0 += 1;
            match input {
                KeyedInput::Leaf(leaf) => {
                    let ranges = self.tables.get(leaf.scan.table.table()).map_or(0, Vec::len);
                    let senders = u32::try_from(ranges).unwrap_or(u32::MAX);
                    let first = next.1;
                    next.1 += senders;
                    inputs.push((exchange, Feed::Leaf { first, senders }));
                }
                KeyedInput::Stage(below) => {
                    let shape = self.shape_of(below, exchange, next);
                    inputs.push((exchange, Feed::Stage(shape)));
                }
            }
        }
        let first_partition = next.1;
        next.1 += partitions;
        Shape { first_partition, partitions, out, inputs }
    }

    /// Opens `cut` in the coordinator's order (`keyed::opening::opening_order`) against the routers of the nodes: each
    /// opening's receivers listen at once, and each sender it opens sends its first frame at once to every partition
    /// it sends to. A first frame whose receiver does not listen yet waits on its node, which keeps only a few of a
    /// statement and drops the rest: none may wait.
    fn check_opening(&mut self, cut: &KeyedCut) -> Result<(), String> {
        // Exchange 0 gathers at the coordinator, which listens before it opens anything.
        let shape = self.shape_of(cut, 0, &mut (1, 0));
        let mut stages: BTreeMap<u32, (Vec<u32>, u32)> = BTreeMap::new();
        let mut receivers: BTreeMap<u32, u32> = BTreeMap::from([(0, 1)]);
        collect_shape(&shape, &mut stages, &mut receivers);
        let mut listening: BTreeSet<(u32, u32)> = BTreeSet::from([(0, 0)]);
        let mut waited = 0;
        for step in opening_order(&shape) {
            let (senders, exchange) = match step {
                OpenStep::Partitions { first, count } => {
                    let (receives, out) = stages
                        .get(&first)
                        .cloned()
                        .ok_or_else(|| format!("keyed stage {first} opened without its numbers"))?;
                    for partition in 0..count {
                        listening.extend(receives.iter().map(|&exchange| (exchange, partition)));
                    }
                    (count, out)
                }
                OpenStep::Leaves { count, exchange, .. } => (count, exchange),
            };
            let to = receivers.get(&exchange).copied().unwrap_or(0);
            for _ in 0..senders {
                waited += (0..to).filter(|&p| !listening.contains(&(exchange, p))).count();
            }
        }
        self.seen.openings += 1;
        if waited > 0 {
            return Err(format!(
                "{waited} first frames of a keyed cut reached their node before their receiver listened"
            ));
        }
        Ok(())
    }
}

/// By the first partition of each stage of `shape`: the exchanges it receives through and the one it sends through;
/// and by exchange, how many partitions receive through it.
fn collect_shape(
    shape: &Shape,
    stages: &mut BTreeMap<u32, (Vec<u32>, u32)>,
    receivers: &mut BTreeMap<u32, u32>,
) {
    let receives = shape.inputs.iter().map(|(exchange, _)| *exchange).collect();
    stages.insert(shape.first_partition, (receives, shape.out));
    for (exchange, feed) in &shape.inputs {
        receivers.insert(*exchange, shape.partitions);
        if let Feed::Stage(below) = feed {
            collect_shape(below, stages, receivers);
        }
    }
}

impl Workload for SqlExchange {
    fn name(&self) -> &'static str {
        "sql-exchange"
    }

    fn cluster(&self) -> bool {
        false
    }

    fn start(&mut self, w: &mut World) {
        for client in 0..CLIENTS {
            Self::next_turn(w, client);
        }
    }

    fn on_client(&mut self, w: &mut World, client: u32) {
        if self.failed.is_none() {
            if w.rng.chance(JOIN_SPILL) {
                self.join_spill(w);
            } else {
                self.turn(w);
            }
        }
        Self::next_turn(w, client);
    }

    fn on_completions(&mut self, _w: &mut World, _node: u32, _core: u16, _c: Completions) {}

    fn on_crash(&mut self, _w: &mut World, _node: u32) {}

    fn on_restart(&mut self, _w: &mut World, _node: u32) -> Result<(), Violation> {
        self.failed.clone().map_or(Ok(()), Err)
    }

    fn on_heal(&mut self, _w: &mut World) {}

    fn finish(&mut self, _w: &mut World) -> Result<(), Violation> {
        if let Some(v) = self.failed.clone() {
            return Err(v);
        }
        if self.checked == 0 {
            return Err(Violation::liveness(
                CHECKER,
                format!(
                    "no statement was checked ({} ended retryably, {} lost their coordinator)",
                    self.retried_out, self.orphaned
                ),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// A workload over three nodes of a world whose network loses one message in fifty.
    fn lossy(seed: u64) -> (World, SqlExchange) {
        let mut w = World::new(seed, 3, 1, false);
        w.net.params.loss = 0.02;
        (w, SqlExchange { nodes: 3, ..SqlExchange::default() })
    }

    #[test]
    fn spread_statements_give_the_rows_of_one_core_through_late_frames_losses_and_dead_attempts() {
        let (mut w, mut spread) = lossy(7);
        for _ in 0..300 {
            spread.turn(&mut w);
        }
        assert_eq!(spread.failed, None);
        assert!(spread.checked > 100, "checked {}", spread.checked);
        // The faults the check is for were reached: attempts ran again, frames of replaced attempts arrived after
        // their next attempt started, and frames of one line overtook those of another.
        assert!(spread.seen.retries > 10, "{:?}", spread.seen);
        assert!(spread.seen.late_frames > 0, "{:?}", spread.seen);
        assert!(spread.seen.overtaken > 0, "{:?}", spread.seen);
        // Nodes died and hung, and next attempts were placed while the routing table still named one of them: none
        // went there, or its exchange would have stalled.
        assert!(spread.seen.deaths > 0, "{:?}", spread.seen);
        assert!(spread.seen.stale_routes > 0, "{:?}", spread.seen);
        // Joins broadcast their small side and kept their probe rows on their own core, and some statements were
        // counted as under `EXPLAIN ANALYZE`.
        assert!(spread.seen.broadcasts > 0, "{:?}", spread.seen);
        assert!(spread.seen.locals > 0, "{:?}", spread.seen);
        assert!(spread.seen.counted > 0, "{:?}", spread.seen);
        // Coordinators were lost and the live nodes let go of what their statements held there.
        assert!(spread.seen.coordinators_lost > 0 && spread.orphaned > 0, "{:?}", spread.seen);
        assert!(spread.seen.ended_remotely > 0, "{:?}", spread.seen);
        // Keyed stages fed by keyed stages sent through the network (turns whose cluster reads them), and `NOT IN`
        // spread by key with its build side's null keys sent everywhere.
        assert!(spread.seen.chained > 0, "{:?}", spread.seen);
        assert!(spread.seen.null_aware > 0, "{:?}", spread.seen);
        // Chunk ends reached only partitions that got rows of their chunk, cuts opened top-down without a frame that
        // waited, some opened again without a fallen node, and clusters with a node that recorded no protocol refused.
        assert!(spread.seen.chunk_marks > 0 && spread.seen.openings > 0, "{:?}", spread.seen);
        assert!(spread.seen.reopened > 0, "{:?}", spread.seen);
        assert!(spread.refused > 0, "{}", spread.refused);
        assert_eq!(spread.finish(&mut w), Ok(()));
    }

    #[test]
    fn a_node_of_the_build_before_that_recorded_nothing_keeps_both_gates_shut() {
        let old = Versions {
            recorded: vec![Some(STAGE_CHAINS), None, Some(STAGE_CHAINS)],
            old: Some((1, 7)),
        };
        assert!(!every_node_at_least(old.recorded.iter().copied(), SQL_FRAMES));
        let recorded = Versions { recorded: vec![Some(9), Some(8), Some(9)], old: Some((1, 8)) };
        assert!(every_node_at_least(recorded.recorded.iter().copied(), SQL_FRAMES));
        assert!(!every_node_at_least(recorded.recorded.iter().copied(), STAGE_CHAINS));
    }

    #[test]
    fn the_next_attempt_after_a_death_never_goes_to_the_node_that_hangs() {
        let voters = [0_u32, 1, 2];
        let lost = BTreeSet::from([1_u32]);
        // The routing table still names the dead node as the range's leader.
        assert_eq!(next_attempt_node(Some(1), &voters, &lost), Some(0));
        assert_eq!(next_attempt_node(Some(2), &voters, &lost), Some(2));
    }

    #[test]
    fn the_small_table_goes_whole_into_its_ranges_with_their_rows_counted() {
        let rows = vec![(Some("a".to_owned()), 1_i64), (None, 2), (Some("z".to_owned()), 3)];
        let (parts, infos) = table_ranges(&rows, &[1, 3], 3, 101, small_batch).expect("ranges");
        assert_eq!(parts.iter().map(RecordBatch::num_rows).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(
            infos.iter().map(|info| (info.id, info.rows)).collect::<Vec<_>>(),
            vec![(101, 1), (102, 2)]
        );
    }

    #[test]
    fn a_network_that_loses_nothing_checks_or_retries_every_statement() {
        let mut w = World::new(5, 3, 1, false);
        w.net.params.loss = 0.0;
        let mut spread = SqlExchange { nodes: 3, ..SqlExchange::default() };
        for _ in 0..100 {
            spread.turn(&mut w);
        }
        assert_eq!(spread.failed, None);
        // Every statement is checked, ends retryably (its nodes died three times in a row), lost its coordinator or was
        // refused by a cluster with a node that did not record the SQL frames; none breaks.
        assert_eq!(spread.checked + spread.retried_out + spread.orphaned + spread.refused, 100);
        assert!(spread.checked > spread.retried_out, "{} {}", spread.checked, spread.retried_out);
    }

    #[test]
    fn the_coordinators_receiver_numbers_a_new_attempt_as_the_coordinator_does() {
        let schema = schema();
        let mut receiver =
            ExchangeReceiver::try_new(0, 1, CREDIT, Rc::clone(&schema)).expect("a receiver");
        // Attempt 1 died before any frame arrived, and so did attempt 2: the grants still follow the coordinator.
        assert_eq!(receiver.next_attempt(0).attempt, 2);
        assert_eq!(receiver.next_attempt(0).attempt, 3);
    }
}
