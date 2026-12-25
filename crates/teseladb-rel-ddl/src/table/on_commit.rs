//! Translated from the actions `ON COMMIT` of commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::dependency::{Deletion, drop_objects};
use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::OnCommitAction;

use super::truncate::{check_foreign_keys, empty_at_commit};

/// A temporary table with something to do when a transaction ends: to go, or else to be left empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Item {
    table: Oid,
    goes: bool,
}

/// Those of the session, the last one first.
#[derive(Default)]
struct OnCommit(Vec<Item>);

/// Runs `undo` if what has just been done is undone, now or with any of the transactions that hold this one.
fn if_undone(s: &mut Session, undo: Box<dyn FnOnce(&mut Session)>) -> SqlResult<()> {
    let hook = Box::new(move |s: &mut Session, stays: bool| {
        if !stays {
            undo(s);
            return Ok(());
        }
        if s.txn().depth(s) > 0 { if_undone(s, undo) } else { Ok(()) }
    });
    s.txn().at_sub_end(s, hook)
}

/// Notes what to do with a new table.
pub(crate) fn register(s: &mut Session, table: Oid, action: OnCommitAction) -> SqlResult<()> {
    let goes = match action {
        OnCommitAction::OncommitNoop | OnCommitAction::OncommitPreserveRows => return Ok(()),
        OnCommitAction::OncommitDeleteRows => false,
        OnCommitAction::OncommitDrop => true,
    };
    s.slot::<OnCommit>().0.insert(0, Item { table, goes });
    if_undone(s, Box::new(move |s| s.slot::<OnCommit>().0.retain(|i| i.table != table)))
}

/// Notes that a table is no longer there.
pub(crate) fn forget(s: &mut Session, table: Oid) -> SqlResult<()> {
    let items = &mut s.slot::<OnCommit>().0;
    let Some(at) = items.iter().position(|i| i.table == table) else { return Ok(()) };
    let item = items.remove(at);
    if_undone(s, Box::new(move |s| s.slot::<OnCommit>().0.insert(0, item)))
}

/// Empties and takes away the tables that asked for it. Whoever commits a transaction calls it before.
pub fn before_commit(s: &mut Session) -> SqlResult<()> {
    let items = s.slot::<OnCommit>().0.clone();
    let of = |goes: bool| items.iter().filter(move |i| i.goes == goes).map(|i| i.table);
    let stay: Vec<Oid> = of(false).collect();
    if !stay.is_empty() {
        check_foreign_keys(s, &stay, true)?;
        for table in stay {
            empty_at_commit(s, table)?;
        }
    }
    let gone: Vec<_> = of(true).map(|t| ObjectAddress::new(PgClass::CATALOG, t)).collect();
    if gone.is_empty() {
        return Ok(());
    }
    let how = Deletion { cascade: true, internal: true, quietly: true, ..Deletion::default() };
    drop_objects(s, &gone, how)
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::services::Isolation;

    use super::*;
    use crate::testing::kit;

    fn tables(s: &mut Session) -> Vec<Oid> {
        s.slot::<OnCommit>().0.iter().map(|i| i.table).collect()
    }

    #[test]
    fn what_is_undone_leaves_the_list_as_it_was() {
        let mut kit = kit();
        let s = &mut kit.session;
        let txn = s.txn();
        let (a, b) = (Oid(20_001), Oid(20_002));
        txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
        register(s, a, OnCommitAction::OncommitDeleteRows).unwrap();
        register(s, b, OnCommitAction::OncommitPreserveRows).unwrap();
        assert_eq!(tables(s), [a]);
        txn.commit(s).unwrap();
        txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
        txn.sub_begin(s).unwrap();
        txn.sub_begin(s).unwrap();
        register(s, b, OnCommitAction::OncommitDrop).unwrap();
        forget(s, a).unwrap();
        txn.sub_commit(s).unwrap();
        assert_eq!(tables(s), [b]);
        // What joined the outer one goes with it.
        txn.sub_abort(s).unwrap();
        assert_eq!(tables(s), [a]);
        forget(s, a).unwrap();
        txn.rollback(s).unwrap();
        assert_eq!(tables(s), [a]);
    }
}
