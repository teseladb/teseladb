//! The mark a snapshot reads at (033 FR-001, FR-003).

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_hlc::Hlc;
use teseladb_range::intents::TxnId;
use teseladb_rel_core::error::SqlResult;

use super::reads::Reads;
use crate::port::Cluster;

/// The mark a snapshot reads at and what was read there.
#[derive(Debug)]
pub struct Mark {
    /// Where it was when it was taken.
    name: Hlc,
    ts: Cell<Hlc>,
    pub(super) uncertain_to: Cell<Hlc>,
    /// Whether a commit from before it may never be missed, though what was read has to be given up.
    pub(super) strict: bool,
    pub(super) reads: RefCell<Reads>,
    /// The transactions whose writes were left out because they had not ended: they may commit above the mark.
    pub(super) met: RefCell<BTreeSet<TxnId>>,
}

impl Mark {
    /// A mark of now. When a write that may be from before it is found and what was already read changed too, a strict one
    /// fails, and another goes on without that write: a statement of READ COMMITTED cannot fail for this.
    ///
    /// # Errors
    ///
    /// Those of [`Cluster::mark`].
    pub fn now(cluster: &dyn Cluster, strict: bool) -> SqlResult<Rc<Mark>> {
        let ts = cluster.mark()?;
        let uncertain_to = match cluster.uncertain_ms() {
            0 => ts,
            ms => Hlc { physical: ts.physical.saturating_add(ms), logical: u32::MAX },
        };
        Ok(Rc::new(Mark {
            name: ts,
            ts: Cell::new(ts),
            uncertain_to: Cell::new(uncertain_to),
            strict,
            reads: RefCell::default(),
            met: RefCell::default(),
        }))
    }

    /// The mark of a whole transaction. It is above every commit answered before now and does not move: what commits
    /// later is not seen, and whoever finds it in its way knows. Only while a node does not say how its clock is may a
    /// version found be from before the mark, and then it moves as one of now does.
    pub fn fixed(cluster: &dyn Cluster) -> SqlResult<Rc<Mark>> {
        let mark = Mark::now(cluster, true)?;
        if mark.uncertain_to.get() <= mark.ts() {
            return Ok(mark);
        }
        Ok(match cluster.highest_clock()? {
            Some(top) => Mark::of(top.max(mark.ts())),
            None => mark,
        })
    }

    /// A mark of before, which another transaction took.
    pub fn of(ts: Hlc) -> Rc<Mark> {
        Rc::new(Mark {
            name: ts,
            ts: Cell::new(ts),
            uncertain_to: Cell::new(ts),
            strict: true,
            reads: RefCell::default(),
            met: RefCell::default(),
        })
    }

    /// What it is called: where it was when it was taken, also after it moves.
    pub fn name(&self) -> Hlc {
        self.name
    }

    /// Whether a key was read at it.
    pub fn has_read(&self, key: &[u8]) -> bool {
        self.reads.borrow().has(key)
    }

    /// Where it is.
    pub fn ts(&self) -> Hlc {
        self.ts.get()
    }

    /// Moves it up. `above` are those that were writing what was read and will commit above it, if they do: their values may
    /// stay below it, where nobody looks again.
    pub(super) fn move_to(&self, ts: Hlc, above: Vec<TxnId>) {
        self.ts.set(ts);
        self.met.borrow_mut().extend(above);
    }
}
