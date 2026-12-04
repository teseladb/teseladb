//! What the native SQL counts (025 FR-086, `contracts/options-metrics.md`): the statements of the node in the node's
//! atomics, the steps of each shard in that shard's thread-locals and in the node's histogram of that shard, which
//! only that shard writes. [`render`] writes them for `/metrics` and [`status`] for `serverStatus`. No metric holds
//! the text of a statement, a value or a credential.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use teseladb_bson::Document;

/// `teseladb_sql_statements_running`.
static RUNNING: AtomicU64 = AtomicU64::new(0);
/// `teseladb_sql_statements_queued`.
static QUEUED: AtomicU64 = AtomicU64::new(0);

/// The upper bounds, in microseconds, of the buckets of the histograms of the SQL; the last bucket is `+Inf`.
pub const BUCKETS_MICROS: [u64; 8] = [50, 100, 200, 500, 1_000, 10_000, 100_000, 1_000_000];

/// A histogram of durations, in microseconds, that any thread may add to.
#[derive(Debug)]
pub struct Histogram {
    /// Each bucket's count, `+Inf` last; not cumulative.
    buckets: [AtomicU64; BUCKETS_MICROS.len() + 1],
    count: AtomicU64,
    sum: AtomicU64,
}

impl Histogram {
    /// An empty histogram.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buckets: [const { AtomicU64::new(0) }; BUCKETS_MICROS.len() + 1],
            count: AtomicU64::new(0),
            sum: AtomicU64::new(0),
        }
    }

    /// Adds one duration of `micros`.
    pub fn observe(&self, micros: u64) {
        let bucket = BUCKETS_MICROS
            .iter()
            .position(|&bound| micros <= bound)
            .unwrap_or(BUCKETS_MICROS.len());
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum.fetch_add(micros, Ordering::Relaxed);
    }

    /// The durations added.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    /// Their sum, in microseconds.
    #[must_use]
    pub fn sum(&self) -> u64 {
        self.sum.load(Ordering::Relaxed)
    }

    /// Writes its lines in the exposition format under `name`, with `labels` (`key="value"` pairs, or empty).
    fn render(&self, out: &mut String, name: &str, labels: &str) {
        let mut cumulative = 0;
        let sep = if labels.is_empty() { "" } else { "," };
        for (i, bound) in BUCKETS_MICROS.iter().enumerate() {
            cumulative += self.buckets[i].load(Ordering::Relaxed);
            let _ = writeln!(out, "{name}_bucket{{{labels}{sep}le=\"{bound}\"}} {cumulative}");
        }
        cumulative += self.buckets[BUCKETS_MICROS.len()].load(Ordering::Relaxed);
        let _ = writeln!(out, "{name}_bucket{{{labels}{sep}le=\"+Inf\"}} {cumulative}");
        let braces = if labels.is_empty() { String::new() } else { format!("{{{labels}}}") };
        let _ = writeln!(out, "{name}_sum{braces} {}", self.sum());
        let _ = writeln!(out, "{name}_count{braces} {}", self.count());
    }
}

impl Default for Histogram {
    fn default() -> Self {
        Self::new()
    }
}

/// The shards whose steps have a histogram of their own; a shard past them shares the last one.
const SHARD_HISTOGRAMS: usize = 256;

/// `teseladb_sql_step_micros{shard}`.
static STEP_MICROS: [Histogram; SHARD_HISTOGRAMS] = [const { Histogram::new() }; SHARD_HISTOGRAMS];
/// `teseladb_sql_queue_wait_micros`.
static QUEUE_WAIT: Histogram = Histogram::new();
/// `teseladb_sql_steps_over_budget_total{shard,operator}`: written only when a step passes its budget.
static OVER_BUDGET: Mutex<BTreeMap<(u32, String), u64>> = Mutex::new(BTreeMap::new());
/// `teseladb_sql_spill_bytes_total{operator}`: written only when an operator spills.
static SPILL_BYTES: Mutex<BTreeMap<&'static str, u64>> = Mutex::new(BTreeMap::new());
/// `teseladb_sql_spill_files`: the files of the statements in the node's temporary store now.
static SPILL_FILES: AtomicU64 = AtomicU64::new(0);
/// `teseladb_sql_memory_bytes{shard}`: what each shard's core last read of its statements' memory.
static SHARD_MEMORY: [AtomicU64; SHARD_HISTOGRAMS] =
    [const { AtomicU64::new(0) }; SHARD_HISTOGRAMS];

/// `teseladb_sql_exchange_credit_waits_total`: times a sender of the exchange stopped for want of credit.
static CREDIT_WAITS: AtomicU64 = AtomicU64::new(0);
/// `teseladb_sql_fragment_retries_total`: leaf fragments a coordinator sent again to another node.
static FRAGMENT_RETRIES: AtomicU64 = AtomicU64::new(0);
/// `teseladb_sql_fragments_total{result}`: leaf fragments that ended on this node, by [`FragmentResult`].
static FRAGMENTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// How a leaf fragment ended (`teseladb_sql_fragments_total{result}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentResult {
    /// Every piece went to its partitions.
    Ok,
    /// Its statement ended it, or its coordinator's node died.
    Cancelled,
    /// It failed.
    Error,
}

impl FragmentResult {
    const ALL: [FragmentResult; 3] =
        [FragmentResult::Ok, FragmentResult::Cancelled, FragmentResult::Error];

    /// Its value of the label `result`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            FragmentResult::Ok => "ok",
            FragmentResult::Cancelled => "cancelled",
            FragmentResult::Error => "error",
        }
    }

    fn index(self) -> usize {
        match self {
            FragmentResult::Ok => 0,
            FragmentResult::Cancelled => 1,
            FragmentResult::Error => 2,
        }
    }
}

/// Counts a sender of the exchange that stopped for want of credit: once each time it starts to wait.
pub fn credit_wait() {
    CREDIT_WAITS.fetch_add(1, Ordering::Relaxed);
}

/// The times the senders of this node waited for credit.
#[must_use]
pub fn credit_waits() -> u64 {
    CREDIT_WAITS.load(Ordering::Relaxed)
}

/// Counts a leaf fragment that ended on this node with `result`.
pub fn fragment_ended(result: FragmentResult) {
    FRAGMENTS[result.index()].fetch_add(1, Ordering::Relaxed);
}

/// The leaf fragments that ended on this node with `result`.
#[must_use]
pub fn fragments_ended(result: FragmentResult) -> u64 {
    FRAGMENTS[result.index()].load(Ordering::Relaxed)
}

/// Counts a leaf fragment its coordinator sent again.
pub fn fragment_retried() {
    FRAGMENT_RETRIES.fetch_add(1, Ordering::Relaxed);
}

/// The leaf fragments the coordinators of this node sent again.
#[must_use]
pub fn fragment_retries() -> u64 {
    FRAGMENT_RETRIES.load(Ordering::Relaxed)
}

/// The port a statement came by (`teseladb_sql_statements_total{port}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Port {
    /// The `sql` command of the drivers' port.
    Wire,
    /// The REST interface.
    Rest,
    /// The MCP server.
    Mcp,
    /// The port of the BI tools.
    Sql,
    /// Flight SQL.
    Flight,
}

impl Port {
    const ALL: [Port; 5] = [Port::Wire, Port::Rest, Port::Mcp, Port::Sql, Port::Flight];

    /// Its value of the label `port`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Port::Wire => "wire",
            Port::Rest => "rest",
            Port::Mcp => "mcp",
            Port::Sql => "sql",
            Port::Flight => "flight",
        }
    }
}

/// `teseladb_sql_statements_total{port,result}`: by port, statements that ended well, those that failed and those
/// whose cursor let them go before their end.
static FINISHED: [[AtomicU64; 3]; 5] = [const { [const { AtomicU64::new(0) }; 3] }; 5];

/// The steps of one shard.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ShardSteps {
    /// The steps taken (the count of `teseladb_sql_step_micros{shard}`).
    pub steps: u64,
    /// Their time, in microseconds (the sum of `teseladb_sql_step_micros{shard}`).
    pub micros: u64,
    /// `teseladb_sql_steps_over_budget_total{shard,operator}`, by operator.
    pub over_budget: BTreeMap<String, u64>,
}

impl ShardSteps {
    /// The steps over budget of every operator.
    #[must_use]
    pub fn over_budget_total(&self) -> u64 {
        self.over_budget.values().sum()
    }
}

thread_local! {
    static STEPS: RefCell<ShardSteps> = RefCell::new(ShardSteps::default());
}

/// Counts a step of `operator` that took `took`, over its budget when longer than `budget`.
pub fn step(operator: &str, took: Duration, budget: Duration) {
    let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
    let shard = teseladb_io::engine::wait::this_shard().unwrap_or(0);
    let histogram = usize::try_from(shard).unwrap_or(usize::MAX).min(SHARD_HISTOGRAMS - 1);
    STEP_MICROS[histogram].observe(micros);
    let over = took > budget;
    STEPS.with(|s| {
        let mut s = s.borrow_mut();
        s.steps += 1;
        s.micros = s.micros.saturating_add(micros);
        if over {
            *s.over_budget.entry(operator.to_owned()).or_default() += 1;
        }
    });
    if over {
        let mut all = OVER_BUDGET.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *all.entry((shard, operator.to_owned())).or_default() += 1;
    }
}

/// Counts the wait of a statement in the node's queue.
pub fn queue_wait(waited: Duration) {
    QUEUE_WAIT.observe(u64::try_from(waited.as_micros()).unwrap_or(u64::MAX));
}

/// Counts a statement of `port` that ended, well or with an error.
pub fn finished(port: Port, ok: bool) {
    let i = Port::ALL.iter().position(|&p| p == port).unwrap_or(0);
    FINISHED[i][usize::from(!ok)].fetch_add(1, Ordering::Relaxed);
}

/// The statements of `port` that ended well, and those that failed.
#[must_use]
pub fn finished_of(port: Port) -> (u64, u64) {
    let i = Port::ALL.iter().position(|&p| p == port).unwrap_or(0);
    (FINISHED[i][0].load(Ordering::Relaxed), FINISHED[i][1].load(Ordering::Relaxed))
}

/// Counts a statement of `port` whose cursor let it go before its rows ended: `killCursors`, the cursor timeout, a
/// client that left, a node that stopped.
pub fn killed(port: Port) {
    let i = Port::ALL.iter().position(|&p| p == port).unwrap_or(0);
    FINISHED[i][2].fetch_add(1, Ordering::Relaxed);
}

/// The statements of `port` whose cursor let them go before their end.
#[must_use]
pub fn killed_of(port: Port) -> u64 {
    let i = Port::ALL.iter().position(|&p| p == port).unwrap_or(0);
    FINISHED[i][2].load(Ordering::Relaxed)
}

/// Counts `bytes` operator `operator` spilled to its statement's temporary store.
pub fn spilled(operator: &'static str, bytes: u64) {
    let mut all = SPILL_BYTES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    *all.entry(operator).or_default() += bytes;
}

/// The bytes the operators spilled, by operator.
#[must_use]
pub fn spilled_by_operator() -> BTreeMap<&'static str, u64> {
    SPILL_BYTES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// One more file of a statement in the temporary store.
pub fn spill_file_opened() {
    SPILL_FILES.fetch_add(1, Ordering::Relaxed);
}

/// `n` files of statements went from the temporary store.
pub fn spill_files_closed(n: u64) {
    let _ = SPILL_FILES
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |f| Some(f.saturating_sub(n)));
}

/// The files of the statements in the temporary store now.
#[must_use]
pub fn spill_files() -> u64 {
    SPILL_FILES.load(Ordering::Relaxed)
}

/// What the statements of `shard` hold now, as its core read it.
pub fn shard_memory(shard: u32, bytes: u64) {
    let i = usize::try_from(shard).unwrap_or(usize::MAX).min(SHARD_HISTOGRAMS - 1);
    SHARD_MEMORY[i].store(bytes, Ordering::Relaxed);
}

/// The steps of the calling shard.
#[must_use]
pub fn shard_steps() -> ShardSteps {
    STEPS.with(|s| s.borrow().clone())
}

/// The statements running as coordinator on the node.
#[must_use]
pub fn running() -> u64 {
    RUNNING.load(Ordering::Relaxed)
}

/// The statements waiting in the node's queue.
#[must_use]
pub fn queued() -> u64 {
    QUEUED.load(Ordering::Relaxed)
}

/// The counters of the reads of the statements' tables, from the scans of the command (`teseladb_sql_blocks_total`,
/// `teseladb_sql_schema_mismatches_total`).
/// The kinds of `teseladb_sql_blocks_total{kind}`: blocks read as columns, blocks read as their documents because they
/// lacked a column of the statement, blocks ruled out by their zone maps where the statement read them, and blocks
/// this node's cores ruled out by the zone maps of a fragment's filters in the parts at its mark the views did not
/// serve (025 FR-052).
fn reads() -> [(&'static str, u64); 4] {
    use teseladb_wire::commands::sql::scan;
    [
        ("columns", scan::column_blocks_total()),
        ("rows", scan::row_blocks_total()),
        ("pruned", scan::blocks_pruned_total()),
        ("core_pruned", crate::pushed::core_blocks_pruned_total()),
    ]
}

/// The tables whose values did not fit their column, the most first, at most the cardinality limit of the
/// per-collection series ([`crate::archive_metrics::MOST_COLLECTIONS`]).
fn mismatches_by_table() -> Vec<((String, String), u64)> {
    let mut tables: Vec<((String, String), u64)> =
        teseladb_wire::commands::sql::scan::schema_mismatches_by_table().into_iter().collect();
    tables.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    tables.truncate(crate::archive_metrics::MOST_COLLECTIONS);
    tables
}

/// Writes the metrics of the SQL in the exposition format of `/metrics`.
pub fn render(out: &mut String) {
    let name = "teseladb_sql_statements_total";
    let _ = writeln!(out, "# HELP {name} Statements of the SQL that ended, by port and result.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for port in Port::ALL {
        let (ok, failed) = finished_of(port);
        let label = port.label();
        let _ = writeln!(out, "{name}{{port=\"{label}\",result=\"ok\"}} {ok}");
        let _ = writeln!(out, "{name}{{port=\"{label}\",result=\"error\"}} {failed}");
        let killed = killed_of(port);
        let _ = writeln!(out, "{name}{{port=\"{label}\",result=\"killed\"}} {killed}");
    }
    for (name, help, value) in [
        (
            "teseladb_sql_statements_running",
            "Statements of the SQL running as coordinator.",
            running(),
        ),
        (
            "teseladb_sql_statements_queued",
            "Statements of the SQL waiting in the node's queue.",
            queued(),
        ),
        (
            "teseladb_sql_cursors_open",
            "Cursors of the SQL open, each statement waiting stopped in a thread of the engine.",
            super::cursor::open_statements(),
        ),
    ] {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}");
    }
    let name = "teseladb_sql_queue_wait_micros";
    let _ = writeln!(out, "# HELP {name} Wait of the statements in the node's queue.");
    let _ = writeln!(out, "# TYPE {name} histogram");
    QUEUE_WAIT.render(out, name, "");
    let name = "teseladb_sql_step_micros";
    let _ = writeln!(out, "# HELP {name} Duration of each step of the operators of the SQL.");
    let _ = writeln!(out, "# TYPE {name} histogram");
    for (shard, histogram) in STEP_MICROS.iter().enumerate() {
        if histogram.count() > 0 {
            histogram.render(out, name, &format!("shard=\"{shard}\""));
        }
    }
    let name = "teseladb_sql_steps_over_budget_total";
    let _ = writeln!(out, "# HELP {name} Steps that lasted longer than sqlStepBudgetMicros.");
    let _ = writeln!(out, "# TYPE {name} counter");
    let over = OVER_BUDGET.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    for ((shard, operator), n) in over {
        let _ = writeln!(out, "{name}{{shard=\"{shard}\",operator=\"{operator}\"}} {n}");
    }
    let name = "teseladb_sql_spill_bytes_total";
    let _ = writeln!(out, "# HELP {name} Bytes the operators spilled to their temporary stores.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (operator, n) in spilled_by_operator() {
        let _ = writeln!(out, "{name}{{operator=\"{operator}\"}} {n}");
    }
    let name = "teseladb_sql_spill_files";
    let _ = writeln!(out, "# HELP {name} Files of the statements in the temporary store.");
    let _ = writeln!(out, "# TYPE {name} gauge\n{name} {}", spill_files());
    let name = "teseladb_sql_memory_bytes";
    let _ = writeln!(out, "# HELP {name} Memory the statements hold in each shard.");
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (shard, bytes) in SHARD_MEMORY.iter().enumerate() {
        let bytes = bytes.load(Ordering::Relaxed);
        if bytes > 0 {
            let _ = writeln!(out, "{name}{{shard=\"{shard}\"}} {bytes}");
        }
    }
    let name = "teseladb_sql_exchange_bytes_total";
    let _ = writeln!(
        out,
        "# HELP {name} Bytes of rows the exchange moved between the cores of the node and between nodes."
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    let exchange = crate::sql_exchange::counters();
    let _ = writeln!(out, "{name}{{scope=\"core\"}} {}", exchange.bytes_cores);
    let _ = writeln!(
        out,
        "{name}{{scope=\"node\"}} {}",
        exchange.bytes_in.saturating_add(exchange.bytes_out)
    );
    let name = "teseladb_sql_exchange_credit_waits_total";
    let _ = writeln!(out, "# HELP {name} Times a sender of the exchange waited for credit.");
    let _ = writeln!(out, "# TYPE {name} counter\n{name} {}", credit_waits());
    let name = "teseladb_sql_fragments_total";
    let _ = writeln!(out, "# HELP {name} Leaf fragments that ended on the node, by result.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for result in FragmentResult::ALL {
        let n = fragments_ended(result);
        let _ = writeln!(out, "{name}{{result=\"{}\"}} {n}", result.label());
    }
    let name = "teseladb_sql_fragment_retries_total";
    let _ = writeln!(out, "# HELP {name} Leaf fragments the node's coordinators sent again.");
    let _ = writeln!(out, "# TYPE {name} counter\n{name} {}", fragment_retries());
    let name = "teseladb_sql_blocks_total";
    let _ = writeln!(
        out,
        "# HELP {name} Blocks read as columns, read as rows, ruled out by their zone maps, and ruled out by the cores."
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    for (kind, n) in reads() {
        let _ = writeln!(out, "{name}{{kind=\"{kind}\"}} {n}");
    }
    let name = "teseladb_sql_schema_mismatches_total";
    let _ = writeln!(out, "# HELP {name} Values that did not fit the type of their column.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for ((db, collection), n) in mismatches_by_table() {
        let (db, collection) = (escape(&db), escape(&collection));
        let _ = writeln!(out, "{name}{{db=\"{db}\",collection=\"{collection}\"}} {n}");
    }
    connections(out);
}

/// `teseladb_sql_connections{port}` and `teseladb_sql_connections_total{port}`: the connections open and taken by the
/// BI tools' port (`sql`) and Flight SQL (`flight`), each family's samples together.
fn connections(out: &mut String) {
    let ports = [("sql", super::listener::connections()), ("flight", super::flight::connections())];
    let name = "teseladb_sql_connections";
    let _ = writeln!(out, "# HELP {name} Connections open on the ports of the SQL.");
    let _ = writeln!(out, "# TYPE {name} gauge");
    for (port, (open, _)) in ports {
        let _ = writeln!(out, "{name}{{port=\"{port}\"}} {open}");
    }
    let name = "teseladb_sql_connections_total";
    let _ = writeln!(
        out,
        "# HELP {name} Connections the ports of the SQL took since the node started."
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    for (port, (_, taken)) in ports {
        let _ = writeln!(out, "{name}{{port=\"{port}\"}} {taken}");
    }
}

/// `text` as the value of a label: its backslashes, quotes and line ends escaped.
pub(crate) fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// The section `sql` of `serverStatus`: the same counters as [`render`], summed over shards and ports.
#[must_use]
pub fn status() -> Document {
    let mut statements =
        Document::new().with("running", count(running())).with("queued", count(queued()));
    for port in Port::ALL {
        let (ok, failed) = finished_of(port);
        let killed = count(killed_of(port));
        statements.push(
            port.label(),
            Document::new()
                .with("ok", count(ok))
                .with("error", count(failed))
                .with("killed", killed),
        );
    }
    let (steps, step_micros) =
        STEP_MICROS.iter().fold((0, 0), |(n, sum), h| (n + h.count(), sum + h.sum()));
    let over: u64 =
        OVER_BUDGET.lock().unwrap_or_else(std::sync::PoisonError::into_inner).values().sum();
    let mut blocks = Document::new();
    for (kind, n) in reads() {
        blocks.push(kind, count(n));
    }
    Document::new()
        .with("statements", statements)
        .with(
            "queueWait",
            Document::new()
                .with("count", count(QUEUE_WAIT.count()))
                .with("micros", count(QUEUE_WAIT.sum())),
        )
        .with(
            "steps",
            Document::new()
                .with("count", count(steps))
                .with("micros", count(step_micros))
                .with("overBudget", count(over)),
        )
        // The statements whose operators a cursor keeps, and the fragments and partitions this node runs for any
        // coordinator: what a statement that ended must not leave behind (025 FR-025).
        .with("cursors", count(super::cursor::open_statements()))
        .with("fragments", count(crate::sql_host::fragments_running()))
        // The leaf fragments this node ran since it started, and those of its fragments and partitions that ended
        // with an error, with the last error: a fragment that ended at once shows here, not in `fragments`.
        .with("fragmentsRun", count(crate::sql_host::fragments_run().0))
        .with("fragmentsFromOtherNodes", count(crate::sql_host::fragments_from_other_nodes()))
        // The leaf fragments this node's coordinators sent again (`teseladb_sql_fragment_retries_total`), and the
        // replica leaves it held before their end (`sql_host::hold_replica_leaves`).
        .with("fragmentRetries", count(fragment_retries()))
        .with("replicaLeavesHeld", count(crate::sql_host::replica_leaves_held()))
        .with("fragmentErrors", {
            let (n, last) = crate::sql_fragments::fragment_errors();
            let d = Document::new().with("count", count(n));
            match last {
                Some((code, message)) => d.with("lastCode", code).with("lastMessage", message),
                None => d,
            }
        })
        // The pieces read away from their fragment, by where they read: this node's replicas (a statement whose read
        // preference reads replicas, T074b) or the leaders (FR-045).
        .with("piecesAway", {
            let (replicas, leaders) = crate::sql_host::pieces_away_by_source();
            Document::new().with("replicas", count(replicas)).with("leaders", count(leaders))
        })
        // The keyed cuts this node's statements opened again after a node fell (FR-055), and the partitions a test
        // held before their end (`sql_stage::hold_feeding_partitions`).
        // Where this node's statements with a read preference that reads replicas placed their leaves (T074b).
        .with("replicaPlacement", {
            let placed = super::replica::placements();
            let mut d = Document::new();
            for (p, n) in super::replica::ReplicaPlacement::ALL.iter().zip(placed) {
                d.push(p.name(), count(n));
            }
            d
        })
        .with("cutsReopened", count(crate::sql_dist::keyed_cuts_reopened()))
        .with("partitionsHeld", count(crate::sql_stage::feeding_partitions_held()))
        .with("spillBytes", count(spilled_by_operator().values().sum()))
        .with("spillFiles", count(spill_files()))
        .with("memoryBytes", count(SHARD_MEMORY.iter().map(|m| m.load(Ordering::Relaxed)).sum()))
        .with("blocks", blocks)
        .with(
            "schemaMismatches",
            count(teseladb_wire::commands::sql::scan::schema_mismatches_total()),
        )
}

/// A count as the int64 of a document; one past its range shows as the largest.
fn count(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A gauge of the node moved by one, back when dropped.
#[derive(Debug)]
pub struct Gauge(&'static AtomicU64);

impl Gauge {
    /// One more statement running until the returned gauge drops.
    #[must_use]
    pub fn running() -> Gauge {
        RUNNING.fetch_add(1, Ordering::Relaxed);
        Gauge(&RUNNING)
    }

    /// One more statement queued until the returned gauge drops.
    #[must_use]
    pub fn queued() -> Gauge {
        QUEUED.fetch_add(1, Ordering::Relaxed);
        Gauge(&QUEUED)
    }
}

impl Drop for Gauge {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_histogram_writes_cumulative_buckets_its_sum_and_its_count() {
        let h = Histogram::new();
        for micros in [10, 150, 150, 2_000_000] {
            h.observe(micros);
        }
        let mut out = String::new();
        h.render(&mut out, "m", "shard=\"3\"");
        assert!(out.lines().any(|l| l == "m_bucket{shard=\"3\",le=\"50\"} 1"), "{out}");
        assert!(out.lines().any(|l| l == "m_bucket{shard=\"3\",le=\"200\"} 3"), "{out}");
        assert!(out.lines().any(|l| l == "m_bucket{shard=\"3\",le=\"1000000\"} 3"), "{out}");
        assert!(out.lines().any(|l| l == "m_bucket{shard=\"3\",le=\"+Inf\"} 4"), "{out}");
        assert!(out.lines().any(|l| l == "m_sum{shard=\"3\"} 2000310"), "{out}");
        assert!(out.lines().any(|l| l == "m_count{shard=\"3\"} 4"), "{out}");
    }

    #[test]
    fn each_count_of_the_exchange_and_the_fragments_moves_its_own_series() {
        let (waits, retries) = (credit_waits(), fragment_retries());
        let (ok, error) =
            (fragments_ended(FragmentResult::Ok), fragments_ended(FragmentResult::Error));
        credit_wait();
        fragment_retried();
        fragment_ended(FragmentResult::Ok);
        fragment_ended(FragmentResult::Error);
        fragment_ended(FragmentResult::Error);
        // Other tests of this process count too: each series grew at least by what this one counted.
        assert!(credit_waits() > waits && fragment_retries() > retries);
        assert!(fragments_ended(FragmentResult::Ok) > ok);
        assert!(fragments_ended(FragmentResult::Error) >= error + 2);
    }

    /// The contract: the labels `db` and `collection` follow the cardinality limit of the per-collection series, the
    /// tables with the most values first.
    #[test]
    fn the_mismatches_name_at_most_the_limit_of_tables_the_most_first() {
        use teseladb_wire::commands::sql::scan::count_mismatches;
        let most = crate::archive_metrics::MOST_COLLECTIONS;
        for i in 0..most + 50 {
            count_mismatches("cap", &format!("t{i}"), 1);
        }
        count_mismatches("cap", "most", 1_000_000);
        let mut out = String::new();
        render(&mut out);
        let lines: Vec<&str> = out
            .lines()
            .filter(|l| l.starts_with("teseladb_sql_schema_mismatches_total{"))
            .collect();
        assert!(lines.len() <= most, "{} tables named", lines.len());
        assert!(
            lines.iter().any(|l| l.contains("collection=\"most\"")),
            "the table with the most values is named: {lines:?}"
        );
    }

    #[test]
    fn the_metrics_name_every_counter_of_the_contract_and_no_statement_text() {
        finished(Port::Wire, true);
        finished(Port::Wire, false);
        step("Sort", Duration::from_millis(5), Duration::from_micros(200));
        queue_wait(Duration::from_micros(70));
        spilled("HashJoin", 4_096);
        spill_file_opened();
        shard_memory(3, 1_000);
        let mut out = String::new();
        render(&mut out);
        for name in [
            "# TYPE teseladb_sql_statements_total counter",
            "# TYPE teseladb_sql_statements_running gauge",
            "# TYPE teseladb_sql_statements_queued gauge",
            "# TYPE teseladb_sql_cursors_open gauge",
            "# TYPE teseladb_sql_queue_wait_micros histogram",
            "# TYPE teseladb_sql_step_micros histogram",
            "# TYPE teseladb_sql_steps_over_budget_total counter",
            "# TYPE teseladb_sql_spill_bytes_total counter",
            "# TYPE teseladb_sql_spill_files gauge",
            "# TYPE teseladb_sql_memory_bytes gauge",
            "# TYPE teseladb_sql_exchange_bytes_total counter",
            "# TYPE teseladb_sql_exchange_credit_waits_total counter",
            "# TYPE teseladb_sql_fragments_total counter",
            "# TYPE teseladb_sql_fragment_retries_total counter",
            "# TYPE teseladb_sql_blocks_total counter",
            "# TYPE teseladb_sql_schema_mismatches_total counter",
            "# TYPE teseladb_sql_connections gauge",
            "# TYPE teseladb_sql_connections_total counter",
        ] {
            assert!(out.lines().any(|l| l == name), "{name} in {out}");
        }
        for kind in ["columns", "rows", "pruned", "core_pruned"] {
            let name = format!("teseladb_sql_blocks_total{{kind=\"{kind}\"}} ");
            assert!(out.lines().any(|l| l.starts_with(&name)), "{name} in {out}");
        }
        assert!(
            out.contains("teseladb_sql_statements_total{port=\"wire\",result=\"error\"}"),
            "{out}"
        );
        assert!(out.contains("operator=\"Sort\""), "{out}");
        assert!(out.contains("teseladb_sql_spill_bytes_total{operator=\"HashJoin\"} "), "{out}");
        assert!(out.contains("teseladb_sql_memory_bytes{shard=\"3\"} 1000"), "{out}");
        for scope in ["core", "node"] {
            let line = format!("teseladb_sql_exchange_bytes_total{{scope=\"{scope}\"}} ");
            assert!(out.contains(&line), "{line} in {out}");
        }
        for result in ["ok", "cancelled", "error"] {
            let line = format!("teseladb_sql_fragments_total{{result=\"{result}\"}} ");
            assert!(out.contains(&line), "{line} in {out}");
        }
        for port in ["sql", "flight"] {
            for name in ["teseladb_sql_connections", "teseladb_sql_connections_total"] {
                let line = format!("{name}{{port=\"{port}\"}} ");
                assert!(out.contains(&line), "{line} in {out}");
            }
        }
        spill_files_closed(1);
        let status = status();
        assert!(status.get("statements").is_some() && status.get("steps").is_some(), "{status:?}");
    }
}
