//! The versions of a single process, for the tests and for a node that works alone. What it writes takes effect at once.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::{HashMap, Oid, Session, SqlResult};

use super::{Host, Lease, Notices};

#[derive(Default)]
struct Database {
    version: u64,
    leases: Vec<Lease>,
    notices: Notices,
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

    /// The process hears of every change since a moment, or can miss some.
    pub fn hears(&self, database: Oid, since: Option<i64>) {
        self.with(database, |d| d.notices.since = since);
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
    fn lease(&self, _: &mut Session, database: Oid, expiry: i64) -> SqlResult<u64> {
        let holder = self.holder;
        Ok(self.with(database, |d| {
            let version = d.version;
            d.leases.retain(|l| (l.holder, l.version) != (holder, version));
            d.leases.push(Lease { holder, version, expiry });
            version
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

    fn advance(&self, _: &mut Session, database: Oid, from: u64) -> SqlResult<bool> {
        Ok(self.with(database, |d| {
            let same = d.version == from;
            if same {
                d.version = from + 1;
            }
            same
        }))
    }

    fn notify(&self, _: &mut Session, database: Oid, version: u64) -> SqlResult<()> {
        self.with(database, |d| d.notices.add(version));
        Ok(())
    }

    fn notices(&self, database: Oid) -> Notices {
        self.with(database, |d| d.notices)
    }

    fn reserve_oids(&self, _: &mut Session, count: u32) -> SqlResult<u32> {
        let first = self.state.next_oid.get();
        let next = first.checked_add(count).unwrap_or(Oid::FIRST_NORMAL.0);
        self.state.next_oid.set(next.max(Oid::FIRST_NORMAL.0));
        Ok(first)
    }
}
