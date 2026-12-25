//! 036 FR-007, 001 FR-018: a cluster whose nodes die while its databases are made. What the one that made them left does not
//! keep its next start, nor another node, from finishing, and SQL opens.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    nodes::main();
}

#[cfg(target_os = "linux")]
mod nodes {
    use std::net::SocketAddr;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use teseladb_meta::bootstrap::SQL_START;
    use teseladb_names::rel::PRODUCT_LOWER;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::pki::{ROOT_CREDENTIALS, root_password};
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};
    use teseladb_sqlwire::rel::password::verify_password;
    use teseladb_types::GroupId;

    use crate::common::{DataDir, READY, config, until};
    use crate::procs;
    use crate::rel_client::{Client, MADE, first_values, state};

    const RECIPE: &str = "node";
    /// How long a node's core may take to answer a test.
    const ASK: Duration = Duration::from_secs(2);
    /// How much the range of the rows applies in a start before its nodes die: the first rows, and more each time.
    const CUTS: [u64; 4] = [3, 8, 20, 40];

    pub fn main() {
        procs::main(
            &[
                (
                    "a_start_cut_again_and_again_is_finished",
                    a_start_cut_again_and_again_is_finished,
                ),
                ("three_nodes_that_die_at_once_finish_it", three_nodes_that_die_at_once_finish_it),
                (
                    "a_node_that_just_opened_stops_with_nothing_running",
                    a_node_that_just_opened_stops_with_nothing_running,
                ),
                (
                    "who_has_no_password_does_not_finish_what_who_has_it_left",
                    who_has_no_password_does_not_finish_what_who_has_it_left,
                ),
                (
                    "the_first_node_cut_halfway_keeps_its_password",
                    the_first_node_cut_halfway_keeps_its_password,
                ),
                (
                    "the_first_node_without_its_password_makes_a_new_one",
                    the_first_node_without_its_password_makes_a_new_one,
                ),
            ],
            &[(RECIPE, recipe)],
        );
    }

    /// The node has no port of SQL.
    const CLOSED: &str = "closed=1";
    /// The node is secure and has no password for the first role, as one that joined.
    const JOINED: &str = "joined=1";
    /// The node is secure and has it.
    const HOLDER: &str = "holder=1";
    /// The node is secure and has what its credentials file says, as the first one.
    const FIRST: &str = "first=1";

    /// The rules of a node, beside its folder.
    fn rules_of(dir: &Path) -> PathBuf {
        dir.with_extension("hba")
    }

    fn recipe(a: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let holds = a.param("holder").is_some();
        let secure = holds || a.param("joined").is_some() || a.param("first").is_some();
        let mut access = Access { insecure: !secure, ..Access::default() };
        if secure {
            // The tests look at the password from inside.
            let rules = rules_of(a.dir.as_ref().expect("a folder"));
            std::fs::write(&rules, "host all all 127.0.0.1/32 trust\n").expect("the rules");
            access.rules_file = Some(rules);
            access.password = holds.then(|| "of the first role".into());
            if a.param("first").is_some() {
                access.password =
                    root_password(a.dir.as_ref().expect("a folder")).expect("credentials");
                access.folder.clone_from(&a.dir);
            }
        }
        let rel = RelPortConfig { addrs: vec![local], tls: None, access };
        NodeConfig { rel: a.param("closed").is_none().then_some(rel), ..config(a.join.clone()) }
    }

    fn start(dir: &DataDir, join: &[String]) -> NodeProc {
        start_as(dir, join, &[])
    }

    fn start_as(dir: &DataDir, join: &[String], params: &[&str]) -> NodeProc {
        let node = start_self(RECIPE, join, Some(&dir.0), params);
        assert!(node.wait_ready(READY));
        node
    }

    /// How much the range of the rows has applied in a node, once it has it.
    fn applied(node: &NodeProc) -> Option<u64> {
        let holds = |start: &[u8], end: &[u8]| {
            start <= &SQL_START[..] && (end.is_empty() || &SQL_START[..] < end)
        };
        let range: GroupId = node.ranges().iter().find(|e| holds(&e.start, &e.end))?.group;
        node.range_status(range, ASK).filter(|s| s.open).map(|s| s.applied)
    }

    /// Waits until the range of the rows applies some entries more in a node.
    fn grow(node: &NodeProc, more: u64) {
        let before = until("the range of the rows", || applied(node));
        until("the rows of the databases", || applied(node).filter(|now| *now >= before + more));
    }

    /// Waits until the range of the rows applies some entries more, and kills the nodes while the databases are being made.
    fn cut(nodes: &mut [NodeProc], after: u64) {
        grow(&nodes[0], after);
        assert_closed(&nodes[0]);
        nodes.iter_mut().for_each(NodeProc::kill);
        nodes.iter_mut().for_each(|n| n.restart().expect("the node starts again"));
    }

    fn assert_closed(node: &NodeProc) {
        let (_, answer) = Client::enter(node.rel_addrs()[0], PRODUCT_LOWER);
        assert_eq!(state(&answer).as_deref(), Some("57P03"), "{answer:?}");
    }

    /// Every node takes sessions, and its databases are whole.
    fn assert_made(nodes: &[NodeProc]) {
        for node in nodes {
            assert!(node.wait_sql_ready(MADE), "SQL did not open: {}", node.log_text());
            let (mut c, answer) = Client::enter(node.rel_addrs()[0], PRODUCT_LOWER);
            assert_eq!(state(&answer), None, "{answer:?}");
            let count = |c: &mut Client, text: &str| first_values(&c.query(text)).join(",");
            assert_eq!(count(&mut c, "select count(*) from pg_database"), "3");
            assert_eq!(
                count(&mut c, "select count(*) from pg_class where relname = 'pg_class'"),
                "1"
            );
            assert_eq!(
                count(&mut c, "select count(*) from information_schema.sql_features"),
                "755"
            );
        }
    }

    fn a_start_cut_again_and_again_is_finished() {
        let dir = DataDir::new("founding-cut");
        let mut nodes = [start(&dir, &[])];
        for after in CUTS {
            cut(&mut nodes, after);
        }
        assert_made(&nodes);
        nodes.into_iter().for_each(|n| assert!(n.stop().success()));
    }

    fn three_nodes_that_die_at_once_finish_it() {
        let dirs = ["founding-1", "founding-2", "founding-3"].map(DataDir::new);
        let first = start(&dirs[0], &[]);
        let seed = [first.peer_addr().to_string()];
        let mut nodes = vec![first, start(&dirs[1], &seed), start(&dirs[2], &seed)];
        cut(&mut nodes, CUTS[1]);
        assert_made(&nodes);
        let mut c = Client::new(nodes[0].rel_addrs()[0]);
        assert_eq!(state(&c.query("create table t (a int primary key)")), None);
        nodes.into_iter().for_each(|n| assert!(n.stop().success()));
    }

    /// The stop of a node ends what its sessions and its own work do instead of waiting for it, and tells the sessions.
    fn a_node_that_just_opened_stops_with_nothing_running() {
        let dir = DataDir::new("founding-stops");
        let mut node = start(&dir, &[]);
        assert!(node.wait_sql_ready(MADE), "SQL did not open: {}", node.log_text());
        let at = node.rel_addrs()[0];
        let (mut idle, mut busy) = (Client::new(at), Client::new(at));
        busy.send("select pg_sleep(60)");
        assert!(node.terminate().success());
        let log = node.log_text();
        assert_eq!(log.lines().find(|l| l.contains("Work still ran")), None);
        assert_eq!(idle.last_words().as_deref(), Some("57P01"));
        assert_eq!(busy.last_words().as_deref(), Some("57P01"));
    }

    /// The first role gets its password when the databases are made: a node that does not have it leaves them to one that
    /// does, also when that one fell halfway, and says so for as long as it waits.
    fn who_has_no_password_does_not_finish_what_who_has_it_left() {
        /// Longer than a transaction may say nothing before anybody undoes it, and several looks of the node.
        const ABANDONED: Duration = Duration::from_secs(12);
        let dirs = ["password-1", "password-2", "password-3"].map(DataDir::new);
        let first = start_as(&dirs[0], &[], &[CLOSED]);
        let seed = [first.peer_addr().to_string()];
        let joined = start_as(&dirs[1], &seed, &[JOINED]);
        let leaves =
            || joined.rel_waits_for().filter(|cause| cause.contains("start the first node"));
        until("it leaves the databases to others", leaves);
        assert_closed(&joined);
        let mut holder = start_as(&dirs[2], &seed, &[HOLDER]);
        grow(&first, CUTS[2]);
        assert_closed(&holder);
        holder.kill();
        std::thread::sleep(ABANDONED);
        assert!(leaves().is_some(), "{:?}", joined.rel_waits_for());
        assert_closed(&joined);
        holder.restart().expect("the node starts again");
        let nodes = [holder, joined];
        assert_made(&nodes);
        for node in &nodes {
            let mut c = Client::new(node.rel_addrs()[0]);
            let secret =
                c.query("select rolpassword like 'SCRAM-SHA-256$%' from pg_authid where oid = 10");
            assert_eq!(first_values(&secret), ["t"]);
            assert_eq!(node.rel_waits_for(), None);
        }
        nodes.into_iter().chain([first]).for_each(|n| assert!(n.stop().success()));
        for dir in &dirs[1..] {
            std::fs::remove_file(rules_of(&dir.0)).expect("the rules");
        }
    }

    /// A first node, with its credentials file, cut while it makes the databases.
    fn first_cut(name: &str) -> (DataDir, NodeProc) {
        let dir = DataDir::new(name);
        std::fs::create_dir_all(&dir.0).expect("the folder");
        std::fs::write(dir.0.join(ROOT_CREDENTIALS), "user=first\npassword=the one before\n")
            .expect("the file");
        let mut node = start_as(&dir, &[], &[FIRST]);
        grow(&node, CUTS[2]);
        assert_closed(&node);
        node.kill();
        (dir, node)
    }

    /// The first role comes in with what the credentials file says, which it gives.
    fn assert_password(dir: &DataDir, node: NodeProc) -> String {
        let nodes = [node];
        assert_made(&nodes);
        let password = root_password(&dir.0).expect("credentials").expect("the file").0;
        let mut c = Client::new(nodes[0].rel_addrs()[0]);
        let secret = c.query("select rolpassword from pg_authid where oid = 10");
        assert!(verify_password("", &first_values(&secret)[0], &password));
        nodes.into_iter().for_each(|n| assert!(n.stop().success()));
        std::fs::remove_file(rules_of(&dir.0)).expect("the rules");
        password
    }

    fn the_first_node_cut_halfway_keeps_its_password() {
        let (dir, mut node) = first_cut("first-keeps");
        node.restart().expect("the node starts again");
        assert_eq!(assert_password(&dir, node), "the one before");
    }

    /// While the new password cannot be written, the databases are not made.
    fn the_first_node_without_its_password_makes_a_new_one() {
        /// Longer than a transaction may say nothing before anybody undoes it.
        const ABANDONED: Duration = Duration::from_secs(12);
        let (dir, mut node) = first_cut("first-lost");
        let file = dir.0.join(ROOT_CREDENTIALS);
        let in_its_way = dir.0.join(format!("{ROOT_CREDENTIALS}.new"));
        std::fs::remove_file(&file).expect("the file");
        std::fs::create_dir(&in_its_way).expect("a folder in its way");
        node.restart().expect("the node starts again");
        std::thread::sleep(ABANDONED);
        assert_closed(&node);
        assert!(!file.exists());
        std::fs::remove_dir(&in_its_way).expect("the folder");
        assert_ne!(assert_password(&dir, node), "the one before");
    }
}
