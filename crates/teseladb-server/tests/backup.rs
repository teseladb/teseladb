//! 039 FR-006: a backup of the databases while they are written, and its restore into a new cluster that waits for it
//! (contract `backup-admin.md`): what was committed before the mark and nothing else, with its roles and its indexes, on
//! every replica; and a restore that was cut goes on.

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
    use std::cell::Cell;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
    use std::time::Duration;

    use teseladb_bson::{Document, Value};
    use teseladb_names::rel::PRODUCT_LOWER;
    use teseladb_rest::media::{Format, decode};
    use teseladb_server::admin::AdminError;
    use teseladb_server::admin_http::{Method, request};
    use teseladb_server::backup::Cli;
    use teseladb_server::node::NodeConfig;
    use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
    use teseladb_server::rel::{Access, RelPortConfig};
    use teseladb_sqlwire::messages::Backend;

    use crate::common::{READY, config, until};
    use crate::procs;
    use crate::rel_client::{Client, first_values, state};

    const RECIPE: &str = "node";
    /// The parameter of a node whose cluster waits for a backup.
    const WAITS: &str = "waits=1";
    /// How long a node's core may take to answer a test.
    const ASK: Duration = Duration::from_secs(2);

    pub fn main() {
        procs::main(
            &[
                (
                    "a_backup_holds_what_was_committed_up_to_its_mark",
                    a_backup_holds_what_was_committed_up_to_its_mark,
                ),
                (
                    "a_restore_leaves_every_replica_with_the_rows",
                    a_restore_leaves_every_replica_with_the_rows,
                ),
                ("a_restore_that_was_cut_goes_on", a_restore_that_was_cut_goes_on),
                (
                    "a_backup_under_writes_has_everything_committed_before_it",
                    a_backup_under_writes_has_everything_committed_before_it,
                ),
            ],
            &[(RECIPE, recipe)],
        );
    }

    fn recipe(a: &NodeArgs) -> NodeConfig {
        let local = SocketAddr::from(([127, 0, 0, 1], 0));
        let access = Access { insecure: true, ..Access::default() };
        NodeConfig {
            admin_listen: Some(local),
            rel: Some(RelPortConfig { addrs: vec![local], tls: None, access }),
            wait_for_restore: a.param("waits").is_some(),
            ..config(a.join.clone())
        }
    }

    fn start(join: &[String], params: &[&str]) -> NodeProc {
        let node = start_self(RECIPE, join, None, params);
        assert!(node.wait_ready(READY));
        node
    }

    /// Three nodes of a cluster that waits for a backup, each with a replica of the rows.
    fn three_that_wait() -> Vec<NodeProc> {
        let first = start(&[], &[WAITS]);
        let seed = [first.peer_addr().to_string()];
        let nodes = vec![first, start(&seed, &[]), start(&seed, &[])];
        until("three replicas", || nodes.iter().all(|n| voters(n) == 3).then_some(()));
        nodes
    }

    fn voters(n: &NodeProc) -> usize {
        n.data_status(ASK).map_or(0, |s| s.voters.len())
    }

    fn client(node: &NodeProc) -> Client {
        Client::new(node.rel_addrs()[0])
    }

    fn run(c: &mut Client, text: &str) {
        let answer = c.query(text);
        assert_eq!(state(&answer), None, "{text}: {answer:?}");
    }

    fn one(c: &mut Client, text: &str) -> String {
        let answer = c.query(text);
        first_values(&answer).pop().unwrap_or_else(|| panic!("{text}: {answer:?}"))
    }

    /// Runs `teseladb admin` against `node`: its code and its two outputs.
    fn admin(node: &NodeProc, args: &[&str]) -> (i32, String) {
        let at = node.admin_addr().unwrap().to_string();
        let argv: Vec<String> =
            ["admin", "--node", &at].iter().chain(args).map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
        (code, String::from_utf8([out, err].concat()).unwrap())
    }

    /// What the command calls the port of `node` with.
    fn port(
        node: &NodeProc,
    ) -> impl Fn(Method, &str, &[u8]) -> Result<Document, AdminError> + use<> {
        let at = node.admin_addr().unwrap().to_string();
        move |method, target, body| {
            let failed = |status, message| AdminError { status, message };
            let (status, answer) =
                request(&at, method, target, body).map_err(|e| failed(503, e.to_string()))?;
            let doc =
                decode(&answer, Format::Relaxed).map_err(|e| failed(503, format!("{e:?}")))?;
            match (status, doc.get("error")) {
                (200, _) => Ok(doc),
                (_, Some(Value::String(m))) => Err(failed(status, m.clone())),
                _ => Err(failed(status, format!("HTTP {status}"))),
            }
        }
    }

    /// A directory of its own under the system's temporary one, removed at the end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let own = format!("teseladb-backup-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(own);
            let _ = std::fs::remove_dir_all(&path);
            Dir(path)
        }

        fn text(&self) -> &str {
            self.0.to_str().unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn back_up(node: &NodeProc, dir: &Dir) {
        let (code, text) = admin(node, &["backup", "--out", dir.text()]);
        assert_eq!(code, 0, "{text}");
    }

    /// The backup of a cluster of its own whose table `t` has the numbers up to `rows`.
    fn backup_of(rows: u32, name: &str) -> Dir {
        let (node, dir) = (start(&[], &[]), Dir::new(name));
        let mut c = client(&node);
        run(&mut c, "create table t (a int primary key)");
        run(&mut c, &format!("insert into t select generate_series(1, {rows})"));
        back_up(&node, &dir);
        node.stop();
        dir
    }

    fn a_backup_holds_what_was_committed_up_to_its_mark() {
        let (node, dir) = (start(&[], &[]), Dir::new("mark"));
        let mut c = client(&node);
        for text in [
            "create role ann login",
            "create table t (a int primary key, b text)",
            "create index t_b on t (b)",
            "insert into t select i, 'row ' || i from generate_series(1, 200) i",
            "grant select on t to ann",
        ] {
            run(&mut c, text);
        }
        // One in course when the mark is taken, and one after it: neither is in the backup.
        let mut open = client(&node);
        run(&mut open, "begin");
        run(&mut open, "insert into t values (1000, 'open')");
        back_up(&node, &dir);
        run(&mut open, "commit");
        run(&mut c, "insert into t values (1001, 'after')");
        assert_eq!(one(&mut c, "select count(*) from t"), "202");
        // A cluster with databases takes no backup.
        let (code, text) = admin(&node, &["restore", "--from", dir.text()]);
        assert!(code != 0 && text.contains("--wait-for-restore"), "{text}");
        assert_eq!(one(&mut c, "select count(*) from t"), "202");
        node.stop();

        let fresh = start(&[], &[WAITS]);
        let says = |m: &Backend| matches!(m, Backend::ErrorResponse(f) if f.iter().any(|(_, v)| v.contains("backup")));
        // It lets nobody in meanwhile, and says why once it knows.
        until("a node that says it waits for a backup", || {
            let (_, answer) = Client::enter(fresh.rel_addrs()[0], PRODUCT_LOWER);
            assert_eq!(state(&answer).as_deref(), Some("57P03"), "{answer:?}");
            answer.iter().any(says).then_some(())
        });
        let (code, text) = admin(&fresh, &["restore", "--from", dir.text()]);
        assert_eq!(code, 0, "{text}");
        let mut c = client(&fresh);
        assert_eq!(one(&mut c, "select count(*) from t"), "200");
        run(&mut c, "set enable_seqscan = off");
        assert_eq!(one(&mut c, "select a from t where b = 'row 77'"), "77");
        assert_eq!(state(&c.query("insert into t values (1, 'again')")).as_deref(), Some("23505"));
        run(&mut c, "insert into t values (201, 'new')");
        let (mut ann, _) = Client::enter(fresh.rel_addrs()[0], "ann");
        assert_eq!(one(&mut ann, "select count(*) from t"), "201");
        assert_eq!(state(&ann.query("delete from t")).as_deref(), Some("42501"));
        fresh.stop();
    }

    fn a_restore_leaves_every_replica_with_the_rows() {
        let dir = backup_of(300, "three");
        let mut nodes = three_that_wait();
        let (code, text) = admin(&nodes[0], &["restore", "--from", dir.text()]);
        assert_eq!(code, 0, "{text}");
        for node in &nodes {
            assert_eq!(one(&mut client(node), "select count(*) from t"), "300");
        }
        // Without the leader of the rows, the others have them all.
        let leads = |n: &NodeProc| {
            n.data_status(ASK).is_some_and(|s| s.role == Some(teseladb_raft::Role::Leader))
        };
        let leader = until("a leader", || nodes.iter().position(leads));
        nodes.remove(leader).stop();
        until("the rows without the old leader", || {
            let answer = client(&nodes[0]).query("select count(*) from t");
            (first_values(&answer) == ["300"]).then_some(())
        });
        for node in nodes {
            node.stop();
        }
    }

    fn a_restore_that_was_cut_goes_on() {
        let dir = backup_of(300, "cut");
        let nodes = three_that_wait();
        let call = port(&nodes[0]);
        let ingested = Cell::new(0);
        // It ends once the first replica has its files.
        let cut = |m: Method, t: &str, b: &[u8]| {
            if ingested.get() > 0 {
                return Err(AdminError { status: 503, message: "cut".to_owned() });
            }
            let done = call(m, t, b);
            ingested.set(ingested.get() + u32::from(t.ends_with("/ingest") && done.is_ok()));
            done
        };
        let first = Cli { call: &cut, wait: Duration::ZERO }.restore(&dir.0, false);
        assert!(first.is_err(), "{first:?}");
        let (_, answer) = Client::enter(nodes[1].rel_addrs()[0], PRODUCT_LOWER);
        assert_eq!(state(&answer).as_deref(), Some("57P03"), "it still waits");
        let (code, text) = admin(&nodes[0], &["restore", "--from", dir.text(), "--resume"]);
        assert_eq!(code, 0, "{text}");
        for node in &nodes {
            assert_eq!(one(&mut client(node), "select sum(a) from t"), "45150");
        }
        for node in nodes {
            node.stop();
        }
    }

    fn a_backup_under_writes_has_everything_committed_before_it() {
        let (node, dir) = (start(&[], &[]), Dir::new("load"));
        run(&mut client(&node), "create table t (a int primary key, twin int unique)");
        let (stop, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicI32::new(0)));
        let writer = {
            let (stop, done, mut c) = (stop.clone(), done.clone(), client(&node));
            std::thread::spawn(move || {
                let mut i = 0;
                while !stop.load(Ordering::Relaxed) && i < 5_000 {
                    i += 1;
                    run(&mut c, &format!("insert into t values ({i}, {i})"));
                    done.store(i, Ordering::Relaxed);
                }
            })
        };
        until("some rows", || (done.load(Ordering::Relaxed) > 20).then_some(()));
        let before = done.load(Ordering::Relaxed);
        back_up(&node, &dir);
        let after = done.load(Ordering::Relaxed) + 1;
        stop.store(true, Ordering::Relaxed);
        writer.join().unwrap();
        node.stop();
        let fresh = start(&[], &[WAITS]);
        let (code, text) = admin(&fresh, &["restore", "--from", dir.text()]);
        assert_eq!(code, 0, "{text}");
        let mut c = client(&fresh);
        let rows: i32 = one(&mut c, "select count(*) from t").parse().unwrap();
        // The first ones of the writer, without a hole, and the index has the same.
        assert!(before <= rows && rows <= after, "{before} <= {rows} <= {after}");
        assert_eq!(one(&mut c, "select max(a) from t"), rows.to_string());
        run(&mut c, "set enable_seqscan = off");
        assert_eq!(one(&mut c, "select count(*) from t where twin > 0"), rows.to_string());
        fresh.stop();
    }
}
