//! Translated from `index_drop` of catalog/index.c of the reference (see NOTICE).

use teseladb_rel_catalog::dependency::Deletion;
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgIndex, PgInherits};
use teseladb_rel_catalog::lock;
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_index, pg_inherits};
use teseladb_rel_core::services::{Store, WaitPolicy};
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{Oid, Session, SqlResult};

use super::{begin, table_of};
use crate::links::Links;
use crate::rows::{class, erase};
use crate::table::{has_storage, remove_statistics};

/// Takes an index out of the catalogs.
pub(crate) fn drop_index(s: &mut Session, index: Oid, how: Deletion) -> SqlResult<()> {
    let table = table_of(s, index)?;
    let mode = if how.concurrently { lock::SHARE_UPDATE_EXCLUSIVE } else { lock::ACCESS_EXCLUSIVE };
    let txn = s.txn();
    txn.lock_table(s, table, mode, WaitPolicy::Block)?;
    txn.lock_table(s, index, mode, WaitPolicy::Block)?;
    let form = class(s, index)?;
    check_not_in_use(s, index, &form.relname, "DROP INDEX")?;
    if how.concurrently {
        // It stops being read and written first, each change in a transaction of its own.
        let leave = s.slot::<Links>().leave_index;
        txn.commit(s)?;
        let left = leave(s, index);
        begin(s)?;
        left?;
        txn.lock_table(s, table, lock::SHARE_UPDATE_EXCLUSIVE, WaitPolicy::Block)?;
        txn.lock_table(s, index, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    }
    if has_storage(form.relkind) {
        let relation = s.relation(index)?;
        let store = s.store();
        Store::drop(&*store, s, &relation)?;
    }
    erase(s, PgIndex::CATALOG, &[(pg_index::INDEXRELID, index.into())])?;
    remove_statistics(s, index, None)?;
    erase(s, PgAttribute::CATALOG, &[(pg_attribute::ATTRELID, index.into())])?;
    erase(s, PgClass::CATALOG, &[(pg_class::OID, index.into())])?;
    erase(s, PgInherits::CATALOG, &[(pg_inherits::INHRELID, index.into())]).map(|_| ())
}
