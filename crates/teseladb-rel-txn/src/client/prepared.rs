//! `PREPARE TRANSACTION` over the ranges (033 FR-011, `spec/tla/PreparedReads.tla`). The name of a prepared transaction is
//! a key that it is removing: nobody else can take the name while it is there, and it leaves nothing when it ends.

use teseladb_hlc::Hlc;
use teseladb_keys::rel::TableSpace;
use teseladb_range::host::{RangeError, Reply, TxnOp};
use teseladb_range::intents::{Push, TxnId, TxnRecord, TxnStatus, is_abandoned, record_key, succ};
use teseladb_range::rows::record::{Prepared, RecordChange};
use teseladb_range::rows::{LockMode, Peeked, RowEnd, Span};
use teseladb_rel_core::SqlResult;

use super::ids::xid_of;
use super::write::{Put, Wants, Written};
use super::{Client, Mark, Waits, dependencies, failed, releases, unexpected};
use crate::prepared::reads_of;

/// The part of the names among those of the table 0, which no table has.
const NAMES: u32 = 0xFFFF_FFFA;
/// How many keys are looked at at once.
const PAGE: u32 = 1_000;
/// How long who commits waits for one that is being prepared to say what it read.
const BEING_PREPARED_MS: u64 = 100;

fn name_key(gid: &str) -> Vec<u8> {
    let mut key = TableSpace { database: 0, table: 0 }.part(NAMES);
    key.extend_from_slice(gid.as_bytes());
    key
}

/// Whether a key is in some intervals, which are in order and apart.
fn inside(spans: &[Span], key: &[u8]) -> bool {
    let at = spans.partition_point(|(start, _)| start.as_slice() <= key);
    at.checked_sub(1).is_some_and(|at| key < spans[at].1.as_slice())
}

impl Client {
    /// Every key of an interval as it is.
    fn all(
        &self,
        span: &Span,
        mut each: impl FnMut(&Client, Vec<Peeked>) -> SqlResult<()>,
    ) -> SqlResult<()> {
        let mut start = span.0.clone();
        while start < span.1 {
            let (keys, next) = self.peek((&start, &span.1), PAGE)?;
            each(self, keys)?;
            match next {
                Some(next) => start = next,
                None => break,
            }
        }
        Ok(())
    }

    pub(super) fn record_now(&self, txn: TxnId) -> SqlResult<Option<TxnRecord>> {
        match self.one(record_key(txn), TxnOp::ReadRecord { txn })? {
            Ok(Reply::Record(r)) => Ok(Some(r)),
            Err(RangeError::NoSuchTransaction) => Ok(None),
            Ok(other) => Err(unexpected(&other)),
            Err(e) => Err(failed(&e)),
        }
    }

    /// The record of another transaction, which is undone first when it has said nothing since `intent_ts` or for too long.
    pub(super) fn record_unless_abandoned(
        &self,
        txn: TxnId,
        intent_ts: Hlc,
    ) -> SqlResult<Option<TxnRecord>> {
        let record = self.record_now(txn)?;
        if !is_abandoned(record.as_ref(), txn, intent_ts, self.cluster.now()) {
            return Ok(record);
        }
        let push = TxnOp::PushTxn { txn, push: Push::AbortIfAbandoned { intent_ts } };
        match self.one(record_key(txn), push)? {
            Ok(Reply::Record(r)) => Ok(Some(r)),
            Ok(other) => Err(unexpected(&other)),
            Err(e) => Err(failed(&e)),
        }
    }

    /// The names taken, with who has each one and the last mark at which one that had it committed.
    fn names(&self) -> SqlResult<Vec<Peeked>> {
        let space = TableSpace { database: 0, table: 0 };
        let mut names = Vec::new();
        self.all(&(space.part(NAMES), space.part(NAMES + 1)), |_, keys| {
            names.extend(keys);
            Ok(())
        })?;
        Ok(names)
    }

    /// The prepared transactions, by name.
    pub fn prepared(&self) -> SqlResult<Vec<TxnRecord>> {
        let mut found = Vec::new();
        for (txn, _) in self.names()?.into_iter().filter_map(|n| n.writing) {
            found.extend(self.record_now(txn)?.filter(is_prepared));
        }
        Ok(found)
    }

    /// The prepared transaction of a name.
    pub fn prepared_as(&self, gid: &str) -> SqlResult<Option<TxnRecord>> {
        let key = name_key(gid);
        let (keys, _) = self.peek((&key, &[key.as_slice(), &[0]].concat()), 1)?;
        let Some((txn, _)) = keys.into_iter().next().and_then(|p| p.writing) else {
            return Ok(None);
        };
        Ok(self.record_now(txn)?.filter(is_prepared))
    }

    /// Whether something written stands in the way of the reads of a SERIALIZABLE transaction that is prepared: its commit
    /// cannot fail, so whoever would change them fails. Those that already ended go below this one.
    ///
    /// # Errors
    ///
    /// 40001.
    pub(super) fn guard(&mut self) -> SqlResult<()> {
        let own = self.own.map(|o| o.id);
        for name in self.names()? {
            if let Some((at, _)) = name.committed {
                self.floor = self.floor.max(succ(at));
            }
            let Some((txn, _)) = name.writing.filter(|w| Some(w.0) != own) else { continue };
            let reads = self.kept_as_read(txn, name.ts)?;
            if self.keys.keys().any(|k| inside(&reads, k)) {
                return Err(dependencies());
            }
        }
        Ok(())
    }

    /// What nobody changes until the end of the transaction that has a name since a mark: nothing when it already ended.
    fn kept_as_read(&mut self, txn: TxnId, since: Hlc) -> SqlResult<Vec<Span>> {
        for _ in 0..=BEING_PREPARED_MS {
            // Its record was there before its name. One that is not there went with its leader, and its transaction does not
            // know it yet: whoever waits for it creates it again (`spec/tla/PreparedReads.tla`).
            let record = self.record_unless_abandoned(txn, since)?;
            match record.as_ref().map(|r| (r.status, r.commit_ts)) {
                Some((TxnStatus::Aborted, _)) => return Ok(Vec::new()),
                Some((TxnStatus::Committed, at)) => {
                    self.floor = self.floor.max(succ(at));
                    return Ok(Vec::new());
                }
                Some((TxnStatus::Pending, _)) | None => {}
            }
            if let Some(p) = record.and_then(|r| r.sql).and_then(|s| s.prepared) {
                return reads_of(&p.state);
            }
            self.cluster.sleep_ms(1)?;
            self.beat()?;
        }
        // What it read is not known yet, and two that are being prepared would wait for each other.
        Err(dependencies())
    }

    /// Takes a name for the transaction: `false` when another has it.
    pub fn take_name(&mut self, gid: &str) -> SqlResult<bool> {
        // Who commits meanwhile finds by its record that it is being prepared.
        self.has_record()?;
        let put =
            Put { key: name_key(gid), value: None, wants: Wants::Any, mode: LockMode::Update };
        let written = self.write(&[put], &[], Waits::default())?;
        Ok(matches!(written, Written::Done(_)))
    }

    /// Whether it wrote anything: what it locked changes nothing for the others once it ends.
    pub fn has_written(&self) -> bool {
        self.wrote
    }

    /// What was read at a mark, once it is sure that nobody changes it before the end of the transaction, whenever that is.
    /// It already has its name.
    ///
    /// # Errors
    ///
    /// 40001: something changed.
    pub fn settle(&mut self, mark: &Mark) -> SqlResult<Vec<Span>> {
        self.guard()?;
        let to = self.floor.max(self.cluster.mark()?);
        if self.unchanged(mark, to, true)?.is_none() {
            return Err(dependencies());
        }
        Ok(mark.reads.borrow_mut().intervals().to_vec())
    }

    /// Takes the locks that another client of the session has in some keys.
    pub fn take_over(&mut self, from: &Client, keys: &[Vec<u8>]) -> SqlResult<()> {
        let to = self.own()?.id;
        let Some(holder) = from.own else { return Ok(()) };
        let order = self.orders.take()?;
        keys.iter().for_each(|k| self.touch(k, order));
        self.in_log = true;
        self.release_keys(holder.id, &RowEnd::Handed(to, order), keys)
    }

    /// Leaves the transaction prepared. From here on this is another one that has done nothing.
    pub fn leave_prepared(&mut self, prepared: Prepared) -> SqlResult<()> {
        let own = self.has_record()?;
        self.land()?;
        let prepared = Prepared { next: self.orders.last().saturating_add(1), ..prepared };
        let (spans, undone) = self.left();
        let change = RecordChange::Prepare {
            spans,
            undone,
            // Its reads stand whatever its mark is.
            validated: None,
            ts: self.floor,
            prepared,
        };
        self.record(change)?.map_err(|e| failed(&e))?;
        self.cluster.leave_xid(own.xid);
        self.renew();
        Ok(())
    }

    /// Ends a prepared transaction: `false` when another session did it before, or undid the attempt that this client is.
    pub fn end_prepared(&self, r: &TxnRecord, commit: bool) -> SqlResult<bool> {
        let ts = self.floor.max(self.cluster.mark()?);
        let wanted = if commit { TxnStatus::Committed } else { TxnStatus::Aborted };
        let change = match commit {
            true => RecordChange::CommitPrepared { ts, attempt: self.attempt() },
            false => RecordChange::Abort { spans: Vec::new() },
        };
        let r = match self.record_of(r.txn, change, false)? {
            Ok(r) if r.status == wanted => r,
            Ok(_) | Err(RangeError::NoSuchTransaction) => return Ok(false),
            Err(e) => return Err(failed(&e)),
        };
        let undone = r.sql.as_ref().map(|s| s.undone.clone()).unwrap_or_default();
        let (at, end) = match commit {
            true => (r.commit_ts, RowEnd::Committed(r.commit_ts, undone)),
            false => (ts, RowEnd::Aborted),
        };
        if let Some(xid) = xid_of(r.txn) {
            self.cluster.end_xid(xid, at);
            if commit {
                self.cluster.committed(xid, at);
            }
        }
        // Whoever meets what is left resolves it by its record: nobody waits for this.
        for span in &r.spans {
            self.all(span, |client, keys| {
                let has = |p: &Peeked| {
                    p.writing.as_ref().is_some_and(|w| w.0 == r.txn)
                        || p.locks.iter().any(|l| l.txn == r.txn)
                };
                let keys: Vec<Vec<u8>> = keys.into_iter().filter(has).map(|p| p.key).collect();
                let parts = client.by_range(&keys)?;
                client.cluster.post(releases(r.txn, &end, &keys, &parts));
                Ok(())
            })?;
        }
        if commit {
            self.cluster.reach(at)?
        }
        Ok(true)
    }
}

fn is_prepared(r: &TxnRecord) -> bool {
    r.status == TxnStatus::Pending && r.sql.as_ref().is_some_and(|s| s.prepared.is_some())
}
