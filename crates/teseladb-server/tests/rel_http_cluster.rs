//! The statements of the HTTP port of a cluster of two nodes, each in a process of its own (036 FR-013): a role made by one signs
//! in to the other, which goes on with a cursor of the first, and a client that leaves while the other node reads stops the
//! statement where it runs.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/statements.rs"]
mod statements;

#[cfg(target_os = "linux")]
fn main() {
    cluster::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod cluster {
    use std::net::{Shutdown, SocketAddr};
    use std::time::Duration;

    use teseladb_bson::Value;
    use teseladb_http::server::Settings;
    use teseladb_names::rel::PRODUCT_LOWER;
    use teseladb_server::http_listener::HttpPortConfig;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};
    use teseladb_server::service_config::ServiceConfig;

    use crate::common::{READY, config, until};
    use crate::procs;
    use crate::statements::{OWNER, ROOT, Statements, Who, with};

    const ANA: Who<'static> = Who("ana", "hers");

    pub fn main() {
        procs::main(
            &[
                (
                    "any_node_goes_on_with_a_cursor_of_another",
                    any_node_goes_on_with_a_cursor_of_another,
                ),
                (
                    "every_node_counts_the_cluster_and_has_the_limits_of_a_database",
                    every_node_counts_the_cluster_and_has_the_limits_of_a_database,
                ),
                (
                    "a_plan_knows_what_another_node_did_to_its_table",
                    a_plan_knows_what_another_node_did_to_its_table,
                ),
            ],
            &[("node", recipe)],
        );
    }

    fn recipe(of: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let base = config(of.join.clone());
        let service = ServiceConfig { auth: true, ..ServiceConfig::default() };
        let http = HttpPortConfig { addrs: vec![local], tls: None, settings: Settings::default() };
        // The keeper comes in to one database, and to no other.
        let rules = std::env::temp_dir().join(format!("rules-{}", std::process::id()));
        let of_keeper = "host kept keeper 127.0.0.0/8 scram-sha-256\nhost all keeper all reject";
        std::fs::write(&rules, format!("{of_keeper}\nhost all all 127.0.0.0/8 scram-sha-256\n"))
            .unwrap();
        let access =
            Access { password: Some(OWNER.into()), rules_file: Some(rules), ..Access::default() };
        let rel = RelPortConfig { addrs: vec![local], tls: None, access };
        NodeConfig { service, http: Some(http), rel: Some(rel), ..base }
    }

    fn start(join: &[String]) -> (NodeProc, Statements) {
        let node = start_self("node", join, None, &[]);
        assert!(node.wait_ready(READY));
        let asks = Statements { at: node.http_addrs()[0], node: node.node_id().0 };
        asks.wait_made();
        (node, asks)
    }

    fn open(on: &Statements, who: Who<'_>, text: &str) -> String {
        let (status, first) = on.sql(who, text, ", \"batchSize\": 1");
        assert_eq!(status, 200, "{first:?}");
        let Some(Value::String(id)) = first.get("cursor") else { panic!("{first:?}") };
        id.clone()
    }

    fn every_node_counts_the_cluster_and_has_the_limits_of_a_database() {
        let (a, one) = start(&[]);
        let join = [a.peer_addr().to_string()];
        let ((b, two), (c, three)) = (start(&join), start(&join));
        let nodes = [&one, &two, &three];
        one.rows(ROOT, "create role ana login password 'hers'", "");
        one.rows(ROOT, &format!("alter database {PRODUCT_LOWER} owner to ana"), "");
        one.rows(ROOT, "grant all on schema public to ana", "");
        one.rows(ANA, "create table t (n int, b text)", "");

        // Each node has a session that stays, and each one gives those of all of them.
        let held: Vec<String> = nodes
            .iter()
            .map(|on| open(on, ANA, "select n as held from generate_series(1, 9) n"))
            .collect();
        for on in nodes {
            let look = "select count(*) from pg_stat_activity where usename = 'ana' and query like '%as held%'";
            until("the sessions", || (on.rows(ROOT, look, "") == ["3"]).then_some(()));
            let look =
                "select numbackends >= 4 from pg_stat_database where datname = current_database()";
            assert_eq!(on.rows(ROOT, look, ""), ["true"]);
        }
        let inserted =
            "select tup_inserted from pg_stat_database where datname = current_database()";
        let of_table = "select n_tup_ins from pg_stat_user_tables where relname = 't'";
        let count = |on: &Statements| on.rows(ROOT, inserted, "")[0].parse::<i64>().unwrap();
        let before = count(&one);
        for on in nodes {
            on.rows(
                ANA,
                "insert into t select i, repeat('x', 100) from generate_series(1, 100) i",
                "",
            );
        }
        for on in nodes {
            until("the rows of the table", || {
                (on.rows(ROOT, of_table, "") == ["300"]).then_some(())
            });
            assert!(count(on) >= before + 300, "{} {before}", count(on));
        }

        // The node that forwards a cursor or takes a new session looks at the limits of its database.
        let set = |what: &str| {
            one.rows(ROOT, &format!("alter database {PRODUCT_LOWER} set teseladb.{what}"), "")
        };
        set("allowed_networks = '192.0.2.0/24'");
        for on in nodes {
            until("the networks", || {
                let (status, answer) = on.sql(ANA, "select 1 n", "");
                (status != 200).then(|| {
                    assert_eq!(answer.get("sqlState"), Some(&Value::String("28000".into())))
                })
            });
            assert_eq!(on.rows(ROOT, "select 1 n", ""), ["1"]);
        }
        set("allowed_networks = '127.0.0.0/8'");

        // A closed door is closed in every node, for the statements to come and for those that go on.
        let left: Vec<String> =
            nodes.iter().map(|on| open(on, ANA, "select generate_series(1, 9)")).collect();
        set("rest_enabled = off");
        for (on, id) in nodes.iter().zip(&left) {
            until("the door", || (on.sql(ANA, "select 1 n", "").0 != 200).then_some(()));
            assert_eq!(on.fails(ANA, "select 1 n", ""), (403, "42501".into()));
            assert_eq!(on.rows(ROOT, "select 1 n", ""), ["1"]);
            assert!(!on.tool(ANA, "select 1 n", "").0);
            assert_eq!(on.cursor(ANA, "GET", id).0, 403);
        }
        set("rest_enabled = on");
        set("mcp_enabled = off");
        for on in nodes {
            until("the other door", || on.tool(ANA, "select 1 n", "").0.then_some(()));
            let refused = |who: Who<'_>| on.tool(who, "select 1 n", "");
            let (_, text) = refused(ANA);
            assert!(text.starts_with("403") && text.contains("the MCP server"), "{text}");
            assert!(refused(Who("ana", "his")).1.starts_with("401"));
            assert!(!refused(ROOT).0);
            assert_eq!(on.rows(ANA, "select 1 n", ""), ["1"]);
        }
        set("mcp_enabled = on");
        set("database_connection_limit = 3");
        for on in nodes {
            until("the connections", || {
                (on.sql(ANA, "select 1 n", "").0 != 200)
                    .then(|| on.fails(ANA, "select 1 n", ""))
                    .filter(|(_, state)| state == "53300")
            });
        }
        set("database_connection_limit = -1");
        for (on, id) in nodes.iter().zip(&held) {
            assert_eq!(on.cursor(ROOT, "DELETE", id).0, 200);
        }
        set("database_size_limit = 1");
        // What a core knows of a database is good for half a minute.
        std::thread::sleep(Duration::from_secs(31));
        for on in nodes {
            assert_eq!(on.fails(ANA, "insert into t values (1, 'y')", "").1, "53100");
            on.rows(ANA, "delete from t where n = 1", "");
        }
        c.stop();
        b.stop();
        a.stop();
    }

    /// The rows that the plan of a read of the whole table expects.
    fn expected(on: &Statements) -> u64 {
        let plan = on.rows(ROOT, "explain select * from acc", "").join(" ");
        let at = plan.find("rows=").expect(&plan) + 5;
        plan[at..].split(' ').next().unwrap().parse().expect(&plan)
    }

    fn a_plan_knows_what_another_node_did_to_its_table() {
        let (a, one) = start(&[]);
        let (b, other) = start(&[a.peer_addr().to_string()]);
        let run = |on: &Statements, text: &str| {
            let (status, answer) = on.sql(ROOT, text, "");
            assert_eq!(status, 200, "{text}: {answer:?}");
        };
        run(&one, "create table acc (aid int primary key, bal int)");
        run(&one, "insert into acc select n, 0 from generate_series(1, 1000) n");
        run(&one, "analyze acc");
        // Both keep the size, and the second time it is the one they keep.
        for on in [&one, &other, &one, &other] {
            assert_eq!(expected(on), 1_000);
        }
        // Without another `ANALYZE`, the rows expected grow with the size of the table.
        run(&one, "insert into acc select n, 0 from generate_series(1001, 5000) n");
        for on in [&one, &other] {
            let rows = expected(on);
            assert!((4_000..6_000).contains(&rows), "{rows}");
        }
        run(&other, "analyze acc");
        for on in [&one, &other] {
            assert_eq!(expected(on), 5_000);
        }
        run(&other, "alter table acc add column note text default 'new'");
        for on in [&one, &other] {
            assert_eq!(on.rows(ROOT, "select note from acc where aid = 7", ""), ["new"]);
        }
        run(&other, "truncate acc");
        for on in [&one, &other] {
            assert_eq!(on.rows(ROOT, "select count(*) from acc", ""), ["0"]);
        }
        b.stop();
        a.stop();
    }

    fn any_node_goes_on_with_a_cursor_of_another() {
        let (a, one) = start(&[]);
        let (b, other) = start(&[a.peer_addr().to_string()]);
        assert_ne!(one.node, other.node);
        one.rows(ROOT, "create role ana login password 'hers'", "");
        assert_eq!(other.rows(ANA, "select current_user::text", ""), ["ana"]);

        let id = open(&one, ANA, "select n from generate_series(1, 4) n");
        assert_eq!(other.cursor(ROOT, "GET", &id).0, 404, "it is of another role");
        assert_eq!(other.cursor(Who("ana", "his"), "GET", &id).0, 401);
        let (status, text) = other.cursor(ANA, "GET", &id);
        assert_eq!(status, 200, "{text}");
        assert!(text.contains("[[2],[3],[4]]") && text.contains("\"cursor\":null"), "{text}");
        assert_eq!(other.cursor(ANA, "GET", &id).0, 404, "it is over");

        let id = open(&one, ANA, "select n from generate_series(1, 4) n");
        assert_eq!(other.cursor(ANA, "DELETE", &id).0, 200);
        assert_eq!(one.cursor(ANA, "GET", &id).0, 404, "the other node ended it");

        // Only the node of a cursor knows its database, whose rule lets its role in.
        one.rows(ROOT, "create role keeper login password 'known'", "");
        one.rows(ROOT, "create database kept", "");
        let keeper = Who("keeper", "known");
        let (status, first) = one.sql(
            keeper,
            "select n from generate_series(1, 3) n",
            ", \"batchSize\": 1, \"database\": \"kept\"",
        );
        assert_eq!(status, 200, "{first:?}");
        let Some(Value::String(id)) = first.get("cursor") else { panic!("{first:?}") };
        assert_eq!(other.sql(keeper, "select 1", "").0, 401);
        assert_eq!(other.cursor(Who("keeper", "guessed"), "GET", id).0, 401);
        let (status, text) = other.cursor(keeper, "GET", id);
        assert!(status == 200 && text.contains("[[2],[3]]"), "{status} {text}");

        // Rows that take longer than a request between nodes waits.
        let late =
            "select n, case when n > 1 then pg_sleep(8) end as late from generate_series(1, 2) n";
        let id = open(&one, ANA, late);
        let (status, text) = other.cursor(ANA, "GET", &id);
        assert!(status == 200 && text.contains("[[2,"), "{status} {text}");

        // The client leaves while the other node reads the row that takes long.
        let slow = "select n, case when n > 1 then pg_sleep(120) end as left_alone from generate_series(1, 2) n";
        let id = open(&one, ANA, slow);
        let mut request = with(Some(ANA), &format!("/v1/cursors/{id}"), "");
        request.method = "GET".into();
        let s = other.open(request);
        one.waits_start("left_alone");
        s.shutdown(Shutdown::Both).unwrap();
        one.waits_end("left_alone");
        assert_eq!(one.cursor(ANA, "GET", &id).0, 404);

        // Each cursor leaves its table when it ends, whichever node is asked to, and when its node stops.
        let change = |how: &str, seconds: u32| {
            let soon = format!(", \"maxTimeMS\": {}", seconds * 1000);
            for n in 0..2 {
                one.rows(ROOT, &format!("alter table kept add {how}{n} int"), &soon);
                one.rows(ROOT, &format!("create role {how}{n}"), &soon);
            }
        };
        one.rows(ROOT, "create table kept (n int)", "");
        one.rows(ROOT, "insert into kept select generate_series(1, 9)", "");
        let id = open(&one, ROOT, "select n from kept");
        assert_eq!(other.cursor(ROOT, "DELETE", &id).0, 200);
        change("ended", 30);
        let id = open(&one, ROOT, "select n from kept");
        assert_eq!(other.cursor(ROOT, "GET", &id).0, 200);
        change("read", 30);
        let (c, third) = start(&[a.peer_addr().to_string()]);
        open(&third, ROOT, "select n from kept");
        c.stop();
        // It gave back the schema that it had, too.
        change("stopped", 30);
        b.stop();
        a.stop();
    }
}
