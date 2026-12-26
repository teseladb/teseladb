//! What a node knows of its sessions, and what the nodes ask each other about theirs: to cancel a statement, the
//! numbers of the transactions in course, the snapshots left for others, how many connections there are and what each
//! one does (036 FR-009, FR-010, FR-011). It has no socket and no lock: the server puts a [`Sessions`] behind one and
//! carries the messages.

pub mod activity;
pub mod alone;
pub mod databases;
pub mod found;
pub mod freeing;
pub mod leases;
mod lock_message;
pub(crate) mod message;
pub mod queue;
pub mod shared;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
mod waits;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_rel_catalog::lease::{MAX_SKEW, Notices, TTL};
use teseladb_rel_catalog::namespace::Round;
use teseladb_rel_core::services::SchemaSeen;
use teseladb_rel_core::{HashMap, Oid, Session, SqlError, SqlResult};
use teseladb_rel_ext::stat_statements::Reset;
pub use teseladb_rel_ext::stat_statements::Statements;
use teseladb_rel_txn::deadlock::{Blocker, SessionView, Wait};
use teseladb_rel_txn::locks::Object;
use teseladb_rel_txn::locks::node::{Blocked, NodeAsk, NodeLocks, Owner};
use teseladb_rel_txn::snapshot::Exported;
use teseladb_rel_txn::xid::table::{XidReport, XidTable};
use teseladb_sqlwire::rel::cancel::{BackendId, CancelKey};

use crate::channel::Stop;
use crate::crew::Terms;
pub use crate::logical::sender::status::{Sending, Stage};
pub use crate::logical::workers::{Applying, Work};
use crate::start::Of;
use crate::stat::meter::{Meter, Meters};
use crate::stat::table::{self, Counted, StatAsk, StatTable};

/// What a session is doing (`pg_stat_activity`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    /// It is coming in.
    #[default]
    Starting = 1,
    /// It waits for the client.
    Idle = 2,
    /// It runs a statement.
    Running = 3,
    /// It waits for the client in a transaction.
    IdleInTransaction = 4,
    /// It runs a function by its number.
    FastPath = 5,
    /// It waits for the client in a transaction that failed.
    IdleInTransactionAborted = 6,
    /// It does not say.
    Disabled = 7,
}

/// The encryption of a connection (`pg_stat_ssl`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Encryption {
    /// The version of the protocol.
    pub version: String,
    /// The cipher.
    pub cipher: String,
    /// The bits of its key.
    pub bits: i32,
    /// The name of the certificate of the client, its number and who signed it; empty without one.
    pub client: [String; 3],
}

/// What a session tells the others about itself. The times are microseconds since 2000, 0 for none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// Its number.
    pub backend: i32,
    /// Its database, invalid before it has one.
    pub database: Oid,
    /// Its role, invalid before it has one.
    pub user: Oid,
    /// `application_name`.
    pub application: String,
    /// What it does.
    pub state: State,
    /// The statement in course, or the last one.
    pub query: String,
    /// The number of the statement, 0 for none.
    pub query_id: i64,
    /// What it waits for: the kind and the name.
    pub wait: Option<(String, String)>,
    /// When it came in, and when its transaction, its statement and its state began.
    pub started: i64,
    /// When its transaction began.
    pub transaction: i64,
    /// When its statement began.
    pub statement: i64,
    /// When its state changed.
    pub changed: i64,
    /// The address of the client.
    pub address: Option<core::net::SocketAddr>,
    /// Its encryption.
    pub encryption: Option<Encryption>,
    /// The number of its transaction, 0 without one.
    pub xid: u64,
    /// The first transaction that its snapshot does not see ended, 0 without one.
    pub xmin: u64,
    /// How many transactions it has had, with the one in course.
    pub transactions: u32,
    /// Whether it may go on reading at the snapshot it has.
    pub reads: bool,
    /// The mark of the first snapshot of its transaction, as far back as it can read; [`activity::TAKING`] while it takes it.
    pub reads_from: Option<Hlc>,
    /// What it is: a client, or a sender of changes.
    pub kind: Kind,
    /// The session whose statement it works for, 0 for none.
    pub leader: i32,
    /// How far the command it runs is, for those that say it.
    pub progress: Option<Progress>,
    /// How far a sender is.
    pub sending: Option<Sending>,
    /// How far a worker of a subscription is.
    pub applying: Option<Applying>,
    /// What it counted and its node has not added yet. It does not leave the node.
    pub counted: Counted,
    /// The statements it ran and its node has not added yet, and how many the node may keep. They do not leave the node.
    pub statements: Option<(Statements, usize)>,
    /// The name of its database and what it did there that its node has not added yet. It does not leave the node.
    pub meter: Option<Box<(String, Meter)>>,
}

/// The commands that say how far they are, by the number of the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(missing_docs)]
pub enum Command {
    Vacuum = 1,
    Analyze = 2,
    CreateIndex = 3,
    BaseBackup = 4,
    Copy = 5,
    Repack = 6,
}

/// How many numbers a command says of itself.
pub const PROGRESS: usize = 20;

/// How far a command is (`pg_stat_progress_*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    /// The command.
    pub command: Command,
    /// The table it works on.
    pub target: Oid,
    /// Its numbers, whose sense is of each command.
    pub values: [i64; PROGRESS],
}

/// What a session is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// It serves a client.
    #[default]
    Client = 1,
    /// It sends changes.
    Sender = 2,
    /// It applies the changes of a subscription.
    Applier = 3,
    /// It works for the statement of another session.
    Parallel = 4,
}

impl Kind {
    /// What `pg_stat_activity` calls it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::Client => "client backend",
            Kind::Sender => "walsender",
            Kind::Applier => "logical replication apply worker",
            Kind::Parallel => "parallel worker",
        }
    }
}

/// How a node reaches one of its sessions, from any thread.
pub trait Reach {
    /// Asks it to stop what it does.
    fn stop(&self, why: Stop);
    /// One of those it waits for ended or released a lock: it looks again now and not when its pause is over.
    fn look_again(&self) {}
    /// Where it tells the versions of the schemas it works at. By default it does not.
    fn schema(&self) -> Option<Rc<dyn SchemaSeen>> {
        None
    }
}

/// What a node asks of another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// To cancel the statement of the connection of a key, as a client asks.
    Cancel(CancelKey),
    /// To stop a session, as another one asks.
    Stop(i32, Stop),
    /// The numbers of its transactions at a mark.
    Running(Hlc),
    /// A snapshot one of its sessions left.
    Exported(String),
    /// To doubt its leases of the schema of a database that are older than a version, which is about to be the committed one.
    Changing(Oid, u64),
    /// To give back those that nobody uses of them, and the others as their statements end: the version is the committed one,
    /// and a session waits for them.
    Changed(Oid, u64),
    /// What it was told of so. A node of this number asks it, which is there again.
    Told(u64),
    /// To look at the notifications of a database: its queue ends at a place.
    Notified(Oid, u64),
    /// Which of its sessions listens to the notifications of a database from further back.
    Listening(Oid),
    /// How many connections it has of a role or to a database.
    Count(Of),
    /// What its sessions do, of one of them or of all.
    Activity(Option<i32>),
    /// To do something with its locks of the tables.
    Lock(NodeAsk),
    /// The locks of the tables it has.
    Locks,
    /// Those of them that every node has.
    Strong,
    /// What its sessions wait for.
    Waits,
    /// To note that a transaction of a number ended at a mark, if the number is of this node.
    Ended(u64, Hlc),
    /// To read the settings of the cluster again.
    Reload,
    /// To do something with what it has counted.
    Stats(StatAsk),
    /// The statements it has counted, after it forgets something of them.
    Statements(Option<Reset>),
    /// Its clock.
    Clock,
    /// The last of its transactions that committed.
    LastCommit,
    /// To look at the subscriptions, as they changed. The worker of this one, if it is valid, can start at once.
    Subscriptions(Oid),
    /// To say when some end that its sessions or its transactions are, as another node has sessions that wait for them.
    Watch(Vec<Blocker>),
    /// To wake its sessions that wait for some that ended.
    Over(Vec<Blocker>),
    /// To start sessions that work for the statement of one of another node, up to a number of them.
    Hire(Terms, usize),
    /// To leave in its boxes what comes from a shard of another node: the numbers of the lane and of the piece, and its bytes.
    Boxes {
        /// The node and the shard.
        from: (u64, u32),
        /// The lane and the piece.
        at: (u64, u64),
        /// What it has.
        bytes: Vec<u8>,
    },
}

/// What a node answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Whether it had what was asked for.
    Found(bool),
    /// The numbers.
    Running(XidReport),
    /// The snapshot, if it has it.
    Exported(Option<Exported>),
    /// How many.
    Count(i64),
    /// What the sessions do.
    Activity(Vec<Activity>),
    /// Its place in the queue and its number.
    Listening(Option<(u64, i32)>),
    /// Who is in the way of the lock.
    Blocked(Vec<Blocked>),
    /// What is locked, by whom and how.
    Locks(Vec<(Object, Owner, u8)>),
    /// What a node that starts has to do with its own locks to have those of every node.
    Strong(Vec<NodeAsk>),
    /// The sessions with what each one waits for.
    Waits(Vec<SessionView>),
    /// What it has counted.
    Stats(Counted),
    /// The statements it has counted.
    Statements(Statements),
    /// A mark above those it gave.
    Clock(Hlc),
    /// The number of the transaction and its mark, if there is one since the node started.
    LastCommit(Option<(u64, Hlc)>),
    /// The boxes of the sessions it started, or those that are not there.
    Boxes(Vec<u64>),
    /// Whether it heard of every change of a schema, and the newest version it was told of for each database.
    Told(bool, Vec<(Oid, u64)>),
}

/// The other nodes, as a session asks them.
pub trait Peers {
    /// Asks every node, this one too, and gives the answers of those that are alive.
    ///
    /// # Errors
    ///
    /// The statement was cancelled while it waited, or a node that is alive did not answer.
    fn ask(&self, ask: &Ask) -> SqlResult<Vec<Answer>>;
    /// Tells every node, this one before it returns, something nobody waits for.
    fn tell(&self, ask: &Ask);
    /// What this node was told of the changes of the schema of a database.
    fn changes(&self, database: Oid) -> Notices;
    /// The furthest place of the queue of the notifications of a database that this node was told of.
    fn notified(&self, database: Oid) -> u64;
    /// Notes in this node that a session listens to the notifications of a database from a place on, or that it does no
    /// more.
    fn hear(&self, database: Oid, backend: i32, from: Option<u64>);
    /// Changes what a session of this node tells of itself.
    fn note(&self, backend: i32, change: &mut dyn FnMut(&mut Activity));
    /// What tells the sessions of this node from those of another with the same numbers ([`BackendId::round`]).
    fn round(&self) -> u64;
    /// Where a session of this node tells the versions of the schemas it works at. By default nobody reads them.
    fn schema_of(&self, _backend: i32) -> Option<Rc<dyn SchemaSeen>> {
        None
    }
    /// How many times this node was told to look at the subscriptions, and those whose worker can start at once since it
    /// had been told so many times. By default nobody tells.
    fn woken(&self, _since: u64) -> (u64, Vec<Oid>) {
        (0, Vec::new())
    }
    /// Starts a worker of a subscription in this node; whether it could. By default a node has none.
    fn start(&self, _job: &crate::logical::workers::Job) -> bool {
        false
    }
}

/// The slot of the other nodes.
#[derive(Default)]
struct Slot(Option<Rc<dyn Peers>>);

/// Gives a session its nodes.
pub fn attach(s: &mut Session, peers: Rc<dyn Peers>) {
    s.slot::<Round>().0 = peers.round();
    s.slot::<Slot>().0 = Some(peers);
}

/// The nodes of a session.
///
/// # Errors
///
/// Nobody gave them.
pub fn peers(s: &mut Session) -> SqlResult<Rc<dyn Peers>> {
    s.slot::<Slot>().0.clone().ok_or_else(|| SqlError::internal("the session has no nodes"))
}

/// The bits of the number of a session that are of its node, above those of its place in it. The highest one of all is of
/// the prepared transactions.
const NODE_MASK: u64 = 0x7fff;
const NUMBER_BITS: u32 = 48;

/// A session of the node.
struct Entry<R> {
    key: CancelKey,
    /// A number that no other session of the cluster has or had, unlike that of the key.
    number: u64,
    activity: Activity,
    waits: Option<Wait>,
    reach: R,
}

/// The sessions of a node and what they leave for others.
pub struct Sessions<R> {
    node: u64,
    next: u64,
    entries: BTreeMap<i32, Entry<R>>,
    /// The numbers of the transactions the node gave.
    pub xids: XidTable,
    /// The locks of the tables the node knows of.
    pub locks: NodeLocks,
    /// What the node has counted.
    pub stats: StatTable,
    /// The statements it has counted.
    pub statements: Statements,
    /// What it did since it started, for `/metrics`.
    meters: Meters,
    exported: BTreeMap<String, (i32, Exported)>,
    exports: u64,
    changing: HashMap<Oid, Notices>,
    /// Since when it hears of every change of a schema, if it does.
    hears: Option<i64>,
    /// Since when it asks the others which ones it missed.
    asks: Option<i64>,
    notified: HashMap<Oid, u64>,
    listening: BTreeMap<(Oid, i32), u64>,
    reloads: u64,
    last_commit: Option<(u64, Hlc)>,
    woken: u64,
    /// Those of this node that sessions of others wait for.
    watched: BTreeSet<Blocker>,
    /// Those of them that ended and the other nodes were not told of.
    over: Vec<Blocker>,
    /// How many of its sessions wait for others.
    waiters: usize,
    at_once: BTreeMap<Oid, u64>,
}

impl<R: Reach> Sessions<R> {
    /// The sessions of a node that starts now: `first` is a number that grows from one start to the next, so that a
    /// backend does not take the number of one from before.
    pub fn new(node: u64, first: u64) -> Sessions<R> {
        Sessions {
            node,
            next: first,
            entries: BTreeMap::new(),
            xids: XidTable::default(),
            locks: NodeLocks::default(),
            stats: StatTable::default(),
            statements: Statements::new(0),
            meters: Meters::default(),
            exported: BTreeMap::new(),
            exports: 0,
            changing: HashMap::default(),
            hears: Some(0),
            asks: None,
            notified: HashMap::default(),
            listening: BTreeMap::new(),
            reloads: 0,
            last_commit: None,
            woken: 0,
            at_once: BTreeMap::new(),
            watched: BTreeSet::new(),
            over: Vec::new(),
            waiters: 0,
        }
    }

    /// A session comes in: its key, once the version of its protocol is known.
    pub fn enter(&mut self, protocol: u32, random: [u8; 32], reach: R) -> CancelKey {
        let (backend, number) = loop {
            let (id, number) = (BackendId::new(self.node, self.next), self.next);
            self.next = self.next.wrapping_add(1);
            if !self.entries.contains_key(&id.0) {
                break (id, number);
            }
        };
        let number = ((self.node & NODE_MASK) << NUMBER_BITS) | (number & ((1 << NUMBER_BITS) - 1));
        let key = CancelKey::new(backend, protocol, random);
        let activity = Activity { backend: backend.0, ..Activity::default() };
        let entry = Entry { key: key.clone(), number, activity, waits: None, reach };
        self.entries.insert(backend.0, entry);
        key
    }

    /// What tells its sessions from those of another node with the same numbers ([`BackendId::round`]).
    #[must_use]
    pub fn round(&self) -> u64 {
        BackendId::round(self.node)
    }

    /// The number of a session that no other of the cluster has or had.
    #[must_use]
    pub fn number(&self, backend: i32) -> Option<u64> {
        self.entries.get(&backend).map(|e| e.number)
    }

    /// Where a session of this node tells the versions of the schemas it works at.
    #[must_use]
    pub fn schema_of(&self, backend: i32) -> Option<Rc<dyn SchemaSeen>> {
        self.entries.get(&backend).and_then(|e| e.reach.schema())
    }

    /// How to reach a session of this node.
    #[must_use]
    pub fn reach(&self, backend: i32) -> Option<&R> {
        self.entries.get(&backend).map(|e| &e.reach)
    }

    /// What a session of this node tells of itself.
    #[must_use]
    pub fn activity(&self, backend: i32) -> Option<&Activity> {
        self.entries.get(&backend).map(|e| &e.activity)
    }

    /// Says what a session waits for, at a moment in milliseconds of the clock.
    pub fn waiting(&mut self, backend: i32, waits: Option<Wait>, now_ms: u64) {
        let Some(entry) = self.entries.get_mut(&backend) else { return };
        let event = |w: &Wait| ("Lock".to_owned(), w.object.kind().to_owned());
        entry.activity.wait = waits.as_ref().map(event);
        let ends = waits.is_none();
        self.waiters += usize::from(!ends);
        let before = std::mem::replace(&mut entry.waits, waits);
        self.waiters -= usize::from(before.is_some());
        if let Some(before) = before.filter(|_| ends) {
            self.meters.waited(now_ms.saturating_sub(before.since_ms));
        }
    }

    /// What the sessions do and did since the node started, as `/metrics` writes it.
    #[must_use]
    pub fn metrics(&self) -> String {
        self.meters.render(self.entries.values().map(|e| &e.activity))
    }

    /// A session goes, with the snapshots it left and its locks of the tables of this node.
    pub fn leave(&mut self, backend: i32) {
        if let Some(entry) = self.entries.remove(&backend) {
            self.waiters -= usize::from(entry.waits.is_some());
            self.lock(NodeAsk::LeaveAll { session: entry.number }, 0);
        }
        self.stats.leave(backend);
        self.exported.retain(|_, (owner, _)| *owner != backend);
        self.listening.retain(|(_, b), _| *b != backend);
    }

    /// A transaction of the node committed.
    pub fn committed(&mut self, xid: u64, at: Hlc) {
        if self.last_commit.is_none_or(|(_, before)| before < at) {
            self.last_commit = Some((xid, at));
        }
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Changes what a session tells of itself. The ones that do the work of the node itself are not among those there are,
    /// and what they count is of the node all the same.
    pub fn note(&mut self, backend: i32, change: impl FnOnce(&mut Activity)) {
        let Some(entry) = self.entries.get_mut(&backend) else {
            let mut own = Activity::default();
            change(&mut own);
            own.counted.retain(|(key, _)| key.kind != table::Kind::Backend);
            self.stats.add(own.counted);
            return;
        };
        let transaction = |a: &Activity| (a.transaction != 0).then_some(a.transactions);
        let before = transaction(&entry.activity);
        change(&mut entry.activity);
        self.stats.add(std::mem::take(&mut entry.activity.counted));
        if let Some((ran, max)) = entry.activity.statements.take() {
            self.statements.absorb(ran, max);
        }
        if let Some(did) = entry.activity.meter.take() {
            self.meters.add(entry.activity.database, *did);
        }
        if before.is_some() && transaction(&entry.activity) != before {
            let session = entry.number;
            self.let_go(Blocker::Session(session));
        }
    }

    /// Does something with the locks of this node and gives who is in the way.
    pub fn lock(&mut self, ask: NodeAsk, now_ms: u64) -> Vec<Blocked> {
        let releases = match &ask {
            NodeAsk::Leave { session, .. }
            | NodeAsk::LeaveTables { session }
            | NodeAsk::LeaveAll { session } => Some(Blocker::Session(*session)),
            NodeAsk::LeaveTxn { txn } => Blocker::of(*txn),
            _ => None,
        };
        let blocked = self.locks.apply(ask, now_ms);
        if let Some(who) = releases {
            self.let_go(who);
        }
        blocked
    }

    /// A transaction with a number of this node ended at a mark: whether it was of this node.
    pub fn end_xid(&mut self, xid: u64, at: Hlc) -> bool {
        let mine = self.xids.is_running(xid);
        if mine {
            self.xids.end(xid, at);
            self.let_go(Blocker::Xid(xid));
        }
        mine
    }

    /// Who may have what others wait for no longer has it.
    fn let_go(&mut self, who: Blocker) {
        self.wake(&[who]);
        if !self.watched.contains(&who) {
            return;
        }
        // One that released a lock and goes on is watched until it ends.
        if !self.goes_on(who) {
            self.watched.remove(&who);
        }
        self.over.push(who);
    }

    /// Whether it is of this node and has not ended.
    fn goes_on(&self, who: Blocker) -> bool {
        match who {
            Blocker::Xid(xid) => self.xids.is_running(xid),
            Blocker::Session(session) => {
                self.entries.values().any(|e| e.number == session && e.activity.transaction != 0)
            }
        }
    }

    fn wake(&self, ended: &[Blocker]) {
        if self.waiters == 0 {
            return;
        }
        let waits = |e: &&Entry<R>| {
            e.waits.as_ref().is_some_and(|w| w.on.iter().any(|(b, _)| ended.contains(b)))
        };
        self.entries.values().filter(waits).for_each(|e| e.reach.look_again());
    }

    /// Those that ended or released something and that sessions of other nodes wait for: the node tells them with
    /// [`Ask::Over`].
    pub fn take_over(&mut self) -> Vec<Blocker> {
        std::mem::take(&mut self.over)
    }

    /// Those of a wait that may be of other nodes, which say when they end if they are asked with [`Ask::Watch`].
    #[must_use]
    pub fn elsewhere(&self, wait: &Wait) -> Vec<Blocker> {
        let here = |b: &Blocker| match b {
            Blocker::Xid(xid) => self.xids.is_running(*xid),
            Blocker::Session(session) => session >> NUMBER_BITS == self.node & NODE_MASK,
        };
        wait.on.iter().map(|(b, _)| *b).filter(|b| !here(b)).collect()
    }

    fn watch(&mut self, whom: &[Blocker]) {
        for who in whom {
            if self.goes_on(*who) {
                self.watched.insert(*who);
            }
        }
    }

    /// Asks every session to stop, when the node does.
    pub fn stop_all(&self) {
        self.entries.values().for_each(|e| e.reach.stop(Stop::Terminate));
    }

    /// Leaves a snapshot of a session for others and gives its name.
    pub fn export(&mut self, backend: i32, snapshot: Exported) -> String {
        self.exports += 1;
        let name = format!("{backend:08X}-{:08X}-1", self.exports as u32);
        self.exported.insert(name.clone(), (backend, snapshot));
        name
    }

    /// Forgets a snapshot.
    pub fn forget_export(&mut self, name: &str) {
        self.exported.remove(name);
    }

    /// What the node was told of the changes of the schema of a database.
    #[must_use]
    pub fn changes(&self, database: Oid) -> Notices {
        let told = self.changing.get(&database).copied().unwrap_or_default();
        Notices { since: self.hears, ..told }
    }

    /// The others may have changed a schema without telling this node.
    pub fn misses(&mut self) {
        (self.hears, self.asks) = (None, None);
    }

    /// Whether it hears of every change of a schema.
    #[must_use]
    pub fn hears(&self) -> bool {
        self.hears.is_some()
    }

    /// Takes what the others were told of, once they find this node when they look for whom to tell, and gives what it did
    /// not know. From then on it hears of every change, if one of them does or there is none. Otherwise who told of a
    /// change can be gone while its commit is on its way, and the node waits for longer than any commit lasts: since
    /// `gone`, when the last of those that are not there was for the last time, or since it asks if others start too.
    pub fn learn(&mut self, others: Vec<Answer>, gone: Option<i64>, now: i64) -> Vec<(Oid, u64)> {
        let asks = *self.asks.get_or_insert(now);
        let last = if others.is_empty() { gone } else { Some(asks) };
        let mut hears = last.is_none_or(|last| now >= last + TTL + MAX_SKEW);
        let mut new = Vec::new();
        for answer in others {
            let Answer::Told(all, changes) = answer else { continue };
            hears |= all;
            for (database, version) in changes {
                let told = self.changing.entry(database).or_default();
                if told.version < version {
                    told.add(version);
                    new.push((database, version));
                }
            }
        }
        if hears {
            (self.hears, self.asks) = (Some(now), None);
        }
        new
    }

    /// How many times the node was asked to read the settings of the cluster again.
    #[must_use]
    pub fn reloads(&self) -> u64 {
        self.reloads
    }

    /// Up to where there are notifications of a database that the node was told of.
    #[must_use]
    pub fn notified(&self, database: Oid) -> u64 {
        self.notified.get(&database).copied().unwrap_or(0)
    }

    /// How many times it was told to look at the subscriptions, and those whose worker can start at once since then.
    pub fn woken(&self, since: u64) -> (u64, Vec<Oid>) {
        let later = self.at_once.iter().filter(|(_, at)| **at > since);
        (self.woken, later.map(|(id, _)| *id).collect())
    }

    /// Notes from where a session listens to the notifications of a database, or that it does no more.
    pub fn hear(&mut self, database: Oid, backend: i32, from: Option<u64>) {
        match from {
            Some(from) => self.listening.insert((database, backend), from),
            None => self.listening.remove(&(database, backend)),
        };
    }

    /// The sessions that listen to the notifications of a database.
    pub fn listeners(&self, database: Oid) -> impl Iterator<Item = i32> {
        self.listening.keys().filter(move |(d, _)| *d == database).map(|(_, backend)| *backend)
    }

    fn view(entry: &Entry<R>) -> SessionView {
        let a = &entry.activity;
        SessionView {
            session: entry.number,
            pid: a.backend,
            xid: (a.xid != 0).then_some(a.xid),
            virtual_xid: (a.backend, a.transactions),
            in_transaction: a.transaction != 0,
            wait: entry.waits.clone(),
            schema: entry.reach.schema().map_or_else(Vec::new, |at| at.versions()),
        }
    }

    /// Answers another node, or this one, at a moment in milliseconds.
    pub fn answer(&mut self, ask: &Ask, now_ms: u64) -> Answer {
        match ask {
            Ask::Cancel(key) => {
                let entry = self.entries.get(&key.backend.0).filter(|e| e.key.matches(key));
                Answer::Found(entry.map(|e| e.reach.stop(Stop::Cancel)).is_some())
            }
            Ask::Stop(backend, why) => {
                Answer::Found(self.entries.get(backend).map(|e| e.reach.stop(*why)).is_some())
            }
            Ask::Running(at) => Answer::Running(self.xids.report(*at)),
            Ask::Exported(name) => {
                Answer::Exported(self.exported.get(name).map(|(_, snapshot)| snapshot.clone()))
            }
            Ask::Changing(database, version) => {
                self.changing.entry(*database).or_default().add(*version);
                Answer::Found(true)
            }
            Ask::Changed(database, version) => {
                self.changing.entry(*database).or_default().passed(*version);
                Answer::Found(true)
            }
            Ask::Told(_) => {
                let all = self.changing.iter().map(|(database, told)| (*database, told.version));
                Answer::Told(self.hears(), all.collect())
            }
            Ask::Notified(database, at) => {
                let last = self.notified.entry(*database).or_insert(*at);
                *last = (*last).max(*at);
                Answer::Found(true)
            }
            Ask::Listening(database) => {
                let of_it = self.listening.iter().filter(|((d, _), _)| d == database);
                Answer::Listening(of_it.map(|((_, backend), at)| (*at, *backend)).min())
            }
            Ask::Count(of) => {
                let of_it = |a: &Activity| match of {
                    Of::Role(role) => a.user == *role,
                    Of::Database(database) => a.database == *database,
                };
                let is_client = |a: &Activity| matches!(a.kind, Kind::Client | Kind::Sender);
                let all = self.entries.values().map(|e| &e.activity);
                let count = all.filter(|a| is_client(a) && of_it(a)).count();
                Answer::Count(count as i64)
            }
            Ask::Activity(backend) => {
                let asked = |e: &&Entry<R>| backend.is_none_or(|b| b == e.activity.backend);
                let found = self.entries.values().filter(asked).map(|e| e.activity.clone());
                Answer::Activity(found.collect())
            }
            Ask::Lock(ask) => Answer::Blocked(self.lock(*ask, now_ms)),
            Ask::Locks => Answer::Locks(self.locks.held().collect()),
            Ask::Strong => Answer::Strong(self.locks.strong()),
            Ask::Waits => Answer::Waits(self.entries.values().map(Self::view).collect()),
            Ask::Ended(xid, at) => Answer::Found(self.end_xid(*xid, *at)),
            Ask::Watch(whom) => {
                self.watch(whom);
                Answer::Found(true)
            }
            Ask::Over(whom) => {
                self.wake(whom);
                Answer::Found(true)
            }
            Ask::Reload => {
                self.reloads += 1;
                Answer::Found(true)
            }
            Ask::Stats(ask) => Answer::Stats(self.stats.answer(ask)),
            Ask::Statements(reset) => {
                if let Some(reset) = reset {
                    self.statements.reset(reset);
                }
                Answer::Statements(self.statements.clone())
            }
            Ask::Clock => Answer::Clock(Hlc { physical: now_ms, logical: 0 }),
            // Whoever has the sessions and the boxes answers these.
            Ask::Hire(..) | Ask::Boxes { .. } => Answer::Found(false),
            Ask::LastCommit => Answer::LastCommit(self.last_commit),
            Ask::Subscriptions(at_once) => {
                self.woken += 1;
                if at_once.is_valid() {
                    self.at_once.insert(*at_once, self.woken);
                }
                Answer::Found(true)
            }
        }
    }
}
