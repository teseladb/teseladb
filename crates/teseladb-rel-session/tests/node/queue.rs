//! The queue of the notifications.

use std::rc::Rc;

use teseladb_rel_core::{Oid, SqlError};
use teseladb_rel_session::node::Peers;
use teseladb_rel_session::node::queue::Queue;
use teseladb_rel_session::notify::{Bus, Notification, deliver_now};

use crate::cluster::TestCluster;
use crate::statements::Client;
use crate::{Conn, DB, Nodes, ROOT};

struct Talker {
    conn: Conn,
    queue: Queue,
}

fn note(channel: &str, payload: &str) -> Notification {
    Notification { channel: channel.into(), payload: payload.into() }
}

impl Talker {
    fn new(cluster: &Rc<TestCluster>, nodes: &Nodes, node: usize, backend: i32) -> Talker {
        Talker::of(cluster, nodes, node, (DB, backend))
    }

    fn of(cluster: &Rc<TestCluster>, nodes: &Nodes, node: usize, who: (Oid, i32)) -> Talker {
        let conn = Conn::new(cluster);
        let peers: Rc<dyn Peers> = Rc::new(nodes.at(node));
        let queue = Queue::new(cluster.clone(), peers, conn.txns.clone(), ROOT.to_vec(), who);
        Talker { conn, queue }
    }

    fn listen(&mut self, channel: &str) {
        self.queue.listen(&mut self.conn.kit.session, channel).unwrap();
    }

    fn write(&mut self, channel: &str, payload: &str) -> Result<(), SqlError> {
        self.queue.publish(&mut self.conn.kit.session, &[note(channel, payload)])
    }

    fn commit(&mut self) {
        self.conn.commit();
        self.queue.ended(true);
    }

    fn notify(&mut self, channel: &str, payload: &str) {
        self.write(channel, payload).unwrap();
        self.commit();
    }

    fn heard(&self) -> Vec<(i32, String)> {
        let all = self.queue.take().unwrap().into_iter();
        all.map(|(backend, n)| (backend, format!("{} {}", n.channel, n.payload))).collect()
    }
}

fn said(backend: i32, what: &str) -> (i32, String) {
    (backend, what.to_owned())
}

#[test]
fn it_comes_to_every_node_in_the_order_of_the_commits() {
    let (cluster, nodes) = (TestCluster::new(), Nodes::new());
    let mut a = Talker::new(&cluster, &nodes, 0, 1);
    let mut b = Talker::new(&cluster, &nodes, 1, 2);
    let mut elsewhere = Talker::of(&cluster, &nodes, 1, (Oid(6), 3));
    a.notify("x", "before");
    a.listen("x");
    b.listen("x");
    b.listen("y");
    elsewhere.listen("x");
    b.notify("x", "one");
    a.notify("y", "two");
    a.notify("z", "none hears it");
    assert_eq!(a.heard(), [said(2, "x one")]);
    assert_eq!(b.heard(), [said(2, "x one"), said(1, "y two")]);
    assert!(a.heard().is_empty() && b.heard().is_empty() && elsewhere.heard().is_empty());
    b.queue.unlisten("x");
    a.notify("x", "three");
    a.notify("y", "");
    assert_eq!(b.heard(), [said(1, "y ")]);
    b.queue.unlisten("y");
    a.notify("y", "four");
    assert!(b.heard().is_empty());
}

#[test]
fn what_is_undone_is_never_heard() {
    let (cluster, nodes) = (TestCluster::new(), Nodes::new());
    let mut a = Talker::new(&cluster, &nodes, 0, 1);
    a.listen("x");
    a.write("x", "undone").unwrap();
    a.conn.rollback();
    a.queue.ended(false);
    a.write("x", "written").unwrap();
    cluster.pass(2_000);
    assert!(a.heard().is_empty());
    a.commit();
    assert_eq!(a.heard(), [said(1, "x written")]);
}

#[test]
fn a_node_that_missed_the_message_looks_by_itself() {
    let (cluster, nodes, apart) = (TestCluster::new(), Nodes::new(), Nodes::new());
    let mut a = Talker::new(&cluster, &nodes, 0, 1);
    let mut b = Talker::new(&cluster, &apart, 0, 2);
    b.listen("x");
    assert!(b.heard().is_empty());
    a.notify("x", "one");
    assert!(b.heard().is_empty());
    cluster.pass(1_000);
    assert_eq!(b.heard(), [said(1, "x one")]);
}

#[test]
fn what_everyone_read_makes_room() {
    let (cluster, nodes) = (TestCluster::new(), Nodes::new());
    let mut a = Talker::new(&cluster, &nodes, 0, 1);
    let mut slow = Talker::new(&cluster, &nodes, 1, 2);
    slow.listen("x");
    a.conn.kit.session.guc.set("max_notify_queue_pages", "8");
    let long = "p".repeat(7_000);
    let mut written = 0;
    let refused = loop {
        match a.write("x", &long) {
            Ok(()) => a.commit(),
            Err(e) => break e,
        }
        written += 1;
        assert!(written < 100);
    };
    assert_eq!(refused.message, "too many notifications in the NOTIFY queue");
    a.conn.rollback();
    a.queue.ended(false);
    assert_eq!(a.conn.kit.notices.borrow()[0].message, "NOTIFY queue is 50% full");
    assert_eq!(a.queue.usage(&mut a.conn.kit.session).unwrap(), 1.0);
    assert_eq!(slow.heard().len(), written);
    assert_eq!(a.queue.usage(&mut a.conn.kit.session).unwrap(), 0.0);
    a.notify("x", "again");
    assert_eq!(slow.heard(), [said(1, "x again")]);
}

#[test]
fn a_session_of_the_node_hears_another_one() {
    let mut a = Client::new();
    let mut b = a.another();
    let mut far = a.elsewhere();
    assert_eq!(b.send("listen orders"), "[LISTEN]\n");
    assert_eq!(far.send("listen orders"), "[LISTEN]\n");
    assert_eq!(a.send("notify orders, 'one'"), "[NOTIFY]\n");
    a.send("begin; select pg_notify('orders', 'two')");
    assert_eq!(b.send("select 1 n"), "n\n1\n[SELECT 1]\nheard orders one \n");
    a.send("commit");
    deliver_now(&mut b.session).unwrap();
    deliver_now(&mut far.session).unwrap();
    assert_eq!(b.heard(), "heard orders two \n");
    assert_eq!(far.heard(), "heard orders one \nheard orders two \n");
    // Its own come before it waits for the client.
    assert_eq!(b.send("notify orders"), "[NOTIFY]\nheard orders  \n");
    assert_eq!(b.send("unlisten *"), "[UNLISTEN]\n");
    a.send("notify orders, 'three'");
    assert_eq!(b.send("select 1 n"), "n\n1\n[SELECT 1]\n");
}
