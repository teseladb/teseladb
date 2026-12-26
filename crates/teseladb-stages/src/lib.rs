//! How long each stage of an operation takes (012 FR-015): one histogram per [`Stage`], shared by
//! the whole process, that `/metrics` gives as `teseladb_stage_seconds{stage="…"}`.
//!
//! The counters are atomics, so any thread records without a lock (012 FR-008), and the crate
//! never reads a clock: the caller measures with the time it already has and passes nanoseconds.
//! The buckets are powers of two in microseconds, from 1 µs to 32 s (2²⁵ µs), and one more for
//! what is longer.
//!
//! ```
//! use teseladb_stages::{Stage, record, render};
//!
//! record(Stage::WriteLatchWait, 3_000);
//! let mut out = String::new();
//! render(&mut out);
//! assert!(out.contains("teseladb_stage_seconds_count{stage=\"write_latch_wait\"}"));
//! ```
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

/// The name of the histogram.
pub const NAME: &str = "teseladb_stage_seconds";
/// Buckets with a bound: the one of bucket `i` is 2ⁱ µs.
pub const BOUNDS: usize = 26;
/// Buckets with the one past the largest bound.
const SLOTS: usize = BOUNDS + 1;

/// A stage of an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// A write's wait for the latches of its keys on the range's leader.
    WriteLatchWait,
    /// From a write's proposal to its application on the leader.
    WriteProposeToApplied,
    /// A write in its range, from its arrival on the core to its answer.
    WriteRange,
    /// The busy part of one turn of a core's loop.
    CoreStep,
    /// A tick of a core: its periodic duties, with the step of its data that ends them.
    CoreTick,
    /// The result of a disk operation of a core's Raft log, with the entries it applies.
    CoreLogDone,
    /// The result of a disk operation of a core's data.
    CoreDataDone,
    /// A client's data request as its core takes it in.
    CoreRequest,
    /// A step of a core's data: its ranges' requests, duties and answers.
    CoreDataStep,
    /// A stretch of the background work of a core's LSM, until its next disk operation.
    CoreLsmWork,
    /// A transaction's `EndTxn(Begin)`.
    TxnBegin,
    /// A transaction's `PutIntents`.
    TxnIntents,
    /// A transaction's `LockKeys` or `UnlockKeys` (008 FR-022).
    TxnLock,
    /// A transaction's `CheckIntents` before its commit.
    TxnCheck,
    /// A transaction's `EndTxn(Commit)` or `EndTxn(Abort)`.
    TxnEnd,
    /// A transaction committed in one phase.
    TxnOnePhase,
    /// The resolution of a transaction's intents in one range.
    TxnResolve,
    /// A commit's wait for the clock to reach its mark.
    TxnClockWait,
    /// A statement of a transaction, from its arrival to its answer.
    TxnStatement,
    /// A transaction from its first request to its outcome.
    TxnTotal,
    /// A scan served on a connection's thread.
    ScanOutside,
    /// A scan the core served.
    ScanCore,
    /// A scan's wait on its connection's thread for a view that holds the writes answered
    /// before it began.
    ViewWait,
    /// A read's wait in its range for the node's wall clock to reach the mark it was given.
    ReadClockWait,
    /// A read's wait in its range for the core to confirm the leadership.
    ReadConfirm,
    /// A read's wait in its range for the writes in flight at or below its mark.
    ReadLatchWait,
    /// A disk operation's wait in the queue of its core's disk thread, or of its core's
    /// io_uring executor until it starts.
    DiskQueueWait,
    /// A sync on the io_uring executor, from its start to its completion.
    DiskSync,
    /// A message's wait in the mailbox of its core: a request, a disk result, another core's.
    MailboxWait,
    /// Entries of a Raft log from their append to the core's log until the core learns they are
    /// durable.
    LogAppendToDurable,
    /// A core's sync in its queue to the node's device log until the log's writer takes it.
    LogQueueWait,
    /// What a core asked of the device log, from a part of a joint commit whose others were not there until the log had
    /// them all (012 FR-047).
    LogHeld,
    /// A sync the device log's writer took until the sync of its group starts: the oldest of the
    /// group's.
    LogTurnWait,
    /// The write of the record that starts a group of the device log.
    LogWrite,
    /// The sync of a group of the device log, from the end of its record's write.
    LogSync,
    /// The answer of a sync of the device log in its core's mailbox until the core takes it.
    LogNotify,
    /// A frame of Raft or of heartbeats from another node: the wall clock of the core that reads
    /// it minus the one it carried, its delay between nodes of one machine.
    PeerFrameFlight,
    /// A tick of a core past the time it was due: the beats of its groups go out with it.
    CoreTickLate,
    /// A write of the HLC's bound to disk: a core whose marks passed the bound sends no frame
    /// until it ends.
    HlcBoundWrite,
    /// An aggregation split over the ranges (010 FR-034), from its plan to its results.
    AggScattered,
    /// An aggregation that could split over the ranges and read by an index with its documents
    /// instead, from its plan to its results.
    AggByIndex,
    /// An aggregation read by an index whose documents lie together, folded on the cores over
    /// the spans of its entries' keys (010 FR-034), from its plan to its results.
    AggIndexRuns,
    /// The part of [`Stage::AggIndexRuns`] that reads the entries of the index scan alone, on
    /// the connection's thread.
    AggRunsEntries,
    /// The part of [`Stage::AggIndexRuns`] from sending the spans of the entries' document
    /// keys to their cores until the last one answers.
    AggRunsFold,
    /// One of those spans in its core, from the core taking it to its answer: its own scan
    /// and fold, without the way there and back.
    FoldSpanCore,
    /// A range of an aggregation's scan folded in its core (010 FR-034), from the core taking
    /// its first part to its answer, with the waits of its next parts in the background queue.
    FoldRangeCore,
    /// A range of an aggregation's scan folded on a fold thread (012 FR-037), from the thread
    /// taking it to its answer.
    FoldRangePool,
    /// A client's `find` on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdFind,
    /// A client's `insert` on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdInsert,
    /// A client's `update` on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdUpdate,
    /// A client's `delete` on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdDelete,
    /// A client's `findAndModify` on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdFindAndModify,
    /// A client's `aggregate` on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdAggregate,
    /// A client's `getMore` on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdGetMore,
    /// A client's `commitTransaction` on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdCommit,
    /// A client's any other command on this node, from its dispatch to its answer: what the node took
    /// of what the client measured.
    CmdOther,
    /// A background request's wait in its core's background queue until the core runs it (012
    /// FR-030).
    BackgroundWait,
    /// A pass of the statistics of the ranges compactions rewrote (010 FR-029), from the
    /// routing table to its last range published.
    StatsPass,
    /// The read of the values of a collection's indexes in one range for its statistics.
    StatsRead,
    /// The build of one range's statistics from the values read: their sort and histograms.
    StatsBuild,
    /// An aggregation that reads by an index, from its plan to its documents read: the entries
    /// of the index and the documents they name. The rest of [`Stage::AggByIndex`] is its
    /// pipeline.
    AggIndexRead,
    /// The read of several spans of keys for one request of a command, such as the entries of
    /// an index in each partition of a collection.
    SpansRead,
    /// The read of the documents the entries of an index name, for one request of a command.
    DocumentsFetch,
    /// A message to a core, from its sender to the core's shard taking it off the queue between
    /// the shards: the part of [`Stage::MailboxWait`] before the core's own turn.
    MailboxTransit,
    /// An answer of the device log, from the log's shard to the core's shard taking it: the
    /// part of [`Stage::LogNotify`] before the core's own turn.
    LogNotifyTransit,
    /// In a turn of a core that took a quarter of a millisecond or more, the part spent on
    /// the disk operations that ended: which part makes the long turns that messages wait behind.
    TurnLongIo,
    /// In a turn of a core that took a quarter of a millisecond or more, the part spent on
    /// the answers of the device log: which part makes the long turns that messages wait behind.
    TurnLongLog,
    /// In a turn of a core that took a quarter of a millisecond or more, the part spent on
    /// what the connections read: which part makes the long turns that messages wait behind.
    TurnLongNet,
    /// In a turn of a core that took a quarter of a millisecond or more, the part spent on
    /// the messages of its inbox: which part makes the long turns that messages wait behind.
    TurnLongInputs,
    /// In a turn of a core that took a quarter of a millisecond or more, the part spent on
    /// a background request: which part makes the long turns that messages wait behind.
    TurnLongBackground,
    /// In a turn of a core that took a quarter of a millisecond or more, the part spent on
    /// the work a turn before left to go on: which part makes the long turns that messages wait behind.
    TurnLongResume,
    /// In a turn of a core that took a quarter of a millisecond or more, the part spent on
    /// its tick: which part makes the long turns that messages wait behind.
    TurnLongTick,
    /// In a turn of a core that took a quarter of a millisecond or more, the part spent on
    /// handing out disk operations and frames, with the storage's own steps: which part makes the long turns that messages wait behind.
    TurnLongPump,
    /// A write of a client's command on its connection's shard, from the request sent to its
    /// range's core to the answer back: both hops between the shards with the range's work.
    WriteAsk,
    /// Entries of a core's Raft log from the first one appended to its batch until the batch's
    /// sync is handed to the disk or to the device log.
    LogAppendToSyncOut,
    /// An index build's creation of one index in the catalog and its change to write-only,
    /// each with the wait for its barrier (009 FR-006).
    IndexBuildStart,
    /// The read of one chunk of documents of an index build's backfill.
    IndexBuildScan,
    /// The write of the entries of one chunk of an index build's backfill.
    IndexBuildWrite,
    /// An index build's change of one index to ready.
    IndexBuildReady,
    /// The read of a block from its file by a reader outside the cores, with its wait in the
    /// engine's I/O queue: the shared block cache did not give it the block.
    OutsideBlockRead,
    /// What a piece of a fold waits in the node's queue of pieces before a reactor takes it
    /// (012 FR-039).
    FoldPieceWait,
    /// One call of a `$rerank` stage that scores a batch of its documents with the rerank model (026 FR-086,
    /// FR-088).
    Rerank,
}

impl Stage {
    /// Every stage, in the order `/metrics` gives them.
    pub const ALL: [Stage; 82] = [
        Stage::WriteLatchWait,
        Stage::WriteProposeToApplied,
        Stage::WriteRange,
        Stage::CoreStep,
        Stage::CoreTick,
        Stage::CoreLogDone,
        Stage::CoreDataDone,
        Stage::CoreRequest,
        Stage::CoreDataStep,
        Stage::CoreLsmWork,
        Stage::TxnBegin,
        Stage::TxnIntents,
        Stage::TxnLock,
        Stage::TxnCheck,
        Stage::TxnEnd,
        Stage::TxnOnePhase,
        Stage::TxnResolve,
        Stage::TxnClockWait,
        Stage::TxnStatement,
        Stage::TxnTotal,
        Stage::ScanOutside,
        Stage::ScanCore,
        Stage::ViewWait,
        Stage::ReadClockWait,
        Stage::ReadConfirm,
        Stage::ReadLatchWait,
        Stage::DiskQueueWait,
        Stage::DiskSync,
        Stage::MailboxWait,
        Stage::LogAppendToDurable,
        Stage::LogQueueWait,
        Stage::LogHeld,
        Stage::LogTurnWait,
        Stage::LogWrite,
        Stage::LogSync,
        Stage::LogNotify,
        Stage::PeerFrameFlight,
        Stage::CoreTickLate,
        Stage::HlcBoundWrite,
        Stage::AggScattered,
        Stage::AggByIndex,
        Stage::AggIndexRuns,
        Stage::AggRunsEntries,
        Stage::AggRunsFold,
        Stage::FoldSpanCore,
        Stage::FoldRangeCore,
        Stage::FoldRangePool,
        Stage::CmdFind,
        Stage::CmdInsert,
        Stage::CmdUpdate,
        Stage::CmdDelete,
        Stage::CmdFindAndModify,
        Stage::CmdAggregate,
        Stage::CmdGetMore,
        Stage::CmdCommit,
        Stage::CmdOther,
        Stage::BackgroundWait,
        Stage::StatsPass,
        Stage::StatsRead,
        Stage::StatsBuild,
        Stage::AggIndexRead,
        Stage::SpansRead,
        Stage::DocumentsFetch,
        Stage::MailboxTransit,
        Stage::LogNotifyTransit,
        Stage::TurnLongIo,
        Stage::TurnLongLog,
        Stage::TurnLongNet,
        Stage::TurnLongInputs,
        Stage::TurnLongBackground,
        Stage::TurnLongResume,
        Stage::TurnLongTick,
        Stage::TurnLongPump,
        Stage::WriteAsk,
        Stage::LogAppendToSyncOut,
        Stage::IndexBuildStart,
        Stage::IndexBuildScan,
        Stage::IndexBuildWrite,
        Stage::IndexBuildReady,
        Stage::OutsideBlockRead,
        Stage::FoldPieceWait,
        Stage::Rerank,
    ];

    /// Its label in the metrics.
    pub fn label(self) -> &'static str {
        match self {
            Stage::WriteLatchWait => "write_latch_wait",
            Stage::WriteProposeToApplied => "write_propose_to_applied",
            Stage::WriteRange => "write_range",
            Stage::CoreStep => "core_step",
            Stage::CoreTick => "core_tick",
            Stage::CoreLogDone => "core_log_done",
            Stage::CoreDataDone => "core_data_done",
            Stage::CoreRequest => "core_request",
            Stage::CoreDataStep => "core_data_step",
            Stage::CoreLsmWork => "core_lsm_work",
            Stage::TxnBegin => "txn_begin",
            Stage::TxnIntents => "txn_intents",
            Stage::TxnLock => "txn_lock",
            Stage::TxnCheck => "txn_check",
            Stage::TxnEnd => "txn_end",
            Stage::TxnOnePhase => "txn_one_phase",
            Stage::TxnResolve => "txn_resolve",
            Stage::TxnClockWait => "txn_clock_wait",
            Stage::TxnStatement => "txn_statement",
            Stage::TxnTotal => "txn_total",
            Stage::ScanOutside => "scan_outside",
            Stage::ScanCore => "scan_core",
            Stage::ViewWait => "view_wait",
            Stage::ReadClockWait => "read_clock_wait",
            Stage::ReadConfirm => "read_confirm",
            Stage::ReadLatchWait => "read_latch_wait",
            Stage::DiskQueueWait => "disk_queue_wait",
            Stage::DiskSync => "disk_sync",
            Stage::MailboxWait => "mailbox_wait",
            Stage::LogAppendToDurable => "log_append_to_durable",
            Stage::LogQueueWait => "log_queue_wait",
            Stage::LogHeld => "log_held",
            Stage::LogTurnWait => "log_turn_wait",
            Stage::LogWrite => "log_write",
            Stage::LogSync => "log_sync",
            Stage::LogNotify => "log_notify",
            Stage::PeerFrameFlight => "peer_frame_flight",
            Stage::CoreTickLate => "core_tick_late",
            Stage::HlcBoundWrite => "hlc_bound_write",
            Stage::AggScattered => "agg_scattered",
            Stage::AggByIndex => "agg_by_index",
            Stage::AggIndexRuns => "agg_index_runs",
            Stage::AggRunsEntries => "agg_runs_entries",
            Stage::AggRunsFold => "agg_runs_fold",
            Stage::FoldSpanCore => "fold_span_core",
            Stage::FoldRangeCore => "fold_range_core",
            Stage::FoldRangePool => "fold_range_pool",
            Stage::CmdFind => "cmd_find",
            Stage::CmdInsert => "cmd_insert",
            Stage::CmdUpdate => "cmd_update",
            Stage::CmdDelete => "cmd_delete",
            Stage::CmdFindAndModify => "cmd_find_and_modify",
            Stage::CmdAggregate => "cmd_aggregate",
            Stage::CmdGetMore => "cmd_get_more",
            Stage::CmdCommit => "cmd_commit",
            Stage::CmdOther => "cmd_other",
            Stage::BackgroundWait => "background_wait",
            Stage::StatsPass => "stats_pass",
            Stage::StatsRead => "stats_read",
            Stage::StatsBuild => "stats_build",
            Stage::AggIndexRead => "agg_index_read",
            Stage::SpansRead => "spans_read",
            Stage::DocumentsFetch => "documents_fetch",
            Stage::MailboxTransit => "mailbox_transit",
            Stage::LogNotifyTransit => "log_notify_transit",
            Stage::TurnLongIo => "turn_long_io",
            Stage::TurnLongLog => "turn_long_log",
            Stage::TurnLongNet => "turn_long_net",
            Stage::TurnLongInputs => "turn_long_inputs",
            Stage::TurnLongBackground => "turn_long_background",
            Stage::TurnLongResume => "turn_long_resume",
            Stage::TurnLongTick => "turn_long_tick",
            Stage::TurnLongPump => "turn_long_pump",
            Stage::WriteAsk => "write_ask",
            Stage::LogAppendToSyncOut => "log_append_to_sync_out",
            Stage::IndexBuildStart => "index_build_start",
            Stage::IndexBuildScan => "index_build_scan",
            Stage::IndexBuildWrite => "index_build_write",
            Stage::IndexBuildReady => "index_build_ready",
            Stage::OutsideBlockRead => "outside_block_read",
            Stage::FoldPieceWait => "fold_piece_wait",
            Stage::Rerank => "rerank",
        }
    }
}

/// The counters of one stage, from a cache line boundary (012 FR-031): two stages that cores
/// record at once do not share a line.
#[repr(align(64))]
struct Counters {
    buckets: [AtomicU64; SLOTS],
    sum_nanos: AtomicU64,
}

impl Counters {
    const fn new() -> Counters {
        Counters { buckets: [const { AtomicU64::new(0) }; SLOTS], sum_nanos: AtomicU64::new(0) }
    }
}

static STAGES: [Counters; Stage::ALL.len()] = [const { Counters::new() }; Stage::ALL.len()];

/// The bucket of `nanos`: the first whose bound, 2ⁱ µs, holds it.
fn bucket(nanos: u64) -> usize {
    let micros = nanos.div_ceil(1_000);
    if micros <= 1 {
        return 0;
    }
    // ⌈log₂ micros⌉: a power of two stays in its own bucket.
    let i = (micros - 1).ilog2() as usize + 1;
    i.min(BOUNDS)
}

/// Counts a stage that took `nanos`.
pub fn record(stage: Stage, nanos: u64) {
    let c = &STAGES[stage as usize];
    c.buckets[bucket(nanos)].fetch_add(1, Ordering::Relaxed);
    c.sum_nanos.fetch_add(nanos, Ordering::Relaxed);
}

/// How many times `stage` was recorded.
pub fn count(stage: Stage) -> u64 {
    STAGES[stage as usize].buckets.iter().map(|b| b.load(Ordering::Relaxed)).sum()
}

/// The nanoseconds `stage` added up.
pub fn total_nanos(stage: Stage) -> u64 {
    STAGES[stage as usize].sum_nanos.load(Ordering::Relaxed)
}

/// `nanos` in seconds as Prometheus writes a number: `0.000001`, `1`, `33.554432`.
fn seconds(nanos: u64) -> String {
    let whole = nanos / 1_000_000_000;
    let fraction = nanos % 1_000_000_000;
    if fraction == 0 {
        return whole.to_string();
    }
    let digits = format!("{fraction:09}");
    format!("{whole}.{}", digits.trim_end_matches('0'))
}

/// Writes every stage's histogram to `out`, its buckets cumulative as Prometheus reads them.
pub fn render(out: &mut String) {
    let _ = writeln!(out, "# HELP {NAME} How long each stage of an operation took on this node.");
    let _ = writeln!(out, "# TYPE {NAME} histogram");
    for stage in Stage::ALL {
        let c = &STAGES[stage as usize];
        let label = stage.label();
        let mut total = 0u64;
        for i in 0..BOUNDS {
            total += c.buckets[i].load(Ordering::Relaxed);
            let le = seconds((1u64 << i) * 1_000);
            let _ = writeln!(out, "{NAME}_bucket{{stage=\"{label}\",le=\"{le}\"}} {total}");
        }
        total += c.buckets[BOUNDS].load(Ordering::Relaxed);
        let _ = writeln!(out, "{NAME}_bucket{{stage=\"{label}\",le=\"+Inf\"}} {total}");
        let sum = seconds(c.sum_nanos.load(Ordering::Relaxed));
        let _ = writeln!(out, "{NAME}_sum{{stage=\"{label}\"}} {sum}");
        let _ = writeln!(out, "{NAME}_count{{stage=\"{label}\"}} {total}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn each_stage_starts_a_cache_line() {
        // 012 FR-031.
        assert_eq!(std::mem::align_of::<super::Counters>(), 64);
        assert_eq!(std::ptr::addr_of!(super::STAGES) as usize % 64, 0);
    }

    use super::*;

    #[test]
    fn a_duration_falls_in_the_first_power_of_two_of_microseconds_that_holds_it() {
        assert_eq!(bucket(0), 0);
        assert_eq!(bucket(1_000), 0);
        assert_eq!(bucket(1_001), 1);
        assert_eq!(bucket(2_000), 1);
        assert_eq!(bucket(3_000), 2);
        assert_eq!(bucket(4_000), 2);
        assert_eq!(bucket(1_000_000), 10);
        assert_eq!(bucket((1 << 25) * 1_000), 25);
        assert_eq!(bucket((1 << 25) * 1_000 + 1_000), BOUNDS);
        assert_eq!(bucket(u64::MAX), BOUNDS);
    }

    #[test]
    fn every_stage_has_its_own_label_and_place() {
        for (i, s) in Stage::ALL.iter().enumerate() {
            assert_eq!(*s as usize, i);
        }
        let mut labels: Vec<&str> = Stage::ALL.iter().map(|s| s.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), Stage::ALL.len());
    }

    #[test]
    fn the_text_has_cumulative_buckets_a_sum_and_a_count_per_stage() {
        record(Stage::TxnClockWait, 1_500_000);
        record(Stage::TxnClockWait, 40_000_000_000);
        let mut out = String::new();
        render(&mut out);
        let line = |le: &str| {
            let key = format!("{NAME}_bucket{{stage=\"txn_clock_wait\",le=\"{le}\"}} ");
            out.lines().find_map(|l| l.strip_prefix(key.as_str())).map(str::to_owned)
        };
        let count = count(Stage::TxnClockWait);
        assert!(count >= 2);
        assert_eq!(line("0.001024").as_deref(), Some("0"));
        assert!(line("0.002048").is_some_and(|n| n.parse::<u64>().unwrap() >= 1));
        assert_eq!(line("+Inf"), Some(count.to_string()));
        assert!(out.contains("teseladb_stage_seconds_count{stage=\"txn_clock_wait\"}"));
        assert!(out.contains("teseladb_stage_seconds_sum{stage=\"txn_clock_wait\"} 4"));
        assert_eq!(out.matches("# TYPE").count(), 1);
    }

    #[test]
    fn seconds_are_written_without_trailing_zeros() {
        assert_eq!(seconds(0), "0");
        assert_eq!(seconds(1_000), "0.000001");
        assert_eq!(seconds(1_500_000_000), "1.5");
        assert_eq!(seconds(33_554_432_000), "33.554432");
    }
}
