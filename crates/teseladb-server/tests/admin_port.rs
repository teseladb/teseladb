//! The administration port and `teseladb admin` (007 FR-020, contract `admin-cli.md`): `/healthz`,
//! `/metrics` and each subcommand against a running node, with the exit codes of the contract.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/ranges.rs"]
mod ranges;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
use common::{READY, config, local, until};
#[cfg(target_os = "linux")]
use ranges::{admin, whole};
#[cfg(target_os = "linux")]
use rel_client::{Client, state};
#[cfg(target_os = "linux")]
use teseladb_names::rel::PRODUCT_LOWER;
#[cfg(target_os = "linux")]
use teseladb_server::admin_http::{Method, request};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "health_and_metrics_are_served_on_the_administration_port",
                health_and_metrics_are_served_on_the_administration_port,
            ),
            ("every_subcommand_works_against_a_node", every_subcommand_works_against_a_node),
            ("refused_subcommands_say_why", refused_subcommands_say_why),
            ("usage_errors_exit_with_2", usage_errors_exit_with_2),
            (
                "a_drained_node_gives_its_replicas_away_and_ends_its_sessions",
                a_drained_node_gives_its_replicas_away_and_ends_its_sessions,
            ),
            (
                "a_node_that_replaces_the_only_one_answers_alone_once_it_left",
                a_node_that_replaces_the_only_one_answers_alone_once_it_left,
            ),
            (
                "range_leaders_publish_themselves_and_spread_over_the_nodes",
                range_leaders_publish_themselves_and_spread_over_the_nodes,
            ),
            (
                "group_0_keeps_answering_while_nodes_join_and_leave_one_at_a_time",
                group_0_keeps_answering_while_nodes_join_and_leave_one_at_a_time,
            ),
        ],
        &[("admin", |a| with_admin(a.join.clone()))],
    );
}

#[cfg(target_os = "linux")]
fn with_admin(join: Vec<String>) -> NodeConfig {
    NodeConfig { admin_listen: Some(local()), ..config(join) }
}

/// Node `id` as `teseladb admin --format json nodes` lists it once removed, without whitespace: neither voter,
/// learner nor non-voting (025 FR-080), in state `removed`.
#[cfg(target_os = "linux")]
fn removed_entry(id: &str) -> String {
    format!(
        "{{\"_id\":{id},\"voter\":false,\"learner\":false,\
         \"nonVoting\":false,\"state\":\"removed\"}}"
    )
}

/// A table of ten rows, with a session that reads it.
#[cfg(target_os = "linux")]
fn ten_rows(n: &teseladb_server::procs::NodeProc) -> Client {
    let mut c = Client::of(n);
    c.run("create table c (id int primary key, x int)");
    c.run("insert into c select i, i from generate_series(0, 9) i");
    c
}

#[cfg(target_os = "linux")]
fn health_and_metrics_are_served_on_the_administration_port() {
    let n = teseladb_server::procs::start_self("admin", &[], None, &[]);
    assert!(n.wait_ready(READY));
    let at = n.admin_addr().unwrap().to_string();
    assert_eq!(request(&at, Method::Get, "/healthz", b"").unwrap(), (200, Vec::new()));
    let metrics = until("the data range's replica", || {
        let (status, body) = request(&at, Method::Get, "/metrics", b"").unwrap();
        let text = String::from_utf8(body).unwrap();
        (status == 200 && text.contains("teseladb_range_leader{range=\"1\"} 1")).then_some(text)
    });
    assert!(metrics.contains("# TYPE teseladb_up gauge\nteseladb_up 1\n"), "{metrics}");
    assert!(metrics.contains("teseladb_range_applied_index{range=\"1\"} "), "{metrics}");
    assert_eq!(request(&at, Method::Get, "/nothing", b"").unwrap().0, 404);
    n.stop();
    assert!(request(&at, Method::Get, "/healthz", b"").is_err(), "the port closes with the node");
}

#[cfg(target_os = "linux")]
fn every_subcommand_works_against_a_node() {
    let n = teseladb_server::procs::start_self("admin", &[], None, &[]);
    assert!(n.wait_ready(READY));
    let at = n.admin_addr().unwrap().to_string();
    let (code, out, _) = admin(&at, &["nodes"]);
    assert_eq!(code, 0);
    assert!(out.contains(&format!("{}\tvoter\tGroup 0 leader", n.node_id().0)), "{out}");
    let (code, out, _) = admin(&at, &["--format", "json", "nodes"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("{\"nodes\": [") || out.starts_with("{\"nodes\":["), "{out}");
    // A table to split, and its ranges.
    let mut c = ten_rows(&n);
    let table = whole("c");
    let (code, out, _) = admin(&at, &["ranges", "--table", &table]);
    assert_eq!((code, out.lines().count()), (0, 1), "{out}");
    let one = out.split('\t').next().unwrap().to_owned();
    let (code, _, err) = admin(&at, &["ranges", "--table", &whole("none")]);
    assert_eq!(code, 1);
    assert!(err.contains("none") && err.contains("does not exist"), "{err}");
    let before = ranges::all(&at).unwrap().len();
    let (code, out, err) = admin(&at, &["range", "split", "--table", &table, "--at", "(5)"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("range ") && out.ends_with(" splits at (5)\n"), "{out}");
    let two = until("the split", || {
        let (_, out, _) = admin(&at, &["ranges", "--table", &table]);
        (out.lines().count() == 2).then_some(out)
    });
    assert_eq!(ranges::all(&at).unwrap().len(), before + 1);
    let ids: Vec<&str> = two.lines().map(|l| l.split('\t').next().unwrap()).collect();
    assert_eq!(ids[0], one);
    // The rows on both sides of the cut still read.
    let found = until("both sides of the cut", || c.attempt("select id from c order by id").ok());
    assert_eq!(found.len(), 10);
    let (code, out, err) = admin(&at, &["range", "merge", &one]);
    assert_eq!(code, 0, "{err}");
    let right = ids[1];
    assert!(
        out.contains(&format!("\"right\": {right}")) || out.contains(&format!("\"right\":{right}")),
        "{out}"
    );
    let (code, _, err) = admin(&at, &["range", "merge", right]);
    assert_eq!(code, 1, "{err}");
    let (code, _, err) = admin(&at, &["range", "split", "77777"]);
    assert_eq!((code, err.as_str()), (1, "teseladb admin: no range 77777\n"));
    // Without `--at`, by the middle of the range's data, which the node measures on request: a range without any is
    // refused. The merge answers before the range has settled, and one in the middle of a change says so.
    for key in ["(1000)", "(2000)"] {
        until("a cut where there are no rows", || {
            let (code, _, err) = admin(&at, &["range", "split", "--table", &table, "--at", key]);
            assert!(code == 0 || err.contains("RangeBusy"), "{err}");
            (code == 0).then_some(())
        });
    }
    let three = until("the empty range", || {
        let (_, out, _) = admin(&at, &["ranges", "--table", &table]);
        (out.lines().count() == 3).then_some(out)
    });
    let empty = three.lines().nth(1).and_then(|l| l.split('\t').next()).unwrap();
    let err = until("the empty range settled", || {
        let (code, _, err) = admin(&at, &["range", "split", empty]);
        assert_eq!(code, 1, "{err}");
        (!err.contains("RangeBusy")).then_some(err)
    });
    assert!(err.contains("no data of the range to cut it by size"), "{err}");
    // Cluster parameters.
    let (code, _, err) =
        admin(&at, &["config", "set", "teselaLoadSplitOpsPerSecond", r#"{"opsPerSecond": 250}"#]);
    assert_eq!(code, 0, "{err}");
    let (code, out, _) = admin(&at, &["config", "get", "teselaLoadSplitOpsPerSecond"]);
    assert_eq!(code, 0);
    assert!(out.contains("250"), "{out}");
    let (code, _, err) = admin(&at, &["config", "get", "noSuchParameter"]);
    assert_eq!(code, 1);
    assert!(err.starts_with("teseladb admin: "), "{err}");
    // A node started without a PKI issues no enrollment tokens.
    let (code, _, err) = admin(&at, &["token", "create", "--ttl", "30m"]);
    assert_eq!((code, err.as_str()), (1, "teseladb admin: this node has no PKI (--insecure)\n"));
    let (code, _, err) = admin(&at, &["cert", "rotate"]);
    assert_eq!((code, err.as_str()), (1, "teseladb admin: this node has no PKI (--insecure)\n"));
    n.stop();
    let (code, _, err) = admin(&at, &["nodes"]);
    assert_eq!(code, 1);
    assert!(err.starts_with(&format!("teseladb admin: cannot reach {at}: ")), "{err}");
}

/// What the port refuses, with the reason: a name that is not a table's, a split key that is not one of the table or that
/// its type does not take, a cut where a range begins already, and a merge of a range that does not exist.
#[cfg(target_os = "linux")]
fn refused_subcommands_say_why() {
    let n = teseladb_server::procs::start_self("admin", &[], None, &[]);
    assert!(n.wait_ready(READY));
    let at = n.admin_addr().unwrap().to_string();
    let _c = ten_rows(&n);
    let table = whole("c");
    let refused = |args: &[&str]| {
        let (code, _, err) = admin(&at, args);
        assert_eq!(code, 1, "{args:?}: {err}");
        assert!(err.starts_with("teseladb admin: ") && err.len() > 20, "{err}");
        err
    };
    refused(&["ranges", "--table", "nodot"]);
    assert!(refused(&["ranges", "--table", &whole("\"c d\"")]).contains("does not exist"));
    let split = |at: &str| refused(&["range", "split", "--table", &table, "--at", at]);
    assert!(split("(1, 2)").contains("key"));
    assert!(split("('five')").contains("invalid input syntax for type integer"));
    let (code, _, err) = admin(&at, &["range", "split", "--table", &table, "--at", "(5)"]);
    assert_eq!(code, 0, "{err}");
    until("the split", || (ranges::of_table(&at, "c").ok()?.len() == 2).then_some(()));
    split("(5)");
    assert_eq!(ranges::of_table(&at, "c").unwrap().len(), 2);
    assert_eq!(refused(&["range", "merge", "77777"]), "teseladb admin: no range 77777\n");
    n.stop();
}

#[cfg(target_os = "linux")]
fn usage_errors_exit_with_2() {
    for args in [
        &[][..],
        &["nodes", "--at", "x"],
        &["--format", "xml", "nodes"],
        &["token", "create", "--ttl", "5y"],
        &["token", "create", "--ttl", "h"],
        &["range", "split", "x"],
        &["range", "merge", "x"],
        &["config", "get"],
        &["nodes", "--node"],
        &["nodes", "--weird", "1"],
        &["range", "split", "--table", "a.b.c"],
    ] {
        let (code, _, err) = admin("127.0.0.1:1", args);
        assert_eq!(code, 2, "{args:?}: {err}");
    }
}

/// `node drain` and `node remove` (007 T021, FR-015): a node is removed only once it holds
/// nothing; a drained one gives its replicas to the others and
/// closes the port of its clients.
#[cfg(target_os = "linux")]
fn a_drained_node_gives_its_replicas_away_and_ends_its_sessions() {
    let n1 = teseladb_server::procs::start_self("admin", &[], None, &[]);
    assert!(n1.wait_ready(READY));
    let seed = vec![n1.peer_addr().to_string()];
    let n2 = teseladb_server::procs::start_self("admin", &seed, None, &[]);
    let n3 = teseladb_server::procs::start_self("admin", &seed, None, &[]);
    assert!(n2.wait_ready(READY) && n3.wait_ready(READY));
    let three = [n1.node_id(), n2.node_id(), n3.node_id()];
    until("three replicas", || {
        let d = n1.view(READY)?.data_range?;
        (d.nodes() == three && !d.settling).then_some(())
    });
    let at = n1.admin_addr().unwrap().to_string();
    let id = n3.node_id().0.to_string();
    let (code, _, err) = admin(&at, &["node", "remove", &id]);
    assert_eq!(code, 1);
    assert!(err.contains("drain it first"), "{err}");
    let (code, _, err) = admin(&at, &["node", "drain", "77"]);
    assert_eq!(code, 1);
    assert!(err.contains("not in the cluster"), "{err}");
    let port = n3.rel_addrs()[0];
    let mut open = Client::new(port);
    let (code, out, _) = admin(&at, &["node", "drain", &id]);
    assert_eq!((code, out), (0, format!("node {id} draining\n")));
    until("the range leaves node 3", || {
        let d = n1.view(READY)?.data_range?;
        (!d.nodes().contains(&n3.node_id()) && !d.settling).then_some(())
    });
    // Whoever asks for a session goes to another node, and so does whoever had one.
    until("node 3 takes no session", || {
        let (_, answer) = Client::enter(port, PRODUCT_LOWER);
        (state(&answer).as_deref() == Some("57P03")).then_some(())
    });
    assert_eq!(open.last_words().as_deref(), Some("57P01"));
    until("node 3 leaves Group 0's voters", || {
        let v = n1.view(READY)?;
        (!v.voters.contains(&n3.node_id()) && v.voters.len() == 2).then_some(())
    });
    // The list of nodes says each one's state: whoever drained node 3 sees it removed (021 FR-040).
    until("the list says node 3 is removed", || {
        let (code, out, _) = admin(&at, &["--format", "json", "nodes"]);
        let text: String = out.chars().filter(|c| !c.is_whitespace()).collect();
        let removed = removed_entry(&id);
        (code == 0 && text.contains(&removed) && text.contains("\"state\":\"active\""))
            .then_some(())
    });
    for n in [n3, n2, n1] {
        n.stop();
    }
}

/// A cluster of one node that changes it for another, as a dedicated cluster changes version or
/// size (021 FR-040, FR-041): node 2 joins, node 1 drains until it is `removed` and stops, and node
/// 2 alone answers for every row of node 1.
#[cfg(target_os = "linux")]
fn a_node_that_replaces_the_only_one_answers_alone_once_it_left() {
    let n1 = teseladb_server::procs::start_self("admin", &[], None, &[]);
    assert!(n1.wait_ready(READY));
    let mut c1 = Client::of(&n1);
    c1.run("create table c (id int primary key)");
    c1.run("insert into c select generate_series(0, 49)");
    drop(c1);
    let n2 = teseladb_server::procs::start_self("admin", &[n1.peer_addr().to_string()], None, &[]);
    assert!(n2.wait_ready(READY));
    let at = n2.admin_addr().unwrap().to_string();
    let one = n1.node_id().0.to_string();
    let (code, _, err) = admin(&at, &["node", "drain", &one]);
    assert_eq!(code, 0, "{err}");
    until("node 1 is removed", || {
        let (code, out, _) = admin(&at, &["--format", "json", "nodes"]);
        let text: String = out.chars().filter(|c| !c.is_whitespace()).collect();
        let removed = removed_entry(&one);
        (code == 0 && text.contains(&removed)).then_some(())
    });
    n1.stop();
    let mut c2 = Client::of(&n2);
    let started = std::time::Instant::now();
    let found = until("node 2 answers alone", || c2.attempt("select id from c").ok());
    assert_eq!(found.len(), 50);
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
    n2.stop();
}

/// The leaders of each range, from `teseladb admin --format json ranges`: the node each range's
/// descriptor names (`leaderHint`).
#[cfg(target_os = "linux")]
fn leader_hints(at: &str) -> Vec<Option<i64>> {
    let (_, out, _) = admin(at, &["--format", "json", "ranges"]);
    let Ok(d) =
        teseladb_rest::media::decode(out.trim().as_bytes(), teseladb_rest::media::Format::Relaxed)
    else {
        return Vec::new();
    };
    let Some(teseladb_bson::Value::Array(ranges)) = d.get("ranges") else { return Vec::new() };
    ranges
        .iter()
        .map(|r| match r {
            teseladb_bson::Value::Document(r) => match r.get("leaderHint") {
                // Relaxed Extended JSON gives a small number back as an `int`.
                Some(teseladb_bson::Value::Int64(n)) => Some(*n),
                Some(teseladb_bson::Value::Int32(n)) => Some(i64::from(*n)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// How many ranges a node may lead over another: a tenth of them, rounded up.
#[cfg(target_os = "linux")]
fn hints_apart(ranges: usize) -> usize {
    ranges.div_ceil(10)
}

/// The leaders of the ranges publish themselves in Group 0, and the balancer's moves spread them
/// over the nodes until no node leads more than ⌈ranges / 10⌉ over another (007 T019, FR-010).
#[cfg(target_os = "linux")]
fn range_leaders_publish_themselves_and_spread_over_the_nodes() {
    let n1 = teseladb_server::procs::start_self("admin", &[], None, &[]);
    assert!(n1.wait_ready(READY));
    let seed = vec![n1.peer_addr().to_string()];
    let n2 = teseladb_server::procs::start_self("admin", &seed, None, &[]);
    let n3 = teseladb_server::procs::start_self("admin", &seed, None, &[]);
    assert!(n2.wait_ready(READY) && n3.wait_ready(READY));
    let at = n1.admin_addr().unwrap().to_string();
    let mut c = Client::of(&n1);
    c.run("create table c (id int primary key)");
    c.run("insert into c select generate_series(0, 59)");
    let three = [n1.node_id(), n2.node_id(), n3.node_id()];
    until("three replicas", || {
        let d = n1.view(READY)?.data_range?;
        (d.nodes() == three && !d.settling).then_some(())
    });
    ranges::cut(&at, "c", &["(10)", "(20)", "(30)", "(40)", "(50)"]);
    let count = ranges::all(&at).unwrap().len();
    assert!(count >= 6, "{count}");
    let spread = until("leaders on every node", || {
        let hints = leader_hints(&at);
        if hints.len() < count || hints.iter().any(Option::is_none) {
            return None;
        }
        let mut by_node = std::collections::BTreeMap::<i64, usize>::new();
        for h in hints.into_iter().flatten() {
            *by_node.entry(h).or_default() += 1;
        }
        let (most, fewest) = (by_node.values().max()?, by_node.values().min()?);
        (by_node.len() == 3 && most - fewest <= hints_apart(by_node.values().sum()))
            .then_some(by_node)
    });
    assert!(spread.values().sum::<usize>() >= count, "{spread:?}");
    for n in [n3, n2, n1] {
        n.stop();
    }
}

/// A cluster that changes its nodes one at a time, as a change of size does (021 FR-040): a fourth node joins three,
/// the first is drained until removed, and a fifth joins. Group 0 answers the administration port within moments of
/// each change, through the node that stays.
#[cfg(target_os = "linux")]
fn group_0_keeps_answering_while_nodes_join_and_leave_one_at_a_time() {
    const ANSWER: std::time::Duration = std::time::Duration::from_secs(15);
    let n1 = teseladb_server::procs::start_self("admin", &[], None, &[]);
    assert!(n1.wait_ready(READY));
    let seed = vec![n1.peer_addr().to_string()];
    let n2 = teseladb_server::procs::start_self("admin", &seed, None, &[]);
    let n3 = teseladb_server::procs::start_self("admin", &seed, None, &[]);
    assert!(n2.wait_ready(READY) && n3.wait_ready(READY));
    let at2 = n2.admin_addr().unwrap().to_string();
    let answers = |at: &str, what: &str| {
        let started = std::time::Instant::now();
        loop {
            let (code, _, _) = admin(at, &["nodes"]);
            if code == 0 {
                return;
            }
            assert!(started.elapsed() < ANSWER, "Group 0 did not answer {what} in {ANSWER:?}");
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    };
    answers(&at2, "with three nodes");
    let n4 = teseladb_server::procs::start_self("admin", &seed, None, &[]);
    assert!(n4.wait_ready(READY));
    answers(&at2, "after a fourth node joined");
    let id1 = n1.node_id().0.to_string();
    let (code, _, err) = admin(&at2, &["node", "drain", &id1]);
    assert_eq!(code, 0, "{err}");
    until("node 1 is removed", || {
        let (code, out, _) = admin(&at2, &["--format", "json", "nodes"]);
        let text: String = out.chars().filter(|c| !c.is_whitespace()).collect();
        (code == 0 && text.contains(&removed_entry(&id1))).then_some(())
    });
    answers(&at2, "after node 1 left");
    let n5 = teseladb_server::procs::start_self("admin", &[n2.peer_addr().to_string()], None, &[]);
    assert!(n5.wait_ready(READY));
    answers(&at2, "after a fifth node joined");
    for n in [n5, n4, n3, n2, n1] {
        n.stop();
    }
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
