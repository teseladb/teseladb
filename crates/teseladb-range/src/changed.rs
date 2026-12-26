//! What changed in an interval of a range since a mark, as a read at another one sees it (032 `Kv::changes`): for each key
//! whose visible version came after, its value, so that whoever kept the interval as it was brings it up to date without
//! reading it all.
//!
//! The read walks the versions of `(since, at]`. A transaction that is still open may have written there and commit above
//! `at`, with its intent below: who reads next from `at` on would not find it. So the read says up to which mark it is
//! whole ([`ChangedPage::upto`]), below every intent it left out, and the next one goes on from there. What a transaction
//! writes after the read goes above `at`, since the read is noted as any other. With that, no read looks for intents of
//! others below its `since`. Those of its own come whole every time, wherever they are ([`Since::own`]).

use std::cell::RefCell;

use teseladb_hlc::Hlc;
use teseladb_lsm::{Kind, Lsm, Step, TimeScan};
use teseladb_types::{DecodeError, Decoder, Encoder};

use crate::intents::{Intent, IntentOp, pred};
use crate::push::{Decision, Known, Met, ReadFault, SCAN_STEP_ENTRIES, TxnView};
use crate::rows::NOBODY;
use crate::sm::split_value;

/// The newest mark: the reader's own intents are looked for up to it.
const NEWEST: Hlc = Hlc { physical: u64::MAX, logical: u32::MAX };
/// The bytes a page gives at most, besides those of its last key.
const BYTES: usize = 1 << 20;

/// From where a read of what changed goes, both marks left out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Since {
    /// What was committed comes from here on.
    pub all: Hlc,
    /// What the reader's own transaction wrote is above this, which may be below the other one: it comes whole.
    pub own: Hlc,
}

impl From<Hlc> for Since {
    fn from(mark: Hlc) -> Since {
        Since { all: mark, own: mark }
    }
}

/// A key that changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    /// The key.
    pub key: Vec<u8>,
    /// Its value, `None` when it was removed.
    pub value: Option<Vec<u8>>,
    /// Whether the reader's own transaction wrote it. What was committed below it comes before, if it changed too.
    pub own: bool,
}

/// Some of the keys that changed, in their order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedPage {
    /// The keys.
    pub rows: Vec<Changed>,
    /// Where to go on; `None` when it was all.
    pub next: Option<Vec<u8>>,
    /// The mark the page is whole up to: the next read of these keys goes from it.
    pub upto: Hlc,
}

impl ChangedPage {
    /// Writes the page.
    pub fn encode(&self, e: &mut Encoder) {
        e.var(self.rows.len() as u64);
        for row in &self.rows {
            e.bytes(&row.key).bool(row.own).bool(row.value.is_some());
            if let Some(value) = &row.value {
                e.bytes(value);
            }
        }
        e.bool(self.next.is_some());
        if let Some(next) = &self.next {
            e.bytes(next);
        }
        e.u64(self.upto.physical).u32(self.upto.logical);
    }

    /// Reads a page.
    ///
    /// # Errors
    ///
    /// The bytes are not one.
    pub fn decode(d: &mut Decoder<'_>) -> Result<ChangedPage, DecodeError> {
        let mut rows = Vec::new();
        // Every row takes a byte at least, so a count past the bytes that are left ends at the first one that is missing.
        for _ in 0..d.var()? {
            let (key, own) = (d.bytes()?.to_vec(), d.bool()?);
            let value = if d.bool()? { Some(d.bytes()?.to_vec()) } else { None };
            rows.push(Changed { key, value, own });
        }
        let next = if d.bool()? { Some(d.bytes()?.to_vec()) } else { None };
        Ok(ChangedPage { rows, next, upto: Hlc { physical: d.u64()?, logical: d.u32()? } })
    }
}

/// A read of what changed, in progress.
pub(crate) struct ChangedScan {
    cursor: TimeScan,
    since: Hlc,
    read_ts: Hlc,
    uncertain_to: Option<Hlc>,
    limit: usize,
    page: ChangedPage,
    bytes: usize,
    /// The key it looks at, and whether what is committed of it is known.
    key: Vec<u8>,
    settled: bool,
    paused: bool,
    /// The owners it met.
    met: Met,
}

impl ChangedScan {
    /// A read of `[start, end)` from a mark on, of about `limit` keys.
    pub(crate) fn new(
        lsm: &RefCell<Lsm>,
        (start, end): (&[u8], &[u8]),
        (since, read_ts, uncertain_to): (Since, Hlc, Option<Hlc>),
        own: bool,
        limit: usize,
    ) -> ChangedScan {
        // The reader's own intents count at whatever mark they are.
        let (from, to) =
            if own { (since.all.min(since.own), NEWEST) } else { (since.all, read_ts) };
        let cursor = lsm.borrow().view().scan_time(start, end, from, to);
        ChangedScan {
            cursor,
            since: since.all,
            read_ts,
            uncertain_to,
            limit,
            page: ChangedPage { rows: Vec::new(), next: None, upto: read_ts },
            bytes: 0,
            key: Vec::new(),
            settled: false,
            paused: false,
            met: Met::default(),
        }
    }

    /// Whether the last step stopped at its entries and not for a block: the read goes on at once.
    pub(crate) fn paused(&self) -> bool {
        self.paused
    }

    fn give(&mut self, value: Option<Vec<u8>>, own: bool) {
        self.bytes += self.key.len() + value.as_ref().map_or(0, Vec::len);
        let row = Changed { key: self.key.clone(), value, own };
        // The versions of a key come from the newest, and what is committed goes first.
        let below =
            self.page.rows.last().is_some_and(|last| !own && last.own && last.key == row.key);
        let at = self.page.rows.len() - usize::from(below);
        self.page.rows.insert(at, row);
    }

    /// An intent of the key it looks at.
    fn intent(&mut self, bytes: &[u8], at: Hlc, view: &TxnView) -> Result<(), ReadFault> {
        let intent = Intent::decode(bytes).map_err(|_| ReadFault::Unavailable)?;
        let txn = intent.txn;
        let own = view.own == Some(txn);
        if ((at > self.read_ts || at <= self.since) && !own) || txn == NOBODY {
            return Ok(());
        }
        let left_out = match view.known.get(&txn) {
            _ if own => true,
            Some(Known::Committed(c)) => *c > self.read_ts,
            Some(Known::Pushed) => true,
            Some(Known::Aborted) | None => false,
        };
        if left_out {
            self.page.upto = self.page.upto.min(pred(at));
        }
        match view.decide(&self.key, intent, at, (self.read_ts, self.uncertain_to)) {
            Decision::Value(op) => {
                let value = match op {
                    IntentOp::Put { value, .. } => Some(value),
                    IntentOp::Delete => None,
                };
                self.give(value, own);
                self.settled = !own;
                Ok(())
            }
            Decision::Below(_) => Ok(()),
            Decision::Push(owner) => {
                self.met.add(vec![owner], self.cursor.walked());
                Ok(())
            }
            Decision::Uncertain(c) => Err(ReadFault::Uncertain(c)),
        }
    }

    /// The page, once it is read; `None` while a block is being read or when the step took its entries.
    pub(crate) fn step(
        &mut self,
        lsm: &RefCell<Lsm>,
        view: &TxnView,
    ) -> Option<Result<ChangedPage, ReadFault>> {
        let limit = self.cursor.walked() + SCAN_STEP_ENTRIES;
        self.paused = false;
        loop {
            let Some(step) = self.cursor.next_within(&mut lsm.borrow_mut(), limit) else {
                self.paused = true;
                return None;
            };
            let item = match step {
                Step::Item(item) => item,
                Step::Done => {
                    return Some(self.met.take().map_or_else(|| Ok(self.page.clone()), Err));
                }
                Step::Miss(_) => return None,
                Step::Failed(_) => return Some(Err(ReadFault::Unavailable)),
            };
            if item.key != self.key {
                let full = self.page.rows.len() >= self.limit || self.bytes >= BYTES;
                if full || self.met.enough(self.cursor.walked()) {
                    if let Some(fault) = self.met.take() {
                        return Some(Err(fault));
                    }
                    self.page.next = Some(item.key);
                    return Some(Ok(self.page.clone()));
                }
                (self.key, self.settled) = (item.key, false);
            }
            if self.settled {
                continue;
            }
            match item.kind {
                Kind::Intent => {
                    if let Err(e) = self.intent(&item.value, item.ts, view) {
                        return Some(Err(e));
                    }
                }
                Kind::Put | Kind::Delete if item.ts > self.read_ts => {}
                Kind::Put | Kind::Delete if item.ts <= self.since => self.settled = true,
                Kind::Put => {
                    let Some((_, value)) = split_value(&item.value) else {
                        return Some(Err(ReadFault::Unavailable));
                    };
                    self.give(Some(value.to_vec()), false);
                    self.settled = true;
                }
                Kind::Delete => {
                    self.give(None, false);
                    self.settled = true;
                }
                Kind::Retract => {}
            }
        }
    }
}
