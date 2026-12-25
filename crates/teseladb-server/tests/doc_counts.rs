//! `count(*)` over a table in several ranges adds up what each one has (007 FR-039, H-004): exact after inserts and deletes
//! that are committed, and without those that are not.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/ranges.rs"]
mod ranges;
#[path = "common/rel_client.rs"]
mod rel_client;

use common::{READY, config, local, until};
use rel_client::Client;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_server::node::{Node, NodeConfig};

const COUNT: &str = "select count(*) from c";

#[test]
fn a_count_adds_up_the_rows_of_every_range_of_the_table() {
    let with_admin = NodeConfig { admin_listen: Some(local()), ..config(Vec::new()) };
    let node = Node::start(with_admin, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let at = node.admin_addr().unwrap().to_string();
    let (mut c, mut other) = (Client::of(&node), Client::of(&node));
    c.run("create table c (id int primary key)");
    c.run("insert into c select generate_series(0, 299)");
    c.run("delete from c where id < 30");
    assert_eq!(c.one(COUNT), "270");
    for cut in ["(100)", "(200)"] {
        // A range that is still splitting answers that it is busy, which a client tries again.
        until("the split", || {
            let r = ranges::admin(
                &at,
                &["range", "split", "--table", &ranges::whole("c"), "--at", cut],
            );
            (r.0 == 0).then_some(())
        });
    }
    until("three ranges", || (ranges::of_table(&at, "c").ok()?.len() >= 3).then_some(()));
    assert_eq!(c.one(COUNT), "270");
    other.run("begin");
    other.run("insert into c select generate_series(1000, 1049)");
    other.run("delete from c where id in (99, 100, 250)");
    assert_eq!((other.one(COUNT), c.one(COUNT)), ("317".into(), "270".into()));
    other.run("commit");
    assert_eq!((other.one(COUNT), c.one(COUNT)), ("317".into(), "317".into()));
    // The rows that it counts are there.
    assert_eq!(c.rows("select id from c").len(), 317);
    drop((c, other));
    node.stop();
}
