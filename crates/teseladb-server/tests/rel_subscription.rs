//! A node subscribed to another one, each in a process of its own (036 FR-008): the tables are copied, the changes follow, the
//! sequences have the values of their publisher, and all goes on after the publisher ends the connection.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
fn main() {
    subscription::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod subscription {
    use std::net::SocketAddr;
    use std::time::{Duration, Instant};

    use teseladb_names::rel::PRODUCT_LOWER;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};

    use crate::common::{READY, config};
    use crate::procs;
    use crate::rel_client::{Client, first_values, state};

    /// How long the workers may take for something.
    const FOLLOWED: Duration = Duration::from_secs(60);

    pub fn main() {
        procs::main(
            &[("a_node_follows_the_tables_of_another", a_node_follows_the_tables_of_another)],
            &[("node", recipe)],
        );
    }

    fn recipe(of: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let access = Access { insecure: true, ..Access::default() };
        let rel = RelPortConfig { addrs: vec![local], tls: None, access };
        NodeConfig { rel: Some(rel), ..config(of.join.clone()) }
    }

    fn start() -> (NodeProc, Client) {
        let node = start_self("node", &[], None, &[]);
        assert!(node.wait_ready(READY));
        let client = Client::new(node.rel_addrs()[0]);
        (node, client)
    }

    fn all_go(client: &mut Client, texts: &[&str]) {
        for text in texts {
            let answer = client.query(text);
            assert_eq!(state(&answer), None, "{text}: {answer:?}");
        }
    }

    fn follows(client: &mut Client, text: &str, wanted: &[&str]) {
        let until = Instant::now() + FOLLOWED;
        loop {
            let found = first_values(&client.query(text));
            if found == wanted {
                return;
            }
            assert!(Instant::now() < until, "{text}: {found:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn a_node_follows_the_tables_of_another() {
        let (a, mut there) = start();
        let (b, mut here) = start();
        let table = "create table t (a int primary key, b text)";
        all_go(
            &mut there,
            &[
                table,
                "insert into t values (1, 'one'), (2, 'two')",
                "create sequence q",
                "select nextval('q') from generate_series(1, 100)",
                "create publication p for all tables, all sequences",
            ],
        );
        let at = a.rel_addrs()[0].port();
        let create = format!(
            "create subscription s connection 'host=127.0.0.1 port={at} user={PRODUCT_LOWER} dbname={PRODUCT_LOWER}' publication p"
        );
        all_go(&mut here, &[table, "create sequence q", &create]);
        let rows = "select a || ' ' || b from t order by a";
        follows(&mut here, rows, &["1 one", "2 two"]);
        follows(&mut here, "select last_value from q", &["100"]);

        all_go(
            &mut there,
            &[
                "update t set b = 'uno' where a = 1; delete from t where a = 2; insert into t values (3, 'three')",
            ],
        );
        follows(&mut here, rows, &["1 uno", "3 three"]);

        let ends = "select pg_terminate_backend(pid)::text from pg_stat_replication where application_name = 's'";
        assert_eq!(first_values(&there.query(ends)), ["true"]);
        all_go(&mut there, &["insert into t values (4, 'four')"]);
        follows(&mut here, rows, &["1 uno", "3 three", "4 four"]);

        all_go(&mut here, &["drop subscription s"]);
        let slots = "select count(*)::text from pg_replication_slots";
        assert_eq!(first_values(&there.query(slots)), ["0"]);
        b.stop();
        a.stop();
    }
}
