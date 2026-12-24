//! What a session keeps of its transaction.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use teseladb_hlc::Hlc;
use teseladb_rel_core::services::{EndHook, Isolation, Snapshot, WaitPolicy};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};

use super::Txns;
use crate::client::{Client, Mark, Waits};
use crate::locks::Object;
use crate::locks::advisory::Advisory;
use crate::locks::tables::Tables;

/// A snapshot: a mark, and the order below which the writes of the transaction itself are seen.
#[derive(Debug)]
pub struct Snap {
    /// The mark.
    pub mark: Rc<Mark>,
    /// The order.
    pub order: u32,
}

impl Snap {
    /// The snapshot a caller holds.
    ///
    /// # Errors
    ///
    /// It is not one of this service.
    pub fn of(snapshot: &Snapshot) -> SqlResult<Rc<Snap>> {
        let any = snapshot.0.clone();
        any.downcast().map_err(|_| SqlError::internal("a snapshot of another service"))
    }
}

/// Something left for the end of a level.
pub(super) struct Left {
    pub hook: EndHook,
    /// Whether it is for the end of the level it was left in, and not for that of the transaction.
    pub of_level: bool,
}

/// A transaction open inside another, or the outermost one.
#[derive(Default)]
pub(super) struct Level {
    pub read_only: bool,
    /// What to do when it ends.
    pub hooks: Vec<Left>,
    /// What to do once there is none of those.
    pub last: Vec<Left>,
    /// What to do only if it is undone: it was already told of the commit.
    pub told: Vec<Left>,
    /// How many snapshots were active when it began.
    pub active: usize,
    /// Whether what was left for its end is running: it counts no more, and what is left from then on is for the one that
    /// holds it. It is still there because it is undone if any of that fails.
    pub closing: bool,
}

/// The transaction of a session.
pub(super) struct Tx {
    /// The service it is of, for the functions of SQL.
    pub txns: Txns,
    /// Whether a statement already took its snapshot.
    pub begun: bool,
    /// The snapshots it left for others.
    pub exports: Vec<String>,
    pub client: Rc<RefCell<Client>>,
    pub isolation: Isolation,
    pub deferrable: bool,
    pub levels: Vec<Level>,
    /// Whether one of those that follow a level is being told of the commit: what it leaves again is to know if that
    /// fails.
    pub telling: bool,
    /// What to do once it has ended, when nothing can change how.
    pub after: Vec<EndHook>,
    pub active: Vec<Rc<Snap>>,
    pub given: Rc<RefCell<Given>>,
    pub timeouts: Rc<Cell<Timeouts>>,
    /// The locks of its tables.
    pub tables: Tables,
    /// Those of the transaction it reads for, which do not stop it.
    pub lent: Vec<(Object, u8)>,
    /// Whether `PREPARE TRANSACTION` is under way.
    pub preparing: bool,
    /// Why it cannot be prepared.
    pub cannot: Option<SqlError>,
    /// What is left for the end of the prepared one, by kind.
    pub kinds: Vec<(String, Vec<u8>)>,
}

/// How long a transaction waits for the others, as the variables say when a statement asks for the ranges.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Timeouts {
    pub lock_ms: u64,
    pub deadlock_ms: u64,
}

impl Timeouts {
    pub fn of(s: &Session) -> Timeouts {
        let ms = |name, default| u64::try_from(s.guc.int(name, default)).unwrap_or(0);
        Timeouts { lock_ms: ms("lock_timeout", 0), deadlock_ms: ms("deadlock_timeout", 1_000) }
    }

    pub fn waits(self, wait: WaitPolicy) -> Waits {
        Waits {
            block: wait == WaitPolicy::Block,
            lock_timeout_ms: self.lock_ms,
            deadlock_timeout_ms: self.deadlock_ms,
            what: None,
            more: false,
        }
    }
}

/// Every snapshot of a transaction that may still be read at.
#[derive(Debug, Default)]
pub(crate) struct Given {
    snaps: Vec<Weak<Snap>>,
    /// The mark of every statement, above READ COMMITTED.
    pub first: Option<Rc<Mark>>,
    /// Whether what was read at that mark has to stand at the commit.
    pub validated: bool,
    /// Whether the mark is of the command under way: the commit looks at what changes during it.
    pub fresh: bool,
}

impl Given {
    fn open(&self) -> impl Iterator<Item = Rc<Snap>> {
        self.snaps.iter().filter_map(Weak::upgrade)
    }

    /// The orders the snapshots that are still open see up to.
    pub fn orders(&self) -> Vec<u32> {
        self.open().map(|s| s.order).collect()
    }

    /// The mark of a name, if a snapshot open has it.
    pub fn mark(&self, name: Hlc) -> Option<Rc<Mark>> {
        self.open().map(|s| s.mark.clone()).chain(self.first.clone()).find(|m| m.name() == name)
    }
}

impl Tx {
    pub fn new(txns: Txns, isolation: Isolation, read_only: bool, deferrable: bool) -> Tx {
        let client = Client::new(txns.cluster().clone());
        Tx {
            txns,
            begun: false,
            exports: Vec::new(),
            client: Rc::new(RefCell::new(client)),
            isolation,
            deferrable,
            levels: vec![Level { read_only, ..Level::default() }],
            telling: false,
            after: Vec::new(),
            active: Vec::new(),
            given: Rc::default(),
            timeouts: Rc::default(),
            tables: Tables::default(),
            lent: Vec::new(),
            preparing: false,
            cannot: None,
            kinds: Vec::new(),
        }
    }

    /// Gives a snapshot at a mark that sees what the commands before this one wrote.
    pub fn give(&mut self, mark: Rc<Mark>) -> Rc<Snap> {
        let snap = Rc::new(Snap { mark, order: self.client.borrow().orders.seen() });
        let snaps = &mut self.given.borrow_mut().snaps;
        snaps.retain(|s| s.strong_count() > 0);
        snaps.push(Rc::downgrade(&snap));
        snap
    }

    pub fn innermost(&mut self) -> SqlResult<&mut Level> {
        self.levels.iter_mut().rfind(|l| !l.closing).ok_or_else(outside)
    }

    /// How many levels are open.
    pub fn depth(&self) -> usize {
        self.levels.iter().filter(|l| !l.closing).count()
    }
}

/// The transactions of a session: the slot is empty outside any.
#[derive(Default)]
pub(super) struct Slot {
    pub tx: Option<Tx>,
    /// The locks the sessions agree on, which outlive the transactions.
    pub advisory: Option<Advisory>,
}

pub(super) fn outside() -> SqlError {
    SqlError::new(states::NO_ACTIVE_SQL_TRANSACTION, "there is no transaction in progress")
}

/// The transaction of a session.
pub(super) fn tx(s: &mut Session) -> SqlResult<&mut Tx> {
    s.slot::<Slot>().tx.as_mut().ok_or_else(outside)
}
