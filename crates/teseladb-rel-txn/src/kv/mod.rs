//! The ranges as the store of rows sees them (032 `Kv`), over the transaction of a session (033 FR-016).

mod changes;
mod columns;
mod sample;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_range::pushdown::Program;
use teseladb_range::rows::LockMode;
use teseladb_rel_core::services::{Direction, RowLock, WaitPolicy};
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_store::index::derived::Derived;
use teseladb_rel_store::kv::{
    Expect, Kept, Kv, KvChanges, KvCursor, KvPages, KvPart, KvPieces, KvSample, KvValue, KvWrite,
    LockOutcome, LockedAs, Place, ReadAt, ScanOpts, See, Span, SpanStats, Version, WriteBatch,
    choose,
};

use crate::client::{Client, Locked, Mark, Name, Put, Value, Waits, Wants, Written, dependencies};
use crate::port::{Cluster, Held};
use crate::service::{Given, Timeouts};
use crate::size::{Measurer, Turn};
use changes::Changes;
use columns::{Pieces, Worked};
use sample::Several;

/// The most rows a scan asks for at a time.
const PAGE: usize = 1_000;
/// How many it asks for first when nobody said how many will be read.
const FIRST_PAGE: usize = 100;

/// The ranges, for one session.
pub struct TxnKv {
    cluster: Rc<dyn Cluster>,
    client: Rc<RefCell<Client>>,
    given: Rc<RefCell<Given>>,
    timeouts: Rc<Cell<Timeouts>>,
}

fn mode(lock: RowLock) -> LockMode {
    match lock {
        RowLock::KeyShare => LockMode::KeyShare,
        RowLock::Share => LockMode::Share,
        RowLock::NoKeyUpdate => LockMode::NoKeyUpdate,
        RowLock::Update => LockMode::Update,
    }
}

fn found(v: Value) -> KvValue {
    KvValue { bytes: v.bytes, version: Version(v.name.0), pending: v.pending }
}

/// The interval of one key.
fn only(key: &[u8]) -> Vec<u8> {
    [key, &[0]].concat()
}

impl TxnKv {
    /// The ranges for a transaction, whose snapshots are in `given`.
    pub(crate) fn new(
        cluster: Rc<dyn Cluster>,
        client: Rc<RefCell<Client>>,
        given: Rc<RefCell<Given>>,
        timeouts: Rc<Cell<Timeouts>>,
    ) -> TxnKv {
        TxnKv { cluster, client, given, timeouts }
    }

    /// How much a span holds for this transaction.
    fn held(&self, span: &Span) -> SqlResult<Held> {
        // Its leaders count what is in their logs.
        self.client.borrow_mut().land_in((&span.start, &span.end), None)?;
        self.held_in_logs(span)
    }

    fn held_in_logs(&self, span: &Span) -> SqlResult<Held> {
        let ends = (span.start.as_slice(), span.end.as_slice());
        let view = self.client.borrow().view_in(ends);
        self.cluster.held(ends, &view)
    }

    /// About how much a span holds, as someone who wrote there or nobody measured it before. With `lands` what flies over it
    /// has to be in the logs to be counted.
    fn about_in_logs(
        &self,
        span: &Span,
        by: Option<Measurer>,
        lands: bool,
    ) -> SqlResult<SpanStats> {
        let ends = (span.start.as_slice(), span.end.as_slice());
        let measured = || if lands { self.held(span) } else { self.held_in_logs(span) };
        let Some(sizes) = self.cluster.sizes() else { return measured().map(stats_of) };
        // Asked before it is measured: what is written meanwhile makes it doubtful, and never better known than it is.
        let Some(writes) = self.cluster.writes(ends)? else { return measured().map(stats_of) };
        if let Some((keys, bytes)) = sizes.get(ends, by.as_ref(), writes) {
            let (leaders, here) = self.cluster.leaders(ends)?;
            return Ok(SpanStats { leaders, here, keys, bytes });
        }
        // Only one session of the core measures it at a time: the others plan with what was known of it.
        let _turn = match sizes.turn(ends) {
            Turn::Measure(turn) => turn,
            Turn::Known(keys, bytes) => {
                let (leaders, here) = self.cluster.leaders(ends)?;
                return Ok(SpanStats { leaders, here, keys, bytes });
            }
        };
        let held = measured()?;
        if !held.is_cut {
            sizes.keep(ends, by, writes, (held.keys, held.bytes));
        }
        Ok(stats_of(held))
    }

    fn waits(&self, wait: WaitPolicy) -> Waits {
        self.timeouts.get().waits(wait)
    }

    /// Whether a row that is there now was missing when the transaction read its key: it cannot commit, and hears of that
    /// before it hears of a duplicate.
    fn missed(&self, key: &[u8], now: &Value) -> SqlResult<bool> {
        let given = self.given.borrow();
        let Some(first) = given.first.clone().filter(|m| given.validated && m.has_read(key)) else {
            return Ok(false);
        };
        let read = self.client.borrow_mut().get(&first, None, &[key.to_vec()])?.pop().flatten();
        Ok(read.is_none_or(|v| v.name != now.name))
    }

    /// Whether the transaction holds one of some keys, or could not commit if another one wrote it.
    fn concerns(&self, puts: &[Put]) -> bool {
        let (client, given) = (self.client.borrow(), self.given.borrow());
        let read = given.first.as_ref().filter(|_| given.validated);
        puts.iter().any(|p| client.has_touched(&p.key) || read.is_some_and(|m| m.has_read(&p.key)))
    }

    /// Writes a batch in a transaction of its own, which has ended when this one goes on.
    fn write_apart(&self, puts: &[Put], waits: Waits) -> SqlResult<Written> {
        let mut client = Client::within(&self.client);
        let written = client.write(puts, &[], waits).and_then(|written| {
            if matches!(written, Written::Done(_)) {
                client.commit(None, false)?;
            }
            Ok(written)
        });
        // Nothing is left to undo once it committed; of a failure, the first error is the one that counts.
        let undone = client.abort();
        let written = written?;
        undone.map(|()| written)
    }

    /// The mark of a read: the one of a snapshot, which moves with it, or one of before.
    fn mark(&self, at: ReadAt) -> Rc<Mark> {
        self.given.borrow().mark(at.mark).unwrap_or_else(|| Mark::of(at.mark))
    }
}

fn stats_of(held: Held) -> SpanStats {
    let Held { leaders, here, keys, bytes, .. } = held;
    SpanStats { leaders, here, keys, bytes }
}

impl Kv for TxnKv {
    fn derived(&mut self) -> Option<Rc<Derived>> {
        self.cluster.derived()
    }

    fn get(&mut self, key: &[u8], at: ReadAt) -> SqlResult<Option<KvValue>> {
        Ok(self.get_many(&[key.to_vec()], at)?.pop().flatten())
    }

    fn get_many(&mut self, keys: &[Vec<u8>], at: ReadAt) -> SqlResult<Vec<Option<KvValue>>> {
        let mut client = self.client.borrow_mut();
        if at.see == See::Snapshot {
            let values = client.get(&self.mark(at), Some(at.order), keys)?;
            return Ok(values.into_iter().map(|v| v.map(found)).collect());
        }
        let last = |key: &Vec<u8>| {
            let (mut rows, _) = client.latest((key, &only(key)), 1, at.see == See::Dirty)?;
            Ok(rows.pop().map(|(_, v)| found(v)))
        };
        keys.iter().map(last).collect()
    }

    fn scan(&mut self, span: Span, at: ReadAt, opts: ScanOpts) -> SqlResult<Box<dyn KvCursor>> {
        let asked = usize::try_from(opts.limit).unwrap_or(PAGE);
        let page = if asked == 0 { FIRST_PAGE } else { asked.min(PAGE) };
        let left = Some(span).filter(|s| !s.is_empty());
        Ok(Box::new(Cursor {
            client: self.client.clone(),
            mark: self.mark(at),
            at,
            backward: opts.direction == Direction::Backward,
            page,
            to_the_end: asked == 0,
            left,
            rows: VecDeque::new(),
        }))
    }

    fn scan_columns(&mut self, span: Span, at: ReadAt) -> SqlResult<Option<Box<dyn KvPieces>>> {
        if at.see != See::Snapshot {
            return Ok(None);
        }
        let mut pieces = Pieces::new(self.client.clone(), self.mark(at), at, span);
        // The first ones say whether the ranges give them so.
        Ok(pieces.read()?.then(|| Box::new(pieces) as Box<dyn KvPieces>))
    }

    fn work(
        &mut self,
        span: Span,
        at: ReadAt,
        program: &Rc<Program>,
    ) -> SqlResult<Option<Box<dyn KvPages>>> {
        if at.see != See::Snapshot {
            return Ok(None);
        }
        let mut worked = Worked::new(self.client.clone(), (self.mark(at), at), span, program);
        Ok(worked.read()?.then(|| Box::new(worked) as Box<dyn KvPages>))
    }

    fn changes(
        &mut self,
        span: Span,
        since: Kept,
        at: ReadAt,
    ) -> SqlResult<Option<Box<dyn KvChanges>>> {
        let mark = self.mark(at);
        if since.seen > mark.ts() {
            return Ok(None);
        }
        let mut changes = Changes::new(self.client.clone(), (mark, at), span, since.from);
        Ok(changes.read()?.then(|| Box::new(changes) as Box<dyn KvChanges>))
    }

    fn write(&mut self, batch: WriteBatch) -> SqlResult<KvWrite> {
        let put = |op: teseladb_rel_store::kv::Op| Put {
            key: op.key,
            value: op.value.map(|v| v.to_vec()),
            wants: match op.expect {
                Expect::Any => Wants::Any,
                Expect::Absent => Wants::Absent,
                Expect::Version(v) => Wants::Name(Name(v.0)),
            },
            mode: mode(op.lock),
        };
        let puts: Vec<Put> = batch.ops.into_iter().map(put).collect();
        let (orders, waits) = (self.given.borrow().orders(), self.waits(batch.wait));
        let written = match batch.apart && !self.concerns(&puts) {
            true => self.write_apart(&puts, waits)?,
            false => self.client.borrow_mut().write(&puts, &orders, waits)?,
        };
        Ok(match written {
            Written::Done(name) => KvWrite::Done(Version(name.0)),
            Written::Exists { at, value } if self.missed(&puts[at].key, &value)? => {
                return Err(dependencies());
            }
            Written::Exists { at, value } => KvWrite::Exists { op: at, value: found(value) },
            Written::Changed { at, value, own } => {
                KvWrite::Changed { op: at, value: value.map(found), own }
            }
            Written::Blocked { at } => KvWrite::Blocked { op: at },
        })
    }

    fn lock(
        &mut self,
        keys: &[Vec<u8>],
        _: ReadAt,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<Vec<LockOutcome>> {
        let got = self.client.borrow_mut().lock(keys, mode(lock), self.waits(wait))?;
        let outcome = |held| if held { LockOutcome::Locked } else { LockOutcome::Blocked };
        Ok(got.into_iter().map(outcome).collect())
    }

    fn lock_as(
        &mut self,
        key: &[u8],
        at: ReadAt,
        (lock, wait): (RowLock, WaitPolicy),
        version: Version,
    ) -> SqlResult<LockedAs> {
        let (keys, wants) = ([key.to_vec()], [Wants::Name(Name(version.0))]);
        let (looks, waits) = ((&wants[..], false), self.waits(wait));
        let got = self.client.borrow_mut().lock_seeing(&keys, looks, mode(lock), waits)?.pop();
        let value = match got.unwrap_or(Locked::Blocked) {
            Locked::Blocked => return Ok(LockedAs::Blocked),
            Locked::Done | Locked::Has { expected: true, .. } => return Ok(LockedAs::Same),
            Locked::Has { value, .. } => value.map(found),
            Locked::Unsure => self.get(key, at.seeing(See::Latest))?,
        };
        let is_same = value.as_ref().is_some_and(|v| v.version == version);
        Ok(if is_same { LockedAs::Same } else { LockedAs::Other(value) })
    }

    fn unlock(&mut self, key: &[u8], _: ReadAt) -> SqlResult<()> {
        self.client.borrow_mut().unlock_last(key)
    }

    fn wait_for(&mut self, _: ReadAt, txn: u64, wait: WaitPolicy) -> SqlResult<bool> {
        self.client.borrow_mut().wait_for(txn, self.waits(wait))
    }

    fn counted(&mut self, key: &[u8]) -> SqlResult<u64> {
        self.client.borrow().counted(key)
    }

    fn counted_at_most(&mut self, keys: &[Vec<u8>], at: ReadAt) -> SqlResult<Vec<u64>> {
        let mark = self.mark(at);
        self.client.borrow_mut().counted_at_most(&mark, keys)
    }

    fn reserve(&mut self, key: &[u8], count: u64) -> SqlResult<u64> {
        let cache = u32::try_from(count)
            .map_err(|_| SqlError::internal(format!("cannot reserve {count} numbers at once")))?;
        self.client.borrow_mut().reserve(key, cache)
    }

    fn clear(&mut self, span: Span) -> SqlResult<()> {
        self.cluster.clear((&span.start, &span.end))
    }

    fn join_ranges(&mut self, span: &Span) -> SqlResult<usize> {
        self.cluster.join_ranges((&span.start, &span.end))
    }

    fn place(&mut self, _: ReadAt) -> SqlResult<Place> {
        let orders = self.given.borrow().orders();
        let mut client = self.client.borrow_mut();
        Ok(Place {
            txn: client.xid()?,
            order: client.orders.take()?,
            keep: Some(client.orders.keep(orders)),
        })
    }

    fn sample(&mut self, span: Span, at: ReadAt, how: (usize, u64)) -> SqlResult<KvSample> {
        let chosen = sample::pieces(&*self.cluster, &span, how)?;
        let open = |span| self.scan(span, at, ScanOpts::default());
        let sample = choose(&mut Several { spans: chosen.spans, open, at: None }, how)?;
        Ok(KvSample { total: (sample.total * chosen.each).round(), ..sample })
    }

    fn stats(&mut self, span: &Span) -> SqlResult<SpanStats> {
        let held = self.held(span)?;
        Ok(stats_of(held))
    }

    fn about(&mut self, span: &Span) -> SqlResult<SpanStats> {
        let ends = (span.start.as_slice(), span.end.as_slice());
        // What it wrote is added here while no log has it, and the size is that of everyone.
        let flown = self.client.borrow().flown_in(ends);
        let by = self.client.borrow().whose_in(ends).filter(|_| flown.is_none());
        let of = self.about_in_logs(span, by, flown.is_none())?;
        let (keys, bytes) = flown.unwrap_or_default();
        let (keys, bytes) =
            (of.keys.saturating_add_signed(keys), of.bytes.saturating_add_signed(bytes));
        Ok(SpanStats { keys, bytes, ..of })
    }

    fn leaders(&mut self, span: &Span) -> SqlResult<Vec<u64>> {
        Ok(self.cluster.leaders((&span.start, &span.end))?.0)
    }

    fn parts(&mut self, span: &Span) -> SqlResult<Vec<KvPart>> {
        self.cluster.pieces((&span.start, &span.end))
    }

    fn part_cuts(&mut self, part: &KvPart, places: &[u64]) -> SqlResult<Vec<Vec<u8>>> {
        let spans = self.cluster.piece_spans(part, places)?;
        Ok(spans.into_iter().map(|(start, _)| start).collect())
    }
}

/// A scan: it asks for the next rows when it has given the ones it had.
struct Cursor {
    client: Rc<RefCell<Client>>,
    mark: Rc<Mark>,
    at: ReadAt,
    backward: bool,
    page: usize,
    /// Whether all of it is going to be read, as far as is known.
    to_the_end: bool,
    left: Option<Span>,
    rows: VecDeque<(Vec<u8>, Value)>,
}

impl Cursor {
    /// Reads the next rows of what is left.
    fn read(&mut self, span: Span) -> SqlResult<()> {
        let mut client = self.client.borrow_mut();
        let ends = (span.start.as_slice(), span.end.as_slice());
        if self.at.see == See::Snapshot {
            let order = Some(self.at.order);
            // One more than the page says whether there is anything after it, which would be another request.
            let (page, more) = (self.page, usize::from(self.to_the_end));
            let (mut rows, mut next) =
                client.scan(&self.mark, order, ends, page + more, self.backward)?;
            if rows.len() > page
                && let Some((key, _)) = rows.pop()
            {
                next = Some(if self.backward { [key.as_slice(), &[0]].concat() } else { key });
            }
            self.rows.extend(rows);
            self.left = next.map(|k| match self.backward {
                true => Span { start: span.start, end: k },
                false => Span { start: k, end: span.end },
            });
            self.page = self.page.saturating_mul(2).min(PAGE);
            return Ok(());
        }
        // The last state is only read forward.
        let dirty = self.at.see == See::Dirty;
        let mut start = Some(span.start);
        while let Some(from) = start {
            let (rows, next) = client.latest((&from, &span.end), PAGE as u32, dirty)?;
            self.rows.extend(rows);
            start = next;
            if !self.backward && !self.rows.is_empty() {
                break;
            }
        }
        if self.backward {
            self.rows.make_contiguous().reverse();
        }
        self.left = start.map(|start| Span { start, end: span.end });
        Ok(())
    }
}

impl KvCursor for Cursor {
    fn next(&mut self) -> SqlResult<Option<(Vec<u8>, KvValue)>> {
        while self.rows.is_empty() {
            match self.left.take() {
                Some(span) => self.read(span)?,
                None => return Ok(None),
            }
        }
        Ok(self.rows.pop_front().map(|(k, v)| (k, found(v))))
    }
}
