//! The transactions of the session in memory: each level keeps a copy of the data to go back to.

use std::rc::Rc;

use teseladb_rel_core::services::{EndHook, Isolation, Snapshot, TxnModes, WaitPolicy};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, Txn, states};

use crate::{Data, Memory};

pub(crate) struct MemoryTxn(pub Rc<Memory>);

/// How many snapshots are active, for a test that puts a number here because it reads with none. In a slot of the session.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ActiveSnapshots(pub Option<usize>);

/// The locks of tables, for a test to see those a command took and to say which are not to be had. In a slot of the session.
#[derive(Debug, Default)]
pub struct TableLocks {
    /// Those the session has, with their modes, in the order it took them.
    pub held: Vec<(Oid, i32)>,
    /// The tables that others have locked: who does not wait for them does not get them.
    pub taken: Vec<Oid>,
}

#[derive(Default)]
struct State {
    /// What to go back to, one for each level.
    saved: Vec<Data>,
    isolation: Isolation,
    read_only: bool,
    deferrable: bool,
    hooks: Vec<EndHook>,
    /// Those of the transactions inside, with the level each one waits for.
    sub_hooks: Vec<(usize, EndHook)>,
    xid: u64,
}

fn outside() -> SqlError {
    SqlError::new(states::NO_ACTIVE_SQL_TRANSACTION, "there is no transaction in progress")
}

impl MemoryTxn {
    fn end(s: &mut Session, commit: bool) -> SqlResult<()> {
        for hook in std::mem::take(&mut s.slot::<State>().hooks) {
            hook(s, commit)?;
        }
        Ok(())
    }

    /// Runs the hooks of the level that has just ended.
    fn sub_end(s: &mut Session, commit: bool) -> SqlResult<()> {
        let state = s.slot::<State>();
        let level = state.saved.len() + 1;
        let (ended, left) =
            std::mem::take(&mut state.sub_hooks).into_iter().partition(|h| h.0 >= level);
        state.sub_hooks = left;
        let ended: Vec<(usize, EndHook)> = ended;
        ended.into_iter().try_for_each(|(_, hook)| hook(s, commit))
    }

    fn back_to(&self, saved: Data) {
        let mut data = self.0.data.borrow_mut();
        // What was given out is not given again, and what was read of the schema is old.
        let (next_oid, next_row, version) = (data.next_oid, data.next_row, data.version + 1);
        let sequences = std::mem::take(&mut data.sequences);
        *data = Data { next_oid, next_row, version, sequences, ..saved };
    }
}

impl Txn for MemoryTxn {
    fn begin(
        &self,
        s: &mut Session,
        isolation: Isolation,
        read_only: bool,
        deferrable: bool,
    ) -> SqlResult<()> {
        let saved = self.0.data.borrow().clone();
        let state = s.slot::<State>();
        if !state.saved.is_empty() {
            return Err(SqlError::new(
                states::ACTIVE_SQL_TRANSACTION,
                "there is already a transaction in progress",
            ));
        }
        *state = State {
            saved: vec![saved],
            isolation,
            read_only,
            deferrable,
            xid: state.xid + 1,
            ..State::default()
        };
        Ok(())
    }

    // The rows are the same for every session.
    fn share(&self, _: &mut Session) -> SqlResult<Option<Vec<u8>>> {
        Ok(Some(Vec::new()))
    }

    fn join(&self, s: &mut Session, _: &[u8]) -> SqlResult<()> {
        self.begin(s, Isolation::default(), true, false)
    }

    fn commit(&self, s: &mut Session) -> SqlResult<()> {
        Self::end(s, true)?;
        s.slot::<State>().saved.clear();
        Ok(())
    }

    fn rollback(&self, s: &mut Session) -> SqlResult<()> {
        if let Some(saved) = s.slot::<State>().saved.drain(..).next() {
            self.back_to(saved);
        }
        Self::sub_end(s, false)?;
        Self::end(s, false)
    }

    fn sub_begin(&self, s: &mut Session) -> SqlResult<()> {
        let saved = self.0.data.borrow().clone();
        s.slot::<State>().saved.push(saved);
        Ok(())
    }

    fn sub_commit(&self, s: &mut Session) -> SqlResult<()> {
        s.slot::<State>().saved.pop().map(drop).ok_or_else(outside)?;
        Self::sub_end(s, true)
    }

    fn sub_abort(&self, s: &mut Session) -> SqlResult<()> {
        let saved = s.slot::<State>().saved.pop().ok_or_else(outside)?;
        self.back_to(saved);
        Self::sub_end(s, false)
    }

    fn depth(&self, s: &mut Session) -> usize {
        s.slot::<State>().saved.len()
    }

    fn isolation(&self, s: &mut Session) -> Isolation {
        s.slot::<State>().isolation
    }

    fn read_only(&self, s: &mut Session) -> bool {
        s.slot::<State>().read_only
    }

    fn deferrable(&self, s: &mut Session) -> bool {
        s.slot::<State>().deferrable
    }

    fn set_modes(&self, s: &mut Session, modes: TxnModes) -> SqlResult<()> {
        let state = s.slot::<State>();
        state.isolation = modes.isolation.unwrap_or(state.isolation);
        state.read_only = modes.read_only.unwrap_or(state.read_only);
        state.deferrable = modes.deferrable.unwrap_or(state.deferrable);
        Ok(())
    }

    fn statement_snapshot(&self, _: &mut Session) -> SqlResult<Snapshot> {
        Ok(Snapshot(Rc::new(())))
    }

    fn active_snapshot(&self, s: &mut Session) -> SqlResult<Snapshot> {
        if *s.slot::<ActiveSnapshots>() == ActiveSnapshots(Some(0)) {
            return Err(SqlError::internal("cannot read without an active snapshot"));
        }
        self.statement_snapshot(s)
    }

    fn push_snapshot(&self, s: &mut Session, _: Snapshot) {
        s.slot::<ActiveSnapshots>().0.iter_mut().for_each(|n| *n += 1);
    }

    /// Every read sees the last state.
    fn update_active_snapshot(&self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn pop_snapshot(&self, s: &mut Session) {
        s.slot::<ActiveSnapshots>().0.iter_mut().for_each(|n| *n -= 1);
    }

    fn command_counter_increment(&self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn xid(&self, s: &mut Session) -> SqlResult<u64> {
        Ok(s.slot::<State>().xid + 730)
    }

    fn lock_table(
        &self,
        s: &mut Session,
        table: Oid,
        mode: i32,
        wait: WaitPolicy,
    ) -> SqlResult<bool> {
        let locks = s.slot::<TableLocks>();
        if wait != WaitPolicy::Block && locks.taken.contains(&table) {
            return Ok(false);
        }
        locks.held.push((table, mode));
        Ok(true)
    }

    fn unlock_table(&self, s: &mut Session, table: Oid, mode: i32) {
        s.slot::<TableLocks>().held.retain(|l| *l != (table, mode));
    }

    /// Nobody else has a snapshot here.
    fn wait_for_older_snapshots(&self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn sequence_next(&self, _: &mut Session, sequence: Oid) -> SqlResult<i64> {
        let mut data = self.0.data.borrow_mut();
        let state = data.sequences.entry(sequence).or_insert((1, false));
        *state = (state.0 + i64::from(state.1), true);
        Ok(state.0)
    }

    fn sequence_set(
        &self,
        _: &mut Session,
        sequence: Oid,
        value: i64,
        called: bool,
    ) -> SqlResult<()> {
        self.0.data.borrow_mut().sequences.insert(sequence, (value, called));
        Ok(())
    }

    fn sequence_last(&self, _: &mut Session, sequence: Oid) -> SqlResult<(i64, bool)> {
        Ok(self.0.data.borrow().sequences.get(&sequence).copied().unwrap_or((1, false)))
    }

    fn at_end(&self, s: &mut Session, hook: EndHook) {
        s.slot::<State>().hooks.push(hook);
    }

    fn at_sub_end(&self, s: &mut Session, hook: EndHook) -> SqlResult<()> {
        match self.depth(s) {
            0 | 1 => self.at_end(s, hook),
            level => s.slot::<State>().sub_hooks.push((level, hook)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Seen(Vec<bool>);

    fn wait(s: &mut Session) {
        let hook: EndHook = Box::new(|s, joined| {
            s.slot::<Seen>().0.push(joined);
            if joined && s.txn().depth(s) > 0 {
                s.txn().at_sub_end(
                    s,
                    Box::new(|s, joined| {
                        s.slot::<Seen>().0.push(joined);
                        Ok(())
                    }),
                )
            } else {
                Ok(())
            }
        });
        s.txn().at_sub_end(s, hook).unwrap();
    }

    #[test]
    fn the_end_of_each_level_is_told() {
        let mut kit = crate::Kit::new(&[]);
        let s = &mut kit.session;
        let txn = s.txn();
        txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
        txn.sub_begin(s).unwrap();
        wait(s);
        txn.sub_abort(s).unwrap();
        assert_eq!(s.slot::<Seen>().0, [false]);
        txn.sub_begin(s).unwrap();
        wait(s);
        txn.sub_commit(s).unwrap();
        assert_eq!(s.slot::<Seen>().0, [false, true]);
        txn.sub_begin(s).unwrap();
        wait(s);
        // The one that joined and the one still open.
        txn.rollback(s).unwrap();
        assert_eq!(s.slot::<Seen>().0, [false, true, false, false]);
    }
}
