//! The leases of the schema, with two cores.

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_catalog::lease::{Host, Leases, MAX_SKEW, Notices, TTL, Versions};
use teseladb_rel_core::{Oid, states};
use teseladb_rel_session::node::leases::{
    ClusterLeases, CoreLeases, Leased, attach, next_xid, reserve_xids,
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

    fn change(&mut self) {
        self.leases.change(&mut self.conn.kit.session, DB).unwrap();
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
    a.change();
    assert_eq!(peers.changes(DB), Notices { count: 1, version: first + 1, since: Some(0) });
    assert_eq!(peers.changes(Oid(6)), Notices::default());
    assert_eq!(b.acquire(), first);
    a.conn.commit();
    peers.tell(&Ask::Changing(DB, first + 1));
    assert_eq!(b.acquire(), first + 1);
}

#[test]
fn a_change_that_is_undone_leaves_the_version_there_was() {
    let (mut a, mut b, _) = two();
    let first = a.acquire();
    a.change();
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
    a.change();
    core.told(&mut b.conn.kit.session, DB, 1).unwrap();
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

/// A node that stops in order: the changes after it wait for no lease of it to run out.
#[test]
fn a_core_that_stops_gives_back_the_leases_of_every_database() {
    const OTHER: Oid = Oid(6);
    let (mut a, mut b, _) = two();
    let core = CoreLeases::new(b.leases.clone(), b.host.clone());
    let t = &mut b.conn.kit.session;
    b.leases.acquire(t, DB).unwrap();
    b.leases.acquire(t, OTHER).unwrap();
    // Told of a change that is still to commit, it has nothing to wait for either.
    core.told(t, OTHER, 1).unwrap();
    b.leases.acquire(t, OTHER).unwrap();
    core.leave_all(t).unwrap();
    for database in [DB, OTHER] {
        assert!(a.host.leases(&mut a.conn.kit.session, database).unwrap().is_empty());
    }
    let before = a.conn.kit.clock.get();
    a.change();
    a.conn.commit();
    a.leases.wait_for_committed(&mut a.conn.kit.session, DB).unwrap();
    assert_eq!(a.conn.kit.clock.get(), before);
}

#[test]
fn a_statement_that_waits_for_its_own_change_gives_back_its_older_version() {
    let (mut a, _, _) = two();
    let core = CoreLeases::new(a.leases.clone(), a.host.clone());
    a.leases.start(&mut a.conn.kit.session);
    a.acquire();
    a.change();
    a.conn.commit();
    let s = &mut a.conn.kit.session;
    assert!(!core.all_newest(s, DB).unwrap().0);
    core.leave(s, DB).unwrap();
    assert!(core.all_newest(s, DB).unwrap().0);
}

/// A session that ends in the middle of a statement ends nothing: its core would renew its lease for ever, and a change in
/// another node would wait for it.
#[test]
fn a_session_that_is_gone_holds_back_no_change_of_another_core() {
    let (cluster, peers) = (TestCluster::new(), Nodes::new());
    let mut a = Core::new(&cluster, peers.at(0), 1 << 16);
    let mut b = Core::new(&cluster, peers.at(1), 2 << 16);
    let core = Rc::new(CoreLeases::new(b.leases.clone(), b.host.clone()));
    attach(&mut b.conn.kit.session, core.clone());
    core.start(&mut b.conn.kit.session);
    b.acquire();
    a.change();
    a.conn.commit();
    let gone = std::mem::replace(&mut b.conn, Conn::new(&cluster));
    drop(gone);
    core.told(&mut b.conn.kit.session, DB, 1).unwrap();
    let before = a.conn.kit.clock.get();
    a.leases.wait_for_committed(&mut a.conn.kit.session, DB).unwrap();
    assert_eq!(a.conn.kit.clock.get(), before);
}

#[test]
fn a_change_waits_no_longer_than_lock_timeout() {
    let (mut a, mut b, _) = two();
    b.leases.start(&mut b.conn.kit.session);
    b.acquire();
    a.change();
    a.conn.commit();
    let before = a.conn.kit.clock.get();
    a.conn.kit.session.guc.set("lock_timeout", "200");
    let e = a.leases.change(&mut a.conn.kit.session, DB).unwrap_err();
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

/// It waits for who reads at an older snapshot, and meanwhile the locks of the session have to say that they go on.
#[test]
fn an_index_built_concurrently_keeps_the_advisory_locks_of_its_session() {
    const SECOND: i64 = 1_000_000;
    let mut one = Client::new();
    let (mut open, mut other) = (one.another(), one.another());
    one.send("create table t (a int)");
    one.send("select pg_advisory_lock(7)");
    open.send("begin isolation level repeatable read");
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
