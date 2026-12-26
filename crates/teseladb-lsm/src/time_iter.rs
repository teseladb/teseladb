//! Iteration by time (FR-018, research R5): every version written between two timestamps, for
//! change streams (014).
//!
//! Each memtable and each file keeps its lowest and highest timestamps, so a time scan opens only
//! the sources that overlap `(from, to]`; the rest are never read. A scan of one key opens them as it
//! gets to their highest timestamp, and leaves out the files whose filter does not have the key: who
//! wants its newest versions reads no more than the sources that may have them. Versions come in key
//! order and, within a key, from the newest. A `Retract` and the intent it hides do not show: the intent was
//! resolved, and its commit, if any, is a version of its own. Range tombstones of the interval
//! are given apart ([`TimeScan::tombstones`]).

use std::sync::Arc;

use teseladb_keys::Hlc;

use crate::cursor::{Cursor, MemCursor, Pos, Readahead};
use crate::entry::{self, Kind, RangeTombstone};
use crate::lsm::Lsm;
use crate::read::{Deferred, Item, Step, fetch};
use crate::sst::filter;
use crate::version::{Version, View};

/// A memtable or a file of a scan.
struct Source {
    cursor: Cursor,
    /// Its highest timestamp, until the scan gets there and opens it.
    asleep: Option<Hlc>,
}

impl Source {
    /// The entry it stands at, once it is open.
    fn key(&self) -> Option<&[u8]> {
        self.cursor.key().filter(|_| self.asleep.is_none())
    }
}

/// A scan by time in progress: call [`TimeScan::next`] until [`Step::Done`].
pub struct TimeScan {
    version: Arc<Version>,
    start: Vec<u8>,
    end: Vec<u8>,
    from: Hlc,
    to: Hlc,
    /// From the newest to the oldest.
    sources: Option<Vec<Source>>,
    tombstones: Vec<RangeTombstone>,
    last: Vec<u8>,
    /// A version whose value is still in its value file (FR-034).
    ready: Option<(Item, Box<Deferred>)>,
    finished: bool,
    /// Entries of its sources taken so far ([`TimeScan::walked`]).
    walked: u64,
    /// Why the last step stopped before the end, if the caller asked for less ([`TimeScan::next_up_to`]).
    stopped: Option<Stop>,
    /// The key whose other versions are not wanted ([`TimeScan::skip_older`]).
    skipped: Option<Vec<u8>>,
}

/// Why a scan by time stopped before the end: the next call goes on from there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// It took as many entries as the caller let it.
    Limit,
    /// What is left is of keys after the last one the caller asked for.
    Past,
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
            sources: None,
            tombstones: Vec::new(),
            last: Vec::new(),
            ready: None,
            finished: false,
            walked: 0,
            stopped: None,
            skipped: None,
        }
    }
}

/// Opens the sources that have a timestamp from this one on, at the last version the scan gave or where it starts: a memtable
/// may have newer ones since the scan began.
fn wake(sources: &mut [Source], (start, last): (&[u8], &[u8]), from: Hlc) {
    let first = if last.is_empty() { entry::first_version(start) } else { last.to_vec() };
    for s in sources.iter_mut().filter(|s| s.asleep.is_some_and(|max| max >= from)) {
        s.asleep = None;
        s.cursor.seek(first.clone());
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

    /// Whether it is of a single key.
    fn is_of_one_key(&self) -> bool {
        self.end.strip_suffix(&[0]) == Some(self.start.as_slice())
    }

    fn open(&mut self) -> Vec<Source> {
        let v = self.version.clone();
        let one = self.is_of_one_key();
        let hashes = one.then(|| filter::hashes(&self.start));
        let mut sources = Vec::new();
        for m in &v.memtables {
            let (Some(min), Some(max)) = m.times() else { continue };
            if !self.in_time(min, max) {
                continue;
            }
            self.take_tombstones(m.tombstones());
            sources
                .push(Source { cursor: Cursor::Mem(MemCursor::new(m.clone())), asleep: Some(max) });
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
            if hashes.is_some_and(|h| !t.may_contain(h)) {
                continue;
            }
            let cursor = Cursor::Table {
                table: t.clone(),
                data,
                pos: Pos::Done,
                ahead: Readahead::default(),
                level0: false,
                spare: Vec::new(),
            };
            sources.push(Source { cursor, asleep: Some(p.max_ts) });
        }
        if !one {
            wake(&mut sources, (&self.start, &[]), self.from);
        }
        sources
    }

    /// The entries of its sources the scan took so far, those it walked past among them: the versions out of
    /// `(from, to]` it skipped and the older copies of a version (023 FR-044).
    pub fn walked(&self) -> u64 {
        self.walked
    }

    /// Memtables and files the scan read so far.
    pub fn sources(&self) -> usize {
        self.sources.iter().flatten().filter(|s| s.asleep.is_none()).count()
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
        self.next_up_to(lsm, limit, None).ok()
    }

    /// [`TimeScan::next_within`] over the keys up to `last`, itself among them: whoever merges the scan with another one
    /// needs nothing beyond where that one is.
    pub fn next_up_to(
        &mut self,
        lsm: &mut Lsm,
        limit: u64,
        last: Option<&[u8]>,
    ) -> Result<Step, Stop> {
        lsm.reader.begin();
        let step = self.step(lsm, limit, last);
        if !matches!(step, Step::Miss(_)) {
            lsm.reader.finish();
        }
        self.stopped.take().map_or(Ok(step), Err)
    }

    fn step(&mut self, lsm: &mut Lsm, limit: u64, last: Option<&[u8]>) -> Step {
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
        if self.sources.is_none() {
            let opened = self.open();
            self.sources = Some(opened);
        }
        let r = &mut lsm.reader;
        let sources = self.sources.as_mut().expect("opened");
        loop {
            let mut waiting = None;
            for s in sources.iter_mut().filter(|s| s.asleep.is_none()) {
                match s.cursor.ready(r) {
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
            for (i, s) in sources.iter().enumerate() {
                if let Some(k) = s.key()
                    && min.is_none_or(|m| {
                        entry::compare(k, sources[m].key().expect("has a key")).is_lt()
                    })
                {
                    min = Some(i);
                }
            }
            // Those that may have a version as new as the next one are opened before it is given: of one they both have, the
            // order of the sources says which hides the other. Without a next one, the newest of those that are left.
            if let Some(newest) = sources.iter().filter_map(|s| s.asleep).max() {
                let next = min.and_then(|i| sources[i].key()).map(entry::split);
                let next = next.filter(|(logical, _)| *logical < self.end.as_slice());
                let from = next.map_or(newest, |(_, ts)| ts);
                if newest >= from {
                    wake(sources, (&self.start, &self.last), from);
                    continue;
                }
            }
            let Some(i) = min else {
                self.finished = true;
                return Step::Done;
            };
            // The caller's limits, not the end: the next call goes on from this entry.
            let cursor = &mut sources[i].cursor;
            let is_past = |last: &[u8]| entry::logical(cursor.key().expect("has a key")) > last;
            if last.is_some_and(is_past) {
                self.stopped = Some(Stop::Past);
                return Step::Done;
            }
            if self.walked >= limit {
                self.stopped = Some(Stop::Limit);
                return Step::Done;
            }
            self.walked += 1;
            let key = cursor.key().expect("has a key").to_vec();
            let (logical, ts) = entry::split(&key);
            if logical >= self.end.as_slice() {
                self.finished = true;
                return Step::Done;
            }
            if key == self.last {
                // An older copy of the version just taken (or the intent of a `Retract`).
                if let Err(e) = cursor.advance() {
                    return Step::Failed(e);
                }
                continue;
            }
            if self.skipped.as_deref() == Some(logical) {
                cursor.seek(entry::after_all_versions(logical));
                continue;
            }
            if ts > self.to {
                cursor.seek(entry::internal_key(logical, self.to));
                continue;
            }
            if ts <= self.from {
                cursor.seek(entry::after_all_versions(logical));
                continue;
            }
            let kind = cursor.kind();
            let (value, deferred) = match cursor.stored() {
                Ok(v) => v,
                Err(e) => return Step::Failed(e),
            };
            let item = Item { key: logical.to_vec(), ts, kind, value };
            self.last = key;
            if let Err(e) = cursor.advance() {
                return Step::Failed(e);
            }
            if kind != Kind::Retract {
                if let Some(d) = deferred {
                    self.ready = Some((item, d));
                    return self.step(lsm, limit, last);
                }
                return Step::Item(item);
            }
        }
    }
}
