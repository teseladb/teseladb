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
    ("apply_uncommitted", "raft_safety", Default, 1000),
    // The scan of a released window's files keeps the row of a document written again locally over a released one
    // (025 FR-064, lane SIM1): the SQL reads of `sql-archive` give that key twice, the local one and the file's
    // (`sql_equivalence`).
    ("archive_local_rewrite_loses", "sql_equivalence", Default, 1000),
    // A read takes the archived files of windows released above its mark (025 T159): `sql-archive`
    // reads below a window's `Release` and gets the documents of the window written after its mark
    // (`sql_equivalence`; those it sees locally win over the files' rows since lane SIM1).
    ("archive_read_before_release", "sql_equivalence", Default, 1000),
    // A rotation of the cluster's archive keys replaces them instead of adding one (025 FR-066, lane R5):
    // `sql-archive` seals each window with the current key on a drawn node, rotates and rebuilds nodes, and a read of
    // a window sealed before the rotation finds no key to open it (`sql_equivalence`).
    ("archive_rotation_drops_old_keys", "sql_equivalence", Default, 1000),
    // Group 0's leader grants authorization leases, its own included, on its Raft role alone
    // (013 FR-012, D-073): cut off from the others it keeps authorizing while the rest elect a
    // leader and commit changes it never applies (`authz-fence`).
    ("authz_lease_without_quorum", "authz_fence", Default, 1000),
    // A capped insert that evicts only past `max`: the `special-collections` workload's next read
    // finds the collection over `size` with several documents (015 T010).
    ("capped_exceeds_size", "capped", Default, 1000),
    // A transaction of SQL commits above the mark its reads were validated up to (033 FR-003): someone wrote what it read
    // in between, and `rel-txn` finds a cycle between serializable ones: seed 2, and 126 of the first 300 (24-12-2026).
    ("commit_above_validated", "snapshot-isolation", Default, 1000),
    // A commit below a push (008 T024): `splits` reads at a mark above the commit and misses the
    // write (`intents`, seed 7 on main 842d14f). Seed 1 of `txn-append` finds it first: two
    // transactions close a cycle (`snapshot-isolation`, G-SI; measured 04-11-2026 with the
    // fixes of seeds 883 of `indexes` and 790 and 548 of `search`). Measured 14-11-2026 with
    // `--only`: seed 6 of `search` finds it first, a read at a mark above the commit that misses
    // the write (`intents`); `txn-append` still closes a G-SI cycle, at seed 9.
    ("commit_below_push", "intents", Default, 1000),
    // A commit that ignores the reads of its record (008 T043): a reader pushed the transaction by
    // reading its record and read below the intent, and the transaction commits at or below that
    // read: seed 6 of `txn-append` closes a cycle (measured 08-11-2026 on t043 d505e97).
    ("commit_below_record_reads", "snapshot-isolation", Default, 1000),
    // A range writes the counts' key without the intents word while intents are unresolved (007
    // FR-039, MQLR row 13): `indexes`, whose writes are transactions on documents, applies a
    // counted resolution while another transaction's intents lie on a document, and the key that
    // entry wrote says none (`doc_counts`).
    ("counts_short_layout_drops_intents", "doc_counts", Default, 1000),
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
    // A cursor whose resolved mark ignores the pending intents (014 T020): a transaction commits
    // at its intents' mark below what the cursor read past, and `changestream` never emits it
    // (seed 6). Since a search reads up to its own mark (011 FR-010), the `search` workload finds
    // it too (seed 11): a search misses a transaction committed at its intents' mark. Since a
    // range answers by bytes instead of one second at a time (014 T027), `changestream` finds it
    // first, at seed 7 (`changestream_delivery`; measured 04-11-2026 on main e64db16). Since the
    // workloads split again where a merge undid a cut, `search` finds it first, at seed 6
    // (`search_results`; measured 04-11-2026 on lane1 89c89a1).
    ("emit_above_resolved", "search_results", Default, 1000),
    ("follower_local_read", "linearizable", Default, 1000),
    ("follower_read_above_closed", "mvcc", Default, 1000),
    ("fsync_retry_success", "recovery", Default, 1000),
    // A restarted node whose clock is behind writes below marks the range already gave out: the
    // order of a document's versions breaks against the reads answered before (`mvcc`, seed 32
    // of `range-docs`); a lost version (`durability`) needs two writes to fall on one mark, which
    // the node number in the logical counter makes rarer (D-003). The `reshard` workload finds it
    // first, at seed 17: a read of the new order shows for a document a value other than its last
    // committed write at or below the read's mark (measured 03-11-2026 on main be6ca33).
    ("hlc_regress_restart", "reshard", Heavy, 1000),
    // A search index that keeps a document's old version when a newer one comes (011 T018): the
    // `search` workload finds a search whose documents are not those of the collection.
    ("indexer_skips_version", "search_results", Default, 1000),
    // A permanent learner whose log counts for the majority (025 FR-080, T197): in the
    // `non-voting` family a leader commits with the learner and one voter of three, and the two
    // others elect a leader that never had the entry: two replicas apply different entries at
    // one index (`raft_safety`, seed 2 of `non-voting`; measured 30-11-2026 on 025-lane-wire).
    ("learner_counts", "raft_safety", Default, 1000),
    ("lease_without_check_quorum", "raft_safety", Default, 1000),
    // Search segments that score with the statistics of their own range only (011 T018): once the
    // ranges split, the `search` workload's scores differ from one segment's over every document.
    ("local_only_stats", "search_results", Default, 1000),
    // A range a split shrank answers the part of a stream's interval it still holds (014 T020):
    // the cursor takes the rest as read and `changestream` misses the changes there (seed 1: a
    // transaction emitted in part). A search index reads its changes through the same feed, and
    // `search` finds it at seed 2 (a search answers documents other than those one segment over
    // the committed documents gives). Measured 04-11-2026 with the fixes of seeds 883 (`indexes`),
    // 790 and 548 (`search`); before them `search` found it first, at seed 1, and `changestream`
    // at seed 3.
    ("lose_events_on_split", "changestream_delivery", Default, 1000),
    ("memory_raft_ack", "raft_safety", Default, 1000),
    // A range frozen for a merge goes on writing (007 T017): a write the right range acknowledged
    // after its state went to the left one is missing on the replicas that had not applied it
    // (`durability`, seed 4 of `split-merge`). The `changestream` workload, whose ranges split and
    // merge under its writers, finds it first, at seed 1: after the heal no write of its
    // documents is answered within the window (`liveness`; measured 03-11-2026 on main f3f92e6).
    ("merge_without_freeze", "liveness", Default, 1000),
    // Group 0 goes on taking orders on the descriptors it handed over to the Meta2 ranges (007
    // T028): a change it acknowledged afterwards is missing from the Meta2 range that holds the
    // descriptor, and the next lookup there sees an older term.
    ("meta2_stale_route", "meta2", Default, 1000),
    // A write across ranges that does not remove the entries of the version it replaces: the
    // `indexes` workload's next read of everything finds an entry no document needs.
    ("multirange_write_without_index_delta", "index_consistency", Default, 1000),
    // Writes that do not wait for each other's latches: two read-modify-writes of one document read
    // the same version and both succeed. Each answer names the value its write found (a fresh
    // evaluation gives it as its result), so the history holds two writes over the same value:
    // `durability`, which runs before `linearizable`, finds the first one acknowledged, overwritten
    // by no write and missing from the chain of the last read (seed 1 of `changestream`: write
    // 1/178 of `c1-178`, measured 03-11-2026 on main be6ca33); `linearizable` also rejects that
    // history.
    ("no_latch_inc", "durability", Default, 1000),
    // A node that loses a vote and does not start its election timer again: a group can stay
    // without a leader, and `relocate` gets no write answered after the heal (`liveness`, seed
    // 3). On main f3f92e6 the cursors of `changestream` found it first, at seed 1 (none emitted a
    // change while transactions committed); since then seed 1 of `changestream` heals in time and
    // `relocate` at seed 3 is the first (measured 04-11-2026 on main f55d8d7, before the
    // `authz-fence` workload, and again with it).
    ("no_timer_after_lost_vote", "liveness", Heavy, 1000),
    // A read outside the core that does not look at the writes holding latches (005 T049): a
    // write in flight then takes a mark below it, and `outside-reads` sees a read miss a write
    // the majority acknowledged below its mark (`mvcc`, seed 3, measured 09-11-2026).
    ("outside_ignores_latches", "mvcc", Default, 1000),
    // A coordinator that combines one range's partial group twice (010 T026): the `queries`
    // workload's next group differs from the reference evaluator's.
    ("partial_double_count", "queries-oracle", Default, 1000),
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
    // A reader that ignores an intent (008 T024): the index maintenance of `indexes` reads past
    // an intent and leaves an entry missing (`index_consistency`, seed 2). Seed 1 of `txn-bank`
    // finds it first: a committed read of every account adds up to less than the total
    // (`bank-total`; measured 04-11-2026 with the fixes of seeds 883 of `indexes` and 790 and 548
    // of `search`; on main 842d14f `indexes` found it first, at seed 1). Since then seed 1 of
    // `indexes` decides again: `index_consistency` (measured 11-11-2026 on 96a2dd48, where seed 1
    // of `txn-append` found it with `snapshot-isolation`, and with the pipelined intents of 008
    // FR-021, where `indexes` finds it first). Measured 14-11-2026 with `--only`: seed 1 of
    // `changestream`, which sorts before `indexes`, finds it first, a read that misses a committed
    // write whose intent it read past (`intents`); `indexes` still finds it at seed 2.
    ("reader_ignores_intent", "intents", Default, 1000),
    // A reader that ignores what its push found (008 T029): it reads below the intent of a
    // transaction that committed at or below its mark. Seed 1 fails in two workloads: `indexes`,
    // whose index maintenance reads the old document and leaves entries no document needs, and
    // `txn-bank`, whose read of every account misses one side of a transfer. `scripts/sim-mutants.sh`
    // takes the first workload by name within the lowest seed, so `indexes` decides.
    ("reader_ignores_push_result", "index_consistency", Default, 1000),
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
    // A resharding that renames without the writes after its last read of the history (018
    // T002): the `reshard` workload reads a value of the old order the copy never took.
    ("reshard_cutover_loses_writes", "reshard", Default, 1000),
    // The ranges take the writes of a resharding's critical section (018 T005): a plain write that
    // read `old` lands in the old order after the copy's last read of it.
    ("reshard_without_fence", "reshard", Default, 1000),
    // Intents resolved before the commit is durable (008 T024): a transfer's intents resolved on
    // one account while its commit is lost, and `txn-bank`'s read of every account finds a total
    // other than the starting one (`bank-total`, seed 9). On main f3f92e6 seed 1 of `txn-append`
    // found it first (`snapshot-isolation`); on main 78568c9, before the changes of 04-11 to the
    // clock rule and the coordinator, it no longer did (measured 04-11-2026). With the pipelined
    // intents of 008 FR-021 seed 7 of `changestream` finds it first: a change delivered for a
    // write whose commit never became durable (`changestream_delivery`, measured 11-11-2026).
    // Measured 14-11-2026 with `--only`: seed 1 of `txn-append` finds it first, a transaction
    // that read a value of one that then aborted (`snapshot-isolation`, G1a); `changestream`
    // finds it at seed 19 (`intents`) and its delivery checker at seed 45.
    ("resolve_before_durable_commit", "snapshot-isolation", Default, 1000),
    ("resolved_intent_reappears", "lsm", Default, 1000),
    ("rollback_unrecorded", "rollback", Default, 1000),
    // A change of a row does not look at whether the row is still the one it was worked out from (033 FR-001): two
    // appends to one list in `rel-txn` leave only the last one: seed 1, and 242 of the first 300 (24-12-2026).
    ("row_check_skipped", "snapshot-isolation", Default, 1000),
    // A search that answers before its segments reach its mark (011 T018): the `search` workload
    // finds an answer below the mark the search asked for.
    ("search_without_wait", "search_results", Default, 1000),
    // A split completed on an end that matches its cut (007 A007-3-1): with a merge that undid an
    // earlier cut at the same key, a replica behind that merge ends there too, Group 0 records a
    // range that no split made, and the replicas past the merge still hold its keys. The
    // workloads split again now and then where a merge undid a cut, so seed 1 of `multirange`
    // finds it (measured 04-11-2026; before, only the odd seed cut twice at one key).
    ("split_done_by_end", "range_bounds", Heavy, 1000),
    // The split retracts the intents of the half that moves (007 T017): a transaction that commits
    // loses its write there, and `splits` reads an older value at a mark above its commit
    // (`intents`), first at seed 7 since a range answers changes by bytes (014 T027). The cursors
    // of `changestream` find it too, at seed 55: a transaction emitted in part
    // (`changestream_delivery`; measured 04-11-2026 on main e64db16).
    ("split_loses_intents", "intents", Default, 1000),
    // A stream resumed inside a transaction takes the token's mark for the whole transaction
    // (014 T020): `changestream` sees the rest of the transaction dropped after a short batch.
    ("split_txn_events", "changestream_delivery", Default, 1000),
    // A counted operator gives its batches without their last row (025 FR-039, EXPLAIN ANALYZE): `sql-exchange`
    // counts the operators of some statements, which must give the rows of one core all the same.
    ("sql_analyze_changes_rows", "sql_equivalence", Default, 1000),
    // A broadcast build side reaches only the first partition (lane R7): the joins of `sql-exchange`'s other
    // partitions miss its rows, other rows than one core's.
    ("sql_broadcast_to_one_partition", "sql_equivalence", Default, 1000),
    // Partition 0 of a keyed stage fed by another stage drops what that stage sent it (lane STG): the
    // chained statements of `sql-exchange` lose those rows, other rows than one core's.
    ("sql_chained_stage_loses_partition", "sql_equivalence", Default, 1000),
    // A receiver builds again a chunk it took from an earlier attempt (025 T115): `sql-exchange`
    // kills attempts in the middle and the retried chunks come twice, other rows than one core's.
    ("sql_chunk_applied_twice", "sql_equivalence", Default, 1000),
    // The last partition never gets the end of a chunk it got rows of (025 FR-046, lane SIM1): its receiver of
    // `sql-exchange` stays short of those rows, or hears its sender end with a chunk not whole (`sql_equivalence`).
    ("sql_chunk_end_skipped", "sql_equivalence", Default, 1000),
    // The hash join loses the marks of the chunks before at each pass over a chunked stretch's probe rows (025
    // FR-034, lane SIM1): `sql-exchange`'s joins of heavy keys under a few KiB give a semi join's rows once per chunk,
    // and outer and anti joins' matched rows as unmatched (`sql_equivalence`).
    ("sql_chunk_unmatched_bit_lost", "sql_equivalence", Default, 1000),
    // A leader keeps the last view it built while no statement asks for closed marks (025 FR-023,
    // MQLR row 4): after a quiet spell longer than the demand's span, `sql`'s first statement takes
    // the view's old closed mark as current and misses a write the range answered during the spell.
    ("sql_closed_mark_stale_after_idle", "sql_equivalence", Default, 1000),
    // A sender loses the first batch of its second chunk (025 T115): the receiver of `sql-exchange`
    // sees a frame out of order.
    ("sql_exchange_loses_batch", "sql_equivalence", Default, 1000),
    // A node's footer cache keeps ranges by the object's name and place from its end, its version left out (025
    // FR-067, lane SIM1): `sql-archive` writes an object again under its name, of any length, and a SQL read on a node
    // that kept its old footer finds a file that is not its manifest entry's (`sql_equivalence`).
    ("sql_footer_cache_ignores_version", "sql_equivalence", Default, 1000),
    // The first fragment of a statement reads its range one tick after the statement's mark
    // (025 T083): `sql` runs the statement over a write the mark must hide, and `sql_equivalence`
    // finds rows other than those of the equivalent aggregation at the mark.
    ("sql_fragment_other_mark", "sql_equivalence", Default, 1000),
    // A fragment or partition keeps running once its node lost the coordinator's (025 FR-025, lane R3):
    // `sql-exchange` loses coordinators in the middle of exchanges, and once every live node noticed, the senders,
    // credit and partitions the statement still holds there are a leak (`sql_resources`).
    ("sql_fragment_outlives_coordinator", "sql_resources", Default, 1000),
    // A gate of the SQL frames or of chained stages counts a node that recorded no protocol as reading it (025
    // FR-056, lane SIM1): `sql-exchange`'s clusters with a node of the build before that just joined send it a fragment
    // or a chained stage it does not read (`sql_equivalence`).
    ("sql_gate_counts_unrecorded_nodes", "sql_equivalence", Default, 1000),
    // A `linearizable` statement reads at the coordinator's clock (025 FR-081, lane R8): `sql` confirms writes on
    // leaders whose clocks run ahead, and the statement misses them.
    ("sql_linearizable_at_coordinator_clock", "sql_equivalence", Default, 1000),
    // The closed mark of the views is taken below a write they answered or a commit of the session (025 FR-023,
    // lane H): `sql`'s statement misses a write answered before it began.
    ("sql_mark_below_answered_write", "sql_equivalence", Default, 1000),
    // A cut of keyed stages opens bottom-up (025 FR-043, lane SIM1): the first frames of `sql-exchange`'s leaves and
    // lower stages reach their node before the partitions they go to listen (`sql_equivalence`).
    ("sql_open_bottom_up", "sql_equivalence", Default, 1000),
    // The partial half of a top-k aggregation keeps one candidate fewer than its limit (lane R7): `sql-exchange`'s
    // final half misses a group.
    ("sql_partial_topk_drops_candidate", "sql_equivalence", Default, 1000),
    // A receiver never gives back the credit it owes (025 T115): the senders of `sql-exchange`
    // stall once they spent their first credit.
    ("sql_receiver_ignores_credit", "sql_equivalence", Default, 1000),
    // A statement on replicas reads below the client's `afterClusterTime` (025 T074b, lane R8): `sql` misses a write
    // the client saw.
    ("sql_replica_mark_below_after", "sql_equivalence", Default, 1000),
    // A fragment's next attempt goes to a node the statement lost (025 FR-055, lane R3): the dead nodes of
    // `sql-exchange` hang, the attempt never answers and the exchange stalls.
    ("sql_retry_on_lost_node", "sql_equivalence", Default, 1000),
    // A leader's view serves a mark above its closed mark (025 FR-023, lane H): `sql`'s fragment misses a write still
    // in the range's log at or below the statement's mark.
    ("sql_view_serves_above_closed", "sql_equivalence", Default, 1000),
    // A deposed leader's read: `range-docs` reads again at that mark and sees another version, which
    // the `mvcc` check reports before the history is checked (seed 1), and `splits` reads a value
    // committed above its mark (`intents`, seed 1). Seed 1 of `changestream`, first by name, fails
    // too: since a range answers changes by bytes (014 T027) its documents' history is not
    // linearizable (`linearizable`; measured 04-11-2026 on main e64db16). Since the workloads
    // split again where a merge undid a cut, seed 1 of `changestream` first reads a value committed
    // above its mark (`intents`; measured 04-11-2026 on lane1 89c89a1).
    ("stale_lease_read", "intents", Default, 1000),
    // A tenant whose suspension is forgotten (007 T059): `tenants` serves it on a node that
    // applied the suspension.
    ("suspend_ignored", "tenant_limits", Default, 200),
    // The TTL monitor's cutoff adds the index's seconds instead of taking them away: the `indexes`
    // workload's delete takes a document that has not expired.
    ("ttl_deletes_live", "ttl", Default, 1000),
    // A transaction's intent on an index entry taken as free: two documents with one value of a
    // unique index both write its entry, and the `indexes` workload's read finds one without it.
    ("unique_ignores_intents", "index_consistency", Default, 1000),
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
