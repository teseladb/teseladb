//! Sessions of SQL over the cluster of the tests.

use std::rc::Rc;

use teseladb_rel_core::services::{Isolation, PreparedEnd, WaitPolicy};
use teseladb_rel_core::{Datum, FnCall, FnState, Oid, Row, Session, SqlResult, Txn};
use teseladb_rel_store::kv::{Expect, KvSource, KvWrite, ReadAt, See, WriteBatch};
use teseladb_rel_testkit::Kit;
use teseladb_rel_txn::service::Txns;
use teseladb_rel_txn::{locks, prepared, sequence, snapshot, xact, xid};

use super::TestCluster;

/// A role without any privilege.
pub const NOBODY: Oid = Oid(20_000);
pub const A: &[u8] = b"\x01a";
pub const B: &[u8] = b"\x01x";

/// What was kept with the prepared transactions that ended.
#[derive(Default)]
pub struct Ended(pub Vec<(Vec<u8>, bool)>);

/// What the others do once a session wrote what the end of a prepared transaction needs, and before it commits.
#[derive(Default)]
pub struct Meanwhile(pub Option<Box<dyn FnOnce() -> SqlResult<()>>>);

fn write_at_the_end(s: &mut Session, key: &[u8]) -> SqlResult<()> {
    let txns = s.slot::<Option<Rc<Txns>>>().clone().expect("its transactions");
    let kv = txns.kv(s)?;
    let at = ReadAt { see: See::Latest, ..ReadAt::default() };
    let now = kv.borrow_mut().get(key, at)?.expect("a value");
    let next = String::from_utf8(now.bytes.to_vec()).expect("a text") + "+";
    let mut batch = WriteBatch { at, ..WriteBatch::default() };
    batch.add(key.to_vec(), Some(next.into()), Expect::Version(now.version));
    let written = kv.borrow_mut().write(batch)?;
    assert!(matches!(written, KvWrite::Done(_)), "{written:?}");
    Ok(())
}

/// A session with its transactions.
pub struct Conn {
    pub kit: Kit,
    pub txns: Rc<Txns>,
    pub cluster: Rc<TestCluster>,
}

impl Conn {
    pub fn new(cluster: &Rc<TestCluster>) -> Conn {
        let cluster = cluster.seat();
        let ends: [(&str, PreparedEnd); 2] = [
            ("test", |s, bytes, commits| {
                s.slot::<Ended>().0.push((bytes.to_vec(), commits));
                Ok(())
            }),
            ("write", |s, key, commits| {
                let run = std::mem::take(&mut s.slot::<Meanwhile>().0);
                if commits {
                    write_at_the_end(s, key).and_then(|()| run.map_or(Ok(()), |f| f()))
                } else {
                    Ok(())
                }
            }),
        ];
        let txns = Rc::new(Txns::new(cluster.clone()).ending(&ends));
        let txn: Rc<dyn Txn> = txns.clone();
        let functions = [
            xid::functions::FUNCTIONS,
            xid::commit_ts::FUNCTIONS,
            xid::multixact::FUNCTIONS,
            xact::rmgr::FUNCTIONS,
            snapshot::FUNCTIONS,
            locks::functions::FUNCTIONS,
            locks::view::FUNCTIONS,
            sequence::functions::FUNCTIONS,
            prepared::functions::FUNCTIONS,
            &[
                ("has_sequence_privilege_id_id", |s, call| {
                    Ok(Some(Datum::Bool(s.user != NOBODY && call.arg_oid(0)? == s.user)))
                }),
                ("pg_has_role_id_id", |s, call| {
                    Ok(Some(Datum::Bool(s.user != NOBODY && call.arg_oid(0)? == s.user)))
                }),
            ],
        ]
        .concat();
        let mut kit = Kit::with(&functions, |services| teseladb_rel_core::session::Services {
            txn,
            ..services
        });
        *kit.session.slot::<Option<Rc<Txns>>>() = Some(txns.clone());
        Conn { kit, txns, cluster }
    }

    pub fn s(&mut self) -> &mut Session {
        &mut self.kit.session
    }

    pub fn begin(&mut self, isolation: Isolation) {
        let txns = self.txns.clone();
        txns.begin(self.s(), isolation, false, false).unwrap();
    }

    pub fn commit(&mut self) -> SqlResult<()> {
        let txns = self.txns.clone();
        txns.commit(self.s())
    }

    pub fn rollback(&mut self) {
        let txns = self.txns.clone();
        txns.rollback(self.s()).unwrap();
    }

    /// Runs a statement: with its snapshot, and its writes are seen by the next one.
    pub fn statement<T>(&mut self, run: impl FnOnce(&Txns, &mut Session, ReadAt) -> T) -> T {
        let txns = self.txns.clone();
        let s = self.s();
        let snapshot = txns.statement_snapshot(s).unwrap();
        txns.push_snapshot(s, snapshot);
        let at = txns.at(s).unwrap();
        let result = run(&txns, s, at);
        txns.pop_snapshot(s);
        txns.command_counter_increment(s).unwrap();
        result
    }

    /// Writes, and gives what the end of the statement says.
    pub fn last_words(&mut self, key: &[u8], value: &str) -> SqlResult<()> {
        let txns = self.txns.clone();
        let s = self.s();
        let snapshot = txns.statement_snapshot(s)?;
        txns.push_snapshot(s, snapshot);
        let mut batch = WriteBatch { at: txns.at(s)?, ..WriteBatch::default() };
        batch.put(key.to_vec(), value.into());
        let written = txns.kv(s)?.borrow_mut().write(batch)?;
        assert!(matches!(written, KvWrite::Done(_)), "{written:?}");
        txns.pop_snapshot(s);
        txns.command_counter_increment(s)
    }

    pub fn read(&mut self, key: &[u8]) -> Option<String> {
        self.statement(|txns, s, at| read(txns, s, at, key))
    }

    pub fn write(&mut self, key: &[u8], value: &str) {
        let done = self.try_write(key, value, WaitPolicy::Block).unwrap();
        assert!(matches!(done, KvWrite::Done(_)), "{done:?}");
    }

    pub fn try_write(&mut self, key: &[u8], value: &str, wait: WaitPolicy) -> SqlResult<KvWrite> {
        self.statement(|txns, s, at| {
            let mut batch = WriteBatch { at, wait, ..WriteBatch::default() };
            batch.put(key.to_vec(), value.into());
            txns.kv(s)?.borrow_mut().write(batch)
        })
    }
}

pub fn read(txns: &Txns, s: &mut Session, at: ReadAt, key: &[u8]) -> Option<String> {
    let value = txns.kv(s).unwrap().borrow_mut().get(key, at).unwrap();
    value.map(|v| String::from_utf8(v.bytes.to_vec()).unwrap())
}

pub fn some(v: &str) -> Option<String> {
    Some(v.to_string())
}

/// Two sessions over a cluster with a value in each range.
pub fn two() -> (Conn, Conn, Rc<TestCluster>) {
    let cluster = TestCluster::new();
    let mut one = Conn::new(&cluster);
    one.begin(Isolation::ReadCommitted);
    one.write(A, "a0");
    one.write(B, "b0");
    one.commit().unwrap();
    (one, Conn::new(&cluster), cluster)
}

/// Calls a function inside a statement.
pub fn call(c: &mut Conn, function: Oid, args: &[Datum]) -> SqlResult<Option<Datum>> {
    let args: Vec<Option<Datum>> = args.iter().cloned().map(Some).collect();
    c.statement(|_, s, _| s.call(function, Oid(0), &args))
}

/// The rows of a function without arguments.
pub fn set(c: &mut Conn, function: Oid) -> Vec<Row> {
    c.statement(|_, s, _| {
        let info = s.function(function).unwrap();
        let mut state = FnState::default();
        let mut call = FnCall { args: &[], collation: Oid(0), info: &info, state: &mut state };
        s.invoke(&mut call).unwrap();
        state.set.rows.unwrap()
    })
}
