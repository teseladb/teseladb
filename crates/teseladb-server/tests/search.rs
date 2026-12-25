//! The search of the SQL on running nodes in processes of their own (038 FR-002 to FR-004): each node of a cluster finds what
//! any other has written, also when nobody has written for a while; and after the node restarts, killed or stopped, its
//! first answer is the whole one, with the rows written last.

#[cfg(target_os = "linux")]
#[path = "common/admin.rs"]
mod admin;
#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use admin::Admin;
#[cfg(target_os = "linux")]
use common::{READY, config};
#[cfg(target_os = "linux")]
use rel_client::Client;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};

/// How long nobody writes.
#[cfg(target_os = "linux")]
const QUIET: Duration = Duration::from_secs(2);
/// The most a search may take after that.
#[cfg(target_os = "linux")]
const ANSWER_WITHIN: Duration = Duration::from_secs(8);
/// The rows of the table that is found again after a restart, and the one written last.
#[cfg(target_os = "linux")]
const ROWS: u32 = 2_000;
#[cfg(target_os = "linux")]
const LATE: &str = "1000000";

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            ("every_node_finds_what_another_wrote", every_node_finds_what_another_wrote),
            ("a_search_is_whole_after_the_node_is_killed", || whole_after_a_restart(true)),
            ("a_search_is_whole_after_the_node_is_stopped", || whole_after_a_restart(false)),
        ],
        &[("node", node)],
    );
}

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    NodeConfig {
        data_dir: a.dir.clone(),
        inference: teseladb_server::node_versions::inference(&[], embed::MEMORY),
        ..config(a.join.clone())
    }
}

#[cfg(target_os = "linux")]
fn every_node_finds_what_another_wrote() {
    const FOUND: &str = "select id from c where t @@@ 'mundo' order by id";
    let first = start_self("node", &[], None, &[]);
    assert!(first.wait_ready(READY));
    let seed = [first.peer_addr().to_string()];
    let others: Vec<NodeProc> = (0..2).map(|_| start_self("node", &seed, None, &[])).collect();
    assert!(others.iter().all(|n| n.wait_ready(READY)));
    let mut sessions: Vec<Client> =
        [&first, &others[0], &others[1]].map(|n| Client::new(n.rel_addrs()[0])).into();
    let c = &mut sessions[0];
    c.values("create extension tesela_search");
    c.values("create table c (id int primary key, t text)");
    c.values("create index on c using tesela_search (t)");
    c.values("insert into c values (0, 'hola mundo'), (1, 'adios mundo cruel'), (2, 'otra cosa')");
    std::thread::sleep(QUIET);
    let mut wanted = vec!["0".to_owned(), "1".to_owned()];
    for session in &mut sessions {
        let started = Instant::now();
        assert_eq!(session.values(FOUND), wanted);
        assert!(started.elapsed() < ANSWER_WITHIN, "took {:?}", started.elapsed());
    }
    // Each one writes, and the others find it at once.
    for writer in 0..sessions.len() {
        let id = 10 + writer;
        sessions[writer].values(&format!("insert into c values ({id}, 'mundo {id}')"));
        wanted.push(id.to_string());
        for session in &mut sessions {
            assert_eq!(session.values(FOUND), wanted, "after node {writer} wrote");
        }
    }
    drop(sessions);
    assert!(others.into_iter().map(NodeProc::stop).all(|s| s.success()));
    assert!(first.stop().success());
}

/// The words and the meaning of the rows are found after the node restarts, killed with `SIGKILL` when `kill`, or stopped.
#[cfg(target_os = "linux")]
fn whole_after_a_restart(kill: bool) {
    const WORD: &str = "select id from c where t @@@ 'ornitorrinco'";
    const COUNT: &str = "select count(*) from c where t @@@ 'perro'";
    const MEANING: &str = "select id from c where t @@@ tesela_semantic('blanco', 1)";
    let dir = common::DataDir::new(if kill { "search-killed" } else { "search-stopped" });
    let mut n = start_self("node", &[], Some(&dir.0), &[]);
    assert!(n.wait_ready(READY));
    Admin::of(n.admin_addr()).load(embed::MODEL, &embed::static_file());
    let mut c = Client::new(n.rel_addrs()[0]);
    c.values("create extension tesela_search");
    c.values("create table c (id int primary key, t text)");
    c.values(&format!(
        "insert into c select i, case when i % 2 = 0 then 'gato negro' else 'perro blanco' end \
         from generate_series(1, {ROWS}) i"
    ));
    let model = embed::MODEL;
    c.values(&format!("create index on c using tesela_search (t) with (model = '{model}')"));
    // Written after the index: half of the cats are dogs now.
    c.values("update c set t = 'perro' where id % 4 = 0");
    c.values(&format!("insert into c values ({LATE}, 'ornitorrinco blanco')"));
    let dogs = (ROWS / 2 + ROWS / 4).to_string();
    let whole = |c: &mut Client, when: &str| {
        assert_eq!(c.values(WORD), [LATE], "{when}");
        assert_eq!(c.values(COUNT), [dogs.as_str()], "{when}");
        assert_eq!(c.values(MEANING), [LATE], "{when}");
    };
    whole(&mut c, "before the restart");
    if kill {
        n.kill();
    } else {
        n.terminate();
    }
    n.restart().unwrap();
    assert!(n.wait_ready(READY));
    whole(&mut Client::new(n.rel_addrs()[0]), "after the restart");
    assert!(n.stop().success());
}

/// The nodes run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
