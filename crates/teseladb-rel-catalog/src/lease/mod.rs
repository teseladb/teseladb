//! The lease of a version of the schema (031 FR-003, contracts/schema-lease.md). `spec/tla/SchemaLease.tla` is its model.
//!
//! Each core of a node holds leases of its own. A statement runs at the newest version its core has a lease of. A change
//! of the schema commits version `v + 1` once no lease of a version older than `v` is worth anything. The statements that
//! use a table that changes are held back by its lock. What is kept in ranges and what goes between nodes is of a `Host`.

mod memory;

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::services::SchemaInUse;
use teseladb_rel_core::{HashMap, Oid, Session, SqlError, SqlResult, states};

use crate::oid_alloc::OidBlock;

pub use memory::MemoryHost;

/// How long a lease lasts, in microseconds.
pub const TTL: i64 = 60_000_000;
/// How far apart the clocks of two nodes can be.
pub const MAX_SKEW: i64 = 250_000;
/// How long a change sleeps before it looks at the leases again.
const POLL: u64 = 5_000;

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
    /// Since when its node hears of every change, by a mark that is another each time. `None` while it can miss one, as
    /// it starts or its link was cut: who changes the schema tells only the nodes that are there.
    pub since: Option<i64>,
}

impl Default for Notices {
    /// What a process that works alone was told of: it misses nothing.
    fn default() -> Notices {
        Notices { count: 0, version: 0, since: Some(0) }
    }
}

impl Notices {
    /// The core is told of a change that makes a version. The notices can come in another order than the changes.
    pub fn add(&mut self, version: u64) {
        self.count += 1;
        self.version = self.version.max(version);
    }
}

/// What the leases need of the node. The database 0 stands for the catalogs that all of them share.
pub trait Host {
    /// Writes a lease of the committed version for this core and gives the version, which is still the committed one once
    /// the lease is there.
    fn lease(&self, s: &mut Session, database: Oid, expiry: i64) -> SqlResult<u64>;
    /// Writes the lease of a version that is in use with another end.
    fn renew(&self, s: &mut Session, database: Oid, version: u64, expiry: i64) -> SqlResult<()>;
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
    /// Gives back a lease.
    fn release(&self, s: &mut Session, database: Oid, version: u64) -> SqlResult<()>;
    /// The leases of a database, those of this core too.
    fn leases(&self, s: &mut Session, database: Oid) -> SqlResult<Vec<Lease>>;
    /// The committed version.
    fn committed(&self, s: &mut Session, database: Oid) -> SqlResult<u64>;
    /// Writes version `from + 1` in the transaction of the session. `false` if the committed one is no longer `from`.
    fn advance(&self, s: &mut Session, database: Oid, from: u64) -> SqlResult<bool>;
    /// Tells every holder which version is about to be the committed one, and waits until each one knows or has no lease
    /// left.
    fn notify(&self, s: &mut Session, database: Oid, version: u64) -> SqlResult<()>;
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
    /// idle holds nobody back once its node, told of the change, calls `Leases::leave`.
    fn wait_for_committed(&self, s: &mut Session, database: Oid) -> SqlResult<()>;
    /// An identifier no node gave before, which can still be in use after the numbers start over.
    fn next_oid(&self, s: &mut Session) -> SqlResult<Oid>;
}

#[derive(Default)]
struct Held {
    /// The newest version there was a lease of.
    newest: u64,
    /// The leases, the newest one at the end, with how many statements run at each.
    leases: Vec<(u64, i64, u32)>,
    /// How many notices there were when the change of the last one was given up: it did not commit in all its time.
    given_up: u64,
    /// The notices there were of a change that was still to commit, and until when it is waited for.
    doubt: Option<(u64, i64)>,
    /// Since when the node heard of every change as the committed version was read. One that was read before can be older
    /// than a change that is over, of which nobody tells any more.
    since: Option<i64>,
}

impl Held {
    /// Whether no change that the core was told of can replace a version. The notice of a change comes before it commits:
    /// until the version it makes is the committed one, that of before is about to be replaced.
    fn is_last(&self, version: u64, told: Notices) -> bool {
        let hears = told.since.is_some() && self.since == told.since;
        hears && (version >= told.version || self.given_up == told.count)
    }

    /// Takes note of the committed version, read after there were those notices. The change of one that was undone is
    /// waited for some time and then given up.
    fn settle(&mut self, version: u64, told: Notices, now: i64) {
        self.since = told.since;
        if told.since.is_none() {
            return;
        }
        if self.is_last(version, told) {
            self.doubt = None;
            return;
        }
        let until = match self.doubt {
            Some((seen, until)) if seen == told.count => until,
            _ => now + TTL,
        };
        self.doubt = (now < until).then_some((told.count, until));
        if self.doubt.is_none() {
            self.given_up = told.count;
        }
    }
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
    oids: RefCell<OidBlock>,
}

impl<H: Host> Leases<H> {
    /// The leases of a core that has none yet.
    pub fn new(host: Rc<H>) -> Leases<H> {
        Leases { host, held: RefCell::default(), oids: RefCell::default() }
    }

    /// The newest version of a database under a lease worth something, if the version is not about to change.
    fn valid(&self, database: Oid, now: i64) -> Option<u64> {
        let held = self.held.borrow();
        let held = held.get(&database)?;
        let (version, expiry, _) = held.leases.last()?;
        // When nobody uses the newest one it goes back, and a longer statement can still have an older one.
        let is_last =
            *version == held.newest && held.is_last(*version, self.host.notices(database));
        (*expiry > now && is_last).then_some(*version)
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
        let version = self.host.lease(s, database, expiry)?;
        let now = s.env().now();
        let mut held_by_core = self.held.borrow_mut();
        let held = held_by_core.entry(database).or_default();
        held.settle(version, notices, now);
        held.newest = held.newest.max(version);
        match held.leases.iter_mut().find(|(v, ..)| *v == version) {
            Some(lease) => lease.1 = expiry,
            None => held.leases.push((version, expiry, 0)),
        }
        held.leases.sort_unstable();
        drop(held_by_core);
        self.drop_unused(s, database)?;
        Ok((expiry > s.env().now()).then_some(version))
    }

    /// The version to work at when there is none that is surely the last: the committed one, under the lease there is of
    /// it or under a new one.
    fn newest(&self, s: &mut Session, database: Oid) -> SqlResult<u64> {
        let leased = |now: i64| {
            let held = self.held.borrow();
            let lease = held.get(&database).and_then(|h| h.leases.last().copied());
            lease.filter(|(_, expiry, _)| *expiry > now).map(|(version, ..)| version)
        };
        if leased(s.env().now()).is_some() {
            let notices = self.host.notices(database);
            let version = self.host.committed(s, database)?;
            let now = s.env().now();
            if leased(now) == Some(version) {
                if let Some(held) = self.held.borrow_mut().get_mut(&database) {
                    held.settle(version, notices, now);
                }
                return Ok(version);
            }
        }
        self.ask(s, database)
    }

    /// Gives back the leases of older versions no statement runs at.
    fn drop_unused(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        let mut gone = Vec::new();
        if let Some(held) = self.held.borrow_mut().get_mut(&database) {
            let newest = held.leases.last().map_or(0, |(v, ..)| *v);
            held.leases.retain(|(version, _, users)| {
                let keep = *version == newest || *users > 0;
                if !keep {
                    gone.push(*version);
                }
                keep
            });
        }
        gone.into_iter().try_for_each(|version| self.host.release(s, database, version))
    }

    /// Starts a statement: until it ends, the session works at the same versions.
    pub fn start(&self, s: &mut Session) {
        self.unpin(s);
        s.slot::<Pinned>().active = true;
    }

    /// Ends the statement and gives back what only it used.
    pub fn end(&self, s: &mut Session) -> SqlResult<()> {
        let databases: Vec<Oid> = in_use(s).borrow().iter().map(|p| p.0).collect();
        self.unpin(s);
        s.slot::<Pinned>().active = false;
        databases.into_iter().try_for_each(|d| self.drop_unused(s, d))
    }

    /// The statement works at a version from now on. `false` if the core has no lease of it any more: while the statement
    /// asked for it, the core can have been told of a change and have given back what nobody used yet.
    fn pin(&self, s: &mut Session, database: Oid, version: u64) -> bool {
        let mut held = self.held.borrow_mut();
        let leases = held.get_mut(&database).map(|h| &mut h.leases);
        let Some(lease) = leases.and_then(|l| l.iter_mut().find(|l| l.0 == version)) else {
            return false;
        };
        lease.2 += 1;
        s.slot::<SchemaInUse>().add(database, version);
        true
    }

    fn unpin(&self, s: &mut Session) {
        let versions = s.slot::<SchemaInUse>().take();
        self.free(versions);
    }

    /// Statements no longer work at some versions. The leases go when the core is told of a change, or when it renews them.
    pub fn free(&self, versions: Vec<(Oid, u64)>) {
        let mut held = self.held.borrow_mut();
        for (database, version) in versions {
            let lease =
                held.get_mut(&database).and_then(|h| h.leases.iter_mut().find(|l| l.0 == version));
            if let Some(lease) = lease {
                lease.2 = lease.2.saturating_sub(1);
            }
        }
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
            let lease = held.get(database).and_then(|h| h.leases.iter().find(|l| l.0 == *version));
            lease.is_none_or(|(_, expiry, _)| *expiry <= now)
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
    /// leases of a node that is gone run out.
    pub fn renew(&self, s: &mut Session) -> SqlResult<()> {
        let limit = s.env().now() + TTL / 2;
        let mut used = Vec::new();
        for (database, held) in self.held.borrow().iter() {
            let due = held.leases.iter().filter(|(_, expiry, users)| *users > 0 && *expiry < limit);
            used.extend(due.map(|(version, expiry, _)| (*database, *version, *expiry)));
        }
        used.into_iter().try_for_each(|lease| self.extend(s, lease))?;
        let old = |held: &Held| held.leases.last().is_some_and(|(_, expiry, _)| *expiry < limit);
        let due: Vec<Oid> =
            self.held.borrow().iter().filter(|(_, h)| old(h)).map(|(d, _)| *d).collect();
        // One that ended before it was there is asked for again by the next statement.
        due.into_iter().try_for_each(|database| self.ask_once(s, database).map(drop))
    }

    /// Makes the lease of a version in use last longer. One that ended stays so: a change may not have waited for it.
    fn extend(&self, s: &mut Session, (database, version, old): (Oid, u64, i64)) -> SqlResult<()> {
        let now = s.env().now();
        if old <= now {
            return Ok(());
        }
        let expiry = now + TTL;
        self.host.renew(s, database, version, expiry)?;
        // Written after its end, a change may have gone on before it was there.
        let in_time = s.env().now() < old;
        let mut held = self.held.borrow_mut();
        let leases = held.get_mut(&database).map(|h| &mut h.leases);
        let lease = leases.and_then(|l| l.iter_mut().find(|l| l.0 == version));
        match lease {
            Some(lease) => {
                if in_time {
                    lease.1 = expiry;
                }
                Ok(())
            }
            // Its statement ended meanwhile.
            None => {
                drop(held);
                self.host.release(s, database, version)
            }
        }
    }

    /// Waits until no lease of a version older than `kept` is worth anything.
    fn wait(&self, s: &mut Session, database: Oid, kept: u64) -> SqlResult<()> {
        let mut still = |s: &mut Session| {
            let now = s.env().now();
            let old = |l: &Lease| l.version < kept && l.expiry + MAX_SKEW > now;
            Ok(self.host.leases(s, database)?.iter().any(old))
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
        self.drop_unused(s, database)?;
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
        self.leave(s, database)?;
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
    /// Gives back every lease of a database no statement runs at. The node calls it when another one asks to change it.
    pub fn leave(&self, s: &mut Session, database: Oid) -> SqlResult<()> {
        let mut gone = Vec::new();
        if let Some(held) = self.held.borrow_mut().get_mut(&database) {
            gone.extend(held.leases.iter().filter(|l| l.2 == 0).map(|l| l.0));
            held.leases.retain(|l| l.2 > 0);
        }
        gone.into_iter().try_for_each(|version| self.host.release(s, database, version))
    }

    /// The same for every database. A node that stops calls it once its sessions ended, so that no change of the schema
    /// waits for leases that nobody uses until they run out. One that cannot be given back does not keep the others.
    pub fn leave_all(&self, s: &mut Session) -> SqlResult<()> {
        let databases: Vec<Oid> = self.held.borrow().keys().copied().collect();
        let left = databases.into_iter().map(|database| self.leave(s, database));
        left.fold(Ok(()), Result::and)
    }
}

#[cfg(test)]
mod tests;
