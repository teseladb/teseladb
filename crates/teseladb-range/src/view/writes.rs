//! The rows of SQL that a session of the node locks and writes by itself, without the core of their range (033 FR-021), in
//! the table where the leader keeps what the transactions that have not ended have ([`HeldRows`]).
//!
//! It is `spec/tla/SharedRows.tla`, and the order of its steps is what makes it right. The session notes how many writes
//! the range has let go, reads the last version of each key, and then, alone with the keys for a few instructions, looks at
//! whether they are still as it read them and nobody is in the way. The core counts the latch of a key before it looks at
//! the table, so either it finds what the session left or the session finds the latch. A write that was applied after the
//! session read has let its latch go since the session noted the count.
//!
//! All the keys of a request are done or none is. Whatever is missing, the session asks the core, which decides.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_hlc::Hlc;
use teseladb_lsm::{Found, Kind, SharedRead, ViewCache};
use teseladb_types::Nanos;

use super::{NEWEST, RangeView};
use crate::rows::held::{Alone, Busy};
use crate::rows::{Change, Current, Expect, RowOp, RowReply, Writer, goes_on, lock, sight, write};
use crate::sm::split_value;

const ZERO: Hlc = Hlc { physical: 0, logical: 0 };

/// Why a session asks the core of a range for something of its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asks {
    /// It is not something that stays in memory: another request, or one of a transaction with something in the log.
    Logged,
    /// This node publishes no view of the range.
    NoView,
    /// The view is of other keys, or some are in the cold tier.
    Elsewhere,
    /// The last version of a key is provisional.
    Provisional,
    /// A block of the last version of a key is not in memory, or could not be read.
    Blocks,
    /// The version of the store that was read lacks what was written last.
    Early,
    /// Another thread is at the same part of the table.
    Taken,
    /// The leader takes nothing more in memory, because its range is about to change hands, or did since the view.
    Closed,
    /// There is too much in memory.
    Full,
    /// The time of the view ended.
    Expired,
    /// A write has the latch of a key, or let it go while the session read.
    Latched,
    /// Others wait for a key.
    Awaited,
    /// What the transaction had in a key is gone.
    Lost,
    /// Others hold a key, or it does not have what was expected.
    Refused,
}

impl Asks {
    /// Every reason, in the order of [`asks_counts`].
    pub const ALL: [Asks; 14] = [
        Asks::Logged,
        Asks::NoView,
        Asks::Elsewhere,
        Asks::Provisional,
        Asks::Blocks,
        Asks::Early,
        Asks::Taken,
        Asks::Closed,
        Asks::Full,
        Asks::Expired,
        Asks::Latched,
        Asks::Awaited,
        Asks::Lost,
        Asks::Refused,
    ];

    /// Its name in the metrics.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Asks::Logged => "logged",
            Asks::NoView => "no_view",
            Asks::Elsewhere => "elsewhere",
            Asks::Provisional => "provisional",
            Asks::Blocks => "blocks",
            Asks::Early => "early",
            Asks::Taken => "taken",
            Asks::Closed => "closed",
            Asks::Full => "full",
            Asks::Expired => "expired",
            Asks::Latched => "latched",
            Asks::Awaited => "awaited",
            Asks::Lost => "lost",
            Asks::Refused => "refused",
        }
    }

    /// Counts a request that goes to the core for this reason.
    pub fn count(self) {
        ASKS[self as usize].fetch_add(1, Ordering::Relaxed);
    }
}

static ASKS: [AtomicU64; Asks::ALL.len()] = [const { AtomicU64::new(0) }; Asks::ALL.len()];

/// How many requests of the rows went to their core for each reason of [`Asks::ALL`], since the process started.
#[must_use]
pub fn asks_counts() -> [u64; Asks::ALL.len()] {
    std::array::from_fn(|i| ASKS[i].load(Ordering::Relaxed))
}

/// What a session read of the keys of a request before it takes them.
#[derive(Clone, Debug)]
pub struct Looked {
    /// How many writes the range had let go before it read.
    released: u64,
    /// The committed value of each key, with its type.
    committed: Vec<Option<(u8, Vec<u8>)>>,
}

/// Who asks for something that may stay in memory, and the keys it asks for.
fn asked(op: &RowOp) -> Option<(&Writer, Vec<&Vec<u8>>)> {
    let (by, keys) = match op {
        RowOp::Write { by, writes } => (by, writes.iter().map(|w| &w.key).collect()),
        RowOp::Lock { by, keys, .. } => (by, keys.iter().collect()),
        _ => return None,
    };
    by.in_memory.then_some((by, keys))
}

impl RangeView {
    /// Does a request of the rows by itself; `now` gives the monotonic time once it is alone with the keys, and `wall_ms`
    /// is the wall clock.
    ///
    /// # Errors
    ///
    /// Why the core has to do it.
    pub fn hold(
        &self,
        cache: &mut ViewCache,
        op: &RowOp,
        now: impl FnOnce() -> Nanos,
        wall_ms: u64,
    ) -> Result<RowReply, Asks> {
        let looked = self.look(cache, op)?;
        self.take(op, looked, now, wall_ms)
    }

    /// Reads the keys of a request, for [`RangeView::take`].
    ///
    /// # Errors
    ///
    /// Why the core has to do it.
    pub fn look(&self, cache: &mut ViewCache, op: &RowOp) -> Result<Looked, Asks> {
        let (_, keys) = asked(op).ok_or(Asks::Logged)?;
        let inside = |key: &[u8]| self.start.as_slice() <= key && key < self.end.as_slice();
        if self.archive.is_some() || !keys.iter().all(|key| inside(key)) {
            return Err(Asks::Elsewhere);
        }
        // Before it reads: what is written from here on lets its latches go after.
        let released = self.released.load(Ordering::SeqCst);
        let version = self.lsm.view_cached(cache);
        let read = |key: &&Vec<u8>| match version.get(&self.lsm, key, NEWEST) {
            SharedRead::Hit(Found { kind: Kind::Intent, .. }) => Err(Asks::Provisional),
            SharedRead::Hit(Found { kind: Kind::Put, value, .. }) => {
                Ok(split_value(&value).map(|(kind, bytes)| (kind, bytes.to_vec())))
            }
            SharedRead::Hit(_) | SharedRead::NotFound => Ok(None),
            SharedRead::Need(_) | SharedRead::Failed(_) => Err(Asks::Blocks),
        };
        let committed = keys.iter().map(read).collect::<Result<_, _>>()?;
        // One written in a memtable that the version lacks has let its latch go already.
        if version.lacks_a_memtable() {
            return Err(Asks::Early);
        }
        Ok(Looked { released, committed })
    }

    /// Does a request whose keys were read, if they are as they were then and nobody is in the way.
    ///
    /// # Errors
    ///
    /// Why the core has to do it.
    pub fn take(
        &self,
        op: &RowOp,
        looked: Looked,
        now: impl FnOnce() -> Nanos,
        wall_ms: u64,
    ) -> Result<RowReply, Asks> {
        let (by, keys) = asked(op).ok_or(Asks::Logged)?;
        let mut alone =
            self.kept.alone(self.kept_turn, keys.iter().copied()).map_err(|busy| match busy {
                Busy::Taken => Asks::Taken,
                Busy::Closed => Asks::Closed,
            })?;
        if self.kept.is_full() {
            return Err(Asks::Full);
        }
        if self.gone(now) {
            return Err(Asks::Expired);
        }
        // Faulty variant: the count is noted once the keys were read.
        let released = match cfg!(teseladb_bug = "session_counts_late") {
            true => self.released.load(Ordering::SeqCst),
            false => looked.released,
        };
        if keys.iter().any(|key| self.latched_since(key, released)) {
            return Err(Asks::Latched);
        }
        if keys.iter().any(|key| alone.is_awaited(key)) {
            return Err(Asks::Awaited);
        }
        let rows: Vec<Current> =
            keys.iter().zip(looked.committed).map(|(key, c)| with_kept(&alone, key, c)).collect();
        if !goes_on_with(by, &keys, &rows) {
            return Err(Asks::Lost);
        }
        let physical = self.clock.0.peek().physical.max(wall_ms);
        let at = Hlc { physical, logical: 0 };
        let (changes, reply) = changes_of(op, &rows, at).ok_or(Asks::Refused)?;
        changes.into_iter().for_each(|c| alone.set(&c.key, c.intent, at));
        Ok(reply)
    }

    /// Whether a write has the latch of a key, or let it go since the count of those let go was `released`.
    fn latched_since(&self, key: &[u8], released: u64) -> bool {
        // Faulty variants: a session that does not look at one or the other.
        let latched = self.keys.maybe_held(key) && !cfg!(teseladb_bug = "session_ignores_latch");
        // Looked at after the latch: whoever lets it go counts it first.
        let let_go = self.released.load(Ordering::SeqCst) != released
            && !cfg!(teseladb_bug = "session_ignores_releases");
        // Other keys count in the same slot, and other writes of the range in the same count.
        (latched || let_go)
            && self.written_while_read(&(key.to_vec(), [key, &[0]].concat()), released)
    }
}

/// A key as the rules look at it: what is kept of it over what is committed.
fn with_kept(alone: &Alone<'_>, key: &[u8], committed: Option<(u8, Vec<u8>)>) -> Current {
    Current { intent: alone.get(key).map(|k| (k.last, k.intent.clone())), committed }
}

/// Whether what a transaction was told that it had in some keys is there.
fn goes_on_with(by: &Writer, keys: &[&Vec<u8>], rows: &[Current]) -> bool {
    // Faulty variant: a session does not look at whether it still has the key.
    if cfg!(teseladb_bug = "session_goes_on_blind") {
        return true;
    }
    by.had.iter().all(|left| {
        let row = keys.iter().position(|key| **key == left.key).and_then(|at| rows.get(at));
        row.is_none_or(|row| goes_on(row, by, left))
    })
}

/// What a request changes in keys with nothing in the log, and its answer; `None` when some rule is against it.
fn changes_of(op: &RowOp, rows: &[Current], at: Hlc) -> Option<(Vec<Change>, RowReply)> {
    match op {
        RowOp::Write { by, writes } => {
            let changes = writes.iter().zip(rows).map(|(w, row)| write(row, by, w).ok());
            Some((changes.collect::<Option<_>>()?, RowReply::Written(at)))
        }
        RowOp::Lock { by, mode, keys, expect, give } => {
            let (mut changes, mut sights) = (Vec::new(), Vec::new());
            for (n, (key, row)) in (0u32..).zip(keys.iter().zip(rows)) {
                changes.extend(lock(row, by, key, *mode).ok()?);
                let expect = expect.get(n as usize).unwrap_or(&Expect::Any);
                sights.extend(sight(row, by, expect, *give).map(|s| (n, s)));
            }
            Some((changes, RowReply::Locked(ZERO, Vec::new(), sights)))
        }
        _ => None,
    }
}
