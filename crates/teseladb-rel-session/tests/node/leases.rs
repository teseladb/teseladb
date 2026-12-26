//! The leases of the schema, with two cores.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_range::rows::LockMode;
use teseladb_rel_catalog::lease::{Host, Leases, MAX_SKEW, Notices, TTL, Versions};
use teseladb_rel_core::{Oid, states};
use teseladb_rel_session::node::leases::{
    ClusterLeases, CoreLeases, Leased, Seat, attach, clean, next_xid, reserve_xids,
};
use teseladb_rel_session::node::{Ask, Peers};
use teseladb_rel_txn::client::{Client, Put, Waits, Wants};
use teseladb_rel_txn::port::Cluster;

use crate::cluster::TestCluster;
use crate::core::Coming;
use crate::statements::Client as Statements;
use crate::{Conn, DB, Nodes, ROOT};

/// A core with a session in a transaction.
struct Core {
    conn: Conn,
    host: Rc<ClusterLeases>,
    leases: Rc<Leases<ClusterLeases>>,
}

impl Core {
    fn new(cluster: &Rc<TestCluster>, peers: Nodes, holder: u64) -> Core {
        Core::again(cluster, peers, holder, 1)
    }

    /// The core in one of the times that its node ran.
    fn again(cluster: &Rc<TestCluster>, peers: Nodes, holder: u64, run: u64) -> Core {
        let conn = Conn::new(cluster);
        let (source, seat) = (conn.txns.clone(), Seat { holder, run });
        let host = ClusterLeases::new(cluster.clone(), Rc::new(peers), source, seat, ROOT.to_vec());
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
    assert_eq!(peers.changes(DB), Notices { count: 1, version: first + 1, ..Notices::default() });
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
    let (mut a, mut b, peers) = two();
    let core = CoreLeases::new(b.leases.clone(), b.host.clone());
    let of_b = |a: &mut Core| {
        let all = a.host.leases(&mut a.conn.kit.session, DB).unwrap();
        all.iter().filter(|l| l.holder == 2 << 16).map(|l| l.version).collect::<Vec<_>>()
    };
    b.acquire();
    a.change();
    core.told(&mut b.conn.kit.session, &Ask::Changing(DB, 1)).unwrap();
    assert!(of_b(&mut a).is_empty());
    // A statement that comes before the commit leaves a lease of the version that goes away, until someone waits for it.
    b.acquire();
    a.conn.commit();
    core.renew(&mut b.conn.kit.session).unwrap();
    assert_eq!(of_b(&mut a), [0]);
    peers.tell(&Ask::Changed(DB, 1));
    core.told(&mut b.conn.kit.session, &Ask::Changed(DB, 1)).unwrap();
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
    core.told(t, &Ask::Changing(OTHER, 1)).unwrap();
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

/// The versions of the leases of a holder, as the other core sees them.
fn versions_of(a: &mut Core, holder: u64) -> Vec<u64> {
    let all = a.host.leases(&mut a.conn.kit.session, DB).unwrap();
    all.iter().filter(|l| l.holder == holder).map(|l| l.version).collect()
}

/// Its range did not say whether it took it out, and nobody else ever would: a change would wait until it runs out.
#[test]
fn a_lease_that_could_not_be_given_back_is_given_back_later() {
    let (cluster, peers) = (TestCluster::new(), Nodes::new());
    let mut a = Core::new(&cluster, peers.at(0), 1 << 16);
    let mut b = Core::new(&cluster, peers.at(1), 2 << 16);
    let core = CoreLeases::new(b.leases.clone(), b.host.clone());
    b.acquire();
    a.change();
    a.conn.commit();
    cluster.lose_commits((0, 1));
    core.told(&mut b.conn.kit.session, &Ask::Changing(DB, 1)).unwrap_err();
    assert_eq!(versions_of(&mut a, 2 << 16), [0]);
    core.renew(&mut b.conn.kit.session).unwrap();
    assert!(versions_of(&mut a, 2 << 16).is_empty());
}

/// The statement did its work, and may even have committed it.
#[test]
fn a_statement_does_not_fail_because_a_lease_could_not_be_given_back() {
    let (cluster, peers) = (TestCluster::new(), Nodes::new());
    let mut a = Core::new(&cluster, peers.at(0), 1 << 16);
    let mut b = Core::new(&cluster, peers.at(1), 2 << 16);
    let core = CoreLeases::new(b.leases.clone(), b.host.clone());
    b.leases.start(&mut b.conn.kit.session);
    b.acquire();
    a.change();
    a.conn.commit();
    // Another session of the core works at the new version, and only the statement has the old one.
    let mut other = Conn::new(&cluster);
    assert_eq!(b.leases.acquire(&mut other.kit.session, DB).unwrap(), 1);
    cluster.lose_commits((0, 1));
    b.leases.end(&mut b.conn.kit.session);
    assert_eq!(versions_of(&mut a, 2 << 16), [0, 1]);
    core.renew(&mut b.conn.kit.session).unwrap();
    assert_eq!(versions_of(&mut a, 2 << 16), [1]);
}

/// The core writes the lease of the version it has once more, half its life later, and a change commits before it is there.
/// A statement began meanwhile under it: the next change has to wait for it, and its row stays.
#[test]
fn a_change_that_commits_while_a_lease_is_renewed_does_not_leave_a_statement_without_its_own() {
    const MEANWHILE_MS: u64 = 50;
    let (cluster, peers) = (TestCluster::new(), Nodes::new());
    let a = Core::new(&cluster, peers.at(0), 1 << 16);
    let mut b = Core::new(&cluster, peers.at(1), 2 << 16);
    let core = CoreLeases::new(b.leases.clone(), b.host.clone());
    b.acquire();
    let s = &mut b.conn.kit.session;
    s.env().sleep((TTL / 2 + 1).cast_unsigned()).unwrap();
    let statement = Rc::new(RefCell::new(Conn::new(&cluster)));
    statement.borrow().kit.clock.set(b.conn.kit.clock.get());
    a.conn.kit.clock.set(b.conn.kit.clock.get());
    let (leases, long, changer) = (b.leases.clone(), statement.clone(), Rc::new(RefCell::new(a)));
    let other = changer.clone();
    cluster.slow("write", 4 * MEANWHILE_MS);
    cluster.later(MEANWHILE_MS, move || {
        let session = &mut long.borrow_mut().kit.session;
        leases.start(session);
        assert_eq!(leases.acquire(session, DB).unwrap(), 0);
        other.borrow_mut().change();
        other.borrow_mut().conn.commit();
    });
    core.renew(&mut b.conn.kit.session).unwrap();
    let mut a = changer.borrow_mut();
    assert_eq!(a.host.committed(&mut b.conn.kit.session, DB).unwrap(), 1);
    b.leases.check(&mut statement.borrow_mut().kit.session).unwrap();
    assert!(versions_of(&mut a, 2 << 16).contains(&0));
}

/// Who left them is gone, and a change would wait until they run out.
#[test]
fn a_node_that_comes_back_gives_back_the_leases_it_left() {
    let (cluster, peers) = (TestCluster::new(), Nodes::new());
    let mut a = Core::new(&cluster, peers.at(0), 1 << 16);
    let mut gone = Core::new(&cluster, peers.at(1), 2 << 16);
    gone.acquire();
    let mut back = Core::again(&cluster, peers.at(1), 2 << 16, 2);
    back.acquire();
    a.acquire();
    assert_eq!(versions_of(&mut a, 2 << 16), [0, 0]);
    let shared: Rc<dyn Cluster> = cluster.clone();
    clean(&shared, ROOT, 2, &|holder| holder == 2 << 16).unwrap();
    assert_eq!(versions_of(&mut a, 2 << 16), [0]);
    back.leases.leave_all(&mut back.conn.kit.session).unwrap();
    assert!(versions_of(&mut a, 2 << 16).is_empty());
    assert_eq!(versions_of(&mut a, 1 << 16), [0]);
}

/// What the node was writing as it fell is in a log, and its rows are there some time after it is back: one that it wrote, and
/// one that it was taking out and stays.
#[test]
fn a_node_that_comes_back_takes_out_what_it_was_writing_as_it_fell() {
    const SOON_MS: u64 = 300;
    let (cluster, peers) = (TestCluster::new(), Nodes::new());
    let mut a = Core::new(&cluster, peers.at(0), 1 << 16);
    let mut gone = Core::new(&cluster, peers.at(1), 2 << 16);
    gone.acquire();
    let row = |row: u64| {
        let (part, words) = (&[3u8], [2 << 16, 1, row]);
        [ROOT, part, &DB.0.to_be_bytes(), &words.map(u64::to_be_bytes).concat()].concat()
    };
    let write = |key: Vec<u8>, value: Option<Vec<u8>>| {
        let mut client = Client::new(cluster.clone());
        let put = Put { key, value, wants: Wants::Any, mode: LockMode::Update };
        client.write(&[put], &[], Waits::default()).unwrap();
        client
    };
    let lease = [0u64.to_be_bytes(), 1u64.to_be_bytes()].concat();
    let (mut written, mut taken) = (write(row(9), Some(lease)), write(row(1), None));
    assert_eq!(versions_of(&mut a, 2 << 16), [0]);
    cluster.later(SOON_MS, move || {
        written.commit(None, false).unwrap();
        taken.abort().unwrap();
    });
    let shared: Rc<dyn Cluster> = cluster.clone();
    clean(&shared, ROOT, 2, &|holder| holder == 2 << 16).unwrap();
    shared.sleep_ms(2 * SOON_MS).unwrap();
    assert!(versions_of(&mut a, 2 << 16).is_empty());
}

#[test]
fn a_statement_that_waits_for_its_own_change_gives_back_its_older_version() {
    let (mut a, _, _) = two();
    let core = CoreLeases::new(a.leases.clone(), a.host.clone());
    a.leases.start(&mut a.conn.kit.session);
    a.acquire();
    a.change();
    a.conn.commit();
    assert_eq!(versions_of(&mut a, 1 << 16), [0]);
    let before = a.conn.kit.clock.get();
    core.wait_for_committed(&mut a.conn.kit.session, DB).unwrap();
    assert_eq!(a.conn.kit.clock.get(), before);
    assert_eq!(a.acquire(), 1);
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
    core.told(&mut b.conn.kit.session, &Ask::Changing(DB, 1)).unwrap();
    let before = a.conn.kit.clock.get();
    a.leases.wait_for_committed(&mut a.conn.kit.session, DB).unwrap();
    assert_eq!(a.conn.kit.clock.get(), before);
}

/// Its core has nothing newer when it ends, and nobody uses what it has: the next change does not wait until that runs out.
#[test]
fn a_statement_that_ends_after_a_change_holds_back_none_that_comes_later() {
    /// How long a look at the leases lasts for the cluster, while the session sleeps some more.
    const LOOKS: u64 = 40;
    let (cluster, peers) = (TestCluster::new(), Nodes::new());
    let mut a = Core::new(&cluster, peers.at(0), 1 << 16);
    let mut b = Core::new(&cluster, peers.at(1), 2 << 16);
    let core = Rc::new(CoreLeases::new(b.leases.clone(), b.host.clone()));
    let mut long = Conn::new(&cluster);
    b.leases.start(&mut long.kit.session);
    assert_eq!(b.leases.acquire(&mut long.kit.session, DB).unwrap(), 0);
    a.change();
    core.told(&mut b.conn.kit.session, &Ask::Changing(DB, 1)).unwrap();
    a.conn.commit();
    core.renew(&mut b.conn.kit.session).unwrap();
    b.leases.end(&mut long.kit.session);
    let node = Rc::new(RefCell::new(b));
    for n in 1..=3 {
        let (core, node) = (core.clone(), node.clone());
        cluster.later(n * LOOKS, move || {
            core.renew(&mut node.borrow_mut().conn.kit.session).unwrap();
        });
    }
    let before = a.conn.kit.clock.get();
    a.change();
    let waited = a.conn.kit.clock.get() - before;
    assert!(waited < 5_000_000, "it waited for {} ms", waited / 1_000);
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
    a.host.lease(&mut a.conn.kit.session, DB, 1, expiry).unwrap();
    b.host.lease(&mut b.conn.kit.session, DB, 1, expiry + 1).unwrap();
    b.host.lease(&mut b.conn.kit.session, Oid(6), 2, expiry).unwrap();
    let held = |c: &mut Core| {
        let all = c.host.leases(&mut c.conn.kit.session, DB).unwrap();
        all.iter().map(|l| (l.holder, l.version, l.expiry)).collect::<Vec<_>>()
    };
    assert_eq!(held(&mut a), [(1 << 16, 0, expiry), (2 << 16, 0, expiry + 1)]);
    a.host.release(&mut a.conn.kit.session, DB, 1).unwrap();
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
    let mut one = Statements::new();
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
