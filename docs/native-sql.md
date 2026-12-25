# Native SQL

This page is for whoever maintains the native SQL of TeselaDB: which crate owns what, the path a statement takes
from its text to its rows, how it is scheduled on the cores, which mark it reads at, how the cluster learns to speak
it during an upgrade, how it is tested, and where each requirement of its specification lives in the code. The
specification is `specs/025-sql-nativo/` of the `teseladb-specs` repository (`spec.md` with FR-001 to FR-101,
`research.md`, `contracts/`, `quickstart.md`); the FR and contract names below are its own. The module documentation
(`//!`) of each file cited here says more than this page and is kept with the code: when the two disagree, the code
and its module documentation are right and this page is fixed.

The SQL is read only. A statement reads every table it names at one mark of the cluster's clock, under the same
authorization, limits, cursors and errors as a query of the drivers' port. Nothing of it starts on a node that never
receives a statement (FR-083).

## Crate map

Nine crates hold the SQL, plus two that serve them. Six of them carry code brought from the original projects that the
specification names (FR-001 to FR-007): it came in at the versions pinned in `scripts/sql-import.txt`, every source
file of those crates is listed as `brought` or `own` in `scripts/sql-import-files.txt`, and each of those crates has a
`NOTICE` that names the origin. Brought code keeps its algorithms; what changed is that it shares nothing between threads
(`Rc`, no `Arc`, locks, atomics or channels), reads no clock, environment or randomness, does no I/O, and names no other
product. `scripts/check-deps.sh` and `scripts/check-sql-import.sh` hold those rules.

| Crate | Owns | Code |
| --- | --- | --- |
| `teseladb-sqlparse` | The tokenizer, the parser and the syntax tree (`ast/`), one dialect (`dialect.rs`), the nesting limit and the height limit of the tree (`depth.rs`) | brought |
| `teseladb-sqlparse-derive` | `#[derive(Visit, VisitMut)]` for the syntax tree, written without the macro crates the original used | own |
| `teseladb-sqlplan` | The common types and errors (`common/`), logical expressions and the logical plan (`expr/`), the planner from the syntax tree to the plan (`sql/`), the optimizer rules (`optimizer/`), what expressions name of the execution (`physical_common/`, `expr_common/`, `function_args/`), and the statistics of a table built from those of its ranges (`stats.rs`) | brought; `stats.rs`, the plan's height limit (`sql/height.rs`), its hasher and its ordered map own |
| `teseladb-columns` | Columns in memory: buffers, arrays, schemas, record batches, the row format (`row/`), the compute kernels (`compute/`), the open hash table of the SQL (`hash_table.rs`), the statement's memory account (`account.rs`) and the Arrow stream format (`ipc/`). The only SQL crate with `unsafe`; Miri runs its tests | brought; `account.rs`, `hash_table.rs`, `ipc/`, the date and time types (`time/`) and the number formatting (`compute/numfmt/`) own |
| `teseladb-sqlfn` | Scalar, aggregate and window functions with their accumulators and partial states (`scalar/`, `aggregate/`, `window/`), and what a statement gives them from outside: its instant, seed and time zone (`env.rs`) | brought; `env.rs`, `table.rs` and the regular expression kernels over the engine of `teseladb-mql` (`scalar/kernels/`) own |
| `teseladb-sqlexec` | Execution: the operator contract (`operator.rs`, `budget.rs`, `cut.rs`), physical expressions (`physical_expr/`), the physical planner (`physical_planner/`), every operator (filter, project, aggregate, sort, top-k, joins, window, union, unnest, limit, grouping-set expansion, subqueries), spill requests (`spill.rs`), the exchange (`exchange/`), the cut into stages (`stage.rs`, `leaf.rs`, `keyed.rs`), fragment specifications (`fragment*.rs`), statistics answers (`statistics.rs`), and the decisions the node and the simulator share (`statement_mark.rs`, `fragment_mark.rs`, `attempt_node.rs`, `remote_end.rs`) | `physical_expr/` brought; the operators are own files that port the original's algorithms, each module saying which |
| `teseladb-sql` | The SQL layer of the node: tables over the cluster's catalogue (`catalog.rs`), the SQL schema of a collection and its three origins (`schema.rs`, `infer.rs`, `types.rs`), the source of rows over column blocks and documents (`source.rs`, `source/`), sessions, variables, prepared statements and cursors (`session.rs`, `vars.rs`, `statement.rs`, `cursor.rs`), `EXPLAIN` (`explain.rs`), the introspection the BI tools read (`introspection/`) and the cold tier as a source of rows (`archive/`) | own |
| `teseladb-sqlwire` | The BI protocol (version 3 of the protocol the BI tools speak) as a state machine without I/O (`connection.rs`, `startup.rs`, `auth.rs`, `simple.rs`, `extended.rs`, `cancel.rs`, `types.rs`, `errors.rs`), and Flight SQL: its own codec of the Flight messages and the service as a state machine (`flight/`) | own |
| `teseladb-parquet` | The Parquet format of the archive: metadata, encodings, statistics, page index, Bloom filters, encryption (`crypt.rs`), and a reader and a writer that ask for byte ranges (`reader.rs`, `writer.rs`) | brought, `reader.rs`, `writer.rs`, `crypt.rs` own |
| `teseladb-objstore` | The object store client of the cold tier as a state machine: archive URL, signed requests and their replies, retries from 100 ms to 30 s, uploads in parts, and a `file://` store (`local.rs`) | own |
| `teseladb-sqltest` | What the tests of the SQL crates share: the value generator (`rand.rs`), snapshot assertions (`snapshot.rs`) and the fuzzing loop with its mutations (`fuzz.rs`) | own |

Outside those crates the SQL touches:

- `teseladb-wire`: the `sql` command and its cursor (`commands/sql/mod.rs`, `commands/sql/scan.rs`), `sqlSetSchema`,
  `sqlGetSchema` and `sqlGenerateSchema` (`commands/sql_schema.rs`), `explain` of `sql`, the SQL parameters
  (`commands/server_params.rs`), what `setFeatureCompatibilityVersion` waits for (`commands/fcv.rs`) and the reads of
  released archive windows for every read path (`archive_reads.rs`).
- `teseladb-server`: everything that runs on a node. `src/sql/` holds the scheduling group, the driver, the queue of
  statements, the memory share, spill files, cursors, marks, replicas, metrics and the BI, Flight SQL and HTTP ports;
  `sql_dist.rs` is the coordinator, `sql_fragments.rs` and `sql_host.rs` the leaf fragments, `sql_stage.rs` the keyed
  stages, `sql_exchange.rs` the exchange over the port between nodes and `sql_filters.rs` the dynamic filters. The
  cold tier is `archive_job.rs`, `archive_cleanup.rs`, `archive_keys.rs`, `archive_reads.rs`, `archive_metrics.rs`,
  `objstore_io.rs`, `backend/released.rs` and `sql_released.rs` (SQL fragments over released windows); non-voting nodes are `node_voting.rs`; the version gates are
  `node_versions.rs`.
- `teseladb-io`: the SQL frames between nodes (`src/peer/sql.rs`) and the protocol versions (`src/peer.rs`).
- `teseladb-keys` (`columns.rs`) and `teseladb-lsm` (`sst/columns.rs`, `sst/zone.rs`, `config.rs`): the column blocks
  and their pieces. `teseladb-range` (`archive.rs`, `closed_ts.rs`, `doc_count.rs`, `view.rs`): the cold tier's state
  of a range, closed marks, exact counts and published views. `teseladb-meta` (`sql_schema.rs`, `archive.rs`,
  `archive_keys.rs`): the catalog records.
- `teseladb-rest` (`sql.rs`), `teseladb-mcp` (`calls.rs`), `teseladb-http` (`grpc.rs`, `http2.rs`) and
  `teseladb-names` (`sql_wire_types.rs`): the other ports and the literals they send.
- `tools/teseladb-sim` (workloads `sql`, `sql-exchange`, `sql-archive`; checkers `sql_equivalence`, `sql_resources`)
  and `tools/teseladb-bench` (scenarios `sql` and `sql_kernels`).

The crates sit in layers, each depending only on those above it: `teseladb-sqlparse`, then `teseladb-columns`, then
`teseladb-sqlplan`, `teseladb-sqlfn`, `teseladb-sqlexec`, `teseladb-sql`, and the node. Because the plan sits below
the execution, a thread that plans is handed the execution's `create_physical_expr` once, when its shard starts
(`teseladb-sql/src/planning.rs`); the optimizer's rules need it to fold constants.

## The path of a statement

Every port turns its request into the `sql` command of the drivers' port, so the path below is the same for all of
them (see [Ports](#ports)).

1. The command thread. `sql` in `teseladb-wire/src/commands/sql/mod.rs` parses the text into its statements
   (`teseladb_sql::statement::Analysed` over `teseladb-sqlparse`), resolves every table it names
   (`teseladb_sql::catalog`), checks `find` on each before it is resolved (FR-024), reads each table's SQL schema from
   the catalog or computes one (declared with `sqlSetSchema`, else the validator's `$jsonSchema`, else a sample;
   `teseladb-sql/src/schema.rs`, `infer.rs`), and builds a `SqlJob` that owns all of it. It hands the job to the
   backend (`Backend::sql_open`); a statement that names a column its sampled schema lacks samples again, at most once
   a minute per collection, and runs once more.
2. Placement and mark. On a node, `ServerBackend::sql_open` (`teseladb-server/src/backend.rs`) asks
   `sql_dist::placement` where each table is: the ranges of its documents, the node that leads each, the core that
   holds it, its exact count of documents. The placement also fixes the one mark every fragment reads at (see
   [Marks and reads](#marks-and-reads)).
3. Admission. `sql::statement::open` (`teseladb-server/src/sql/statement.rs`) waits for a place in the node's queue
   of statements (`sql/admission.rs`), then moves the statement to an engine thread of the SQL's scheduling group
   (`sql/group.rs`) while the command's thread waits parked.
4. Session and logical plan. `open_job` in the wire crate runs the statement in its session
   (`teseladb_sql::session::Session::run`): `SET`, `SHOW` of a variable and the transaction statements are answered
   there; anything else becomes a logical plan through the planner of `teseladb-sqlplan/src/sql/`. The session is the
   logical session (`lsid`) on the drivers' port, the connection on the BI and Flight SQL ports and the cursor on HTTP
   (`SessionKey`).
5. Optimization. `Runner::optimize` runs the optimizer rules of `teseladb-sqlplan/src/optimizer/`. The node's
   runner (`ReactorRunner` in `sql/statement.rs`) gives the core back between two rules (`sql/driver.rs`,
   `yield_point`).
6. Physical plan. `teseladb_sqlexec::physical_planner::create_physical_plan` walks the optimized plan from its
   leaves and gives a tree of `OperatorSpec`: descriptions of operators that can be built as many times as needed,
   whole on one shard (`PhysicalPlan::instantiate`) or cut into stages. The planner asks the runner for the ranges of
   each table (`Runner::ranges`), which the cut uses.
7. One shard or spread. If no table of the plan is spread over ranges the node has to reach
   (`Placement::spreads`), the plan is instantiated and driven on this shard. Otherwise `sql_dist::run` runs it across
   the cluster.
8. The cut into stages. `teseladb-sqlexec/src/stage.rs` explains the three exchanges a frontier can be: by the
   hash of a key (into a keyed stage), broadcast (the right side of a join without equality) and gather (into the
   coordinator). The node's cut is done by `leaf::instantiate_spread`: first `keyed::keyed_cut` finds the keyed stages
   (the final half of an aggregation with groups, a hash join) and what feeds them, then `leaf::leaf_cut` finds the
   leaves, and the remaining scans become plain gathers. A leaf carries, besides its scan, its filters and projection
   and then the partial half of an aggregation, the top-k of an order with a limit, or the rows of a limit
   (`leaf.rs`). `spread_stages.rs` records the stages as they are opened, for `EXPLAIN`.
9. Leaf fragments. Each leaf becomes a `FragmentSpec` (`fragment.rs`, `fragment_plan.rs`): the columns it reads
   with their types, the filter, the expressions it gives, written as a BSON document whose functions travel by name
   (`fragment_expr.rs`). The coordinator opens one fragment per range with an `SqlFragment` frame. On the range's
   node, `sql_host.rs` checks the specification against its own catalogue (the collection exists, the schema is at the
   version the coordinator planned with) and authorizes `find` for the frame's user with its own users and roles;
   `FragmentRun` in `sql_fragments.rs` cuts the range into pieces at the statement's mark (`sql/pieces.rs`) and passes
   on what each piece reads in the order of its pieces.
10. Exchanges. A fragment or a stage sends through an `ExchangeSender` to `ExchangeReceiver`s
    (`teseladb-sqlexec/src/exchange/`), as two state machines without I/O. Batches cross in the row format and are
    rebuilt in the receiver's memory, so no batch is freed on a shard that did not reserve it (FR-036). The server
    carries the frames: `sql_exchange.rs` translates them to the port's frames, `Router` finds the endpoint of each and
    `Inbox` posts it to the endpoint's shard; a frame for the node itself does not leave it.
11. Keyed stages. A keyed stage runs spread over partitions, the cores that hold the ranges of its leaves, each
    opened on its node with an `SqlFragment` frame whose spec is a `StageSpec` (`keyed.rs`, `sql_stage.rs`). A
    partition takes its rows by the hash of their key, runs the stage's operator and its chain (filters, projections,
    a partial aggregation or a top-k at the end), and sends on to the coordinator, to the next stage's partitions by
    the hash of their keys, to the partition on its own core when the rows are already spread right, or to every
    partition.
12. The coordinator. `sql_dist.rs` makes the plan's operators at the coordinator with each spread leaf or stage
    replaced by the receiver of its exchange, follows the fragments' attempts (`Coordination` in `sql_fragments.rs`)
    and drives the operators in the statement's engine thread, which parks on the statement's inbox while every
    receiver waits. What is left there is the final merge: the final half of an aggregation without groups, the top-k
    over the partitions' top-k, the merge of sorted runs with their limit (FR-053).
13. Rows to the client. The statement's engine thread stays with its operators after the plan
    (`sql/cursor.rs`): each ask of the cursor (the first batch, each `getMore`, a portal's `Execute`, a page of HTTP)
    steps them until they give their next batch, with the asking command's deadline and `killOp` flag, and answers it
    as BSON rows or as Arrow messages. A cursor between two asks holds no place in the queue. The statement ends, and
    lets go of its operators, memory and spill files, when its rows end, a step fails, `killCursors` or the cursor
    timeout releases it, its session ends, or the GC threshold of a range it reads passes its mark
    (`SnapshotTooOld`, 239; `sql/horizon.rs`).

`EXPLAIN` and `EXPLAIN ANALYZE` take the same path. `Runner::stages` gives the stages the statement would run in, by
the same cut, and `Runner::analyze_plan` runs it counted: each fragment and partition counts its operators where it
runs (`teseladb-sqlexec/src/counters.rs`) and sends the counters in its `SqlEnd` frame (`teseladb-sql/src/explain.rs`).

Outside a node, `PlainRunner` of the wire crate and the reference driver of `teseladb-sqlexec/src/driver.rs` drive the
same operators in a plain loop with the temporary store in memory; `teseladb-sqlexec/src/memory.rs` runs a statement
from its text over tables held in memory. The tests and the simulator use them, and the fold threads drive their
pieces with the reference driver.

## Operators

An operator is a state machine with one entry, `step` (FR-027, `contracts/operator-api.md`,
`teseladb-sqlexec/src/operator.rs`). Whoever drives it gives it a `Budget`, the batches it already received
(`Inputs`) and the `StatementEnv`; it answers with a `Step`: a batch, a request for a batch of one of its inputs, a
disk request (`IoRequest`), a yield when its budget is spent, its end or its failure. It does no I/O, reads no clock
and holds no waker. The budget is charged per row and per byte (`budget.rs`); a cut point always lets one row through
(`cut.rs`), so an operator with a budget of one still advances. The same operator with the same input and
environment gives the same batches in the same order under any sequence of budgets.

Where the original's algorithm came in, the module says so (hash aggregation, external sort with a tree of losers,
top-k heap, hash join, window frames, unnest); the wrapper around it is the node's: work cut to the budget, output
coalesced into batches of `batch_rows` rows so the batches do not depend on where a step cut, and spill through
requests to the driver.

A batch has 1,024 rows on a core's reactor and 8,192 on a fold thread and on a node dedicated to reads
(`REACTOR_BATCH_ROWS`, `FOLD_BATCH_ROWS`, FR-029); `sqlBatchRows` fixes both.

## Scheduling

- The SQL's scheduling group. A statement's analysis, planning and operators run in a scheduling group of their
  own on each shard, next to the disk classes and the folds' groups, with the `sqlShares` share against the
  clients' foreground group (`teseladb-server/src/sql/group.rs`). The first statement of the node creates it on every
  shard at once.
- Steps. `sql/driver.rs` drives the operators from a coroutine of the engine (`make_coroutine`): one step at a
  time with the budget of `sqlStepBudgetMicros`, a `maybe_yield` between two steps, and the statement's kill and
  deadline looked at before each. A step longer than its budget counts in `teseladb_sql_steps_over_budget_total`.
- Admission. `sql/admission.rs`: `sqlMaxConcurrentStatements` statements at a time as coordinator, one per core
  by default, the others waiting in arrival order; the wait counts against `maxTimeMS`. The queue lives on shard 0
  and is created by the first statement. A statement holds its place only while it computes an answer. Fragments and
  keyed-stage partitions take no place: their coordinator's statement holds it (FR-038). `sqlGenerateSchema` takes a
  place per namespace while it samples.
- Pieces and fold threads. A range's work is cut into pieces at the block bounds of its published view, at most
  64 MiB of data blocks each (`sql/pieces.rs`, FR-045). The pieces wait in the node's common queue with those of the
  folds (`backend::queue_piece`), at most two of a fragment at once (`MOST_PIECES_AWAY`): a fold thread takes them when
  the node has some (`fold_pool.rs`), otherwise the first reactor whose folds' group gets the CPU. A piece the view
  does not serve goes to the range's core through the node's scan. The fragment passes on what the pieces read in
  their order.
- Dedicated nodes. A node started with `--non-voting` and the tag `workload=analytics` is dedicated to reads
  (`sql/driver.rs`, `is_dedicated`, FR-082): its leaf fragments run on all its cores with the fold threads' batch of
  8,192 rows, since no transaction runs there.

## Memory and spill

A statement has one `MemoryAccount` per shard it runs on (`teseladb-columns/src/account.rs`). While a step runs, its
account is the thread's current one, and every buffer reserved then is charged to it and gives its bytes back when
freed. The accounts belong to the shard's SQL share (`teseladb-server/src/sql/memory.rs`), created by the first
statement, which reserves nothing at rest and grows up to a quarter of the core's memory; the core's block cache gives
up what the share holds while it holds it (FR-034).

An operator keeps a `Reservation`: past `sqlStatementMemoryLimitBytes` it spills, and when it cannot spill it fails
with `ExceededMemoryLimit` (146). The statement fails with the same code when its account passes
`internalQueryMaxMemoryUsageBytesPerOperation`.

Spill goes through requests, never direct I/O (`teseladb-sqlexec/src/spill.rs`): a batch is written in the row
format, cut into chunks of at most 1 MiB, appended with `IoRequest::SpillWrite` and read back with
`IoRequest::SpillRead`, one chunk per step. On a node, `sql/spill.rs` turns each request into disk operations of the
engine's disk executor on files `sql-<n>.run` of the node's temporary store in `<data>/tmp` (shared with the
aggregation spill of `spill.rs`). With encryption at rest each file has its own data key wrapped by the node's master
key. A write past 85 % of the volume, or past a quarter of the volume in temporary files, ends the statement with
`OutOfDiskSpace` (14031). A statement's files go when it ends; a node removes leftovers at start (FR-035).

The aggregation spills by partition and splits a partition again with another seed when it does not fit on merge
(`aggregate/mod.rs`); the sort writes sorted runs and merges them in passes of at most its fan-in (`sort/mod.rs`); the
hash join splits both sides into 16 partitions of the hash and, when the build side does not fit, writes its largest
partitions and their probe rows to the temporary store and joins each alone at the end (`join/hash.rs`, FR-049); a
window partition larger than the operator's memory is evaluated in two passes over rows written to the store
(`window/spilled.rs`).

## Marks and reads

A statement reads every range at one mark (FR-023). `sql_dist::statement_mark` chooses it:

- the client's mark when its read concern gives one (`atClusterTime`, `afterClusterTime`, `snapshot`);
- under `local`, `majority` or `available`, when this node leads every range the statement reads and their views can
  serve it, the lowest closed mark of those views, never below a write they answered or the session's last commit
  (`teseladb_sqlexec::statement_mark::closed_statement_mark`, `sql/mark.rs`); the fragments then read the views on
  their own threads;
- otherwise the node's clock now, which has seen the client's cluster time and every commit of this node;
- under `linearizable`, the highest mark the leaders of its ranges give once each confirmed its leadership, as a
  `linearizable` read of the router does (ReadIndex, `ServerBackend::linearizable_mark`;
  `linearizable_statement_mark`), so a write confirmed by a leader whose clock is ahead is not missed (FR-081).

Closed marks come from `teseladb-range/src/closed_ts.rs`: a leader closes a mark behind its clock while its lease
holds and carries it on its heartbeats; a follower that applied up to it reads at or below it without the leader.
Every fragment reads at the statement's mark, taken from `teseladb_sqlexec::fragment_mark` by the node and by the
simulator alike.

Replicas. With a read preference that reads replicas (`secondary`, `secondaryPreferred`, `nearest`) each leaf
fragment is placed on a replica the preference picks, and the statement reads at a mark the leaders have closed, or at
the client's `afterClusterTime` if later (`replica_statement_mark`; `teseladb-server/src/sql/replica.rs`). `primary`,
`primaryPreferred` and every `linearizable` statement read the leaders. A statement that arrives at a non-voting node,
or that names its tags in `readPreference`, runs its leaf fragments on the learner replicas of the nodes with those
tags (FR-081).

Counts and history. An open cursor does not hold the ranges' GC threshold back. Once the threshold of a range the
statement reads passes its mark, the next ask fails with `SnapshotTooOld`; the ranges are asked only once the clock
less `teselaHistoryRetention` is past the mark (`sql/horizon.rs`).

Liveness and retries (FR-025, FR-055). A link to a peer that fails counts as the loss of that peer
(`sql/peers.rs`). On a lost coordinator, its fragments and partitions end and let go of everything
(`teseladb_sqlexec::remote_end`). On a lost fragment, a range whose leader moved, or a retryable error, `Coordination`
ends the attempt and opens the next on the range's leader or another voter, never on a lost node
(`attempt_node.rs`), at the same mark and with the same pieces; receivers take each chunk once, from the attempt that
completes it first, so no row is lost or seen twice. After three attempts (`MAX_ATTEMPTS`) the statement ends with a
retryable error. A keyed cut with a partition on a lost node is opened again on the partitions left when none of its
rows reached the coordinator yet and it was opened fewer than three times (`sql_dist.rs`, `reopen_trees`); any other
loss of a node that runs a stage ends the statement with a retryable error.

## Statistics shortcuts

`teseladb-sqlexec/src/statistics.rs` answers some aggregates without reading the rows, range by range:

- `count(*)` without a filter, from the exact count of the range's documents at the statement's mark
  (`teseladb-range/src/doc_count.rs`, 007 FR-039). The fragment sends the partial state of the count
  (`count_states`) in place of the rows.
- `min(x)` and `max(x)` without a filter, from the bounds the column blocks keep of each field, type by type, when every
  document of a piece at the mark is in a block the scan takes whole (`bound_states`;
  `teseladb-sql/src/source/bounds.rs` maps the bounds to the column's type). Zone maps are not used for this, since
  they cover every version of a block and compare across types.

The coordinator allows it only where the counts stand for the documents and the mark is one the node took
(`statistics_allowed` in `sql_dist.rs`: `local` or `majority`, no client mark, no replica read); the range's node
decides piece by piece in `sql_host.rs` (`counted_piece`, `bounded_piece`) and scans when it cannot answer. The
coordinator's final half merges the states either way, so the result is the scan's. The bounds of the column blocks
are one of the column pieces gated by the measured set (see [Versions and gates](#versions-and-gates)).

Over a collection with released windows the range's counts and block bounds decline, so the local part of a fragment
is read, and the archived part answers from the files (T240): a fragment whose shape is a count, or only `min` and
`max`, answers each row group of the files it takes whole from the group's exact statistics
(`statistics::archive_statistics`, `teseladb-sql/src/archive/bounds.rs`). In that mode `ArchiveScan` gives, for each
row group it answers, a batch that stands for it under the fragment's partial aggregate (its row count without
columns for a count; two rows, the least and the greatest, for `min` and `max`), so the fragment's operators and the
coordinator's merge do not change. The coordinator allows it where `statistics_allowed` holds with the collection's
counts left aside and no transaction this node answered has unresolved intents over the span
(`ServerBackend::archive_statistics_stand` in `backend/stats.rs`). `sql_released::archive_row_groups()` counts the row
groups read, answered and pruned.

## Dynamic filters

The bounds of a hash join's build side and the threshold of a full top-k reach the fragments that still read, which
drop the rows outside them and hand them to their scan, so zone maps rule out whole blocks (FR-052,
`teseladb-server/src/sql_filters.rs`). A filter is a BSON document with `lo`, `hi` and `in`; values are cast to the
column's type only where the cast loses nothing, so a filter never drops a row a join could match.

- A hash join at the coordinator sends its build side's bounds to the leaf of its probe side directly
  (`teseladb-sqlexec/src/leaf.rs`, `join/bounds.rs`).
- A partition of a keyed stage sends the bounds of its part of the build side to the coordinator, which unites those
  of every partition before sending them on (`DynamicFilter::union`).
- A top-k whose first key puts nulls last sends its worst row's key once its heap is full (`topk.rs`). Which leaves a
  filter may reach is decided by following the column down through the coordinator's operators
  (`dynamic_targets.rs`); anything that could change which rows match (a limit, a window, an expression) stops it.

Filters travel as `SqlFilter` frames (`0x5D`). Blocks ruled out count in `teseladb_sql_blocks_total{kind="pruned"}`.

## Archive reads

The cold tier moves a collection's old documents, by a date field, to Parquet files in an object store
(`contracts/archive.md`, FR-060 to FR-068).

- The rule and the catalog. `collMod` with `archive` sets the rule (`teseladb-wire/src/commands/coll_mod_kinds.rs`);
  Group 0 keeps the rule and the manifest of objects (`teseladb-meta/src/archive.rs`) and the cluster's archive keys
  (`archive_keys.rs`).
- The job. `teseladb_sql::archive::job::next_step` decides each step from the replicated state alone, so a new
  leader resumes where the old one stopped. `teseladb-server/src/archive_job.rs` runs it: `Freeze` with the rule's
  cut (proposed under the span's write latch), the window read at a mark above it, written as files of at most
  256 MiB (`teseladb-sql/src/archive/file.rs` over `teseladb-parquet`), read back and checked, added to the manifest,
  then `Release` and the removal of replaced copies. `archive_cleanup.rs` deletes the index entries of released
  documents before the compaction drops them.
- The range. `teseladb-range/src/archive.rs` holds the cut and the released spans. From `Freeze` a write below the
  cut is refused at every replica; after `Release` the range hides its local copies of the window, and the
  compaction drops them. The protocol is modelled in `spec/tla/ArchiveRelease.tla`.
- MQL reads. A read of a collection with released entries goes through `teseladb-wire/src/archive_reads.rs` (wired
  in `teseladb-server/src/backend/released.rs`): local documents the files hold are hidden and the files' rows of the
  read's keys are merged in, in key order. A read at a mark takes only the entries whose rows were read at or below it
  (`Released::visible`). `teseladb-server/src/archive_reads.rs` fetches whole files from the store, checks them, and
  keeps their rows up to 256 MiB; a store that does not answer fails the read with `HostUnreachable`.
- SQL reads. The coordinator marks the table of a collection with released entries (`TablePlace.archive` in
  `sql_dist.rs`), which sets `FragmentSpec.archive` on each of its leaves; `EXPLAIN` shows an archive line on those
  leaves (`Runner::archived`, `teseladb-sql/src/explain.rs`). The backend's `scan_columns` declines for such a
  collection, since its column blocks still hold the local copies of released documents and none of the files' rows,
  so a statement that runs whole on one shard reads through the MQL union above. A leaf fragment with `archive`
  (`teseladb-server/src/sql_released.rs`, called from `sql_host.rs`) reads the piece's local side, with the copies
  the visible files hold hidden and the keys it gave noted, then an `ArchiveScan` (`teseladb-sql/src/archive/scan.rs`)
  of the entries the statement's mark takes, as the MQL reads choose them, clipped to the piece. The scan asks for
  byte ranges of the objects (`ArchiveFiles::range`) and prunes row groups by their statistics and by the read's keys,
  then by Bloom filters and the page index, under the fragment's dynamic prefilter; it skips the keys the local side
  gave. `ReleasedUnion` (`teseladb-sql/src/archive/union.rs`) gives the local side, then the files, a key in both once.
  The dynamic filters run again over the union. A sealed object (encryption at rest or the cluster's archive keys),
  or a node whose store seals, is not read by ranges: that fragment reads the range through the backend's MQL union
  instead.
- The store. `teseladb-server/src/objstore_io.rs` runs the operations of `teseladb-objstore` over the node's
  outgoing connections with TLS, or on a folder for `file://`. Credentials come from the environment, the instance
  profile or the temporary credentials service, and never reach a log, an error or a metric.

The test of a filter against a least and a greatest value is `teseladb-sql/src/archive/prune.rs`; `ArchiveScan` applies
it to the statistics of each row group and page. `files_to_read` (`teseladb-sql/src/archive/mod.rs`) chooses a read's
files for the simulator's `sql-archive` workload; the node chooses them with `Released::visible`.
`teseladb-server/tests/sql_archive_reads.rs` compares SQL over released windows with the MQL reads, on one node and on
three node processes.

## Vectors

The vector family belongs to specification `026-incrustaciones` (FR-050 to FR-061, `contracts/sql-vector.md`). The
examples of this section run, in order and in one session, against a node with a collection `docs` whose `emb` holds
vectors of three dimensions under the vector index `by_emb` (`euclidean`, with `cat` as a `filter` field):
`teseladb-server/tests/sql_vector.rs` (`the_examples_of_the_native_sql_page_run_on_a_node`) reads them from this page.

The type. A field of BSON vectors (binary subtype 9) or of arrays of numbers is `VECTOR(n)`, a `FixedSizeList` of
Float32, when the definition of its vector index or `sqlSetSchema` gives `n`; without either, a field of BSON vectors is
`VECTOR`, a `List` of Float32 whose rows have their own length (`teseladb-sql/src/types.rs`, `schema.rs`:
`index_vector_dimensions`, `SqlSchema::with_vector_dimensions`). A value of another length is NULL. The int8 and
packed-bit encodings of a BSON vector are read as Float32 straight into the column's buffer (`source/vector.rs`). Statements
name the type through `VectorTypePlanner` (`teseladb-sqlfn/src/scalar/vector/mod.rs`), and `CAST('[…]' AS
VECTOR(n))` reads a text in brackets (`teseladb-columns/src/compute/cast/kernels/vector.rs`).

The functions. `vec_cosine_distance`, `vec_l2_distance`, `vec_inner_product`, `vec_dims` and `vec_norm`
(`teseladb-sqlfn/src/scalar/vector/distance.rs`) compute with the distances of `teseladb-embed`, the ones the search
ranks by. They take a vector column, an array of numbers, a constant or a text in brackets, which they read as the
cast does; two vectors of different dimensions fail with `EmbeddingDimensionMismatch`, and a NULL gives NULL. The
operators `<->`, `<=>` and `<#>` are the euclidean distance, the cosine distance and the negated inner product
(`scalar/vector/planner.rs`); `<=>` between anything that is not a vector stays `IS NOT DISTINCT FROM`.

```sql
SELECT vec_l2_distance(CAST('[1, 1]' AS VECTOR(2)), CAST('[4, 5]' AS VECTOR(2))) AS d;
SELECT CAST('[1, 0]' AS VECTOR(2)) <=> CAST('[0, 1]' AS VECTOR(2)) AS d;
SELECT vec_dims(emb) AS n, vec_norm(emb) AS norm FROM docs WHERE _id = 1;
```

When a statement uses the index. The rule `VectorTopK` (`teseladb-sqlplan/src/optimizer/vector_top_k.rs`) turns an
`ORDER BY f(column, constant) LIMIT k` into a `VectorSearch` node (`expr/logical_plan/vector_search.rs`), which the
physical planner lowers to a search of the index in each range's leaf fragment
(`teseladb-sqlexec/src/physical_planner/vector.rs`, `vector_search.rs`, `fragment/vector.rs`); the node's fragment
reads the index with `NodeVectorReader` (`teseladb-server/src/sql_host/vector.rs`) and the coordinator merges the k
of each range. It does so only when all of these hold, and otherwise the statement computes every row's distance,
exactly:

- `f` is the function of the index's similarity: `vec_cosine_distance` or `<=>` with `cosine`, `vec_l2_distance` or
  `<->` with `euclidean`, `-vec_inner_product(…)` or `<#>` with `dotProduct`;
- the column is of the first level and has a `READY` vector index, and the other argument is a constant of the
  statement (a parameter counts, bound before the plan is optimized);
- the order has one key, ascending with `NULLS LAST`, and between it and the scan there are only projections, filters
  and aliases: no aggregation, window, join, union or other limit;
- every condition of the `WHERE` names a `filter` field of the index and gives the same answer each time: they go
  to the search as its prefilter;
- `vector_index_scan` is `on`, and `OFFSET` plus `LIMIT` is at most 10,000.

```sql
SELECT _id FROM docs WHERE cat = 1 ORDER BY vec_l2_distance(emb, CAST('[0.1, 0.2, 0.3]' AS VECTOR(3))) LIMIT 2;
SELECT _id FROM docs ORDER BY emb <-> CAST('[0.1, 0.2, 0.3]' AS VECTOR(3)) LIMIT 2;
EXPLAIN SELECT _id FROM docs ORDER BY emb <-> CAST('[0.1, 0.2, 0.3]' AS VECTOR(3)) LIMIT 2;
```

`EXPLAIN` names the index, the candidates of each range and whether the search is exact, or says that every row's
distance is computed; `EXPLAIN ANALYZE` adds the time the query's embedding took (`teseladb-sql/src/explain.rs`).
An index whose field has `indexingMethod: "flat"` compares every vector and `EXPLAIN` shows it exact.

The session variables (`teseladb-sql/src/vars.rs`), which the planner reads as its options
`teseladb.optimizer.vector_index_scan` and `teseladb.optimizer.vector_candidates`:

| Variable | Values | Default |
| --- | --- | --- |
| `vector_index_scan` | `on`, `off` | `on`; `off` makes every order by a distance exact |
| `vector_candidates` | the candidates of each range's search, from k to 10,000 | `0`, which means ten times k |
| `vector_read_at` | `latest`, `indexed` | `latest`, which waits for the index to embed what came before the statement's mark; `indexed` reads the whole statement at the mark the indexes already embedded (026 FR-043) |

```sql
SET vector_candidates = 200;
SHOW vector_candidates;
SET vector_index_scan = off;
SELECT _id FROM docs ORDER BY emb <-> CAST('[0.1, 0.2, 0.3]' AS VECTOR(3)) LIMIT 2;
SET vector_index_scan = on;
SET vector_read_at = 'indexed';
SELECT _id FROM docs ORDER BY emb <-> CAST('[0.1, 0.2, 0.3]' AS VECTOR(3)) LIMIT 2;
SET vector_read_at = 'latest';
SET vector_candidates = 0;
```

The embedding of a text. `embed(model, text [, mode])` (`teseladb-sqlfn/src/scalar/vector/embed.rs`, FR-056) gives
the vector of a text with a model of the node's catalog, as a `VECTOR(n)` of the model's dimensions; `mode` is
`'query'`, the default, or `'document'`. The model and the mode are constant texts; the text may be a column, and a
NULL text gives NULL. The node gives a statement its models as a `SqlEmbedder` (`teseladb-server/src/sql_embed.rs`):
a level-1 model runs in the process over its copy of the model's file, a query as `$vectorSearch` embeds it and a
document as the indexer does; level 2 answers `EmbeddingInferenceUnavailable`, and a provider's model needs the `embed`
privilege on the database and answers `EmbeddingProviderUnavailable` while the node sends no text to providers. With
constant arguments and a level-1 model the vector is computed once, when the statement is planned, and the plan holds
it as a constant; over a column the projection embeds the rows its step budget pays for. Each batch counts against the
tenant's `embedTokensPerSecond` (`EmbeddingQuotaExceeded` past it). The function is volatile, so no fragment carries it
to another node.

The score of a pair. `rerank(model, query, text)` (`teseladb-sqlfn/src/scalar/vector/rerank.rs`, FR-087) gives a
`DOUBLE` a row: the score a rerank model of the tenant's provider, or a cross encoder of the node's catalog, gives the
query and the text, as `$rerank` scores. The model is a constant text; the query and the text may be columns, and a
NULL in either gives NULL. It shares the statement's `SqlEmbedder` with `embed()`; the node's side
(`teseladb-server/src/sql_rerank.rs`) checks the `embed` privilege for a provider's model when the statement is planned
and scores within the statement's `maxTimeMS` and the tenant's `embedTokensPerSecond`. A statement scores at most 1,000
rows, and a statement over more fails before any text leaves.

The table functions. `vector_search()`, `text_search()` and `hybrid_search()` in `FROM` give the rows of
`$vectorSearch`, of `$search` and of their fusion at the statement's mark (`teseladb-sql/src/table_search.rs`; the
node's side is `teseladb-wire/src/commands/sql/search.rs`); their `_id` joins the collection. `chunks()` gives the
passages of a text with the chunkers of `teseladb-embed` (`teseladb-sql/src/table_chunks.rs`).

```sql
SELECT d.cat AS cat, s._id AS id, s.score AS score
FROM vector_search('docs', 'by_emb', CAST('[0.1, 0.2, 0.3]' AS VECTOR(3)), 2) AS s
JOIN docs AS d ON d._id = s._id;
```

Through the ports (FR-059). A vector column goes out of the `sql` command as a BSON vector of float32
(`teseladb-wire/src/commands/sql/answer.rs`), and so in the JSON of `POST /v1/sql`; the Arrow stream of `POST
/v1/sql` and Flight SQL carry the statement's own `FixedSizeList<Float32>`; the BI port announces it as text and writes
`[v1,v2,…]` (`teseladb-server/src/sql/ports/bi.rs`). A vector parameter is a BSON vector or an array of numbers in the
`sql` command and in `POST /v1/sql` (`teseladb-sql/src/statement.rs`, `scalar_of`), a list of numbers from Flight SQL
(`teseladb-sqlwire/src/flight/service.rs`), and the text `[v1,v2,…]` from the BI port, which the functions read as a
`VECTOR`. `information_schema.columns` shows a vector column's type as `VECTOR(n)` or `VECTOR`, the dimensions of its
index included (`teseladb-sql/src/introspection/`, `visible_with`); the BI catalogue gives it the type `text`.

Privileges (FR-061, FR-107). Reading a vector column, ordering by its distance and the search functions need `find`
on the collection, as any read of the `sql` command does; `POST /v1/sql` and the MCP `sql` tool run that command with
their credential, so they need the same.

## Ports

All ports run a statement as the `sql` command of the drivers' port, through the node's executor
(`teseladb_rest::api::Executor`) with the connection's user (`teseladb-server/src/sql/ports.rs`). They share its
authorization, sessions, cursors, tenant limits (FR-079) and errors; `ports.rs` turns the reply into what each port
speaks and a failure into a SQLSTATE or a gRPC status.

- Drivers' port. The `sql` command (`contracts/sql-command.md`, FR-037): text, parameters `$1`… as BSON values,
  `batchSize`, read concern and preference; rows as documents with one key per column under the cursor namespace
  `$cmd.sql`, followed by `getMore` and `killCursors`. With `arrow: true` the rows come as Arrow stream messages.
  Column types map to BSON types as `contracts/sql-command.md` says (FR-042).
- BI port. `--bi-port` (27300) on the addresses of `--sql-bind` (`sql/listener.rs`). The state machine is
  `teseladb-sqlwire`; `sql/bi.rs` is its engine. TLS is asked for in clear and run over the same socket;
  SCRAM-SHA-256 and SCRAM-SHA-256-PLUS check the user's credentials; a cancellation names its connection by a 64-bit
  key compared in constant time. The catalogue tables and functions the tools read when they connect are
  `teseladb-sql/src/introspection/`, with the protocol's own syntax rewritten in `introspection/syntax.rs` (FR-072).
- Flight SQL. `--flight-port` (27310) on the same addresses (`sql/flight.rs`): gRPC over the HTTP/2 of
  `teseladb-http` (`grpc.rs`) with the node's TLS. The service is `teseladb-sqlwire/src/flight/`;
  `sql/flight_engine.rs`, `flight_auth.rs` and `flight_info.rs` are the node's side (FR-076).
- HTTP. `POST /v1/sql` (`teseladb-rest/src/sql.rs`, `teseladb-server/src/sql/http.rs`, FR-073): the first batch as
  `{columns, rows, cursor}`, the rest through `GET /v1/cursors/{id}`; with the Arrow stream media type in `Accept`,
  the stream itself, sent in pieces as the statement makes its batches (`teseladb-columns/src/ipc/`, FR-074). With the
  relational layer the statement runs in a session of it (`teseladb-server/src/rel/requests.rs`), made for the request
  and closed with its last row. The shape of the answers is `teseladb-rest/src/statement.rs`. The session has the role
  that signed in with its password (`Authorization: Basic`), which runs statements and nothing else, or the one with the
  name of the user of an API key, a token or a certificate, who has to be of the cluster and not of a tenant; without
  `--auth` it has the initial role. An API key with fewer roles than its user runs no SQL, as the rights of a role are
  not those of a key. A wrong password, a role that is not there and one that cannot log in get the same `401` after the
  same work, and only the log says that it failed. The statement stops when its client closes the connection, and its
  transaction is undone.
- MCP. The `sql` tool (`teseladb-mcp/src/calls.rs`, FR-075), which refuses before sending anything a statement
  whose first word is not one that only reads. In a session of the relational layer its transaction is read only too.

The audit log records each statement as a command, without its values when `redactClientLogData` is set
(`teseladb-wire/src/redact.rs`, `teseladb-auth/src/audit_param.rs`, FR-078). Options, parameters and metrics are in
`contracts/options-metrics.md`; the metrics are written by `teseladb-server/src/sql/metrics.rs` and
`archive_metrics.rs` (FR-086).

## Versions and gates

A cluster upgrades node by node, so nothing new is sent, written or proposed before every node that is not removed
reads it (FR-056). Each node records its versions in Group 0 at start, and `teseladb-server/src/node_versions.rs`
answers what the whole cluster reads:

| Gate | What it lets in | Where |
| --- | --- | --- |
| Protocol 8, `SQL_FRAMES_VERSION` | The SQL frames `0x5A` to `0x5E` (`SqlFragment`, `SqlBatch`, `SqlCredit`, `SqlFilter`, `SqlEnd`). Until every node speaks it, the `sql` command answers `CommandNotSupported` and no fragment is sent | `teseladb-io/src/peer/sql.rs`, `peer.rs`; `node_versions::sql_frames` |
| Protocol 9, `STAGE_CHAINS_VERSION` | Keyed stages fed by other stages, with a chain, or sending elsewhere than to the coordinator: a `StageSpec` of version `CHAINED_SPEC_VERSION`. Until then the coordinator cuts only stages over leaves that send to it | `node_versions::stage_chains`, `teseladb-sqlexec/src/keyed.rs` |
| Range format 6, `FORMAT_ARCHIVE` | The range commands `Freeze`, `Release`, `MergeArchive` and `ClearedIndexes`, and the ranges' newer snapshot state | `teseladb-range/src/command.rs`; `node_versions::reads_range_command`, `newer_range_state` |
| Column pieces | Nested paths, dictionaries, wide blocks and per-field bounds in column blocks, each written only when every node reads it | `teseladb-keys/src/columns.rs` (`Pieces`); `node_versions::column_pieces_read`, `column_pieces` |
| Archive flags | An archive rule waits until every node records `--archive-url`, since any replica may have to read an archived file; it is refused while some node encrypts at rest and some node runs without the cluster's PKI, since they could not share the archive key. Group 0's catalog entries of the archive need its newest format | `node_versions::ArchiveFlags`; `teseladb-meta/src/node_versions.rs` (`all_archive`, `archive_keys_unshared`, `all_read`) |

Right after a start or a join. A node that recorded no versions yet counts as one that may run an older build, so the
gates of protocols 8 and 9 stay shut from the moment a node starts or joins until its versions record is applied, on
its first ticks with Group 0; meanwhile the `sql` command, and every port of the SQL that runs through it, answers
`CommandNotSupported` (115). A node says whether its SQL runs statements now in `serverStatus.sql.ready`: true once
both gates are open and `sqlEnabled` is on (`Backend::sql_ready`, `Node::sql_gates_open`). A client, a test or a
script that starts or joins nodes polls that field on every node before its first statement instead of retrying on
115: the server's tests do it with `common::wait_sql_ready` (or `Node::wait_sql_ready` on a secured node), the
measuring and compatibility tools with `sql/bench/sql_ready.py` of the compatibility repository.

The measured set. A piece also needs its measurement to let it in (FR-059): a node writes the pieces every node
reads intersected with `MEASURED_PIECES`, which is empty at present, so no node writes any piece yet. A measurement run
pins its own pieces with the environment variable `TESELADB_COLUMN_PIECES` (`teseladb-lsm/src/config.rs`). When a
piece passes its measurement, adding it to `MEASURED_PIECES` turns it on.

Going back. `setFeatureCompatibilityVersion` to the version before waits until no file holds a column piece
(nodes record `pieceFiles` while they hold or write some, and stop writing them once the version is lowered), until no
non-voting node is left and no collection has an archive rule or manifest; it drops the SQL schemas that came from a
validator or a sample, which are computed again later (`teseladb-wire/src/commands/fcv.rs`).

Within a frame. A frame is at most 1 MiB; a row larger than that goes alone as `RaftChunk` pieces. Fragment
counters carry their version in their first byte, and a coordinator shows no counters for a fragment of a node that
sends none (`counters.rs`).

## Simulator and fuzzing

The simulator runs the production SQL code over a simulated cluster (FR-088):

- `sql` (`tools/teseladb-sim/src/workloads/sql.rs`, `sql_marks.rs`): statements over ranges at a mark, with steps of a
  drawn budget, compared by `sql_equivalence` with the equivalent aggregation at the same mark; `random()` and `now()`
  reproduce under the same seed (FR-040); the mark choices under writes in flight, replicas and `linearizable`.
- `sql-exchange` (`sql_exchange.rs`): fragments and keyed stages over the simulated network with losses, partitions
  and nodes that die mid-attempt; `sql_equivalence` checks the rows and `sql_resources` checks that nothing of a
  statement whose coordinator was lost still runs.
- `sql-archive` (`sql_archive.rs`): the cold tier of one range with writes, `Freeze`, the job, `Release`, key
  rotations and a store that fails.

Each decision the node and the simulator share lives in `teseladb-sqlexec` (`statement_mark.rs`, `fragment_mark.rs`,
`attempt_node.rs`, `remote_end.rs`, the exchange), and each has faulty variants in `tools/teseladb-sim/src/variants.rs`
(`sql_*` and `archive_*`) that the checkers must catch. A new decision shared with the simulator gets a variant.

Everything that reads outside bytes has a fuzzing target (FR-092), each a test file in its crate over
`teseladb-sqltest::fuzz`: the parser (`teseladb-sqlparse/tests/parse_fuzz.rs`), the BI protocol's messages, start,
negotiation, placeholders and connection (`teseladb-sqlwire/tests/*_fuzz.rs`), Flight SQL (`flight_fuzz.rs`), the
Parquet metadata and reader (`teseladb-parquet/tests/format_fuzz.rs`, `reader_fuzz.rs`), the Arrow stream
(`teseladb-columns/tests/ipc_fuzz.rs`), the exchange and fragment specifications
(`teseladb-sqlexec/tests/exchange_fuzz.rs`, `fragment_fuzz.rs`), the SQL frames (`teseladb-io/tests/sql_frames_fuzz.rs`),
the BI syntax rewrites and session variables (`teseladb-sql/tests/syntax_fuzz.rs`, `vars_fuzz.rs`) and Flight's
credentials (`teseladb-server/src/sql/flight_auth/fuzz.rs`), among the 31 targets of `scripts/fuzz-sql-24h.sh`. The
nine written for the decoders changed on 1-12-2026 also bound what a decoder holds for each input
(`teseladb_sqltest::peak_allocator!`): keyed stage specifications (`teseladb-sqlexec/tests/stage_spec_fuzz.rs`), the
null-aware exchange's chunk marks (`exchange_marks_fuzz.rs`), `SqlEnd` counters (`counters_fuzz.rs`), dynamic filters
(`teseladb-server/tests/sql_filters_fuzz.rs`), sealed objects of several chunks
(`teseladb-parquet/tests/sealed_chunks_fuzz.rs`), the `teseladb.nans` footer record
(`teseladb-sql/tests/archive_nans_fuzz.rs`), the archive store's answers on kept connections
(`teseladb-server/tests/store_response_fuzz.rs`), IPv6 `/64` keys of the failed-login table
(`teseladb-auth/tests/throttle_ipv6_fuzz.rs`) and Bind's result formats (`teseladb-sqlwire/tests/bind_formats_fuzz.rs`).
The gates run them briefly; `scripts/fuzz-sql-24h.sh` runs each for 24 hours, prints the seed of a failure
(`TESELADB_FUZZ_SEED`) and lists its targets with `--list`.

The node-level tests are `teseladb-server/tests/sql_*.rs` (spread statements, fragments, retries, liveness, spill,
dynamic filters, versions, ports) and `teseladb-wire/tests/sql_*.rs` and `archive_*.rs`. The reference comparison
(sqllogictest subset, the differential against the original, the measurement campaign) lives in the
`teseladb-compat` repository (FR-089 to FR-091, FR-101).

## Porting a fix from the original

The brought code stays at its pinned version, and a later fix is ported by hand with its test (FR-017). The steps are
in `quickstart.md` of the specification, section «Traer un arreglo o una versión nueva del original»: pin the version
in `teseladb-compat`, note the files it touches in the inventory, write the test first in the destination crate, port
the change with the crate's adaptations (`Rc`, `step`, neutral names), pass the gates and the differential, then record
the source, commit and version in `scripts/sql-import.txt` and update `scripts/sql-import-files.txt` and the crate's
`NOTICE` if they changed. `scripts/check-sql-import.sh` checks the list and the pins. The parser already carries such
fixes, recorded as the `parser-fixes` line of `scripts/sql-import.txt`.

## Where each requirement lives

The paths are the main homes of each FR; the module documentation of each cites its FRs. Requirements met outside this
repository say where.

| FR | Subject | Code |
| --- | --- | --- |
| 001 to 003 | Pinned versions, inventory, dependency closure | `scripts/sql-import.txt`, `scripts/sql-import-files.txt`, `scripts/check-sql-import.sh`; the inventory is `import/files.tsv` of the specification |
| 004 | The crates, and the `NOTICE` and licence of those with brought code | `crates/teseladb-{sqlparse,sqlplan,columns,sqlfn,sqlexec,parquet,objstore,sql,sqlwire}/`, workspace `Cargo.toml` |
| 005 | No other product's name | `teseladb-specs/scripts/check-product-names.sh` |
| 006, 007 | No I/O, clock, threads or sharing in the SQL crates; the node's hasher | `scripts/check-deps.sh` (`SQL_CRATES`, `check_sql_shard_local`, `check_sql_std_hasher`), `teseladb-columns/src/hash_table.rs` |
| 008 | One dialect, depth and height limits | `teseladb-sqlparse/src/dialect.rs`, `depth.rs` |
| 009 | Same optimized logical plan | `teseladb-sqlplan/src/sql/`, `optimizer/`; `teseladb-sql/src/planning.rs` |
| 010, 011 | Column layout, own hash table | `teseladb-columns/src/`, `hash_table.rs`; `teseladb-sqlfn/src/table.rs` |
| 012 | Function semantics | `teseladb-sqlfn/src/scalar/`, `aggregate/`, `window/` |
| 013 | Original tests come with the code | the `#[cfg(test)]` modules and `tests/` of each brought crate |
| 014 | Build and test cycle under 10 minutes | measured; no code |
| 015 | Vector kernels on both layouts | `tools/teseladb-bench/src/scenarios/sql_kernels.rs` |
| 016 | The reference | `teseladb-compat` |
| 017 | Fixes ported by hand | `scripts/sql-import.txt` (`parser-fixes`), quickstart |
| 018 | Collections and views as tables | `teseladb-sql/src/catalog.rs`, `teseladb-sqlplan/src/common/table_reference.rs` |
| 019 | SQL schema and its origins | `teseladb-sql/src/schema.rs`, `infer.rs`; `teseladb-meta/src/sql_schema.rs`; `teseladb-wire/src/commands/sql_schema.rs` |
| 020, 021 | Type mapping; values that do not fit become NULL; `_id` and `_doc` | `teseladb-sql/src/types.rs`, `schema.rs`, `source.rs`, `source/decode.rs` |
| 022 | Read only | `teseladb-sql/src/session.rs`, `teseladb-wire/src/commands/sql/mod.rs` |
| 023 | One mark per statement | `teseladb-server/src/sql_dist.rs` (`statement_mark`), `sql/mark.rs`, `teseladb-sqlexec/src/statement_mark.rs`, `fragment_mark.rs`, `teseladb-range/src/closed_ts.rs`, `view.rs` |
| 024 | `find` on every table, also on the fragment's node | `teseladb-wire/src/commands/sql/mod.rs`, `teseladb-server/src/sql_host.rs`, `teseladb-sql/src/introspection/mod.rs` |
| 025 | `maxTimeMS`, `killOp`, cursors, `currentOp`, liveness | `teseladb-server/src/sql/cursor.rs`, `sql/driver.rs`, `sql/peers.rs`, `sql_fragments.rs`, `teseladb-sqlexec/src/remote_end.rs` |
| 026 | Divergences documented | the divergences register of the specification repository (DV-110 to DV-113); `teseladb-wire/tests/sql_divergences.rs` |
| 027 | Operators with `step` | `teseladb-sqlexec/src/operator.rs`, `budget.rs`, `cut.rs`, `physical_planner/` |
| 028 | Coroutine driving in the SQL group | `teseladb-server/src/sql/driver.rs`, `sql/group.rs`, `sql/statement.rs` |
| 029 | Batch sizes | `teseladb-sqlexec/src/operator.rs`, `teseladb-server/src/sql/driver.rs` |
| 030 | Reads through the aggregations' path and column blocks | `teseladb-sql/src/source.rs`, `teseladb-wire/src/commands/sql/scan.rs`, `teseladb-server/src/sql/scan.rs` |
| 031 | Expressions and kernels | `teseladb-sqlexec/src/physical_expr/`, `filter.rs`, `project.rs` |
| 032 | Hash aggregation with two halves | `teseladb-sqlexec/src/aggregate/` |
| 033 | External sort and top-k | `teseladb-sqlexec/src/sort/`, `topk.rs` |
| 034 | Memory account and limits | `teseladb-columns/src/account.rs`, `teseladb-server/src/sql/memory.rs`, `sql/statement.rs` |
| 035 | Spill to the temporary store | `teseladb-sqlexec/src/spill.rs`, `teseladb-server/src/sql/spill.rs`, `spill.rs` |
| 036 | Batches freed where reserved | `teseladb-sqlexec/src/exchange/`, `teseladb-server/src/sql_host.rs` |
| 037 | The `sql` command | `teseladb-wire/src/commands/sql/mod.rs` |
| 038 | Queue of statements | `teseladb-server/src/sql/admission.rs`, `sql/statement.rs`, `sql/cursor.rs` |
| 039 | `EXPLAIN` and `EXPLAIN ANALYZE` | `teseladb-sql/src/explain.rs`, `teseladb-sqlexec/src/spread_stages.rs`, `counters.rs`, `teseladb-server/src/sql_dist.rs` |
| 040 | Statement instant, seed and zone | `teseladb-sqlfn/src/env.rs`, `teseladb-sqlplan/src/expr/execution_props.rs` |
| 041 | Parameters, prepared statements, cursors | `teseladb-sql/src/statement.rs`, `session.rs`, `cursor.rs` |
| 042 | Column types as BSON types | `teseladb-wire/src/commands/sql/mod.rs` |
| 043 | Cut into stages | `teseladb-sqlexec/src/stage.rs`, `leaf.rs`, `keyed.rs` |
| 044 | Leaf fragments as specifications | `teseladb-sqlexec/src/fragment.rs`, `fragment_plan.rs`, `fragment_expr.rs`; `teseladb-server/src/sql_fragments.rs`, `sql_host.rs` |
| 045 | Pieces in the common queue | `teseladb-server/src/sql/pieces.rs`, `sql_fragments.rs`, `sql_host.rs`, `fold_pool.rs` |
| 046 | Partial batches by hash of the key, between cores and nodes | `teseladb-sqlexec/src/exchange/`, `keyed.rs`; `teseladb-server/src/sql_exchange.rs`, `sql_stage.rs`; `teseladb-io/src/peer/sql.rs` |
| 047 | Credit flow control | `teseladb-sqlexec/src/exchange/sender.rs`, `receiver.rs`; `teseladb-server/src/sql_exchange.rs` |
| 048 | Final aggregation spread by group | `teseladb-sqlexec/src/keyed.rs`, `leaf.rs`, `aggregate/` |
| 049 | Hash join by hash ranges, build side from statistics | `teseladb-sqlexec/src/join/hash.rs`, `keyed.rs`; `teseladb-sqlplan/src/stats.rs` |
| 050 | Join kinds and nested loop | `teseladb-sqlexec/src/join/` |
| 051 | Window functions | `teseladb-sqlexec/src/window/` |
| 052 | Dynamic filters | `teseladb-server/src/sql_filters.rs`, `teseladb-sqlexec/src/dynamic_targets.rs`, `leaf.rs`, `topk.rs`, `join/bounds.rs` |
| 053 | Final merge at the coordinator | `teseladb-sqlexec/src/sort/merge.rs`, `limit.rs` |
| 054 | Set operations, subqueries, grouping sets, unnest | `teseladb-sqlexec/src/union.rs`, `subquery.rs`, `expand.rs`, `unnest.rs`, `join/` |
| 055 | Whole chunks once, retries, lost nodes | `teseladb-sqlexec/src/exchange/receiver.rs`, `attempt_node.rs`; `teseladb-server/src/sql_dist.rs`, `sql_fragments.rs`, `sql/peers.rs` |
| 056 | Upgrade gates | `teseladb-server/src/node_versions.rs`, `teseladb-io/src/peer.rs`, `teseladb-range/src/command.rs`, `teseladb-wire/src/commands/fcv.rs` |
| 057 | Scaling with cores and nodes | measured in `teseladb-compat`; no code of its own |
| 058, 059 | Column pieces and the measured set | `teseladb-keys/src/columns.rs`, `teseladb-lsm/src/sst/columns.rs`, `config.rs`, `teseladb-server/src/node_versions.rs` (`MEASURED_PIECES`) |
| 060 | Archive rule | `teseladb-wire/src/commands/coll_mod_kinds.rs`, `teseladb-meta/src/archive.rs` |
| 061 | Archive job | `teseladb-sql/src/archive/job.rs`, `file.rs`; `teseladb-server/src/archive_job.rs` |
| 062 | Parquet format | `teseladb-parquet/` |
| 063 | Object store | `teseladb-objstore/`, `teseladb-server/src/objstore_io.rs`, `archive_reads.rs` |
| 064 | Reads of a copy and of released windows | MQL: `teseladb-wire/src/archive_reads.rs`, `teseladb-server/src/backend/released.rs`, `archive_reads.rs`; SQL: `teseladb-server/src/sql_released.rs`, `sql_host.rs`, `sql_dist.rs` (`FragmentSpec.archive`), `teseladb-sql/src/archive/scan.rs`, `union.rs` |
| 065 | Freeze, release and compaction | `teseladb-range/src/archive.rs`, `command.rs`, `sm.rs`; `teseladb-lsm/src/compaction.rs`; `teseladb-server/src/archive_cleanup.rs` |
| 066 | Archive encryption and keys | `teseladb-meta/src/archive_keys.rs`, `teseladb-server/src/archive_keys.rs`, `teseladb-parquet/src/crypt.rs` |
| 067 | Pruning by row groups, Bloom filters and pages in the SQL reads; statistics answers of row groups (T240) | `teseladb-sql/src/archive/scan.rs`, `prune.rs`, `bounds.rs`, `teseladb-parquet/src/reader.rs`, `teseladb-sqlexec/src/statistics.rs`, `teseladb-server/src/sql_released.rs`; the node does not rule out whole files by the manifest's bounds (see [Archive reads](#archive-reads)) |
| 068 | Objects deleted with their collection | `teseladb-meta/src/archive.rs`, `catalog.rs`, `teseladb-server/src/archive_job.rs` |
| 069 | BI protocol as a state machine | `teseladb-sqlwire/src/` |
| 070 | BI port | `teseladb-server/src/sql/listener.rs`, `cli.rs`, `node_ports.rs` |
| 071 | SCRAM on the BI port | `teseladb-sqlwire/src/auth.rs`, `teseladb-server/src/sql/listener.rs` |
| 072 | Introspection of the BI tools | `teseladb-sql/src/introspection/`, `teseladb-names/src/sql_wire_types.rs` |
| 073, 074 | `POST /v1/sql` and the Arrow stream | `teseladb-rest/src/sql.rs`, `teseladb-server/src/sql/http.rs`, `teseladb-columns/src/ipc/` |
| 075 | MCP `sql` tool | `teseladb-mcp/src/calls.rs` |
| 076 | Flight SQL | `teseladb-sqlwire/src/flight/`, `teseladb-http/src/grpc.rs`, `teseladb-server/src/sql/flight*.rs` |
| 077 | Shared sessions and variables | `teseladb-sql/src/session.rs`, `vars.rs`, `teseladb-server/src/sql/ports.rs`, `sql/bi.rs` |
| 078 | Audit | `teseladb-auth/src/audit_param.rs`, `teseladb-wire/src/redact.rs` |
| 079 | Tenant limits on every port | `teseladb-server/src/sql/listener.rs`, `sql/flight.rs`, `sql/flight_auth.rs`, `tenant_limits.rs`, `teseladb-meta/src/tenants.rs` |
| 080 | `--non-voting` | `teseladb-server/src/node_voting.rs`, `teseladb-meta/src/balancer.rs`, `teseladb-raft/src/raft.rs`, `teseladb-multiraft/src/core.rs` |
| 081 | Reads on non-voting nodes and replicas | `teseladb-server/src/sql/replica.rs`, `sql_dist.rs`, `teseladb-router/src/read_pref.rs` |
| 082 | Dedicated read nodes | `teseladb-server/src/sql/driver.rs` |
| 083 | Nothing before the first statement | `teseladb-server/src/sql/group.rs`, `sql/memory.rs`, `sql/admission.rs` |
| 084 | The engine does not change | `scripts/check-engine.sh` |
| 085 | Sustained load with SQL | `teseladb-compat` |
| 086 | Metrics | `teseladb-server/src/sql/metrics.rs`, `archive_metrics.rs` |
| 087 | Benchmark scenario | `tools/teseladb-bench/src/scenarios/sql.rs` |
| 088 | Simulator family | `tools/teseladb-sim/src/workloads/sql*.rs`, `checkers/sql_*.rs`, `variants.rs` |
| 089 to 091 | sqllogictest, differential, operators below the original | `teseladb-compat` |
| 092 | Fuzzing | the `*_fuzz.rs` targets above, `scripts/fuzz-sql-24h.sh` |
| 093 | Driver battery unchanged | `teseladb-compat` |
| 094 | Options and parameters | `teseladb-server/src/cli.rs`, `config.rs`, `teseladb-wire/src/commands/server_params.rs` |
| 095 to 098 | Nomad ports, console, site documentation, e2e | `teseladb-backend`, `teseladb-frontend`, `teseladb-e2e-tests` |
| 099 to 101 | Records, start of all phases, measurement methodology | `teseladb-specs`, `teseladb-compat` |
