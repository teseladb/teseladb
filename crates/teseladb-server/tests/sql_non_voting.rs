//! The SQL of a non-voting node among processes (025 T198, FR-081, user story 8): three voters and one node started
//! with `--non-voting`, each a process of its own (D4). A statement that comes to the non-voting node runs its leaf
//! fragments on the learner replicas there, which read at a mark the leaders closed (its cores count follower scans);
//! with `afterClusterTime` it waits until the learners' closed mark covers it and sees the write of that time; a
//! `linearizable` statement reads the leaders; a write that comes to it goes to the leaders.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, docs, ok, until, wait_sql_ready, wait_sql_ready_all};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::admin_http::{Method, request};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeProc, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_non_voting_node_reads_its_learners_waits_for_after_cluster_time_and_sends_linearizable_reads_and_writes_to_the_leaders",
            a_non_voting_node_reads_its_learners_waits_for_after_cluster_time_and_sends_linearizable_reads_and_writes_to_the_leaders,
        )],
        &[
            ("voting", |a| config(a.join.clone())),
            ("non_voting", |a| NodeConfig { non_voting: true, ..config(a.join.clone()) }),
        ],
    );
}

#[cfg(target_os = "linux")]
const DB: &str = "analytics";
#[cfg(target_os = "linux")]
const ROWS: i32 = 2000;
#[cfg(target_os = "linux")]
const ASK: Duration = Duration::from_secs(2);
/// The kind of the cores' reads a replica serves at a mark (`teseladb_core_reads_total`).
#[cfg(target_os = "linux")]
const FOLLOWER_SCANS: &str = "teseladb_core_reads_total{kind=\"follower_scan\"} ";

/// The clients' port on a free port the node announces as its host, and the administration port for `/metrics`.
#[cfg(target_os = "linux")]
fn config(join: Vec<String>) -> NodeConfig {
    use teseladb_server::client_listener::ClientConfig;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    NodeConfig {
        client: Some(ClientConfig { addrs: vec![addr], ..ClientConfig::new(Vec::new()) }),
        native_addr: addr.to_string(),
        admin_listen: Some(std::net::SocketAddr::from(([127, 0, 0, 1], 0))),
        ..common::config(join)
    }
}

/// The follower scans the cores of `node` served since it started.
#[cfg(target_os = "linux")]
fn follower_scans(node: &NodeProc) -> u64 {
    let at = node.admin_addr().expect("the administration port").to_string();
    let (status, body) = request(&at, Method::Get, "/metrics", b"").expect("/metrics");
    assert_eq!(status, 200);
    String::from_utf8_lossy(&body)
        .lines()
        .find_map(|line| line.strip_prefix(FOLLOWER_SCANS))
        .and_then(|n| n.trim().parse::<f64>().ok())
        .map_or(0, |n| n as u64)
}

/// The count of `events` that `node` gives for a statement with the fields `with`, or its error.
#[cfg(target_os = "linux")]
fn count(node: &NodeProc, with: &[(&str, Value)]) -> Result<i64, Document> {
    let mut c = Client::new(node);
    let mut cmd =
        Document::new().with("sql", "SELECT count(*) AS n FROM events").with("batchSize", 100);
    for (k, v) in with {
        cmd.push(*k, v.clone());
    }
    let r = c.run(DB, cmd);
    if !ok(&r) {
        return Err(r);
    }
    match batch(&r, "firstBatch").first() {
        Some(Value::Document(row)) => match row.get("n") {
            Some(Value::Int64(n)) => Ok(*n),
            Some(Value::Int32(n)) => Ok(i64::from(*n)),
            other => panic!("a count that is not a number: {other:?}"),
        },
        other => panic!("no row: {other:?}"),
    }
}

/// An insert of `docs` with a majority through `node`: its answer.
#[cfg(target_os = "linux")]
fn insert(node: &NodeProc, documents: Value) -> Document {
    let mut c = Client::new(node);
    let cmd = Document::new()
        .with("insert", "events")
        .with("documents", documents)
        .with("writeConcern", Document::new().with("w", "majority").with("wtimeout", 10_000));
    let r = c.run(DB, cmd);
    assert!(ok(&r) && r.get("writeConcernError").is_none(), "{r:?}");
    r
}

#[cfg(target_os = "linux")]
fn a_non_voting_node_reads_its_learners_waits_for_after_cluster_time_and_sends_linearizable_reads_and_writes_to_the_leaders()
 {
    use teseladb_raft::Role;
    let founder = start_self("voting", &[], None, &[]);
    assert!(founder.wait_ready(READY));
    let seed = vec![founder.peer_addr().to_string()];
    let mut voters = vec![founder];
    for _ in 0..2 {
        let n = start_self("voting", &seed, None, &[]);
        assert!(n.wait_ready(READY));
        voters.push(n);
    }
    let nv = start_self("non_voting", &seed, None, &[]);
    assert!(nv.wait_ready(READY));
    // Every node recorded its versions: the SQL gates of the cluster are open on each.
    wait_sql_ready_all(&voters);
    wait_sql_ready(&nv);
    let nv_id = nv.node_id();
    for from in (0..ROWS).step_by(500) {
        insert(&voters[0], docs(from..from + 500));
    }
    until("a learner of the data on the non-voting node", || {
        let st = nv.data_status(ASK)?;
        (st.role == Some(Role::Learner) && !st.voters.contains(&nv_id)).then_some(())
    });
    // The statement's mark trails the clock by the leaders' lag: the load is under it after the lag.
    std::thread::sleep(Duration::from_millis(teseladb_server::sql::replica::REPLICA_LAG_MS + 500));

    // A statement at the non-voting node: its fragments read the learners there, at a mark the leaders closed.
    let end = Instant::now() + READY;
    loop {
        let before = follower_scans(&nv);
        let got = count(&nv, &[]);
        if got == Ok(i64::from(ROWS)) && follower_scans(&nv) > before {
            break;
        }
        assert!(Instant::now() < end, "the learners never served the statement: {got:?}");
        std::thread::sleep(Duration::from_millis(200));
    }

    // A write answered by the leaders, then a statement after its time: it waits for the learners' closed mark and
    // sees it, still on the learners.
    let written = insert(&voters[1], docs(ROWS..ROWS + 1));
    let time = written.get("operationTime").cloned().expect("the write's operation time");
    let after =
        Value::Document(Document::new().with("level", "majority").with("afterClusterTime", time));
    let before = follower_scans(&nv);
    assert_eq!(count(&nv, &[("readConcern", after)]), Ok(i64::from(ROWS) + 1));
    assert!(follower_scans(&nv) > before, "the learners served the read after the write's time");

    // A linearizable statement reads the leaders: the learners serve none of it.
    let linearizable = Value::Document(Document::new().with("level", "linearizable"));
    let before = follower_scans(&nv);
    assert_eq!(count(&nv, &[("readConcern", linearizable)]), Ok(i64::from(ROWS) + 1));
    assert_eq!(follower_scans(&nv), before, "a linearizable statement reads the leaders");

    // A write that comes to the non-voting node goes to the leaders: every voter's statement sees it.
    insert(&nv, docs(ROWS + 1..ROWS + 2));
    for voter in &voters {
        let got = until("the write through the non-voting node on every voter", || {
            count(voter, &[]).ok().filter(|n| *n == i64::from(ROWS) + 2)
        });
        assert_eq!(got, i64::from(ROWS) + 2);
    }
    assert!(nv.stop().success());
    voters.into_iter().for_each(|n| assert!(n.stop().success()));
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
