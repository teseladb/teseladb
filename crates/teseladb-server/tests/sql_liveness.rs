//! The nodes of a statement as the native SQL sees them (025 FR-025, FR-055): a statement spread over a three-node
//! cluster whose coordinator is killed leaves no fragment running on the other nodes, and one whose fragment's node is
//! killed ends within its time, its rows whole (run again on another replica) or with an error, and lets go of its
//! cursor and its place. Each node runs in a process of its own (D4); a node's counters are read through
//! `serverStatus.sql` (`cursors`, `fragments`, `statements.running`).

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::collections::BTreeSet;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, ok, until, wait_sql_ready_all};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeProc, start_self};

#[cfg(target_os = "linux")]
const DB: &str = "alive";
#[cfg(target_os = "linux")]
const ROWS: i32 = 6000;
/// The credit of each sender of the coordinator's exchanges: the least a node takes, one frame of the exchange. The
/// coordinator takes frames, and gives their credit back, only while its statement runs a step, so a fragment whose
/// rows pass it waits while the cursor is not read.
#[cfg(target_os = "linux")]
const CREDIT: i64 = teseladb_wire::commands::server_params::SQL_EXCHANGE_CREDIT_LEAST;
/// The bytes of the `pad` field of each document: `ROWS` rows of it are 24 MiB, many times the credit of each
/// fragment however the ranges split them.
#[cfg(target_os = "linux")]
const PAD: usize = 4 << 10;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "the_fragments_of_a_coordinator_that_was_killed_end_on_every_other_node",
                the_fragments_of_a_coordinator_that_was_killed_end_on_every_other_node,
            ),
            (
                "a_statement_whose_fragments_node_was_killed_ends_and_lets_go_of_its_cursor_and_place",
                a_statement_whose_fragments_node_was_killed_ends_and_lets_go_of_its_cursor_and_place,
            ),
            (
                "the_fragments_of_a_coordinator_that_hangs_with_its_connections_open_end",
                the_fragments_of_a_coordinator_that_hangs_with_its_connections_open_end,
            ),
            (
                "a_secondary_statement_whose_replica_was_killed_reads_another_replica_at_its_mark",
                a_secondary_statement_whose_replica_was_killed_reads_another_replica_at_its_mark,
            ),
        ],
        &[
            ("node", |a| config(a.join.clone())),
            // A node whose leaves on its replica for another node's coordinator wait `holdReplicaMs` before they end
            // (test seam): a kill of the node lands in the middle of the leaf, however short its read.
            ("held", |a| {
                let hold = a.param("holdReplicaMs").and_then(|ms| ms.parse().ok()).unwrap_or(0);
                teseladb_server::sql_host::hold_replica_leaves(Duration::from_millis(hold));
                config(a.join.clone())
            }),
        ],
    );
}

/// How long a held node's replica leaves wait before they end: long enough for the test to see one and kill its node,
/// short enough that the leaf run again on a held replica delays the statement only by it.
#[cfg(target_os = "linux")]
const HOLD_REPLICA: &str = "holdReplicaMs=5000";

/// Three nodes, `ROWS` documents in a collection over their ranges.
#[cfg(target_os = "linux")]
fn cluster() -> Vec<NodeProc> {
    cluster_of("node", &[])
}

/// [`cluster`] of nodes of `recipe` with `params`.
#[cfg(target_os = "linux")]
fn cluster_of(recipe: &str, params: &[&str]) -> Vec<NodeProc> {
    let first = start_self(recipe, &[], None, params);
    assert!(first.wait_ready(READY), "the first node did not start");
    let seed = vec![first.peer_addr().to_string()];
    let mut nodes = vec![first];
    for _ in 0..2 {
        let p = start_self(recipe, &seed, None, params);
        assert!(p.wait_ready(READY), "a node did not join");
        nodes.push(p);
    }
    // Every node recorded its versions: the SQL gates of the cluster are open on each.
    wait_sql_ready_all(&nodes);
    let mut c = Client::new(&nodes[0]);
    assert!(ok(&c.run(DB, Document::new().with("create", "events"))));
    for from in (0..ROWS).step_by(500) {
        let insert =
            Document::new().with("insert", "events").with("documents", padded(from..from + 500));
        let r = c.run(DB, insert);
        assert!(ok(&r), "{r:?}");
    }
    nodes
}

/// The documents `range`, each with `_id` and a `pad` of [`PAD`] bytes.
#[cfg(target_os = "linux")]
fn padded(range: std::ops::Range<i32>) -> Value {
    let pad = "p".repeat(PAD);
    Value::Array(
        range
            .map(|i| Value::Document(Document::new().with("_id", i).with("pad", pad.as_str())))
            .collect(),
    )
}

/// `serverStatus.sql.<field>` of the node `c` talks to.
#[cfg(target_os = "linux")]
fn sql_status(c: &mut Client, field: &str) -> i64 {
    let r = c.run("admin", Document::new().with("serverStatus", 1));
    let Some(Value::Document(sql)) = r.get("sql") else { panic!("no sql in {r:?}") };
    match sql.get(field) {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("sql.{field} is {other:?}"),
    }
}

/// The statements running as coordinator on the node `c` talks to.
#[cfg(target_os = "linux")]
fn running(c: &mut Client) -> i64 {
    let r = c.run("admin", Document::new().with("serverStatus", 1));
    let Some(Value::Document(sql)) = r.get("sql") else { panic!("no sql in {r:?}") };
    let Some(Value::Document(statements)) = sql.get("statements") else { panic!("{sql:?}") };
    match statements.get("running") {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("statements.running is {other:?}"),
    }
}

/// The cursor's id of reply `r`.
#[cfg(target_os = "linux")]
fn cursor_id(r: &Document) -> i64 {
    let Some(Value::Document(c)) = r.get("cursor") else { panic!("no cursor in {r:?}") };
    let Some(Value::Int64(id)) = c.get("id") else { panic!("no cursor id in {r:?}") };
    *id
}

/// A statement whose fragments run on another node and wait there for credit: the coordinator's index, the index of a
/// node that runs some of them, the coordinator's client and its cursor. Each node is tried as coordinator until one
/// sends fragments elsewhere.
#[cfg(target_os = "linux")]
fn spread_cursor(nodes: &[NodeProc]) -> (usize, usize, Client, i64) {
    spread_cursor_with(nodes, None)
}

/// [`spread_cursor`] with the read preference `pref`, when given.
#[cfg(target_os = "linux")]
fn spread_cursor_with(nodes: &[NodeProc], pref: Option<&Document>) -> (usize, usize, Client, i64) {
    // The ranges get their followers a while after the cluster forms (their snapshots carry the load): until a
    // range's new replicas settle, its descriptor names them learners, a replica preference finds no follower and
    // the fragment stays on the leader. Every node is tried again, round after round, until one sends fragments
    // elsewhere.
    let end = Instant::now() + READY * 2;
    loop {
        if let Some(found) = spread_round(nodes, pref) {
            return found;
        }
        assert!(
            Instant::now() < end,
            "no node sent fragments to another node; where each node placed its leaves: {}",
            placements(nodes)
        );
    }
}

/// `serverStatus.sql.replicaPlacement` and `routes` of every node, to say why no leaf went to another node.
#[cfg(target_os = "linux")]
fn placements(nodes: &[NodeProc]) -> String {
    let mut out = String::new();
    for (i, node) in nodes.iter().enumerate() {
        let r = Client::new(node).run("admin", Document::new().with("serverStatus", 1));
        let placed = match r.get("sql") {
            // Where its statements placed their leaves, the leaves it ran for any coordinator and how many of them
            // ended with an error (a leaf placed here that ended at once never shows in `fragments`).
            Some(Value::Document(sql)) => format!(
                "placed {:?}, ran {:?} ({:?} for other nodes), errors {:?}",
                sql.get("replicaPlacement"),
                sql.get("fragmentsRun"),
                sql.get("fragmentsFromOtherNodes"),
                sql.get("fragmentErrors")
            ),
            other => format!("no sql: {other:?}"),
        };
        let routes: Vec<String> = node
            .ranges()
            .iter()
            .map(|e| {
                format!("range {} voters {:?} leader {:?}", e.group.0, e.voters, e.leader_hint)
            })
            .collect();
        out.push_str(&format!("\nnode {i} ({:?}): {placed}; {routes:?}", node.node_id()));
    }
    out
}

/// One round of [`spread_cursor_with`]: each node as coordinator, for a few seconds each.
#[cfg(target_os = "linux")]
fn spread_round(
    nodes: &[NodeProc],
    pref: Option<&Document>,
) -> Option<(usize, usize, Client, i64)> {
    for coordinator in 0..nodes.len() {
        let mut c = Client::new(&nodes[coordinator]);
        for (name, value) in [("sqlExchangeCreditBytes", CREDIT), ("sqlBatchRows", 16)] {
            let r = c.run("admin", Document::new().with("setParameter", 1).with(name, value));
            assert!(ok(&r), "{name}: {r:?}");
        }
        let mut command =
            Document::new().with("sql", "SELECT _id, pad FROM events").with("batchSize", 1);
        if let Some(pref) = pref {
            command.push("$readPreference", Value::Document(pref.clone()));
        }
        let from_others = |i: usize| {
            sql_status(&mut Client::new(&nodes[i]), "fragmentsFromOtherNodes")
        };
        let before: Vec<i64> = (0..nodes.len()).map(from_others).collect();
        let r = c.run(DB, command);
        assert!(ok(&r), "{r:?}");
        let id = cursor_id(&r);
        assert_ne!(id, 0, "the result is larger than its first batch");
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            // A leaf on a replica may read its part and end between two looks: under a replica preference, a node
            // that ran a leaf for this coordinator since the statement began counts too (no other statement runs).
            let ran_one = |i: usize| pref.is_some() && from_others(i) > before[i];
            let remote = (0..nodes.len()).filter(|&i| i != coordinator).find(|&i| {
                sql_status(&mut Client::new(&nodes[i]), "fragments") > 0 || ran_one(i)
            });
            if let Some(remote) = remote {
                return Some((coordinator, remote, c, id));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let kill = Document::new()
            .with("killCursors", "$cmd.sql")
            .with("cursors", Value::Array(vec![Value::Int64(id)]));
        let _ = c.run(DB, kill);
    }
    None
}

/// The rest of cursor `id`, read with `c`: the `_id`s of its rows and how many came, or the error that ended it.
#[cfg(target_os = "linux")]
fn read_rest(c: &mut Client, mut id: i64) -> Result<(usize, BTreeSet<String>), Document> {
    let started = Instant::now();
    let (mut read, mut ids) = (0_usize, BTreeSet::new());
    while id != 0 {
        assert!(started.elapsed() < READY * 2, "the statement still runs after its node died");
        let more = Document::new()
            .with("getMore", id)
            .with("collection", "$cmd.sql")
            .with("batchSize", 1000);
        let r = c.run(DB, more);
        if !ok(&r) {
            return Err(r);
        }
        for row in batch(&r, "nextBatch") {
            if let Value::Document(row) = row {
                ids.insert(format!("{:?}", row.get("_id")));
            }
            read += 1;
        }
        id = match r.get("cursor") {
            Some(Value::Document(cursor)) => match cursor.get("id") {
                Some(Value::Int64(next)) => *next,
                _ => 0,
            },
            _ => 0,
        };
    }
    Ok((read, ids))
}

/// T074b, FR-055: a `secondary` statement whose fragment's replica is killed runs that fragment again on the other
/// follower of its range, at the statement's mark, never on the leader: its rows are every row once.
#[cfg(target_os = "linux")]
fn a_secondary_statement_whose_replica_was_killed_reads_another_replica_at_its_mark() {
    // Every node holds its replica leaves for other nodes' coordinators before they end: the kill below always lands
    // in the middle of the leaf, which its coordinator must run again on another replica.
    let mut nodes = cluster_of("held", &[HOLD_REPLICA]);
    // The statement's mark trails the clock by the leaders' lag: the load is under it after the lag.
    std::thread::sleep(Duration::from_millis(teseladb_server::sql::replica::REPLICA_LAG_MS + 500));
    let secondary = Document::new().with("mode", "secondary");
    let (_coordinator, remote, mut c, id) = spread_cursor_with(&nodes, Some(&secondary));
    let retries = sql_status(&mut c, "fragmentRetries");
    nodes[remote].kill();
    let (read, ids) = read_rest(&mut c, id).expect("the other replica reads the fragment");
    let rows = usize::try_from(ROWS).expect("rows");
    // The first batch's row and the rest, each once.
    assert_eq!((read + 1, ids.len() + 1), (rows, rows));
    // The leaf of the killed replica was run again, on another replica.
    let after = sql_status(&mut c, "fragmentRetries");
    assert!(after > retries, "no leaf was run again: {retries} -> {after}");
    until("the statement to let go of its cursor and its place", || {
        (sql_status(&mut c, "cursors") == 0 && running(&mut c) == 0).then_some(())
    });
    for (i, node) in nodes.into_iter().enumerate() {
        if i != remote {
            assert!(node.stop().success());
        }
    }
}

/// Sends `signal` (`STOP`, `CONT`) to the process of `node`.
#[cfg(target_os = "linux")]
fn signal(node: &NodeProc, signal: &str) {
    let sent = std::process::Command::new("kill")
        .args([format!("-{signal}"), node.pid().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success(), "kill -{signal}");
}

/// A coordinator whose process stops answering with its connections open (paused): no link fails, but the node's
/// pings no longer hear it past the election timeout, and its fragments on the other nodes end.
#[cfg(target_os = "linux")]
fn the_fragments_of_a_coordinator_that_hangs_with_its_connections_open_end() {
    let nodes = cluster();
    let (coordinator, remote, _c, _id) = spread_cursor(&nodes);
    signal(&nodes[coordinator], "STOP");
    let mut r = Client::new(&nodes[remote]);
    until("the fragments of the silent coordinator to end", || {
        (sql_status(&mut r, "fragments") == 0).then_some(())
    });
    assert_eq!(sql_status(&mut r, "spillFiles"), 0);
    signal(&nodes[coordinator], "CONT");
    for node in nodes {
        assert!(node.stop().success());
    }
}

#[cfg(target_os = "linux")]
fn the_fragments_of_a_coordinator_that_was_killed_end_on_every_other_node() {
    let mut nodes = cluster();
    let (coordinator, remote, _c, _id) = spread_cursor(&nodes);
    // The coordinator dies as a crash does: no `SqlEnd` leaves it. Its statement had no `maxTimeMS`, so only the loss
    // of the link to it can end the fragments.
    nodes[coordinator].kill();
    let mut r = Client::new(&nodes[remote]);
    until("the fragments of the killed coordinator to end", || {
        (sql_status(&mut r, "fragments") == 0).then_some(())
    });
    assert_eq!(sql_status(&mut r, "spillFiles"), 0);
    for (i, node) in nodes.into_iter().enumerate() {
        if i != coordinator {
            assert!(node.stop().success());
        }
    }
}

#[cfg(target_os = "linux")]
fn a_statement_whose_fragments_node_was_killed_ends_and_lets_go_of_its_cursor_and_place() {
    let mut nodes = cluster();
    let (_coordinator, remote, mut c, mut id) = spread_cursor(&nodes);
    nodes[remote].kill();
    // Its fragments run again on another replica of their ranges, or the statement fails with an error: within its
    // time either way, never a wait for a node that is gone.
    let started = Instant::now();
    let mut ids = BTreeSet::new();
    let mut read = 1_usize;
    let failed = loop {
        if id == 0 {
            break None;
        }
        assert!(
            started.elapsed() < READY * 2,
            "the statement still runs after its fragments' node died"
        );
        let r = c.run(
            DB,
            Document::new()
                .with("getMore", id)
                .with("collection", "$cmd.sql")
                .with("batchSize", 1000),
        );
        if !ok(&r) {
            break Some(r);
        }
        let Some(Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
        for row in batch(&r, "nextBatch") {
            if let Value::Document(row) = row {
                ids.insert(format!("{:?}", row.get("_id")));
            }
            read += 1;
        }
        id = match cursor.get("id") {
            Some(Value::Int64(next)) => *next,
            _ => 0,
        };
    };
    match failed {
        // Every row once: the first batch's row and the rest.
        None => {
            let rows = usize::try_from(ROWS).expect("rows");
            assert_eq!((read, ids.len() + 1), (rows, rows));
        }
        Some(r) => assert!(r.get("code").is_some(), "an error with its code: {r:?}"),
    }
    until("the statement to let go of its cursor and its place", || {
        (sql_status(&mut c, "cursors") == 0 && running(&mut c) == 0).then_some(())
    });
    for (i, node) in nodes.into_iter().enumerate() {
        if i != remote {
            assert!(node.stop().success());
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
