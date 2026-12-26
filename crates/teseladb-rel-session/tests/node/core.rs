//! A whole core over the ranges in memory: the cluster is made once, and its sessions read the catalogs it begins with.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_catalog::bootstrap::{Initial, initial};
use teseladb_rel_catalog::lease::Host;
use teseladb_rel_core::server_file::{ServerFiles, ServerPrograms};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{CacheId, Datum, Oid, SqlError, SqlResult};
use teseladb_rel_session::channel::{Arrived, Moment, Port};
use teseladb_rel_session::encoding::{Encoding, to_client, to_server};
use teseladb_rel_session::node::leases::Seat;
use teseladb_rel_session::wiring::{Core, Place};
use teseladb_sqlwire::rel::frame::Message;

use crate::cluster::TestCluster;
use crate::{Nodes, ROOT};

/// What others do at a turn of a client.
type AtTurn = Rc<dyn Fn(&Mute)>;

/// A client that says nothing.
pub struct Mute {
    now: Cell<i64>,
    /// The next number at random: another one each time, for the identifiers made with them not to repeat.
    random: Cell<u64>,
    backend: i32,
    pub sent: RefCell<Vec<u8>>,
    /// What the client says while a statement runs, and when.
    pub coming: RefCell<VecDeque<(i64, Coming)>>,
    /// What others do while it does not take what it is sent.
    pub when_sent: RefCell<Option<Box<dyn FnOnce()>>>,
    /// The settings of its cluster.
    pub settings: RefCell<Vec<(String, String)>>,
    /// What was left in the log.
    pub logged: RefCell<Vec<String>>,
    /// The context of what was left in the log.
    pub contexts: RefCell<Vec<String>>,
    /// What others do each time it gives them its turn.
    pub at_turn: RefCell<Option<AtTurn>>,
}

/// What comes at a time.
pub enum Coming {
    Message(Message),
    /// Something that others do.
    Run(Box<dyn FnOnce()>),
}

impl Mute {
    pub fn new() -> Rc<Mute> {
        Mute::numbered(1)
    }

    pub fn numbered(backend: i32) -> Rc<Mute> {
        Rc::new(Mute {
            now: Cell::new(1_000_000),
            random: Cell::new(7),
            backend,
            sent: RefCell::default(),
            coming: RefCell::default(),
            when_sent: RefCell::default(),
            settings: RefCell::default(),
            logged: RefCell::default(),
            contexts: RefCell::default(),
            at_turn: RefCell::default(),
        })
    }

    /// Lets some microseconds pass.
    pub fn rest(&self, micros: i64) {
        self.now.set(self.now.get() + micros);
    }
}

impl Port for Mute {
    fn backend(&self) -> i32 {
        self.backend
    }
    fn send(&self, bytes: &mut Vec<u8>) -> SqlResult<()> {
        self.sent.borrow_mut().append(bytes);
        if let Some(run) = self.when_sent.take() {
            run();
        }
        Ok(())
    }
    fn receive(&self) -> SqlResult<Option<Message>> {
        // What others do before the client says something.
        while matches!(self.coming.borrow().front(), Some((_, Coming::Run(_)))) {
            self.sleep(1);
        }
        match self.arrived()? {
            Arrived::Message(message) => Ok(Some(message)),
            _ => Ok(None),
        }
    }
    fn arrived(&self) -> SqlResult<Arrived> {
        let next = self.coming.borrow_mut().pop_front_if(|(at, _)| *at <= self.now.get());
        Ok(match next {
            Some((_, Coming::Message(message))) => Arrived::Message(message),
            Some((_, Coming::Run(run))) => {
                run();
                Arrived::Nothing
            }
            None => Arrived::Nothing,
        })
    }
    fn now(&self) -> i64 {
        self.now.replace(self.now.get() + 1)
    }
    fn random(&self) -> u64 {
        self.random.replace(self.random.get() + 1)
    }
    fn sleep(&self, micros: u64) {
        self.now.set(self.now.get() + micros.cast_signed());
        // What the others do meanwhile.
        loop {
            let due = |(at, what): &mut (i64, Coming)| {
                *at <= self.now.get() && matches!(what, Coming::Run(_))
            };
            let next = self.coming.borrow_mut().pop_front_if(due);
            let Some((_, Coming::Run(run))) = next else { return };
            run();
        }
    }
    fn turn(&self) {
        let run = self.at_turn.borrow().clone();
        if let Some(run) = run {
            run(self);
        }
    }
    fn stack_left(&self) -> usize {
        1 << 20
    }
    fn log(&self, message: &SqlError) {
        self.logged.borrow_mut().push(message.message.to_string());
        self.contexts.borrow_mut().extend(message.fields.context.iter().cloned());
    }
    fn settings(&self, _: Moment) -> Vec<(String, String)> {
        self.settings.borrow().clone()
    }
    fn settings_version(&self) -> u64 {
        0
    }
    fn alter_system(&self, _: Option<&str>, _: Option<&str>) -> SqlResult<()> {
        Ok(())
    }
}

pub fn core(cluster: &Rc<TestCluster>, initial: &Initial) -> Core {
    core_of(cluster, initial, &Nodes::new())
}

/// A core of one of some nodes.
pub fn core_of(cluster: &Rc<TestCluster>, initial: &Initial, nodes: &Nodes) -> Core {
    let place = Place {
        cluster: cluster.clone(),
        peers: Rc::new(nodes.clone()),
        seat: Seat { holder: (nodes.1 as u64 + 1) << 16, run: 1 },
        root: [ROOT, b"~"].concat(),
        files: ServerFiles::default(),
        programs: ServerPrograms::default(),
    };
    Core::new(place, initial).expect("the services")
}

#[test]
fn the_cluster_is_made_once_and_its_sessions_read_its_catalogs() {
    let (cluster, initial) = (TestCluster::new(), initial().expect("the catalogs"));
    let (one, two) = (core(&cluster, &initial), core(&cluster, &initial));
    assert!(one.found(&initial, cluster.clone(), Mute::new()).expect("made"));
    assert!(!two.found(&initial, cluster.clone(), Mute::new()).expect("it is there"));

    let (mut session, _) = two.session(cluster.clone(), Mute::new());
    let s = &mut session;
    assert_eq!(two.leases().host.committed(s, Oid::INVALID).expect("a version"), 1);
    let txn = s.txn();
    txn.begin(s, Isolation::ReadCommitted, false, false).expect("a transaction");
    let name = Datum::text(teseladb_names::rel::PRODUCT_LOWER);
    let database = s.lookup(CacheId::Databaseoid, &[Oid(5).into()]).expect("a lookup");
    let database = database.expect("the database");
    assert_eq!(database.need(2).expect("its name"), &name);
    s.database = Oid(5);
    // The catalog of a database, by an index of several columns, and the columns of one of its relations.
    let row = s.lookup(CacheId::Typenamensp, &[Datum::text("int4"), Oid(11).into()]);
    assert_eq!(row.expect("a lookup").expect("a type").oid(1).expect("its oid"), Oid(23));
    let relation = s.relation(Oid(1259)).expect("a catalog");
    assert_eq!((&*relation.name, relation.desc.attributes.len()), ("pg_class", 34));
    // The conversions of the catalogs, by the number that each encoding has in them.
    for (name, bytes, text) in
        [("latin1", &b"\xe9\xa7"[..], "\u{e9}\u{a7}"), ("sjis", b"\x83\x5ca", "\u{30bd}a")]
    {
        let encoding = Encoding::named(name).expect("an encoding");
        assert_eq!(to_server(s, encoding, bytes).expect("a text"), text);
        assert_eq!(to_client(s, &encoding, text).expect("its bytes"), bytes);
    }
    txn.commit(s).expect("the end");
}
