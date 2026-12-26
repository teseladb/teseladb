//! What a session of `rel-txn` runs on its thread: the transactions of SQL as they are, over a cluster that asks the
//! simulator for everything.

use std::rc::Rc;

use teseladb_rel_core::services::{Isolation, RowLock, WaitPolicy};
use teseladb_rel_core::session::Services;
use teseladb_rel_core::{Session, SqlError, SqlResult, Txn, states};
use teseladb_rel_store::kv::{Expect, KvSource, KvValue, KvWrite, ReadAt, WriteBatch};
use teseladb_rel_testkit::Kit;
use teseladb_rel_txn::port::Cluster;
use teseladb_rel_txn::prepared;
use teseladb_rel_txn::service::Txns;

use crate::checkers::snapshot_isolation::MicroOp;
use crate::workloads::rel_cluster::remote::Remote;

/// How long a session thinks at most without saying that it goes on.
const BEAT_MS: u64 = 500;

/// A step of a transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Work {
    /// A statement that reads some lists.
    Read(Vec<Vec<u8>>),
    /// A statement that appends a value to a list.
    Append(Vec<u8>, i64),
    /// A statement that locks a row.
    Lock(Vec<u8>, RowLock),
    /// `SAVEPOINT`.
    Save,
    /// `ROLLBACK TO` the last savepoint, which goes with it.
    Undo,
    /// Nothing for some milliseconds.
    Think(u64),
}

/// How a transaction has to end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Commit,
    Rollback,
    /// `PREPARE TRANSACTION` with this name.
    Prepare(String),
}

/// What a session does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Run(Isolation, Vec<Work>, End),
    /// Commits a prepared transaction, or undoes it.
    Finish(String, bool),
    /// Commits every prepared transaction there is.
    FinishAll,
}

/// How it went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    Committed,
    Aborted,
    Prepared,
    Unknown,
}

/// What a session tells before it asks for its next plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    /// Its first one.
    New,
    /// What stands of a transaction, the appends that were undone in it, how it ended and why.
    Ran(Vec<MicroOp>, Vec<MicroOp>, Fate, Option<String>),
    /// The prepared transactions that it ended.
    Finished(Vec<(String, Fate)>),
}

/// A list, as its values with commas between them.
fn decode(value: Option<&KvValue>) -> Vec<i64> {
    let text = value.map(|v| String::from_utf8_lossy(&v.bytes).into_owned()).unwrap_or_default();
    text.split(',').filter_map(|v| v.parse().ok()).collect()
}

/// The name of a key in the history.
pub fn name(key: &[u8]) -> String {
    String::from_utf8_lossy(&key[1..]).into_owned()
}

fn serialization() -> SqlError {
    SqlError::new(states::T_R_SERIALIZATION_FAILURE, "could not serialize access")
}

struct Conn {
    kit: Kit,
    txns: Rc<Txns>,
    cluster: Rc<dyn Cluster>,
    /// What the transaction did, and where each savepoint is in it.
    ops: Vec<MicroOp>,
    saves: Vec<usize>,
    undone: Vec<MicroOp>,
    /// Why the last transaction did not commit.
    why: Option<String>,
}

impl Conn {
    /// Runs a statement with its snapshot.
    fn statement<T>(
        &mut self,
        run: impl FnOnce(&Txns, &mut Session, ReadAt) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let (txns, s) = (self.txns.clone(), &mut self.kit.session);
        let snapshot = txns.statement_snapshot(s)?;
        txns.push_snapshot(s, snapshot);
        let result = txns.at(s).and_then(|at| run(&txns, s, at));
        txns.pop_snapshot(s);
        let value = result?;
        txns.command_counter_increment(s)?;
        Ok(value)
    }

    fn read(&mut self, keys: &[Vec<u8>]) -> SqlResult<()> {
        let values = self.statement(|txns, s, at| txns.kv(s)?.borrow_mut().get_many(keys, at))?;
        let read = |(key, value): (&Vec<u8>, &Option<KvValue>)| MicroOp::Read {
            key: name(key),
            list: decode(value.as_ref()),
        };
        self.ops.extend(keys.iter().zip(&values).map(read));
        Ok(())
    }

    /// What the executor does to change a row: in READ COMMITTED it goes on from the row as others left it.
    fn append(&mut self, key: &[u8], value: i64) -> SqlResult<()> {
        let list = self.statement(|txns, s, at| {
            let again = txns.isolation(s) < Isolation::RepeatableRead;
            let kv = txns.kv(s)?;
            let mut row = kv.borrow_mut().get(key, at)?;
            loop {
                let list = decode(row.as_ref());
                let text: Vec<String> = list.iter().chain([&value]).map(i64::to_string).collect();
                let mut batch = WriteBatch { at, wait: WaitPolicy::Block, ..WriteBatch::default() };
                let expect = row.as_ref().map_or(Expect::Absent, |r| Expect::Version(r.version));
                batch.add(key.to_vec(), Some(text.join(",").as_str().into()), expect);
                row = match kv.borrow_mut().write(batch)? {
                    KvWrite::Done(_) => return Ok(list),
                    KvWrite::Exists { value, .. } if again => Some(value),
                    KvWrite::Changed { value, .. } if again => value,
                    _ => return Err(serialization()),
                };
            }
        })?;
        self.ops.push(MicroOp::Read { key: name(key), list });
        self.ops.push(MicroOp::Append { key: name(key), value });
        Ok(())
    }

    fn work(&mut self, work: &Work) -> SqlResult<()> {
        match work {
            Work::Read(keys) => self.read(keys),
            Work::Append(key, value) => {
                // Until it is done it may be there.
                self.append(key, *value).inspect_err(|_| {
                    self.undone.push(MicroOp::Append { key: name(key), value: *value });
                })
            }
            Work::Lock(key, lock) => self.statement(|txns, s, at| {
                let keys = std::slice::from_ref(key);
                txns.kv(s)?.borrow_mut().lock(keys, at, *lock, WaitPolicy::Block).map(drop)
            }),
            Work::Save => {
                self.saves.push(self.ops.len());
                self.txns.clone().sub_begin(&mut self.kit.session)
            }
            Work::Undo => {
                let Some(from) = self.saves.pop() else { return Ok(()) };
                self.txns.clone().sub_abort(&mut self.kit.session)?;
                let gone = self.ops.drain(from..);
                self.undone.extend(gone.filter(|op| matches!(op, MicroOp::Append { .. })));
                Ok(())
            }
            Work::Think(ms) => {
                let mut left = *ms;
                while left > 0 {
                    let part = left.min(BEAT_MS);
                    self.cluster.sleep_ms(part)?;
                    self.txns.clone().beat(&mut self.kit.session)?;
                    left -= part;
                }
                Ok(())
            }
        }
    }

    /// Whether an error at the end of a transaction says that it did not commit.
    fn fate(e: &SqlError) -> Fate {
        match e.code == states::T_R_SERIALIZATION_FAILURE {
            true => Fate::Aborted,
            false => Fate::Unknown,
        }
    }

    fn run(
        &mut self,
        isolation: Isolation,
        works: &[Work],
        end: &End,
        ending: impl FnOnce() -> SqlResult<()>,
    ) -> Fate {
        (self.ops, self.saves, self.undone, self.why) = Default::default();
        let txns = self.txns.clone();
        let done = txns
            .begin(&mut self.kit.session, isolation, false, false)
            .and_then(|()| works.iter().try_for_each(|w| self.work(w)));
        let s = &mut self.kit.session;
        self.why = done.as_ref().err().map(|e| format!("{:?}: {}", e.code, e.message));
        if done.is_err() || *end == End::Rollback {
            // It does not commit, whether or not the ranges hear of it.
            let _ = txns.rollback(s);
            return Fate::Aborted;
        }
        while txns.depth(s) > 1 {
            if txns.sub_commit(s).is_err() {
                let _ = txns.rollback(s);
                return Fate::Aborted;
            }
        }
        let (ended, fate) = match end {
            End::Prepare(gid) => (ending().and_then(|()| txns.prepare(s, gid)), Fate::Prepared),
            _ => (ending().and_then(|()| txns.commit(s)), Fate::Committed),
        };
        match ended {
            Ok(()) => fate,
            Err(e) => {
                self.why = Some(format!("{:?} at the end: {}", e.code, e.message));
                // One that is undone without a complaint did not commit, whatever its commit said.
                match txns.rollback(s) {
                    Ok(()) if fate == Fate::Committed => Fate::Aborted,
                    _ => Conn::fate(&e),
                }
            }
        }
    }

    fn finish(&mut self, gid: &str, commit: bool) -> Fate {
        let (txns, s) = (self.txns.clone(), &mut self.kit.session);
        let done = txns
            .begin(s, Isolation::ReadCommitted, false, false)
            .and_then(|()| txns.finish_prepared(s, gid, commit));
        let _ = txns.rollback(s);
        match done {
            Ok(()) if commit => Fate::Committed,
            Ok(()) => Fate::Aborted,
            Err(_) => Fate::Unknown,
        }
    }
}

/// Runs what the simulator plans until it closes the session.
pub fn body(remote: Remote<Plan, Report>) {
    let remote = Rc::new(remote);
    let txns = Rc::new(Txns::new(remote.clone()));
    let txn: Rc<dyn Txn> = txns.clone();
    let kit = Kit::with_catalogs(&[], Vec::new(), |services| Services { txn, ..services });
    let mut conn = Conn {
        kit,
        txns,
        cluster: remote.clone(),
        ops: Vec::new(),
        saves: Vec::new(),
        undone: Vec::new(),
        why: None,
    };
    for (name, value) in
        [("max_prepared_transactions", "10"), ("deadlock_timeout", "50"), ("lock_timeout", "8000")]
    {
        conn.kit.session.guc.set(name, value);
    }
    let mut report = Report::New;
    while let Some(plan) = remote.next(report) {
        report = match plan {
            Plan::Run(isolation, works, end) => {
                let fate = conn.run(isolation, &works, &end, || remote.ending());
                let (ops, undone) =
                    (std::mem::take(&mut conn.ops), std::mem::take(&mut conn.undone));
                Report::Ran(ops, undone, fate, conn.why.take())
            }
            Plan::Finish(gid, commit) => {
                let fate = conn.finish(&gid, commit);
                Report::Finished(vec![(gid, fate)])
            }
            Plan::FinishAll => {
                let all = prepared::list(&conn.cluster).unwrap_or_default();
                let done = all.into_iter().map(|(_, p)| {
                    let fate = conn.finish(&p.gid, true);
                    (p.gid, fate)
                });
                Report::Finished(done.collect())
            }
        };
    }
}
