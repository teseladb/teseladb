//! What the sessions of several nodes share, over the ranges of a cluster in memory (036 FR-007, FR-009).

mod absent_types;
mod allocations;
mod applied;
mod applying;
mod asking;
mod attached;
mod batched;
mod batched_conflicts;
mod bitmaps;
mod bytes;
mod changes;
#[path = "../../../teseladb-rel-txn/tests/cluster/mod.rs"]
mod cluster;
mod connecting;
mod copying;
mod core;
mod cursors;
mod databases;
mod events;
mod extensions;
mod failed_blocks;
mod files;
mod founding;
mod freeing;
mod generated;
mod kept_indexes;
mod leases;
mod limits;
mod log_entries;
mod logging;
mod lost_updates;
mod methods;
mod networks;
mod orders;
mod overlaps;
mod places;
mod planning;
mod plans;
mod prepared;
mod queue;
mod remote;
mod repeated;
mod replication;
mod requests;
mod rows_there;
mod rules;
mod search;
mod sender;
mod servers;
mod serving;
mod shared;
mod statements;
mod stats;
mod subscription;
mod tables;
mod together;
mod transactions;
mod two_phase;
mod types;
mod waiting;
mod work;
mod workers;

use std::cell::RefCell;
use std::rc::Rc;

use cluster::TestCluster;
use teseladb_rel_catalog::lease::Notices;
use teseladb_rel_core::services::{Isolation, SchemaSeen};
use teseladb_rel_core::session::Services;
use teseladb_rel_core::{Oid, SqlResult, Txn};
use teseladb_rel_session::channel::Stop;
use teseladb_rel_session::logical::workers::Job;
use teseladb_rel_session::node::{Activity, Answer, Ask, Peers, Reach, Sessions};
use teseladb_rel_testkit::Kit;
use teseladb_rel_txn::service::Txns;

const DB: Oid = Oid(5);
/// The ranges of the cluster in memory start here.
const ROOT: &[u8] = b"\x01";

/// Nobody stops these sessions, which tell the versions of the schemas they work at.
#[derive(Clone, Default)]
pub struct Deaf(Rc<RefCell<Vec<(Oid, u64)>>>);

impl Reach for Deaf {
    fn stop(&self, _: Stop) {}

    fn schema(&self) -> Option<Rc<dyn SchemaSeen>> {
        Some(Rc::new(self.clone()))
    }
}

impl SchemaSeen for Deaf {
    fn add(&self, database: Oid, version: u64) {
        self.0.borrow_mut().push((database, version));
    }

    fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    fn versions(&self) -> Vec<(Oid, u64)> {
        self.0.borrow().clone()
    }
}

/// The nodes, and which of them this one is.
#[derive(Clone)]
pub struct Nodes(
    pub Rc<Vec<RefCell<Sessions<Deaf>>>>,
    pub usize,
    /// The workers it was asked to start.
    pub Rc<RefCell<Vec<Job>>>,
);

impl Nodes {
    fn new() -> Nodes {
        let nodes = (0..3).map(|n| RefCell::new(Sessions::new(n, 0))).collect();
        Nodes(Rc::new(nodes), 0, Rc::default())
    }

    /// The text of `/metrics` of this node.
    pub fn metrics(&self) -> String {
        self.0[self.1].borrow().metrics()
    }

    fn at(&self, node: usize) -> Nodes {
        Nodes(self.0.clone(), node, self.2.clone())
    }
}

impl Peers for Nodes {
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>> {
        Ok(self.0.iter().map(|n| n.borrow_mut().answer(ask, 0)).collect())
    }

    fn tell(&self, ask: &Ask) {
        self.0.iter().for_each(|n| drop(n.borrow_mut().answer(ask, 0)));
    }

    fn changes(&self, database: Oid) -> Notices {
        self.0[self.1].borrow().changes(database)
    }

    fn notified(&self, database: Oid) -> u64 {
        self.0[self.1].borrow().notified(database)
    }
    fn woken(&self, since: u64) -> (u64, Vec<Oid>) {
        self.0[self.1].borrow().woken(since)
    }

    fn start(&self, job: &Job) -> bool {
        self.2.borrow_mut().push(job.clone());
        true
    }

    fn hear(&self, database: Oid, backend: i32, from: Option<u64>) {
        self.0[self.1].borrow_mut().hear(database, backend, from);
    }

    fn round(&self) -> u64 {
        self.0[self.1].borrow().round()
    }

    fn schema_of(&self, backend: i32) -> Option<Rc<dyn SchemaSeen>> {
        self.0[self.1].borrow().schema_of(backend)
    }

    fn note(&self, backend: i32, change: &mut dyn FnMut(&mut Activity)) {
        self.0[self.1].borrow_mut().note(backend, change);
    }
}

/// A session in a transaction.
pub struct Conn {
    /// The session.
    pub kit: Kit,
    /// Its transactions.
    pub txns: Rc<Txns>,
}

impl Conn {
    fn new(cluster: &Rc<TestCluster>) -> Conn {
        let txns = Rc::new(Txns::new(cluster.clone()));
        let txn: Rc<dyn Txn> = txns.clone();
        let kit = Kit::with(&[], |services| Services { txn, ..services });
        let mut conn = Conn { kit, txns };
        conn.begin();
        conn
    }

    fn begin(&mut self) {
        let txns = self.txns.clone();
        txns.begin(&mut self.kit.session, Isolation::ReadCommitted, false, false).unwrap();
    }

    fn commit(&mut self) {
        let txns = self.txns.clone();
        txns.commit(&mut self.kit.session).unwrap();
        self.begin();
    }

    fn rollback(&mut self) {
        let txns = self.txns.clone();
        txns.rollback(&mut self.kit.session).unwrap();
        self.begin();
    }
}
