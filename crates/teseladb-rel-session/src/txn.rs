//! The service of transactions as the session uses it: over the one of 033, it does what the end of a transaction asks of
//! the rest of the session. The order is that of `CommitTransaction` and `AbortTransaction` of the reference.

use std::rc::Rc;

use teseladb_rel_core::services::{EndHook, Isolation, Snapshot, TxnModes, WaitPolicy};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, Txn};
use teseladb_rel_nodes::hooks::StatementContext;
use teseladb_rel_txn::service::{Snap, Txns};

use crate::logical::origin;
use crate::node::{activity, leases};
use crate::stat::store::{RELATION, TRANSACTION, waited};
use crate::{channel, guc, links, notify, portal, stat};

/// Whether the transaction in course has read, after which its modes do not change.
#[derive(Default)]
struct HasRead(bool);

/// Whether a statement of the transaction has taken a snapshot.
pub(crate) fn has_read(s: &mut Session) -> bool {
    s.slot::<HasRead>().0
}

/// Whether the session goes on reading at the same snapshot in the next statement of its transaction.
pub(crate) fn keeps_snapshot(s: &mut Session) -> bool {
    has_read(s) && s.txn().isolation(s) >= Isolation::RepeatableRead
}

/// The transactions of the session over the ranges, which have to say that they go on.
#[derive(Default)]
pub(crate) struct Beats(pub Option<Rc<Txns>>);

/// The transaction of the session has begun: its channel says that it goes on while it lasts.
pub(crate) fn keep_alive(s: &mut Session) -> SqlResult<()> {
    let Some(txns) = s.slot::<Beats>().0.clone() else { return Ok(()) };
    let client = txns.client(s)?;
    channel::of(s)?.keep_alive(Some(client));
    Ok(())
}

/// The level of the variables of a transaction that is in no other.
const TOP: usize = 1;

fn empty_temporary(s: &mut Session, stays: bool) -> SqlResult<()> {
    if !stays {
        return Ok(());
    }
    let txn = s.txn();
    let snapshot = txn.statement_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    let done = (links::of(s).before_commit)(s);
    txn.pop_snapshot(s);
    done
}

fn say_progress(s: &mut Session, stays: bool) -> SqlResult<()> {
    if stays { origin::before_commit(s) } else { Ok(()) }
}

/// The transaction ended. What the session still has in the ranges has to say that it goes on, as a command can wait before
/// its next transaction.
fn transaction_ended(s: &mut Session) -> SqlResult<()> {
    let txns = s.slot::<Beats>().0.clone();
    let holder = txns.and_then(|txns| txns.holder(s));
    let channel = channel::of(s)?;
    channel.transaction_ended();
    channel.keep_alive(holder);
    Ok(())
}

/// The service over the real one.
pub struct SessionTxn(pub Rc<dyn Txn>);

impl Txn for SessionTxn {
    fn begin(
        &self,
        s: &mut Session,
        isolation: Isolation,
        read_only: bool,
        deferrable: bool,
    ) -> SqlResult<()> {
        let timeout = s.guc.int("transaction_timeout", 0) * 1000;
        let within = s.slot::<StatementContext>().nonatomic;
        channel::of(s)?.transaction_started(timeout, within);
        s.slot::<HasRead>().0 = false;
        self.0.begin(s, isolation, read_only, deferrable)?;
        keep_alive(s)?;
        activity::begin(s);
        guc::begin_level(s);
        Ok(())
    }

    fn commit(&self, s: &mut Session) -> SqlResult<()> {
        portal::before_commit(s, false)?;
        // The triggers that waited are before it.
        s.txn().at_end(s, Box::new(empty_temporary));
        s.txn().at_end(s, Box::new(say_progress));
        notify::before_end(s, false);
        self.0.commit(s)?;
        activity::end(s);
        stat::ended(s, true);
        notify::ended(s, true);
        transaction_ended(s)?;
        guc::end_level(s, true, TOP)
    }

    fn rollback(&self, s: &mut Session) -> SqlResult<()> {
        let result = self.0.rollback(s);
        activity::end(s);
        stat::ended(s, false);
        notify::ended(s, false);
        portal::after_rollback(s);
        transaction_ended(s)?;
        result.and(guc::end_level(s, false, TOP))
    }

    fn sub_begin(&self, s: &mut Session) -> SqlResult<()> {
        self.0.sub_begin(s)?;
        guc::begin_level(s);
        Ok(())
    }

    fn sub_commit(&self, s: &mut Session) -> SqlResult<()> {
        let depth = self.0.depth(s);
        self.0.sub_commit(s)?;
        notify::sub_ended(s, true, depth);
        stat::sub_ended(s, true, depth);
        portal::after_sub_commit(s, depth);
        guc::end_level(s, true, depth)
    }

    fn sub_abort(&self, s: &mut Session) -> SqlResult<()> {
        let depth = self.0.depth(s);
        let result = self.0.sub_abort(s);
        notify::sub_ended(s, false, depth);
        stat::sub_ended(s, false, depth);
        portal::after_sub_abort(s, depth);
        result.and(guc::end_level(s, false, depth))
    }

    fn depth(&self, s: &mut Session) -> usize {
        self.0.depth(s)
    }

    fn isolation(&self, s: &mut Session) -> Isolation {
        self.0.isolation(s)
    }

    fn read_only(&self, s: &mut Session) -> bool {
        self.0.read_only(s)
    }

    fn read_only_depth(&self, s: &mut Session) -> usize {
        self.0.read_only_depth(s)
    }

    fn statement_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        if std::mem::replace(&mut s.slot::<HasRead>().0, true) {
            return self.0.statement_snapshot(s);
        }
        activity::reads(s);
        let snapshot = self.0.statement_snapshot(s)?;
        // One of another service has no mark: the session goes on as if it read from before every one.
        if let Ok(snap) = Snap::of(&snapshot) {
            activity::reads_from(s, snap.mark.name());
        }
        Ok(snapshot)
    }

    fn push_snapshot(&self, s: &mut Session, snapshot: Snapshot) {
        self.0.push_snapshot(s, snapshot);
    }

    fn pop_snapshot(&self, s: &mut Session) {
        self.0.pop_snapshot(s);
    }

    fn update_active_snapshot(&self, s: &mut Session) -> SqlResult<()> {
        self.0.update_active_snapshot(s)
    }

    fn command_counter_increment(&self, s: &mut Session) -> SqlResult<()> {
        self.0.command_counter_increment(s)
    }

    fn xid(&self, s: &mut Session) -> SqlResult<u64> {
        self.0.xid(s)
    }

    fn lock_table(
        &self,
        s: &mut Session,
        table: Oid,
        mode: i32,
        wait: WaitPolicy,
    ) -> SqlResult<bool> {
        let taken = waited(s, RELATION, |s| self.0.lock_table(s, table, mode, wait))?;
        // Whoever had it before may have changed it: what the statement reads of it from here on is what there is now.
        leases::learn(s);
        Ok(taken)
    }

    fn unlock_table(&self, s: &mut Session, table: Oid, mode: i32) {
        self.0.unlock_table(s, table, mode);
    }

    fn sequence_next(&self, s: &mut Session, sequence: Oid) -> SqlResult<i64> {
        self.0.sequence_next(s, sequence)
    }

    fn sequence_set(
        &self,
        s: &mut Session,
        sequence: Oid,
        value: i64,
        called: bool,
    ) -> SqlResult<()> {
        self.0.sequence_set(s, sequence, value, called)
    }

    fn sequence_last(&self, s: &mut Session, sequence: Oid) -> SqlResult<(i64, bool)> {
        self.0.sequence_last(s, sequence)
    }

    fn at_end(&self, s: &mut Session, hook: EndHook) {
        self.0.at_end(s, hook);
    }

    fn at_last(&self, s: &mut Session, hook: EndHook) {
        self.0.at_last(s, hook);
    }

    fn after_end(&self, s: &mut Session, hook: EndHook) {
        self.0.after_end(s, hook);
    }

    fn share(&self, s: &mut Session) -> SqlResult<Option<Vec<u8>>> {
        self.0.share(s)
    }

    fn join(&self, s: &mut Session, shared: &[u8]) -> SqlResult<()> {
        channel::of(s)?.transaction_started(0, false);
        self.0.join(s, shared)?;
        activity::begin(s);
        guc::begin_level(s);
        Ok(())
    }

    fn catalog_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        self.0.catalog_snapshot(s)
    }

    fn deferrable(&self, s: &mut Session) -> bool {
        self.0.deferrable(s)
    }

    fn set_modes(&self, s: &mut Session, modes: TxnModes) -> SqlResult<()> {
        self.0.set_modes(s, modes)
    }

    fn prepare(&self, s: &mut Session, name: &str) -> SqlResult<()> {
        portal::before_commit(s, true)?;
        s.txn().at_end(s, Box::new(empty_temporary));
        notify::before_end(s, true);
        stat::keep_prepared(s)?;
        self.0.prepare(s, name)?;
        activity::end(s);
        stat::prepared(s);
        transaction_ended(s)?;
        guc::end_level(s, true, TOP)
    }

    fn finish_prepared(&self, s: &mut Session, name: &str, commit: bool) -> SqlResult<()> {
        self.0.finish_prepared(s, name, commit)?;
        stat::prepared_ended(s, commit)
    }

    fn import_snapshot(&self, s: &mut Session, id: &str) -> SqlResult<()> {
        // Its owner may end before the first statement here says from when it reads.
        activity::reads_from(s, activity::TAKING);
        self.0.import_snapshot(s, id)
    }

    fn wait_for(&self, s: &mut Session, xid: u64) -> SqlResult<()> {
        waited(s, TRANSACTION, |s| self.0.wait_for(s, xid))
    }

    fn active_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        self.0.active_snapshot(s)
    }

    fn sequence_log_count(&self, s: &mut Session, sequence: Oid) -> SqlResult<i64> {
        self.0.sequence_log_count(s, sequence)
    }

    fn at_sub_end(&self, s: &mut Session, hook: EndHook) -> SqlResult<()> {
        self.0.at_sub_end(s, hook)
    }

    fn preparing(&self, s: &mut Session) -> bool {
        self.0.preparing(s)
    }

    fn cannot_prepare(&self, s: &mut Session, why: SqlError) {
        self.0.cannot_prepare(s, why);
    }

    fn keep_prepared(&self, s: &mut Session, kind: &'static str, state: Vec<u8>) -> SqlResult<()> {
        self.0.keep_prepared(s, kind, state)
    }

    fn wait_for_lockers(&self, s: &mut Session, table: Oid, mode: i32) -> SqlResult<()> {
        self.0.wait_for_lockers(s, table, mode)
    }

    fn wait_for_older_snapshots(&self, s: &mut Session) -> SqlResult<()> {
        let database = s.database;
        let wait = |s: &mut Session| activity::wait_for_those(s, database, |a| a.reads);
        if self.0.depth(s) > 0 {
            return wait(s);
        }
        // Who waits does it in a transaction, so that `pg_locks` has it.
        self.begin(s, Isolation::ReadCommitted, false, false)?;
        match wait(s) {
            Ok(()) => self.commit(s),
            Err(error) => {
                // The first error is the one that counts.
                let _ = self.rollback(s);
                Err(error)
            }
        }
    }

    fn wait_for_schema(&self, s: &mut Session) -> SqlResult<()> {
        leases::wait_for_newest(s)
    }
}
