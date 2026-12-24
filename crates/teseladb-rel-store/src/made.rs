//! Which storages the transactions open have made, as a table that is new for one of them can be loaded in other ways
//! (`rd_createSubid` and `rd_newRelfilelocatorSubid` of utils/cache/relcache.c of the reference, see NOTICE).

use teseladb_rel_core::{Oid, Relation, Session, SqlResult};

use crate::table::storage_of;

/// A storage and how many transactions were open, one inside another, in the one that made it.
struct Storage {
    number: Oid,
    depth: usize,
}

#[derive(Default)]
struct Made(Vec<Storage>);

/// Notes that the innermost transaction has made the storage of a table.
pub(crate) fn note(s: &mut Session, number: Oid) -> SqlResult<()> {
    let depth = s.txn().depth(s);
    if depth == 0 {
        return Ok(());
    }
    s.slot::<Made>().0.push(Storage { number, depth });
    follow(s, number, depth)
}

/// Hands the storage to the transaction that holds this one, or forgets it when it is undone or there is none.
fn follow(s: &mut Session, number: Oid, depth: usize) -> SqlResult<()> {
    let hook = move |s: &mut Session, joined: bool| {
        let made = &mut s.slot::<Made>().0;
        let Some(at) = made.iter().position(|m| m.number == number && m.depth == depth) else {
            return Ok(());
        };
        if !joined || depth == 1 {
            made.swap_remove(at);
            return Ok(());
        }
        made[at].depth = depth - 1;
        follow(s, number, depth - 1)
    };
    s.txn().at_sub_end(s, Box::new(hook))
}

/// Whether the innermost transaction open, or one of those that joined it, made the table or left it empty.
///
/// # Errors
///
/// The row of the table is not well formed.
pub fn is_new_table(s: &mut Session, table: &Relation) -> SqlResult<bool> {
    let (number, depth) = (storage_of(table)?, s.txn().depth(s));
    Ok(s.slot::<Made>().0.iter().any(|m| m.number == number && m.depth == depth))
}
