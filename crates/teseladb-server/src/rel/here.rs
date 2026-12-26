//! The rows that the sessions of a shard read, write and lock by themselves, without the core of their range, from what the
//! cores of the node publish of the ranges they lead (005 FR-045, 033 FR-016 and FR-021). Most of what a row found by its
//! key cost was the request to the core and its answer.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use teseladb_lsm::ViewCache;
use teseladb_range::host::{Reply, TxnOp};
use teseladb_range::rows::RowOp;
use teseladb_range::view::Decline;
use teseladb_range::view::rows::{Part, Rows};
use teseladb_range::view::writes::Asks;
use teseladb_rel_txn::port::{Ask, Read};
use teseladb_types::{GroupId, Nanos};

use super::asked::{self, Asked};
use super::ranges::Ranges;
use crate::logic::NodeMsg;
use crate::routes::RouteCache;

/// How often a core is told that one of its ranges is read here, which keeps its leader awake: well below how long a word
/// of it lasts ([`teseladb_range::host::READS_KEEP_AWAKE`]).
const TELL_EVERY: Duration = Duration::from_millis(250);

/// The parts of intervals that the sessions of the node read without the cores.
static SERVED: AtomicU64 = AtomicU64::new(0);

/// How many parts of intervals the sessions of the node read without the cores since the process started.
#[must_use]
pub fn row_reads_outside() -> u64 {
    SERVED.load(Ordering::Relaxed)
}

/// What a shard keeps to do things by itself.
#[derive(Default)]
pub(super) struct Here {
    /// Where the ranges are.
    routes: RefCell<RouteCache>,
    /// The version of the store of each core that it read last.
    caches: RefCell<Vec<ViewCache>>,
    /// When the core of each range was told last.
    told: RefCell<BTreeMap<GroupId, Instant>>,
    /// Whether it read since the last time it was looked at.
    used: Cell<bool>,
}

impl Here {
    /// Lets go of what it keeps when nobody used it for a while: each version keeps its files on the disk.
    pub(super) fn rest(&self) {
        if !self.used.replace(false) {
            self.routes.take();
            self.caches.borrow_mut().iter_mut().for_each(ViewCache::release);
            self.told.borrow_mut().clear();
        }
    }

    /// The version of the store of a core, for what `f` does with it.
    fn with_cache<T>(&self, core: usize, f: impl FnOnce(&mut ViewCache) -> T) -> T {
        let mut caches = self.caches.borrow_mut();
        if caches.len() <= core {
            caches.resize_with(core + 1, ViewCache::default);
        }
        f(&mut caches[core])
    }

    /// Whether the core of a range has to be told now that it is used here.
    fn has_to_tell(&self, g: GroupId) -> bool {
        let now = Instant::now();
        let mut told = self.told.borrow_mut();
        let late = told.get(&g).is_none_or(|at| now.saturating_duration_since(*at) >= TELL_EVERY);
        if late {
            told.insert(g, now);
        }
        late
    }
}

impl Ranges {
    /// The first rows of an interval, `limit` at most, if this shard can read them by itself.
    pub(super) fn read_here(
        &self,
        span: (&[u8], &[u8]),
        read: &Read,
        (limit, backward): (usize, bool),
    ) -> Option<Part> {
        // One that looks for what is newer than its mark needs the core.
        if read.uncertain_to.is_some_and(|to| to > read.ts) {
            return None;
        }
        let Some((g, core)) = self.place(span.0) else {
            Decline::Unrouted.count();
            return None;
        };
        let views = self.handle.views.get(core)?;
        let rows = Rows { span, at: read.ts, view: &read.view, limit, backward };
        let part =
            self.here.with_cache(core, |cache| views.rows(g, cache, &rows, || self.elapsed()))?;
        SERVED.fetch_add(1, Ordering::Relaxed);
        self.used_here(g, core);
        Some(part)
    }

    /// Writes or locks the rows that a transaction asks for, if they may stay in the memory of their leader, which is of this
    /// node, and nothing is in the way.
    pub(super) fn hold_here(&self, ask: &Ask) -> Option<Reply> {
        let TxnOp::Rows(op) = &ask.op else { return None };
        let kind = match **op {
            RowOp::Write { .. } => Asked::Write,
            RowOp::Lock { .. } => Asked::Lock,
            _ => return None,
        };
        let hold = || {
            let (g, core) = self.place(&ask.at).ok_or(Asks::NoView)?;
            let view = self.handle.views.get(core).and_then(|v| v.get(g)).ok_or(Asks::NoView)?;
            let wall_ms = self.handle.time_ms();
            let reply = self
                .here
                .with_cache(core, |cache| view.hold(cache, op, || self.elapsed(), wall_ms))?;
            self.used_here(g, core);
            Ok(reply)
        };
        let reply = hold().map_err(Asks::count).ok()?;
        asked::avoid(kind);
        Some(Reply::Rows(Box::new(reply)))
    }

    /// The range of a key and the core of this node that has it.
    fn place(&self, key: &[u8]) -> Option<(GroupId, usize)> {
        let (g, core) = self.handle.routes.route_of(&mut self.here.routes.borrow_mut(), key)?;
        Some((g, usize::from(core)))
    }

    /// The monotonic time that the views of the node count in.
    fn elapsed(&self) -> Nanos {
        Nanos(u64::try_from(self.handle.origin.elapsed().as_nanos()).unwrap_or(u64::MAX))
    }

    /// Something of a range was done here: its core is told now and then.
    fn used_here(&self, g: GroupId, core: usize) {
        self.here.used.set(true);
        if self.here.has_to_tell(g) {
            self.tell(core, NodeMsg::OutsideReads(g));
        }
    }
}
