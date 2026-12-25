//! The leases of the schema, with two cores.

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_catalog::lease::{Host, Leases, MAX_SKEW, TTL, Versions};
use teseladb_rel_core::{Oid, states};
use teseladb_rel_session::node::leases::{
    ClusterLeases, CoreLeases, Leased, next_xid, reserve_xids,
};
use teseladb_rel_session::node::{Ask, Peers};

use crate::cluster::TestCluster;
use crate::core::Coming;
use crate::statements::Client;
use crate::{Conn, DB, Nodes, ROOT};

/// A core with a session in a transaction.
struct Core {
    conn: Conn,
    host: Rc<ClusterLeases>,
    leases: Rc<Leases<ClusterLeases>>,
}

impl Core {
    fn new(cluster: &Rc<TestCluster>, peers: Nodes, holder: u64) -> Core {
        let conn = Conn::new(cluster);
        let source = conn.txns.clone();
        let host =
            ClusterLeases::new(cluster.clone(), Rc::new(peers), source, holder, ROOT.to_vec());
        let host = Rc::new(host);
        Core { conn, leases: Rc::new(Leases::new(host.clone())), host }
    }

    fn acquire(&mut self) -> u64 {
        self.leases.acquire(&mut self.conn.kit.session, DB).unwrap()
    }

    fn change(&mut self, exclusive: bool) {
        self.leases.change(&mut self.conn.kit.session, DB, exclusive).unwrap();
    }
}

fn two() -> (Core, Core, Nodes) {
    let (cluster, peers) = (TestCluster::new(), Nodes::new());
    (Core::new(&cluster, peers.at(0), 1 << 16), Core::new(&cluster, peers.at(1), 2 << 16), peers)
}

#[test]
fn a_change_is_seen_by_the_other_core_once_it_commits() {
    let (mut a, mut b, peers) = two();
    let first = b.acquire();
    a.change(false);
    assert_eq!((peers.changes(DB), peers.changes(Oid(6))), (1, 0));
    assert_eq!(b.acquire(), first);
    a.conn.commit();
    peers.tell(&Ask::Changing(DB));
    assert_eq!(b.acquire(), first + 1);
}

#[test]
fn a_change_that_is_undone_leaves_the_version_there_was() {
    let (mut a, mut b, _) = two();
    let first = a.acquire();
    a.change(false);
    a.conn.rollback();
    assert_eq!(a.host.committed(&mut a.conn.kit.session, DB).unwrap(), first);
    assert_eq!(b.acquire(), first);
}

#[test]
fn a_core_that_is_told_gives_back_what_nobody_uses() {
    let (mut a, mut b, _) = two();
    let core = CoreLeases::new(b.leases.clone(), b.host.clone());
    let of_b = |a: &mut Core| {
        let all = a.host.leases(&mut a.conn.kit.session, DB).unwrap();
        all.iter().filter(|l| l.holder == 2 << 16).map(|l| l.version).collect::<Vec<_>>()
    };
    b.acquire();
    a.change(false);
    core.told(&mut b.conn.kit.session, DB).unwrap();
    assert!(of_b(&mut a).is_empty());
    // A statement that comes before the commit leaves a lease of the version that goes away.
    b.acquire();
    a.conn.commit();
    assert_eq!(of_b(&mut a), [0]);
    core.renew(&mut b.conn.kit.session).unwrap();
    assert!(of_b(&mut a).is_empty());
    let before = a.conn.kit.session.env().now();
    a.leases.wait_for_committed(&mut a.conn.kit.session, DB).unwrap();
    assert_eq!(a.conn.kit.session.env().now(), before);
    // The change is known: the next lease stays.
    assert_eq!(b.acquire(), 1);
    core.renew(&mut b.conn.kit.session).unwrap();
    assert_eq!(of_b(&mut a), [1]);
}

#[test]
fn an_exclusive_change_waits_for_the_lease_of_a_statement_and_shuts_the_others_out() {
    let (mut a, mut b, _) = two();
    b.leases.start(&mut b.conn.kit.session);
    b.acquire();
    let before = a.conn.kit.clock.get();
    a.change(true);
    assert!(a.conn.kit.clock.get() >= before + TTL);
    // Closed while the change is not committed: nobody gets a lease.
    b.conn.kit.clock.set(before);
    let expiry = before + TTL;
    assert_eq!(b.host.lease(&mut b.conn.kit.session, DB, expiry).unwrap(), None);
    a.conn.commit();
    a.host.open(&mut a.conn.kit.session, DB).unwrap();
    assert_eq!(b.host.lease(&mut b.conn.kit.session, DB, expiry).unwrap(), Some(1));
}

#[test]
fn a_statement_that_waits_for_its_own_change_gives_back_its_older_version() {
    let (mut a, _, _) = two();
    let core = CoreLeases::new(a.leases.clone(), a.host.clone());
    a.leases.start(&mut a.conn.kit.session);
    a.acquire();
    a.change(false);
    a.conn.commit();
    let s = &mut a.conn.kit.session;
    assert!(!core.all_newest(s, DB).unwrap());
    core.leave(s, DB).unwrap();
    assert!(core.all_newest(s, DB).unwrap());
}

#[test]
fn a_change_waits_no_longer_than_lock_timeout() {
    let (mut a, mut b, _) = two();
    b.leases.start(&mut b.conn.kit.session);
    b.acquire();
    a.change(false);
    a.conn.commit();
    let before = a.conn.kit.clock.get();
    a.conn.kit.session.guc.set("lock_timeout", "200");
    let e = a.leases.change(&mut a.conn.kit.session, DB, false).unwrap_err();
    assert_eq!(
        (e.code, &*e.message),
        (states::LOCK_NOT_AVAILABLE, "canceling statement due to lock timeout")
    );
    assert!((200_000..400_000).contains(&(a.conn.kit.clock.get() - before)));
}

#[test]
fn a_lease_is_of_who_took_it_until_it_gives_it_back() {
    let (mut a, mut b, _) = two();
    let expiry = a.conn.kit.clock.get() + TTL + MAX_SKEW;
    a.host.lease(&mut a.conn.kit.session, DB, expiry).unwrap();
    b.host.lease(&mut b.conn.kit.session, DB, expiry + 1).unwrap();
    b.host.lease(&mut b.conn.kit.session, Oid(6), expiry).unwrap();
    let held = |c: &mut Core| {
        let all = c.host.leases(&mut c.conn.kit.session, DB).unwrap();
        all.iter().map(|l| (l.holder, l.version, l.expiry)).collect::<Vec<_>>()
    };
    assert_eq!(held(&mut a), [(1 << 16, 0, expiry), (2 << 16, 0, expiry + 1)]);
    a.host.release(&mut a.conn.kit.session, DB, 0).unwrap();
    assert_eq!(held(&mut b), [(2 << 16, 0, expiry + 1)]);
}

#[test]
fn the_numbers_of_the_cluster_are_given_once() {
    let (mut a, mut b, _) = two();
    let first = a.host.reserve_oids(&mut a.conn.kit.session, 100).unwrap();
    assert_eq!(first, Oid::FIRST_NORMAL.0);
    assert_eq!(b.host.reserve_oids(&mut b.conn.kit.session, 100).unwrap(), first + 100);
    let cluster = TestCluster::new();
    assert_eq!(next_xid(&*cluster, ROOT).unwrap(), 654);
    assert_eq!(reserve_xids(&*cluster, ROOT, 1_024).unwrap(), 654);
    assert_eq!(reserve_xids(&*cluster, ROOT, 1_024).unwrap(), 1_678);
    assert_eq!(next_xid(&*cluster, ROOT).unwrap(), 2_702);
}

/// It waits for the open transactions between its own ones, where the session has no transaction that says it goes on.
#[test]
fn an_index_built_concurrently_keeps_the_advisory_locks_of_its_session() {
    const SECOND: i64 = 1_000_000;
    let mut one = Client::new();
    let (mut open, mut other) = (one.another(), one.another());
    one.send("create table t (a int)");
    one.send("select pg_advisory_lock(7)");
    open.send("begin");
    open.send("select * from t");
    let (cluster, start) = (one.cluster.clone(), one.session.env().now());
    let committed = Rc::new(Cell::new(false));
    let ended = committed.clone();
    let mut coming = one.port.coming.borrow_mut();
    for n in 1..=12 {
        let cluster = cluster.clone();
        coming.push_back((start + n * SECOND, Coming::Run(Box::new(move || cluster.pass(1_000)))));
    }
    let last = move || {
        let got = other.send("select pg_try_advisory_lock(7)");
        assert_eq!(got, "pg_try_advisory_lock\nf\n[SELECT 1]\n");
        open.send("commit");
        ended.set(true);
    };
    coming.push_back((start + 12 * SECOND, Coming::Run(Box::new(last))));
    drop(coming);
    assert_eq!(one.send("create index concurrently t_a on t (a)"), "[CREATE INDEX]\n");
    assert!(committed.get(), "it did not wait");
    let released = one.send("select pg_advisory_unlock(7)");
    assert_eq!(released, "pg_advisory_unlock\nt\n[SELECT 1]\n");
}
