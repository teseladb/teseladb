//! Faulty variants (002 FR-011): the names the code declares with `cfg(teseladb_bug = "...")`, Raft
//! and its log included (001 FR-023), and
//! the one this binary was built with, with the checker that must catch each one, its plan and its
//! seeds (002 T013). `scripts/sim-mutants.sh` goes through the list and builds one binary per
//! variant.

use crate::faults::FaultPlan;

/// A faulty variant and how the simulator must catch it (data model §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Variant {
    /// Value of `cfg(teseladb_bug = "...")`.
    pub name: &'static str,
    /// Checker that must report it.
    pub checker: &'static str,
    /// Fault plan it runs with.
    pub plan: FaultPlan,
    /// Seeds within which it must be caught.
    pub seeds: u64,
}

/// Declares the variants once: [`VARIANTS`], [`NAMES`] and [`built`] come from the same list.
macro_rules! variants {
    ($(($name:literal, $checker:literal, $plan:ident, $seeds:literal)),* $(,)?) => {
        /// Every variant of the code, in alphabetical order.
        pub const VARIANTS: &[Variant] = &[$(Variant {
            name: $name,
            checker: $checker,
            plan: FaultPlan::$plan,
            seeds: $seeds,
        }),*];

        /// Every variant's name, in alphabetical order.
        pub const NAMES: &[&str] = &[$($name),*];

        /// The variant this binary was built with (`None` for the correct code).
        pub const fn built() -> Option<&'static str> {
            $(if cfg!(teseladb_bug = $name) {
                return Some($name);
            })*
            None
        }
    };
}

variants!(
    ("ack_before_fsync", "durability", Default, 1000),
    // What goes straight to the log of a range and is answered before it is applied is not seen by who looks at an interval
    // (033 FR-004): a SERIALIZABLE transaction misses the name of one that is being prepared (`PreparedReads.tla`), and
    // `rel-txn` finds a cycle between the two.
    ("answered_unseen", "snapshot-isolation", Default, 1000),
    ("apply_uncommitted", "raft_safety", Default, 1000),
    // Group 0's leader grants authorization leases, its own included, on its Raft role alone
    // (013 FR-012, D-073): cut off from the others it keeps authorizing while the rest elect a
    // leader and commit changes it never applies (`authz-fence`).
    ("authz_lease_without_quorum", "authz_fence", Default, 1000),
    // A transaction of SQL commits above the mark its reads were validated up to (033 FR-003): someone wrote what it read
    // in between, and `rel-txn` finds a cycle between serializable ones: seed 2, and 126 of the first 300 (24-12-2026).
    ("commit_above_validated", "snapshot-isolation", Default, 1000),
    // A transaction of SQL commits without asking the ranges whether what it left before a majority had it is there
    // (033 FR-004, `FlyingWrites.tla` with `commit_without_proof`): a leader that falls takes a write with it, and
    // `rel-txn` misses an append of a transaction that committed: seed 11, and 63 of the first 300 (25-12-2026).
    ("commit_before_landing", "snapshot-isolation", Default, 1000),
    // A commit below a push (008 T024): two transactions of `txn-append` close a cycle
    // (`snapshot-isolation`, G-SI), and `search` and `splits` read at a mark above the commit and
    // miss the write (`intents`).
    ("commit_below_push", "intents", Default, 1000),
    // A commit that ignores the reads of its record (008 T043): a reader pushed the transaction by
    // reading its record and read below the intent, and the transaction commits at or below that
    // read: seed 6 of `txn-append` closes a cycle (measured 08-11-2026 on t043 d505e97).
    ("commit_below_record_reads", "snapshot-isolation", Default, 1000),
    // The commit with one entry writes what is left in the memory of the leader, though some of what the transaction did went
    // to the log or was lost (033 FR-004, `KeptWrites.tla`): `rel-txn` sees half of a transaction: seed 1, and 173 of the
    // first 300 (25-12-2026).
    ("commit_what_is_left", "snapshot-isolation", Default, 1000),
    // A recovery that looks for another transaction's record (008): it finds none, answers that
    // the transaction never began and leaves that record aborted; the transaction itself goes on
    // and commits, and `txn_recovery` finds the recovery that answered «not committed».
    ("decision_not_durable", "txn_recovery", Default, 1000),
    // The chunker closes each window one token short (026 T139): the embedding leader of `embed`
    // cuts its documents elsewhere than the oracle, which chunks on its own, and a replica keeps
    // passages with other offsets (`embed`).
    ("embed_chunker_cuts_elsewhere", "embed", Default, 1000),
    // A copy waits as any version and, once the embedding mark and the GC threshold pass it,
    // retires the derived writes of its origin (026 T201): `embed`, whose writers repeat texts and
    // whose ranges keep a short history, finds a copy a read at the threshold sees without vectors.
    ("embed_gc_retires_before_copy", "embed", Default, 1000),
    // An inference thread gives each row of a batch's output to the next text of the batch (026
    // T330): the graph index of `embed`, whose jobs carry the passages of several documents, finds a
    // replica whose version holds another text's vector.
    ("embed_inference_other_text", "embed", Default, 1000),
    // A derived write lands on another version of its document than its order's (026 T201):
    // `embed` finds a replica whose version holds another text's passages.
    ("embed_order_to_other_version", "embed", Default, 1000),
    // A copy of a model counts whatever its version (026 T114): the node of `embed` that holds
    // another version of the indexes' model leads ranges and embeds with it, and a replica keeps
    // vectors other than the oracle's (`embed`).
    ("embed_other_model_version", "embed", Default, 1000),
    // A replaced version stops waiting for its derived write once its successor's applies (026
    // T201): `embed` finds a version the embedding mark passed without its derived write.
    ("embed_replaced_version_loses_write", "embed", Default, 1000),
    // A search with text answers without waiting for the vectors of the versions at its mark (026
    // T114): `embed` finds an answer that ranks a document by the vectors of an older version
    // (seed 3, measured 06-12-2026 on lane/e026-ge once searches no longer starved).
    ("embed_search_without_wait", "embed", Default, 1000),
    // A `sparse` search weighs each token of its text with the next token's weight of the
    // model's table (026 T351): `embed` finds a sparse answer whose scores are not the oracle's.
    ("embed_sparse_query_other_token", "embed", Default, 1000),
    // The first derived write applied after a change of leader takes its version off the
    // waiting list without storing it (026 T201): `embed` finds a version the embedding mark
    // passed without its derived write.
    ("embed_vector_lost_after_leader_change", "embed", Default, 1000),
    ("follower_local_read", "linearizable", Default, 1000),
    ("follower_read_above_closed", "mvcc", Default, 1000),
    ("fsync_retry_success", "recovery", Default, 1000),
    // A restarted node whose clock is behind writes below marks the range already gave out: the
    // order of a document's versions breaks against the reads answered before (`mvcc`, seed 32
    // of `range-docs`); a lost version (`durability`) needs two writes to fall on one mark, which
    // the node number in the logical counter makes rarer (D-003).
    ("hlc_regress_restart", "mvcc", Heavy, 1000),
    // A search index that keeps a document's old version when a newer one comes (011 T018): the
    // `search` workload finds a search whose documents are not those of the collection.
    ("indexer_skips_version", "search_results", Default, 1000),
    // What goes from the memory of the leader to the log leaves the memory when its entry is proposed, and nobody finds it
    // until the entry is applied (033 FR-004): seed 107, the only one of the first 300 (25-12-2026).
    ("kept_until_proposed", "snapshot-isolation", Default, 1000),
    // A permanent learner whose log counts for the majority (025 FR-080, T197): in the
    // `non-voting` family a leader commits with the learner and one voter of three, and the two
    // others elect a leader that never had the entry: two replicas apply different entries at
    // one index (`raft_safety`, seed 2 of `non-voting`; measured 30-11-2026 on 025-lane-wire).
    ("learner_counts", "raft_safety", Default, 1000),
    ("lease_without_check_quorum", "raft_safety", Default, 1000),
    // Search segments that score with the statistics of their own range only (011 T018): once the
    // ranges split, the `search` workload's scores differ from one segment's over every document.
    ("local_only_stats", "search_results", Default, 1000),
    // A range a split shrank answers the part of an interval it still holds (014 T020): the reader
    // takes the rest as read, and a cursor of `changes` misses the changes there or a search of
    // `search` answers documents other than those one segment over the committed ones gives.
    ("lose_events_on_split", "changes_delivery", Default, 1000),
    ("memory_raft_ack", "raft_safety", Default, 1000),
    // A range frozen for a merge goes on writing (007 T017): a write the right range acknowledged
    // after its state went to the left one is missing on the replicas that had not applied it
    // (`durability`, seed 4 of `split-merge`), and `changes`, whose ranges split and merge under
    // its writers, answers no write after the heal within the window (`liveness`).
    ("merge_without_freeze", "liveness", Default, 1000),
    // Group 0 goes on taking orders on the descriptors it handed over to the Meta2 ranges (007
    // T028): a change it acknowledged afterwards is missing from the Meta2 range that holds the
    // descriptor, and the next lookup there sees an older term.
    ("meta2_stale_route", "meta2", Default, 1000),
    // Writes that do not wait for each other's latches: two read-modify-writes of one document read
    // the same version and both succeed. Each answer names the value its write found (a fresh
    // evaluation gives it as its result), so the history holds two writes over the same value:
    // `durability`, which runs before `linearizable`, finds the first one acknowledged, overwritten
    // by no write and missing from the chain of the last read; `linearizable` also rejects that
    // history.
    ("no_latch_inc", "durability", Default, 1000),
    // A node that loses a vote and does not start its election timer again: a group can stay
    // without a leader, and `relocate` gets no write answered after the heal (`liveness`, seed
    // 3; measured 04-11-2026 on main f55d8d7).
    ("no_timer_after_lost_vote", "liveness", Heavy, 1000),
    // A read outside the core that does not look at the writes holding latches (005 T049): a
    // write in flight then takes a mark below it, and `outside-reads` sees a read miss a write
    // the majority acknowledged below its mark (`mvcc`, seed 3, measured 09-11-2026).
    ("outside_ignores_latches", "mvcc", Default, 1000),
    // A proposal the leader refuses leaves its value pending (005 T054): the next write of the key
    // goes on a value that never was in the log, and `range-docs` finds a write acknowledged with
    // `w: 1` in no value and no rollback file (`rollback`, seed 2, measured 09-11-2026).
    ("pending_on_refusal", "rollback", Default, 1000),
    ("plain_write_fails_on_intent", "plain_writes", Default, 1000),
    // A push by read that leaves no read in the cache of the record's key (008 T043): a commit
    // evaluated after it goes at or below the reader's mark, and seed 5 of `txn-append` closes a
    // cycle (measured 08-11-2026 on t043 d505e97).
    ("push_read_not_cached", "snapshot-isolation", Default, 1000),
    // A node that lets every write of a tenant through, whatever its quota (007 T059): the
    // `tenants` workload fills a tenant past its quota by more than a write per node.
    ("quota_ignored", "tenant_limits", Default, 200),
    // A batch of ReadIndex reads answered as soon as its round leaves (005 FR-009): a leader cut
    // off from its quorum serves a read at an index below a commit the new leader already made.
    ("read_batch_without_round", "raft_safety", Default, 1000),
    ("read_before_term_commit", "raft_safety", Default, 1000),
    ("read_skips_inflight_write", "mvcc", Default, 1000),
    // A reader that ignores an intent (008 T024): a read that misses a committed write whose intent
    // it read past (`intents` in the workloads over `splits`), a read of every account of
    // `txn-bank` that adds up to less than the total, or a cycle of `txn-append`.
    ("reader_ignores_intent", "intents", Default, 1000),
    // A reader that ignores what its push found (008 T029): it reads below the intent of a
    // transaction that committed at or below its mark, and a read of every account of `txn-bank`
    // misses one side of a transfer (seed 1).
    ("reader_ignores_push_result", "bank-total", Default, 1000),
    // Reads that do not wait for the pipelined writes of their keys (005 T054): `range-docs` sees
    // a read miss a write committed below its mark (`mvcc`, seed 1, measured 09-11-2026).
    ("reads_skip_pipelined", "mvcc", Default, 1000),
    // A reaper that removes a client transaction's record as soon as it is final (008 record GC):
    // `txn_recovery` finds a removal with no later transaction of its session and its session's
    // time not over.
    ("record_forgotten_early", "txn_recovery", Default, 1000),
    // A recovery that answers «aborted» for a record that does not exist and leaves none (008):
    // the transaction's coordinator, whose first write comes after it, begins and commits it.
    ("record_not_fenced", "txn_recovery", Default, 1000),
    // The reads that a transaction of SQL validates leave no mark, neither in the clock of the leader nor in the cache of
    // the range (033 FR-003): whoever writes them later commits below, and `rel-txn` finds a cycle between serializable
    // ones: seed 46, and 3 of the first 300 (24-12-2026). Without only one of the two the writes still go above, so that
    // is no variant.
    ("refresh_leaves_no_mark", "snapshot-isolation", Default, 1000),
    ("release_log_before_flush", "lsm", Default, 1000),
    // Intents resolved before the commit is durable (008 T024): a transaction of `txn-append` reads
    // a value of one that then aborted (`snapshot-isolation`, G1a), `txn-bank`'s read of every
    // account finds a total other than the starting one, and a cursor of `changes` emits a write
    // whose commit never became durable.
    ("resolve_before_durable_commit", "snapshot-isolation", Default, 1000),
    ("resolved_intent_reappears", "lsm", Default, 1000),
    ("rollback_unrecorded", "rollback", Default, 1000),
    // A change of a row does not look at whether the row is still the one it was worked out from (033 FR-001): two
    // appends to one list in `rel-txn` leave only the last one: seed 1, and 242 of the first 300 (24-12-2026).
    ("row_check_skipped", "snapshot-isolation", Default, 1000),
    // A session that writes or locks a row by itself (033 FR-021, `SharedRows.tla`) and lets one of the steps out.
    ("session_counts_late", "snapshot-isolation", Default, 1000),
    ("session_goes_on_blind", "snapshot-isolation", Default, 1000),
    ("session_ignores_closed", "handed-over", Default, 1000),
    ("session_ignores_latch", "snapshot-isolation", Default, 1000),
    ("session_ignores_releases", "snapshot-isolation", Default, 1000),
    // A session of SQL takes its marks from the wall clock of its node whatever the cores say of it (005 FR-006): one that
    // went back reads below commits that were answered before. `rel-txn` finds the clock that it trusted: seed 1, and 153 of the
    // first 300 (25-12-2026).
    ("session_trusts_its_clock", "session-clock", Heavy, 1000),
    // A split completed on an end that matches its cut (007 A007-3-1): with a merge that undid an
    // earlier cut at the same key, a replica behind that merge ends there too, Group 0 records a
    // range that no split made, and the replicas past the merge still hold its keys. The
    // workloads split again now and then where a merge undid a cut, so seed 1 of `multirange`
    // finds it (measured 04-11-2026; before, only the odd seed cut twice at one key).
    ("split_done_by_end", "range_bounds", Heavy, 1000),
    // The split retracts the intents of the half that moves (007 T017): a transaction that commits
    // loses its write there, and `splits` reads an older value at a mark above its commit
    // (`intents`). The cursors of `changes` find it too: a transaction emitted in part.
    ("split_loses_intents", "intents", Default, 1000),
    // A deposed leader's read: `range-docs` reads again at that mark and sees another version, which
    // the `mvcc` check reports before the history is checked, and the workloads over `splits` read
    // a value committed above its mark (`intents`).
    ("stale_lease_read", "intents", Default, 1000),
    // A tenant whose suspension is forgotten (007 T059): `tenants` serves it on a node that
    // applied the suspension.
    ("suspend_ignored", "tenant_limits", Default, 200),
    // The client says that its transaction was undone when the answer to its commit of one entry is lost, without asking the
    // range (033 FR-004): seed 3, and 117 of the first 300 (25-12-2026).
    ("undo_without_asking", "snapshot-isolation", Default, 1000),
    // An insert of a row takes another transaction's intent on its key as free: both transactions
    // insert the one row, and the second to commit leaves the first one's out (`snapshot-isolation`,
    // in the new rows of `rel-txn`).
    ("unique_ignores_intents", "snapshot-isolation", Default, 1000),
    // A leader's view serves a read at a mark above its closed mark (025 FR-023): `outside-reads`
    // reads at the leader's clock and misses a write still in the range's log at or below the mark
    // (`mvcc`).
    ("view_serves_above_closed", "mvcc", Default, 1000),
    ("vote_after_restart", "raft_safety", Default, 1000),
    ("vote_during_lease", "raft_safety", Default, 1000),
    ("vote_twice", "raft_safety", Default, 1000),
    ("wal_release_hardstate", "recovery", Default, 1000),
    // A leader at the edge of the clock margin, cut off while its lease reads go on (002 research
    // R3e): the next leader writes below them unless the read cache's floor holds it. The voters
    // carry the old leader's clock to the new one (D-069), so only a write within the edge's
    // 90-110 ms of the last lease read shows it, and the election guard (150 ms) comes 40 ms after
    // the lease (110 ms). `range-docs` makes that write: while such a leader is cut off its
    // clients read through it until its lease ends and then write the same documents through the
    // next leader as soon as it leads (75 seeds in 1 000 caught, the first at seed 11). The
    // variant also leaves out the raise of the new leader's clock to the cache's minimum (005
    // research R12): every read takes its mark from the leader's clock or puts it in the clock, so
    // its own later writes go above it anyway, and the cache starts afresh each term, so its
    // minimum is all the floor carries from one leader to the next (D-083, the same rule as
    // `HlcLease.tla`).
    ("write_below_read", "mvcc", Heavy, 1000),
    // A write kept in memory does not look at whether what the transaction had in the key is still there (033 FR-004): a lock
    // lost with the leader lets another one in: seed 14, and 14 of the first 300 (25-12-2026).
    ("write_without_lock", "snapshot-isolation", Default, 1000),
    // Reads without the uncertainty window (008 FR-008): a transaction that begins on a node whose
    // clock is behind, after another's commit on a node whose clock is ahead was acknowledged,
    // reads below that commit and misses it; the real-time order of `txn-append` finds the cycle
    // of its `rw` and the other's `rt` (G-SI-realtime). The ±50 ms of the default clocks suffice.
    ("zero_uncertainty", "snapshot-isolation", Default, 1000),
    // The balancer places replicas without the zones (018 T007): a range inside an interval keeps
    // replicas outside its zone's nodes, or one crosses an interval's edge.
    ("zones_ignored", "zones", Default, 1000),
);

/// The line of `--list-variants`: `<cfg> <checker> <plan> <seeds>`.
pub fn line(v: &Variant) -> String {
    format!("{} {} {} {}", v.name, v.checker, v.plan.name(), v.seeds)
}

/// Checks that this binary is the one of `wanted`: a usage error otherwise, with how to build it.
pub fn check(wanted: &str) -> Result<(), String> {
    if !NAMES.contains(&wanted) {
        return Err(format!("unknown variant: {wanted} ({})", NAMES.join(", ")));
    }
    check_built(built(), wanted)
}

/// [`check`] for a binary built with `built`.
fn check_built(built: Option<&str>, wanted: &str) -> Result<(), String> {
    match built {
        Some(b) if b == wanted => Ok(()),
        Some(b) => Err(format!("this binary was built with variant {b}, not {wanted}")),
        None => Err(format!(
            "this binary was built without a faulty variant; build it with \
             RUSTFLAGS='--cfg teseladb_bug=\"{wanted}\"' \
             (scripts/sim-mutants.sh does it)"
        )),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_sorted_and_the_check_says_what_is_wrong() {
        assert!(NAMES.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(VARIANTS.iter().map(|v| v.name).collect::<Vec<_>>(), NAMES);
        assert_eq!(line(&VARIANTS[0]), "ack_before_fsync durability default 1000");
        assert_eq!(built(), None, "the tests run on the correct code");
        assert!(check("vote_twice").unwrap_err().contains("built without a faulty variant"));
        assert!(check("nope").unwrap_err().starts_with("unknown variant: nope"));
        // A binary built with a faulty variant runs only that one.
        assert_eq!(check_built(Some("vote_twice"), "vote_twice"), Ok(()));
        let other = check_built(Some("ack_before_fsync"), "vote_twice").unwrap_err();
        assert!(other.contains("built with variant ack_before_fsync, not vote_twice"), "{other}");
    }
}
