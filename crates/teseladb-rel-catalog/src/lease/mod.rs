//! The lease of a version of the schema (031 FR-003, contracts/schema-lease.md). `spec/tla/SchemaLease.tla` is its model,
//! and `spec/tla/LeaseRows.tla` that of the rows the leases are written in.
//!
//! Each core of a node holds leases of its own. A statement runs at the newest version its core has a lease of. A change
//! of the schema commits version `v + 1` once no lease of a version older than `v` is worth anything. The statements that
//! use a table that changes are held back by its lock. What is kept in ranges and what goes between nodes is of a `Host`.
//!
//! Every lease has a row of its own, so that to give one back touches no other. A row that nobody uses is taken out until
//! its range says that it is not there.

mod held;
mod memory;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::services::SchemaInUse;
use teseladb_rel_core::{HashMap, Oid, Session, SqlError, SqlResult, states};

use crate::oid_alloc::OidBlock;

use held::{Held, Own};
pub use memory::MemoryHost;

/// How long a lease lasts, in microseconds.
pub const TTL: i64 = 60_000_000;
/// How far apart the clocks of two nodes can be.
pub const MAX_SKEW: i64 = 250_000;
/// How long a change sleeps before it looks at the leases again.
const POLL: u64 = 5_000;
/// How often whoever waits for the leases of older versions says so again: a node that was out did not hear it.
const WANT_AGAIN: i64 = 1_000_000;

/// A lease as it is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lease {
    /// Who has it.
    pub holder: u64,
    /// The version.
    pub version: u64,
    /// When it ends, by the clock of who has it.
    pub expiry: i64,
}

/// What a core was told of the changes of the schema of a database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notices {
    /// How many times.
    pub count: u64,
    /// The newest version that one of those changes makes. One that is undone never commits it, and the next change makes
    /// the same.
    pub version: u64,
    /// The newest version that it was told is the committed one, by someone who waits for the leases of those before.
    pub committed: u64,
    /// Since when its node hears of every change, by a mark that is another each time. `None` while it can miss one, as
    /// it starts or its link was cut: who changes the schema tells only the nodes that are there.
    pub since: Option<i64>,
}

impl Default for Notices {
    /// What a process that works alone was told of: it misses nothing.
    fn default() -> Notices {
        Notices { count: 0, version: 0, committed: 0, since: Some(0) }
    }
}

impl Notices {
    /// The core is told of a change that makes a version. The notices can come in another order than the changes.
    pub fn add(&mut self, version: u64) {
        self.count += 1;
        self.version = self.version.max(version);
    }

    /// The core is told that a version is the committed one, and that someone waits for the leases of those before.
    pub fn passed(&mut self, version: u64) {
        self.committed = self.committed.max(version);
    }
}

/// What the leases need of the node. The database 0 stands for the catalogs that all of them share.
pub trait Host {
    /// Writes a lease of the committed version in a row of this core and gives the version, which is still the committed
    /// one once the lease is there. The row can be there when it fails.
    fn lease(&self, s: &mut Session, database: Oid, row: u64, expiry: i64) -> SqlResult<u64>;
    /// Writes the lease of a version again in its row, with another end.
    fn renew(
        &self,
        s: &mut Session,
        database: Oid,
        row: u64,
        version: u64,
        expiry: i64,
    ) -> SqlResult<()>;
    /// Waits while something is so because someone works at a version of a database older than one. The host sees how
    /// long it may, and tells the others for whom it waits.
    fn wait_while(
        &self,
        s: &mut Session,
        _older: (Oid, u64),
        still: &mut dyn FnMut(&mut Session) -> SqlResult<bool>,
    ) -> SqlResult<()> {
        while still(s)? {
            s.check()?;
            s.env().sleep(POLL)?;
        }
        Ok(())
    }
    /// Takes out a row of this core, if it is there. It can still be when it fails.
    fn release(&self, s: &mut Session, database: Oid, row: u64) -> SqlResult<()>;
    /// The leases of a database, those of this core too.
    fn leases(&self, s: &mut Session, database: Oid) -> SqlResult<Vec<Lease>>;
    /// The committed version.
    fn committed(&self, s: &mut Session, database: Oid) -> SqlResult<u64>;
    /// Writes version `from + 1` in the transaction of the session. `false` if the committed one is no longer `from`.
    fn advance(&self, s: &mut Session, database: Oid, from: u64) -> SqlResult<bool>;
    /// Tells every holder which version is about to be the committed one, and waits until each one knows or has no lease
    /// left.
    fn notify(&self, s: &mut Session, database: Oid, version: u64) -> SqlResult<()>;
    /// Tells every core which version is the committed one, because someone waits for the leases of those before, and waits
    /// for no answer. One that does not hear it is told again.
    fn want(&self, s: &mut Session, database: Oid, committed: u64);
    /// What this core was told so.
    fn notices(&self, database: Oid) -> Notices;
    /// Reserves some identifiers in a row that no other node gets, and gives the first one.
    fn reserve_oids(&self, s: &mut Session, count: u32) -> SqlResult<u32>;
}

/// The versions as the catalogs use them.
pub trait Versions {
    /// The version the session works at, under a lease that is worth something now.
    fn acquire(&self, s: &mut Session, database: Oid) -> SqlResult<u64>;
    /// The version the statement of the session runs at or, if it did not read the schema yet, the newest one the core
    /// had a lease of; zero if it never had one.
    fn held(&self, s: &mut Session, database: Oid) -> u64;
    /// Prepares the commit of a change of the schema of a database.
    fn change(&self, s: &mut Session, database: Oid) -> SqlResult<()>;
    /// Waits, outside any transaction, until no statement runs at a version of the schema older than the committed one: the
    /// part of `Txn::wait_for_schema` about the leases. The transactions that are open are of who has them. A core that is
    /// idle holds nobody back once its node, told that someone waits, calls `Leases::leave_older`.
    fn wait_for_committed(&self, s: &mut Session, database: Oid) -> SqlResult<()>;
    /// An identifier no node gave before, which can still be in use after the numbers start over.
    fn next_oid(&self, s: &mut Session) -> SqlResult<Oid>;
}

/// The versions the statement of a session runs at.
#[derive(Default)]
struct Pinned {
    active: bool,
}

/// Those versions, which the session lets go of before it waits for another.
fn in_use(s: &mut Session) -> Rc<RefCell<Vec<(Oid, u64)>>> {
    s.slot::<SchemaInUse>().versions.clone()
}

/// The leases of a core.
pub struct Leases<H> {
    host: Rc<H>,
    held: RefCell<HashMap<Oid, Held>>,
    /// The number of the last row.
    rows: Cell<u64>,
    oids: RefCell<OidBlock>,
}

impl<H: Host> Leases<H> {
    /// The leases of a core that has none yet.
    pub fn new(host: Rc<H>) -> Leases<H> {
        Leases { host, held: RefCell::default(), rows: Cell::default(), oids: RefCell::default() }
    }

    /// Looks at or changes what the core knows of a database, if it knows something.
    fn with<T>(&self, database: Oid, f: impl FnOnce(&mut Held) -> T) -> Option<T> {
        self.held.borrow_mut().get_mut(&database).map(f)
    }

    /// The newest version of a database under a lease worth something, if the version is not about to change.
    fn valid(&self, database: Oid, now: i64) -> Option<u64> {
        let held = self.held.borrow();
        let held = held.get(&database)?;
        let Own { version, expiry, .. } = held.last()?;
        // When nobody uses the newest one it goes back, and a longer statement can still have an older one.
        let is_last = version == held.newest && held.is_last(version, self.host.notices(database));
        (expiry > now && is_last).then_some(version)
    }

    /// Asks for a lease of the committed version, or renews it.
    fn ask(&self, s: &mut Session, database: Oid) -> SqlResult<u64> {
        loop {
            s.check()?;
            if let Some(version) = self.ask_once(s, database)? {
                return Ok(version);
            }
        }
    }

    /// The same once: `None` when the lease ended before it was there.
    fn ask_once(&self, s: &mut Session, database: Oid) -> SqlResult<Option<u64>> {
        // Read before asking: a notice that comes meanwhile makes the lease doubtful.
        let notices = self.host.notices(database);
        let expiry = s.env().now() + TTL;
        let row = self.rows.get() + 1;
        self.rows.set(row);
        let written = self.host.lease(s, database, row, expiry);
        let now = s.env().now();
        let mut all = self.held.borrow_mut();
        let held = all.entry(database).or_default();
        let version = match written {
            Ok(version) => version,
            Err(e) => {
                held.lost(row);
                return Err(e);
            }
        };
        held.settle(version, notices, now);
        held.take(row, version, expiry);
        drop(all);
        self.drop_unused(s, database);
        Ok((expiry > s.env().now()).then_some(version))
    }

    /// The newest lease, if it is worth something and of the committed version.
    fn confirmed(&self, s: &mut Session, database: Oid) -> SqlResult<Option<Own>> {
        let last = |now: i64| {
            let own = self.with(database, |held| held.last()).flatten();
            own.filter(|own| own.expiry > now)
        };
        if last(s.env().now()).is_none() {
            return Ok(None);
        }
        let notices = self.host.notices(database);
        let version = self.host.committed(s, database)?;
        let now = s.env().now();
        let own = last(now).filter(|own| own.version == version);
        if own.is_some() {
            self.with(database, |held| held.settle(version, notices, now));
        }
        Ok(own)
    }

    /// The version to work at when there is none that is surely the last: the committed one, under the lease there is of
    /// it or under a new one.
    fn newest(&self, s: &mut Session, database: Oid) -> SqlResult<u64> {
        match self.confirmed(s, database)? {
            Some(own) => Ok(own.version),
            None => self.ask(s, database),
        }
    }

    /// Takes out the rows that nobody uses. What its range does not say that it did stays to be done.
    fn give_back(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        let owed = self.with(database, |held| held.owed()).unwrap_or_default();
        owed.into_iter().try_for_each(|row| {
            self.host.release(s, database, row)?;
            self.with(database, |held| held.paid(row));
            Ok(())
        })
    }

    /// Gives back the leases of older versions no statement runs at.
    fn drop_unused(&self, s: &mut Session, database: Oid) {
        self.with(database, |held| held.let_go(false));
        // The statement goes on: it did its work, or can do it. Who renews the leases gives back what is left.
        let _ = self.give_back(s, database);
    }

    /// The same when someone waits for them, the newest one too if the node was told of a later version. Those in use go as
    /// their statements end.
    pub fn leave_older(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        let committed = self.host.notices(database).committed;
        self.with(database, |held| {
            held.passed(committed);
            held.let_go(false);
        });
        self.give_back(s, database)
    }

    /// Starts a statement: until it ends, the session works at the same versions.
    pub fn start(&self, s: &mut Session) {
        self.unpin(s);
        s.slot::<Pinned>().active = true;
    }

    /// Ends the statement and gives back what only it used.
    pub fn end(&self, s: &mut Session) {
        let versions = s.slot::<SchemaInUse>().take();
        self.exit(&versions);
        s.slot::<Pinned>().active = false;
        versions.into_iter().for_each(|(database, _)| self.drop_unused(s, database));
    }

    /// The statement works at a version from now on. `false` if the core has no lease of it any more: while the statement
    /// asked for it, the core can have been told of a change and have given back what nobody used yet.
    fn pin(&self, s: &mut Session, database: Oid, version: u64) -> bool {
        let is_there = self.with(database, |held| held.enter(version)).unwrap_or(false);
        if is_there {
            s.slot::<SchemaInUse>().add(database, version);
        }
        is_there
    }

    fn unpin(&self, s: &mut Session) {
        let versions = s.slot::<SchemaInUse>().take();
        self.exit(&versions);
    }

    fn exit(&self, versions: &[(Oid, u64)]) {
        for (database, version) in versions {
            self.with(*database, |held| held.exit(*version));
        }
    }

    /// Statements no longer work at some versions. The leases go when the core is told of a change, or when it renews them.
    pub fn free(&self, versions: Vec<(Oid, u64)>) {
        self.exit(&versions);
    }

    /// Whether the versions the statement works at are surely the last ones. A core is told of a change before it commits, so
    /// that who gets a lock of whoever made it knows by then.
    pub fn is_newest(&self, s: &mut Session) -> bool {
        let now = s.env().now();
        in_use(s).borrow().iter().all(|(d, v)| self.valid(*d, now) == Some(*v))
    }

    /// Fails if a lease the statement runs under ended: it can be reading what others already write in another way.
    pub fn check(&self, s: &mut Session) -> SqlResult<()> {
        let now = s.env().now();
        let held = self.held.borrow();
        let ended = |(database, version): &(Oid, u64)| {
            let own = held.get(database).and_then(|held| held.of(*version));
            own.is_none_or(|own| own.expiry <= now)
        };
        if in_use(s).borrow().iter().any(ended) {
            return Err(SqlError::new(
                states::T_R_SERIALIZATION_FAILURE,
                "could not go on because the lease of the schema of the database expired",
            ));
        }
        Ok(())
    }

    /// Renews the leases past half their life; the node calls it from time to time. Those of the versions the statements in
    /// course run at are renewed as they are, however old the version is: a change waits for those statements, and only the
    /// leases of a node that is gone run out. It gives back too what nobody uses any more: what could not be given back
    /// before, and that of a session that ended in the middle of a statement.
    ///
    /// What cannot be done for a database keeps nothing else from being done: the statements of the others go on.
    pub fn renew(&self, s: &mut Session) -> SqlResult<()> {
        self.for_all(|database| {
            let used = self.renew_used(s, database);
            let last = self.renew_last(s, database);
            used.and(last).and(self.leave_older(s, database))
        })
    }

    /// Does something for every database that the core knows something of, and gives the first error.
    fn for_all(&self, act: impl FnMut(Oid) -> SqlResult<()>) -> SqlResult<()> {
        let databases: Vec<Oid> = self.held.borrow().keys().copied().collect();
        databases.into_iter().map(act).fold(Ok(()), Result::and)
    }

    fn renew_used(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        let limit = s.env().now() + TTL / 2;
        let used: Option<Vec<Own>> = self.with(database, |held| held.due(limit).collect());
        let used = used.unwrap_or_default().into_iter();
        used.map(|own| self.extend(s, database, own)).fold(Ok(()), Result::and)
    }

    /// The newest one is renewed if it is still of the committed version. Otherwise the core asks for one that is.
    fn renew_last(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        let limit = s.env().now() + TTL / 2;
        let last = self.with(database, |held| held.last()).flatten();
        if last.is_none_or(|own| own.expiry >= limit) {
            return Ok(());
        }
        match self.confirmed(s, database)? {
            Some(own) => self.extend(s, database, own),
            // One that ended before it was there is asked for again by the next statement.
            None => self.ask_once(s, database).map(drop),
        }
    }

    /// Makes a lease last longer. One that ended stays so: a change may not have waited for it.
    fn extend(&self, s: &mut Session, database: Oid, own: Own) -> SqlResult<()> {
        let (now, Own { row, version, .. }) = (s.env().now(), own);
        if own.expiry <= now || !self.with(database, |held| held.renews(row)).unwrap_or(false) {
            return Ok(());
        }
        let expiry = now + TTL;
        let written = self.host.renew(s, database, row, version, expiry);
        // Written after its end, a change may have gone on before it was there.
        let in_time = written.is_ok() && s.env().now() < own.expiry;
        self.with(database, |held| held.renewed(row, in_time.then_some(expiry)));
        written
    }

    /// Waits until no lease of a version older than `kept`, the committed one, is worth anything. It says so to the cores
    /// that have them: told of a change before it commits, they can have taken one after, or have one in use.
    fn wait(&self, s: &mut Session, database: Oid, kept: u64) -> SqlResult<()> {
        // This core can have some too, and nobody has to tell it.
        self.with(database, |held| held.passed(kept));
        self.drop_unused(s, database);
        let mut again = i64::MIN;
        let mut still = |s: &mut Session| {
            let now = s.env().now();
            let old = |l: &Lease| l.version < kept && l.expiry + MAX_SKEW > now;
            let waits = self.host.leases(s, database)?.iter().any(old);
            if waits && now >= again {
                self.host.want(s, database, kept);
                again = now + WANT_AGAIN;
            }
            Ok(waits)
        };
        self.host.wait_while(s, (database, kept), &mut still)
    }
}

impl<H: Host> Versions for Leases<H> {
    fn acquire(&self, s: &mut Session, database: Oid) -> SqlResult<u64> {
        if let Some((_, version)) = in_use(s).borrow().iter().find(|(d, _)| *d == database) {
            return Ok(*version);
        }
        loop {
            let version = match self.valid(database, s.env().now()) {
                Some(version) => version,
                None => self.newest(s, database)?,
            };
            if !s.slot::<Pinned>().active || self.pin(s, database, version) {
                return Ok(version);
            }
            s.check()?;
        }
    }

    fn held(&self, s: &mut Session, database: Oid) -> u64 {
        if let Some((_, version)) = in_use(s).borrow().iter().find(|(d, _)| *d == database) {
            return *version;
        }
        self.held.borrow().get(&database).map_or(0, |h| h.newest)
    }

    fn change(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        // The session no longer reads the version it replaces, and two changes would wait for each other.
        self.unpin(s);
        loop {
            let from = self.host.committed(s, database)?;
            self.wait(s, database, from)?;
            if self.host.advance(s, database, from)? {
                return self.host.notify(s, database, from + 1);
            }
        }
    }

    fn wait_for_committed(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        // The statement that waits no longer reads what it read before.
        self.unpin(s);
        let committed = self.host.committed(s, database)?;
        self.wait(s, database, committed)
    }

    fn next_oid(&self, s: &mut Session) -> SqlResult<Oid> {
        if let Some(oid) = self.oids.borrow_mut().take() {
            return Ok(oid);
        }
        let first = self.host.reserve_oids(s, OidBlock::SIZE)?;
        let mut block = self.oids.borrow_mut();
        *block = OidBlock::new(first);
        block.take().ok_or_else(|| SqlError::internal("a block of identifiers came empty"))
    }
}

impl<H: Host> Leases<H> {
    /// Gives back every lease of a database no statement runs at. The node calls it when another one asks to change it. What
    /// its range does not say that it took out is given back again by who renews the leases.
    pub fn leave(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        self.with(database, |held| held.let_go(true));
        self.give_back(s, database)
    }

    /// The same for every database. A node that stops calls it once its sessions ended, so that no change of the schema
    /// waits for leases that nobody uses until they run out. One that cannot be given back does not keep the others.
    pub fn leave_all(&self, s: &mut Session) -> SqlResult<()> {
        self.for_all(|database| self.leave(s, database))
    }
}

#[cfg(test)]
mod tests;
