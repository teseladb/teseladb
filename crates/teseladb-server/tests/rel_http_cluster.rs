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

    use teseladb_bson::Value;
    use teseladb_http::server::Settings;
    use teseladb_server::client_listener::ClientConfig;
    use teseladb_server::http_listener::HttpPortConfig;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};

    use crate::common::{READY, config};
    use crate::procs;
    use crate::statements::{OWNER, ROOT, Statements, Who, with};

    const ANA: Who<'static> = Who("ana", "hers");

    pub fn main() {
        procs::main(
            &[(
                "any_node_goes_on_with_a_cursor_of_another",
                any_node_goes_on_with_a_cursor_of_another,
            )],
            &[("node", recipe)],
        );
    }

    fn recipe(of: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let base = config(of.join.clone());
        let client = base.client.clone().map(|c| ClientConfig { auth: true, ..c });
        let http = HttpPortConfig { addrs: vec![local], tls: None, settings: Settings::default() };
        let access = Access { password: Some(OWNER.into()), ..Access::default() };
        let rel = RelPortConfig { addrs: vec![local], tls: None, access };
        NodeConfig { client, http: Some(http), rel: Some(rel), ..base }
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
        b.stop();
        a.stop();
    }
}
