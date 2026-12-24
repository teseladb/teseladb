//! Iteration by time (FR-018, research R5): every version written between two timestamps, for
//! change streams (014).
//!
//! Each memtable and each file keeps its lowest and highest timestamps, so a time scan opens only
//! the sources that overlap `(from, to]`; the rest are never read. Versions come in key order and,
//! within a key, from the newest. A `Retract` and the intent it hides do not show: the intent was
//! resolved, and its commit, if any, is a version of its own. Range tombstones of the interval
//! are given apart ([`TimeScan::tombstones`]).

use std::sync::Arc;

use teseladb_keys::Hlc;

use crate::cursor::{Cursor, MemCursor, Pos, Readahead};
use crate::entry::{self, Kind, RangeTombstone};
use crate::lsm::Lsm;
use crate::read::{Deferred, Item, Step, fetch};
use crate::version::{Version, View};

/// A scan by time in progress: call [`TimeScan::next`] until [`Step::Done`].
pub struct TimeScan {
    version: Arc<Version>,
    start: Vec<u8>,
    end: Vec<u8>,
    from: Hlc,
    to: Hlc,
    cursors: Option<Vec<Cursor>>,
    tombstones: Vec<RangeTombstone>,
    last: Vec<u8>,
    /// A version whose value is still in its value file (FR-034).
    ready: Option<(Item, Box<Deferred>)>,
    finished: bool,
    /// Entries of its sources taken so far ([`TimeScan::walked`]).
    walked: u64,
    /// Whether the last step stopped at the caller's limit ([`TimeScan::next_within`]).
    stopped: bool,
    /// The key whose other versions are not wanted ([`TimeScan::skip_older`]).
    skipped: Option<Vec<u8>>,
}

impl std::fmt::Debug for TimeScan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimeScan").field("from", &self.from).field("to", &self.to).finish()
    }
}

impl View {
    /// Every version of `[start, end)` with a timestamp in `(from, to]` (FR-018).
    pub fn scan_time(&self, start: &[u8], end: &[u8], from: Hlc, to: Hlc) -> TimeScan {
        TimeScan {
            version: self.version.clone(),
            start: start.to_vec(),
            end: end.to_vec(),
            from,
            to,
            cursors: None,
            tombstones: Vec::new(),
            last: Vec::new(),
            ready: None,
            finished: false,
            walked: 0,
            stopped: false,
            skipped: None,
        }
    }
}

impl TimeScan {
    fn in_time(&self, min: Hlc, max: Hlc) -> bool {
        max > self.from && min <= self.to
    }

    fn take_tombstones<'a>(&mut self, ts: impl IntoIterator<Item = &'a RangeTombstone>) {
        let (from, to) = (self.from, self.to);
        let (start, end) = (self.start.as_slice(), self.end.as_slice());
        self.tombstones.extend(
            ts.into_iter()
                .filter(|t| {
                    from < t.ts
                        && t.ts <= to
                        && t.start.as_slice() < end
                        && start < t.end.as_slice()
                })
                .cloned(),
        );
    }

    fn open(&mut self) -> Vec<Cursor> {
        let first = entry::first_version(&self.start);
        let v = self.version.clone();
        let mut cursors = Vec::new();
        for m in &v.memtables {
            let (Some(min), Some(max)) = m.times() else { continue };
            if !self.in_time(min, max) {
                continue;
            }
            self.take_tombstones(m.tombstones());
            let mut c = Cursor::Mem(MemCursor::new(m.clone()));
            c.seek(first.clone());
            cursors.push(c);
        }
        // Each file, then its history file with it as its data file (FR-031, FR-035).
        let files = v.tables().flat_map(|t| {
            std::iter::once((t, None)).chain(t.history.as_ref().map(|h| (h, Some(t.clone()))))
        });
        for (t, data) in files {
            let p = &t.props;
            if !self.in_time(p.min_ts, p.max_ts)
                || p.hi.as_slice() < self.start.as_slice()
                || p.lo.as_slice() >= self.end.as_slice()
            {
                continue;
            }
            self.take_tombstones(&p.tombstones);
            let pos = Pos::Seek(first.clone());
            cursors.push(Cursor::Table {
                table: t.clone(),
                data,
                pos,
                ahead: Readahead::default(),
                level0: false,
                spare: Vec::new(),
            });
        }
        cursors
    }

    /// The entries of its sources the scan took so far, those it walked past among them: the versions out of
    /// `(from, to]` it skipped and the older copies of a version (023 FR-044).
    pub fn walked(&self) -> u64 {
        self.walked
    }

    /// Memtables and files the scan reads (known once it has started).
    pub fn sources(&self) -> usize {
        self.cursors.as_ref().map_or(0, Vec::len)
    }

    /// Range tombstones over its range with a timestamp in `(from, to]` (known once it has
    /// started).
    pub fn tombstones(&self) -> &[RangeTombstone] {
        &self.tombstones
    }

    /// Leaves out the older versions of the key it gave last, without walking them: a search in each source goes past
    /// them.
    pub fn skip_older(&mut self) {
        self.skipped = (!self.last.is_empty()).then(|| entry::split(&self.last).0.to_vec());
    }

    /// The next version.
    pub fn next(&mut self, lsm: &mut Lsm) -> Step {
        self.next_within(lsm, u64::MAX).unwrap_or(Step::Done)
    }

    /// The next version, or `None` once the scan has taken `limit` entries of its sources in all ([`TimeScan::walked`])
    /// before it found one: the versions it walks past below `from` cost as much as those it gives, and a caller that
    /// lends its core between two calls bounds what one call takes (023 FR-044). The next call goes on from there.
    pub fn next_within(&mut self, lsm: &mut Lsm, limit: u64) -> Option<Step> {
        lsm.reader.begin();
        let step = self.step(lsm, limit);
        if !matches!(step, Step::Miss(_)) {
            lsm.reader.finish();
        }
        (!std::mem::take(&mut self.stopped)).then_some(step)
    }

    fn step(&mut self, lsm: &mut Lsm, limit: u64) -> Step {
        if let Some(e) = &lsm.reader.failure {
            return Step::Failed(e.clone());
        }
        if let Some((item, d)) = &mut self.ready {
            return match fetch(&mut lsm.reader, d) {
                Err(e) => Step::Failed(e),
                Ok(Err(token)) => Step::Miss(token),
                Ok(Ok(value)) => {
                    item.value = value;
                    Step::Item(self.ready.take().expect("checked").0)
                }
            };
        }
        if self.finished {
            return Step::Done;
        }
        if self.cursors.is_none() {
            let c = self.open();
            self.cursors = Some(c);
        }
        let r = &mut lsm.reader;
        let cursors = self.cursors.as_mut().expect("opened");
        loop {
            let mut waiting = None;
            for c in cursors.iter_mut() {
                match c.ready(r) {
                    Err(e) => return Step::Failed(e),
                    Ok(Some(t)) => {
                        waiting.get_or_insert(t);
                    }
                    Ok(None) => {}
                }
            }
            if let Some(t) = waiting {
                return Step::Miss(t);
            }
            let mut min: Option<usize> = None;
            for (i, c) in cursors.iter().enumerate() {
                if let Some(k) = c.key()
                    && min.is_none_or(|m| {
                        entry::compare(k, cursors[m].key().expect("has a key")).is_lt()
                    })
                {
                    min = Some(i);
                }
            }
            let Some(i) = min else {
                self.finished = true;
                return Step::Done;
            };
            if self.walked >= limit {
                // The caller's limit, not the end: the next call goes on from this entry.
                self.stopped = true;
                return Step::Done;
            }
            self.walked += 1;
            let key = cursors[i].key().expect("has a key").to_vec();
            let (logical, ts) = entry::split(&key);
            if logical >= self.end.as_slice() {
                self.finished = true;
                return Step::Done;
            }
            if key == self.last {
                // An older copy of the version just taken (or the intent of a `Retract`).
                if let Err(e) = cursors[i].advance() {
                    return Step::Failed(e);
                }
                continue;
            }
            if self.skipped.as_deref() == Some(logical) {
                cursors[i].seek(entry::after_all_versions(logical));
                continue;
            }
            if ts > self.to {
                cursors[i].seek(entry::internal_key(logical, self.to));
                continue;
            }
            if ts <= self.from {
                cursors[i].seek(entry::after_all_versions(logical));
                continue;
            }
            let kind = cursors[i].kind();
            let (value, deferred) = match cursors[i].stored() {
                Ok(v) => v,
                Err(e) => return Step::Failed(e),
            };
            let item = Item { key: logical.to_vec(), ts, kind, value };
            self.last = key;
            if let Err(e) = cursors[i].advance() {
                return Step::Failed(e);
            }
            if kind != Kind::Retract {
                if let Some(d) = deferred {
                    self.ready = Some((item, d));
                    return self.step(lsm, limit);
                }
                return Step::Item(item);
            }
        }
    }
}
