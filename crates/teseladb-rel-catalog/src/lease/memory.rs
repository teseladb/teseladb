//! The versions of a single process, for the tests and for a node that works alone. What it writes takes effect at once.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::{HashMap, Oid, Session, SqlResult};

use super::{Host, Lease};

#[derive(Default)]
struct Database {
    version: u64,
    leases: Vec<Lease>,
    closed: i64,
    notices: u64,
}

#[derive(Default)]
struct State {
    databases: RefCell<HashMap<Oid, Database>>,
    next_oid: Cell<u32>,
}

/// One of the cores of the process.
#[derive(Default)]
pub struct MemoryHost {
    state: Rc<State>,
    holder: u64,
}

impl MemoryHost {
    /// The first core of a process.
    pub fn new() -> MemoryHost {
        let host = MemoryHost::default();
        host.state.next_oid.set(Oid::FIRST_NORMAL.0);
        host
    }

    /// Another core of the same process.
    #[must_use]
    pub fn core(&self, holder: u64) -> MemoryHost {
        MemoryHost { state: self.state.clone(), holder }
    }

    fn with<T>(&self, database: Oid, f: impl FnOnce(&mut Database) -> T) -> T {
        f(self.state.databases.borrow_mut().entry(database).or_default())
    }
}

impl Host for MemoryHost {
    fn lease(&self, s: &mut Session, database: Oid, expiry: i64) -> SqlResult<Option<u64>> {
        let now = s.env().now();
        let holder = self.holder;
        Ok(self.with(database, |d| {
            if d.closed > now {
                return None;
            }
            let version = d.version;
            d.leases.retain(|l| (l.holder, l.version) != (holder, version));
            d.leases.push(Lease { holder, version, expiry });
            Some(version)
        }))
    }

    fn renew(&self, _: &mut Session, database: Oid, version: u64, expiry: i64) -> SqlResult<()> {
        let holder = self.holder;
        self.with(database, |d| {
            d.leases.retain(|l| (l.holder, l.version) != (holder, version));
            d.leases.push(Lease { holder, version, expiry });
        });
        Ok(())
    }

    fn release(&self, _: &mut Session, database: Oid, version: u64) -> SqlResult<()> {
        self.with(database, |d| {
            d.leases.retain(|l| (l.holder, l.version) != (self.holder, version));
        });
        Ok(())
    }

    fn leases(&self, _: &mut Session, database: Oid) -> SqlResult<Vec<Lease>> {
        Ok(self.with(database, |d| d.leases.clone()))
    }

    fn committed(&self, _: &mut Session, database: Oid) -> SqlResult<u64> {
        Ok(self.with(database, |d| d.version))
    }

    fn close(&self, _: &mut Session, database: Oid, until: i64) -> SqlResult<()> {
        self.with(database, |d| d.closed = until);
        Ok(())
    }

    fn open(&self, _: &mut Session, database: Oid) -> SqlResult<()> {
        self.with(database, |d| d.closed = 0);
        Ok(())
    }

    fn advance(&self, _: &mut Session, database: Oid, from: u64) -> SqlResult<bool> {
        Ok(self.with(database, |d| {
            let same = d.version == from;
            if same {
                (d.version, d.closed) = (from + 1, 0);
            }
            same
        }))
    }

    fn notify(&self, _: &mut Session, database: Oid) -> SqlResult<()> {
        self.with(database, |d| d.notices += 1);
        Ok(())
    }

    fn notices(&self, database: Oid) -> u64 {
        self.with(database, |d| d.notices)
    }

    fn reserve_oids(&self, _: &mut Session, count: u32) -> SqlResult<u32> {
        let first = self.state.next_oid.get();
        let next = first.checked_add(count).unwrap_or(Oid::FIRST_NORMAL.0);
        self.state.next_oid.set(next.max(Oid::FIRST_NORMAL.0));
        Ok(first)
    }
}
