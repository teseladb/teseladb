//! `spill` scenario (025 FR-035, lane B12 `caf3934f6`): what an aggregation that passes its memory costs, with and
//! without encryption at rest. A node of one core with [`NODE_MEMORY`] bytes (a stage then holds 10 % of it and the
//! SQL's statements a quarter) takes a fixed dataset of [`SPILL_RECORDS`] documents `{_id, g, pad}` (fewer with
//! `--records`), each with a value of `g` of its own and [`PAD`] bytes of padding, and then runs, each timed alone:
//! - the MQL `$group` by `g` keeping `$max` of `pad`, `$sort` by `_id` descending and `$limit: 1`, with
//!   `allowDiskUse` ([`aggregate`]): the groups do not fit and go through the node's temporary store;
//! - the SQL statement that does the same ([`SQL_GROUP`]), when the node has the `sql` command.
//!
//! For each it reports the time per input row (`spill.<variant>.<mql|sql>.ns_per_row`, one sample per run), the bytes
//! the node process sent to its disk per run (`disk_bytes`: `write_bytes` of `/proc/<pid>/io`, Linux only), and, from
//! one more untimed run, what was spilled: for the MQL the `spills` (runs) and `spilledBytes` of the `$group` stage of
//! the `executionStats` explain; for the SQL the growth of `serverStatus.sql.spillBytes` and the most files the
//! statement held at once (`serverStatus.sql.spillFiles`, read every [`POLL`] from a second connection).
//!
//! Without `--target` the scenario starts three nodes in turn, each in a process of its own on a fresh data
//! directory: `clear` (no encryption), `cbc` and `gcm` (encryption at rest in that mode, a fixed master key). With
//! `--target host:port` it measures that node as `target` (the campaign's runner starts it, encrypted or not, with
//! the binary it compares); its process id for the disk bytes comes from [`PID_VAR`]. A node without the `sql`
//! command (a binary before 025) gives only the MQL figures.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_crypto::at_rest::CipherMode;
use teseladb_server::client_listener::ClientConfig;
use teseladb_server::node::NodeConfig;
use teseladb_server::procs::NodeArgs;
use teseladb_types::Histogram;

use super::query::number_at;
use super::{DataDir, keep_going, warm_up};
use crate::cli::Args;
use crate::client::{Client, Target, check, doc, panicked};
use crate::report::Report;

/// Database and collection of the documents; the SQL reads the collection as its table.
const DB: &str = "bench";
const COLLECTION: &str = "spill";
/// The documents of the dataset: their groups take about 110 MB, over a stage's 25.6 MiB and the SQL's 64 MiB of a
/// node of [`NODE_MEMORY`].
pub const SPILL_RECORDS: u64 = 200_000;
/// The padding of each document, which the groups keep (`$max`, `max`).
const PAD: usize = 512;
/// Documents written by each `insert`.
const BATCH: u64 = 500;
/// The memory of the measured node (`--memory-limit` of the runner's nodes): 256 MiB of one core.
pub const NODE_MEMORY: u64 = 256 << 20;
/// At least this many timed runs of each statement, however short the duration.
const MIN_RUNS: u64 = 5;
/// How long a node of the scenario has to start.
const READY: Duration = Duration::from_secs(60);
/// How often the second connection reads the SQL's spill files during the probe.
const POLL: Duration = Duration::from_millis(5);
/// `CommandNotFound`: the node has no `sql` command.
const NO_SUCH_COMMAND: f64 = 59.0;
/// The variable with the process id of the `--target` node, for its disk bytes.
pub const PID_VAR: &str = "TESELADB_BENCH_NODE_PID";
/// The master key of the encrypted nodes the scenario starts.
const KEY: [u8; teseladb_server::at_rest::KEY_LEN] = [0x5a; teseladb_server::at_rest::KEY_LEN];
/// The nodes the scenario starts without `--target`: their label and the recipe's `encrypt`.
const VARIANTS: [(&str, &str); 3] = [("clear", "off"), ("cbc", "cbc"), ("gcm", "gcm")];
/// The SQL statement of the scenario: the same grouping as the MQL pipeline.
pub const SQL_GROUP: &str = "SELECT g, max(pad) AS m FROM spill GROUP BY g ORDER BY g DESC LIMIT 1";

/// The recipe of this scenario's nodes ([`crate::nodes`]).
pub const RECIPE: &str = "spill";

/// The configuration of the node of [`RECIPE`]: one core, the clients' port, `--param memory=<bytes>`, its files in
/// the node process's `--dir` (also its data directory, so that it has the temporary store), and with
/// `--param encrypt=cbc|gcm` encryption at rest in that mode (`off`: none).
///
/// # Errors
///
/// A parameter missing or not one of its values.
pub fn node_config(a: &NodeArgs) -> Result<NodeConfig, String> {
    let memory: u64 = crate::nodes::param(a, "memory")?
        .parse()
        .map_err(|_| "recipe spill: memory is a number of bytes".to_owned())?;
    let mode = match crate::nodes::param(a, "encrypt")? {
        "off" => None,
        "cbc" => Some(CipherMode::Cbc),
        "gcm" => Some(CipherMode::Gcm),
        other => return Err(format!("recipe spill: encrypt is off, cbc or gcm, not {other}")),
    };
    let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
    let mut cfg = NodeConfig {
        cores: Some(1),
        client: Some(ClientConfig { addrs: vec![loopback], ..ClientConfig::new(Vec::new()) }),
        memory_limit: Some(memory),
        data_dir: a.dir.clone(),
        ..NodeConfig::default()
    };
    if let Some(mode) = mode {
        let ring = teseladb_server::at_rest::ring(&KEY, mode);
        cfg.lsm.encryption = Some(ring.clone());
        cfg.storage.encryption = Some(ring);
    }
    Ok(cfg)
}

/// Runs the scenario.
pub fn run(args: &Args) -> Result<Report, String> {
    let rows = args.records.min(SPILL_RECORDS);
    let mut report = Report::new("spill");
    match args.target.as_deref() {
        Some(t) => {
            let target = Target::open(Some(t))?;
            let pid = std::env::var(PID_VAR).ok().and_then(|p| p.parse().ok());
            measure(args, &mut report, "target", (target.addr()?, pid), rows)?;
        }
        None => local(args, &mut report, rows, NODE_MEMORY)?,
    }
    report.notes.push(format!(
        "{rows} documents of {PAD} bytes of padding, one group each; nodes of one core and {} MiB \
         (target {}); MQL runs are the $group's sorted runs, each written in pieces of at most 1 MiB",
        NODE_MEMORY >> 20,
        args.target.as_deref().unwrap_or("clear, cbc and gcm nodes started by the scenario")
    ));
    Ok(report)
}

/// The nodes of [`VARIANTS`] in turn, of `memory` bytes, each on a fresh directory (`--data/<label>` when given).
fn local(args: &Args, report: &mut Report, rows: u64, memory: u64) -> Result<(), String> {
    for (label, encrypt) in VARIANTS {
        let requested = args.data.as_deref().map(|d| d.join(label));
        let dir = DataDir::new(requested.as_deref(), &format!("spill-{label}"))?;
        let params = [format!("memory={memory}"), format!("encrypt={encrypt}")];
        let failure = format!("the {label} node did not start");
        let node = crate::nodes::start(RECIPE, &[], Some(&dir.path), &params, READY, &failure)?;
        let measured = match node.client_addrs().first() {
            Some(&addr) => measure(args, report, label, (addr, Some(node.pid())), rows),
            None => Err("the node has no clients' port".to_owned()),
        };
        node.stop();
        measured?;
    }
    Ok(())
}

/// The figures of the node at `addr` (process `pid` when known) under `label`, after loading `rows` documents.
fn measure(
    args: &Args,
    report: &mut Report,
    label: &str,
    (addr, pid): (SocketAddr, Option<u32>),
    rows: u64,
) -> Result<(), String> {
    let mut c = Client::connect(addr)?;
    // A node that just started answers 115 until its gates of the SQL open: outside the timing.
    c.wait_sql_ready()?;
    load(&mut c, rows)?;
    mql(args, report, label, (&mut c, pid), rows)?;
    sql(args, report, (label, addr), (&mut c, pid), rows)
}

fn coll() -> Value {
    Value::String(COLLECTION.into())
}

/// Writes the dataset, the collection dropped first.
fn load(c: &mut Client, rows: u64) -> Result<(), String> {
    // The collection may not exist yet.
    let _ = c.command(DB, doc(vec![("drop", coll())]));
    let pad = "x".repeat(PAD);
    let mut next = 0;
    while next < rows {
        let end = (next + BATCH).min(rows);
        let docs: Vec<Value> = (next..end)
            .map(|i| {
                let i = i64::try_from(i).unwrap_or(i64::MAX);
                Value::Document(doc(vec![
                    ("_id", Value::Int64(i)),
                    ("g", Value::Int64(i)),
                    ("pad", Value::String(pad.clone())),
                ]))
            })
            .collect();
        // A node that just started may still be electing its leader.
        c.until_ready(DB, doc(vec![("insert", coll()), ("documents", Value::Array(docs))]))?;
        next = end;
    }
    Ok(())
}

/// The MQL pipeline of the scenario, with `allowDiskUse`.
pub(crate) fn aggregate() -> Document {
    let max = Value::Document(doc(vec![("$max", Value::String("$pad".into()))]));
    let group = doc(vec![("_id", Value::String("$g".into())), ("m", max)]);
    let sort = doc(vec![("_id", Value::Int32(-1))]);
    let pipeline = vec![
        Value::Document(doc(vec![("$group", Value::Document(group))])),
        Value::Document(doc(vec![("$sort", Value::Document(sort))])),
        Value::Document(doc(vec![("$limit", Value::Int32(1))])),
    ];
    let mut command = doc(vec![
        ("aggregate", coll()),
        ("pipeline", Value::Array(pipeline)),
        ("cursor", Value::Document(Document::new())),
    ]);
    command.push("allowDiskUse", true);
    command
}

fn sql_command() -> Document {
    doc(vec![("sql", Value::String(SQL_GROUP.into()))])
}

/// The timed runs of one statement: the time per row of each, and the disk bytes per run when known.
struct Timed {
    per_row: Histogram,
    disk_bytes: Option<f64>,
}

impl Timed {
    fn push(&self, report: &mut Report, name: &str) {
        report.latency(&format!("{name}.ns_per_row"), &self.per_row, None, None);
        if let Some(bytes) = self.disk_bytes {
            report.push(&format!("{name}.disk_bytes"), "B", bytes, None);
        }
    }
}

/// Runs `op` untimed for the warm-up, then timed for the duration and at least [`MIN_RUNS`] times, each run a sample
/// of its time over `rows`; the bytes process `pid` wrote meanwhile, per run.
fn timed(
    args: &Args,
    c: &mut Client,
    (rows, pid): (u64, Option<u32>),
    op: &mut dyn FnMut(&mut Client) -> Result<(), String>,
) -> Result<Timed, String> {
    warm_up(args.warmup, || op(&mut *c))?;
    let before = pid.and_then(written_by);
    let mut per_row = Histogram::new();
    let start = Instant::now();
    let mut runs = 0u64;
    while keep_going(runs, MIN_RUNS, start.elapsed() >= args.duration) {
        let t0 = Instant::now();
        op(&mut *c)?;
        let ns = t0.elapsed().as_nanos() / u128::from(rows.max(1));
        per_row.record(u64::try_from(ns).unwrap_or(u64::MAX));
        runs += 1;
    }
    let after = pid.and_then(written_by);
    let disk_bytes =
        before.zip(after).map(|(b, a)| a.saturating_sub(b) as f64 / runs.max(1) as f64);
    Ok(Timed { per_row, disk_bytes })
}

/// The MQL figures.
fn mql(
    args: &Args,
    report: &mut Report,
    label: &str,
    (c, pid): (&mut Client, Option<u32>),
    rows: u64,
) -> Result<(), String> {
    let reply = c.command(DB, aggregate())?;
    check(&reply)?;
    expect_last(&reply, "_id", rows)?;
    let mut op = |c: &mut Client| check(&c.command(DB, aggregate())?);
    let timed = timed(args, c, (rows, pid), &mut op)?;
    let explain = doc(vec![
        ("explain", Value::Document(aggregate())),
        ("verbosity", Value::String("executionStats".into())),
    ]);
    let reply = c.command(DB, explain)?;
    check(&reply)?;
    let explained = RawDoc::from_bytes(&reply).map(Document::from).map_err(crate::client::debug)?;
    let (runs, bytes) = spilled(&explained).ok_or("the explain has no stage with its spills")?;
    if runs == 0 {
        return Err(format!(
            "the $group of {rows} documents did not spill on {label}: give the node {} MiB or less",
            NODE_MEMORY >> 20
        ));
    }
    let name = format!("spill.{label}.mql");
    timed.push(report, &name);
    report.push(&format!("{name}.runs"), "runs", runs as f64, None);
    report.push(&format!("{name}.spilled_bytes"), "B", bytes as f64, None);
    Ok(())
}

/// The SQL figures; none, with a note, on a node without the `sql` command.
fn sql(
    args: &Args,
    report: &mut Report,
    (label, addr): (&str, SocketAddr),
    (c, pid): (&mut Client, Option<u32>),
    rows: u64,
) -> Result<(), String> {
    let reply = c.command(DB, sql_command())?;
    if number_at(&reply, "code") == Some(NO_SUCH_COMMAND) {
        report.notes.push(format!("{label}: the node has no sql command, so no SQL figures"));
        return Ok(());
    }
    check(&reply)?;
    expect_last(&reply, "g", rows)?;
    let mut op = |c: &mut Client| check(&c.command(DB, sql_command())?);
    let timed = timed(args, c, (rows, pid), &mut op)?;
    let (bytes, files) = sql_probe(c, addr)?;
    if bytes == 0 {
        report.notes.push(format!("{label}: WARNING the SQL statement did not spill"));
    }
    let name = format!("spill.{label}.sql");
    timed.push(report, &name);
    report.push(&format!("{name}.spilled_bytes"), "B", bytes as f64, None);
    report.push(&format!("{name}.files_peak"), "files", files as f64, None);
    Ok(())
}

/// One untimed run of the SQL statement: the bytes its operators spilled and the most files it held at once.
fn sql_probe(c: &mut Client, addr: SocketAddr) -> Result<(u64, u64), String> {
    let before = sql_spilled(c)?;
    let stop = Arc::new(AtomicBool::new(false));
    let poller = peak_files(addr, Arc::clone(&stop));
    let ran = c.command(DB, sql_command()).and_then(|reply| check(&reply));
    stop.store(true, Ordering::Relaxed);
    let peak = poller.join().map_err(panicked("the reader of the spill files"))?;
    ran?;
    let after = sql_spilled(c)?;
    Ok((after.saturating_sub(before), peak?))
}

/// `serverStatus.sql.spillBytes`: what the SQL's operators spilled since the node started.
fn sql_spilled(c: &mut Client) -> Result<u64, String> {
    let status = c.command("admin", doc(vec![("serverStatus", Value::Int32(1))]))?;
    Ok(number_at(&status, "sql.spillBytes").map_or(0, |n| n as u64))
}

/// A thread that reads `serverStatus.sql.spillFiles` every [`POLL`] until `stop`, on a connection of its own: the
/// most it read.
fn peak_files(
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<Result<u64, String>> {
    std::thread::spawn(move || {
        let mut c = Client::connect(addr)?;
        let mut peak = 0u64;
        while !stop.load(Ordering::Relaxed) {
            let status = c.command("admin", doc(vec![("serverStatus", Value::Int32(1))]))?;
            peak = peak.max(number_at(&status, "sql.spillFiles").map_or(0, |n| n as u64));
            std::thread::sleep(POLL);
        }
        Ok(peak)
    })
}

/// A whole non-negative number of a document.
fn whole(v: Option<&Value>) -> Option<u64> {
    match v {
        Some(Value::Int32(n)) => u64::try_from(*n).ok(),
        Some(Value::Int64(n)) => u64::try_from(*n).ok(),
        Some(Value::Double(n)) if *n >= 0.0 => Some(*n as u64),
        _ => None,
    }
}

/// `field` of the first document of a reply's first batch.
fn last_key(reply: &[u8], field: &str) -> Option<u64> {
    let d = Document::from(RawDoc::from_bytes(reply).ok()?);
    let Some(Value::Document(cursor)) = d.get("cursor") else { return None };
    let Some(Value::Array(batch)) = cursor.get("firstBatch") else { return None };
    let Some(Value::Document(first)) = batch.first() else { return None };
    whole(first.get(field))
}

/// The statement gave the last group, that of `rows - 1`: it read every document.
fn expect_last(reply: &[u8], field: &str, rows: u64) -> Result<(), String> {
    let (got, want) = (last_key(reply, field), rows.checked_sub(1));
    if got == want {
        return Ok(());
    }
    Err(format!("the last group's {field} is {got:?}, not {want:?}"))
}

/// `spills` and `spilledBytes` of the first document of `d`, at any depth, that has both.
pub(crate) fn spilled(d: &Document) -> Option<(u64, u64)> {
    if let (Some(runs), Some(bytes)) = (whole(d.get("spills")), whole(d.get("spilledBytes"))) {
        return Some((runs, bytes));
    }
    d.iter().find_map(|(_, v)| spilled_in(v))
}

fn spilled_in(v: &Value) -> Option<(u64, u64)> {
    match v {
        Value::Document(d) => spilled(d),
        Value::Array(list) => list.iter().find_map(spilled_in),
        _ => None,
    }
}

/// `write_bytes` of `/proc/<pid>/io`: what process `pid` sent to the storage layer (Linux; `None` elsewhere).
fn written_by(pid: u32) -> Option<u64> {
    write_bytes_of(&std::fs::read_to_string(format!("/proc/{pid}/io")).ok()?)
}

/// `write_bytes` of the text of a `/proc/<pid>/io`.
pub(crate) fn write_bytes_of(text: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix("write_bytes:")).and_then(|v| v.trim().parse().ok())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn bytes(d: Document) -> Vec<u8> {
        d.to_bytes().expect("bson")
    }

    #[test]
    fn the_bytes_a_process_wrote_are_read_from_its_io_counters() {
        let io = "rchar: 10\nwchar: 20\nsyscr: 1\nsyscw: 2\nread_bytes: 4096\nwrite_bytes: 81920\n\
                  cancelled_write_bytes: 0\n";
        assert_eq!(write_bytes_of(io), Some(81_920));
        assert_eq!(write_bytes_of("rchar: 1\n"), None);
        assert_eq!(write_bytes_of("write_bytes: x\n"), None);
    }

    #[test]
    fn the_spills_of_a_stage_are_found_at_any_depth_of_an_explain() {
        let group = doc(vec![
            ("$group", Value::Document(Document::new())),
            ("spills", Value::Int64(4)),
            ("spilledBytes", Value::Int64(1_000)),
        ]);
        let explain = doc(vec![(
            "shards",
            Value::Document(doc(vec![(
                "node1",
                Value::Document(doc(vec![(
                    "stages",
                    Value::Array(vec![Value::Int32(1), Value::Document(group)]),
                )])),
            )])),
        )]);
        assert_eq!(spilled(&explain), Some((4, 1_000)));
        let half = doc(vec![("spills", Value::Int64(4))]);
        assert_eq!(spilled(&half), None, "both figures or none");
    }

    #[test]
    fn the_last_group_is_the_first_of_the_first_batch() {
        let reply = |first: Value| {
            let cursor = doc(vec![("firstBatch", Value::Array(vec![first]))]);
            bytes(doc(vec![("cursor", Value::Document(cursor))]))
        };
        let last = reply(Value::Document(doc(vec![("_id", Value::Int64(9))])));
        assert!(expect_last(&last, "_id", 10).is_ok());
        assert!(expect_last(&last, "_id", 11).is_err(), "a document was not read");
        assert!(expect_last(&last, "g", 10).is_err(), "another field");
        assert_eq!(last_key(&reply(Value::Int32(3)), "_id"), None);
        assert_eq!(last_key(&[1, 2], "_id"), None);
    }

    fn recipe(params: &[&str]) -> Result<NodeConfig, String> {
        node_config(&NodeArgs {
            recipe: RECIPE.to_owned(),
            dir: Some(std::path::PathBuf::from("/data")),
            params: params.iter().map(|p| (*p).to_owned()).collect(),
            ..NodeArgs::default()
        })
    }

    #[test]
    fn the_recipe_seals_the_node_only_when_asked_and_takes_its_memory_and_directory() {
        let clear = recipe(&["memory=1024", "encrypt=off"]).unwrap();
        assert_eq!(clear.memory_limit, Some(1024));
        assert_eq!(clear.data_dir, Some(std::path::PathBuf::from("/data")), "the temporary store");
        assert!(clear.storage.encryption.is_none() && clear.lsm.encryption.is_none());
        for mode in ["encrypt=cbc", "encrypt=gcm"] {
            let sealed = recipe(&["memory=1024", mode]).unwrap();
            assert!(
                sealed.storage.encryption.is_some() && sealed.lsm.encryption.is_some(),
                "{mode}"
            );
        }
        assert!(recipe(&["memory=1024", "encrypt=xts"]).unwrap_err().contains("not xts"));
        assert!(recipe(&["memory=lots", "encrypt=off"]).unwrap_err().contains("number of bytes"));
        assert!(recipe(&["encrypt=off"]).unwrap_err().contains("--param memory="));
    }

    /// A small dataset on nodes of 64 MiB: a stage holds 6.4 MiB, under the 10 MB of the groups.
    #[test]
    fn a_small_spill_reports_the_mql_figures_of_every_node() {
        let args = Args {
            scenario: "spill".into(),
            duration: Duration::ZERO,
            warmup: Duration::ZERO,
            ..Args::default()
        };
        let mut report = Report::new("spill");
        local(&args, &mut report, 20_000, 64 << 20).unwrap();
        for (label, _) in VARIANTS {
            for figure in ["ns_per_row.p50", "runs", "spilled_bytes"] {
                let name = format!("spill.{label}.mql.{figure}");
                let metric = report.metrics.iter().find(|m| m.name == name);
                assert!(metric.is_some_and(|m| m.value > 0.0), "{name}: {report:?}");
            }
        }
    }
}
