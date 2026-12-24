//! Looks for the key of a new row in the index of the referenced table, without a query. Translated from `ri_FastPathCheck`
//! and what it uses of utils/adt/ri_triggers.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::acl::AclResult;
use teseladb_rel_catalog::acl::{denied, object_check, relation_kind, require};
use teseladb_rel_catalog::forms::{Form, PgNamespace};
use teseladb_rel_catalog::lock::ROW_SHARE;
use teseladb_rel_catalog::lsyscache::{
    get_namespace_name, get_op_opfamily_properties, get_op_opfamily_strategy, get_opclass_family,
    get_opcode, op_input_types,
};
use teseladb_rel_catalog::typcache::is_binary_coercible;
use teseladb_rel_core::ids::{pg_am, pg_class};
use teseladb_rel_core::security::as_user;
use teseladb_rel_core::services::{
    Direction, Isolation, RowLock, ScanKey, ScanSpec, StoredRow, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_SELECT, ACL_UPDATE, ACL_USAGE, ObjectType};

use super::info::{Info, check_can_run};
use super::query::{What, column};
use super::run::{AS_OWNER, Tables, violation};
use super::{can_read, values};
use crate::tables::open_oid;

const EQUAL: i16 = 3;

/// How a column of the key is looked for (`FastPathMeta`).
pub(super) struct Part {
    /// The column of the index, from 1.
    column: i16,
    /// The one of the referenced table.
    number: i16,
    strategy: u16,
    subtype: Oid,
    collation: Oid,
    function: Oid,
}

/// How the index is read: the parts of the key, in the order of the foreign key.
pub(super) type Direct = Vec<Part>;

/// `ri_check_fastpath_index` and `ri_populate_fastpath_metadata`: `None` when the index cannot answer for the operators of the
/// foreign key.
fn parts_of(s: &mut Session, info: &Info, tables: Tables<'_>) -> SqlResult<Option<Direct>> {
    let index = s.relation(info.index)?;
    let Some(of) = index.index.clone() else {
        return Err(SqlError::internal(format!("\"{}\" is not an index", index.name)));
    };
    if of.method != pg_am::BTREE_AM_OID {
        return Ok(None);
    }
    let keys = of.columns.iter().take(of.key_columns);
    for (number, collation) in keys.clone().zip(&of.collations) {
        if column(tables.pk, *number)?.2 != *collation {
            return Ok(None);
        }
    }
    let mut parts = Vec::new();
    for (at, number) in info.pk_columns.iter().enumerate() {
        let place = keys.clone().position(|c| c == number).ok_or_else(|| {
            SqlError::internal(format!("the index \"{}\" is not of the key", index.name))
        })?;
        let operator = info.pf_operators[at];
        let family = get_opclass_family(s, of.classes[place])?;
        if get_op_opfamily_strategy(s, operator, family)? != EQUAL {
            return Ok(None);
        }
        let given = column(tables.fk, info.fk_columns[at])?.1;
        let taken = op_input_types(s, operator)?.1;
        if !is_binary_coercible(s, given, taken)? {
            return Ok(None);
        }
        let (strategy, _, subtype) = get_op_opfamily_properties(s, operator, family, false)?;
        parts.push(Part {
            column: place as i16 + 1,
            number: *number,
            strategy: strategy.unsigned_abs(),
            subtype,
            collation: of.collations[place],
            function: get_opcode(s, operator)?,
        });
    }
    Ok(Some(parts))
}

/// Looks for the key of a new row. `false` when it needs a query.
pub(super) fn check(s: &mut Session, info: &Info, fk: &Rc<Relation>, row: &Row) -> SqlResult<bool> {
    if info.pk_is_partitioned || info.period.is_some() || matches!(info.direct.get(), Some(None)) {
        return Ok(false);
    }
    let pk = open_oid(s, info.pk, ROW_SHARE)?;
    let tables = Tables { fk, pk: &pk };
    let txn = s.txn();
    if txn.read_only(s) && pk.persistence != pg_class::RELPERSISTENCE_TEMP {
        let message = "cannot execute SELECT FOR KEY SHARE in a read-only transaction";
        return Err(SqlError::new(states::READ_ONLY_SQL_TRANSACTION, message));
    }
    txn.command_counter_increment(s)?;
    let parts = match info.direct.get() {
        Some(parts) => parts,
        None => {
            let parts = parts_of(s, info, tables)?;
            info.direct.get_or_init(|| parts)
        }
    };
    let Some(parts) = parts else { return Ok(false) };
    let key = values(row, &info.fk_columns);
    let snapshot = txn.statement_snapshot(s)?;
    txn.push_snapshot(s, snapshot);
    let owner = pk.row.oid(pg_class::RELOWNER);
    let found = owner.and_then(|owner| {
        as_user(s, owner, AS_OWNER, |s| {
            check_permissions(s, info, &pk)?;
            parts.iter().try_for_each(|part| check_can_run(s, part.function))?;
            probe(s, info.index, &pk, parts, &key)
        })
    });
    txn.pop_snapshot(s);
    if !found? {
        return Err(violation(s, info, tables, row, What::Look)?);
    }
    Ok(true)
}

/// `ri_CheckPermissions`
fn check_permissions(s: &mut Session, info: &Info, pk: &Relation) -> SqlResult<()> {
    let user = s.user;
    let result = object_check(s, PgNamespace::CATALOG, pk.namespace, user, ACL_USAGE)?;
    let schema = get_namespace_name(s, pk.namespace)?.unwrap_or_default();
    require(result, ObjectType::ObjectSchema, &schema)?;
    if can_read(s, pk.oid, &info.pk_columns, ACL_SELECT | ACL_UPDATE)? {
        return Ok(());
    }
    Err(denied(AclResult::NoPrivilege, relation_kind(pk.kind), &pk.name))
}

/// Finds the row with a key and locks it: `ri_FastPathProbeOne`.
fn probe(
    s: &mut Session,
    index: Oid,
    pk: &Rc<Relation>,
    parts: &[Part],
    key: &[Option<Datum>],
) -> SqlResult<bool> {
    let mut keys: Vec<ScanKey> = parts
        .iter()
        .zip(key)
        .map(|(part, value)| ScanKey {
            column: part.column,
            strategy: part.strategy,
            subtype: part.subtype,
            collation: part.collation,
            function: part.function,
            argument: value.clone(),
            any_of: false,
        })
        .collect();
    keys.sort_by_key(|k| k.column);
    // The index compares by its order. An operator that someone defined can say something else, or do something.
    let asks = parts.iter().any(|part| part.function >= Oid::FIRST_NORMAL);
    let spec =
        ScanSpec { index: Some(index), keys, limit: u64::from(!asks), ..ScanSpec::default() };
    let mut scan = s.store().scan(s, pk, spec)?;
    let found = loop {
        let Some(found) = scan.next(s, Direction::Forward)? else { return Ok(false) };
        if !asks || has_key(s, &found.row, parts, key)? {
            break found;
        }
    };
    match lock(s, pk, found)? {
        None => Ok(false),
        Some((_, false)) => Ok(true),
        // Another transaction changed the row after it was found: it may not have the key any more.
        Some((now, true)) => has_key(s, &now.row, parts, key),
    }
}

/// Whether the operators of the key hold for a row.
fn has_key(s: &mut Session, row: &Row, parts: &[Part], key: &[Option<Datum>]) -> SqlResult<bool> {
    for (part, value) in parts.iter().zip(key) {
        let Some(own) = row.get(part.number) else { return Ok(false) };
        let args = [Some(own.clone()), value.clone()];
        if s.call(part.function, part.collation, &args)? != Some(Datum::Bool(true)) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Locks a row and follows it to its last version: `ri_LockPKTuple`. Says whether it is another one.
fn lock(
    s: &mut Session,
    pk: &Rc<Relation>,
    found: StoredRow,
) -> SqlResult<Option<(StoredRow, bool)>> {
    let one_snapshot = s.txn().isolation(s) >= Isolation::RepeatableRead;
    let concurrent = |what: &str| {
        let message = format!("could not serialize access due to concurrent {what}");
        Err(SqlError::new(states::T_R_SERIALIZATION_FAILURE, message))
    };
    let (mut id, mut moved) = (found.id.clone(), false);
    loop {
        s.check()?;
        match s.store().lock(s, pk, &id, RowLock::KeyShare, WaitPolicy::Block)? {
            WriteOutcome::Done(_) if !moved => return Ok(Some((found, false))),
            WriteOutcome::Done(at) => {
                return Ok(s.store().fetch_latest(s, pk, &at)?.map(|row| (row, true)));
            }
            WriteOutcome::Updated(_) | WriteOutcome::MovedAway if one_snapshot => {
                return concurrent("update");
            }
            WriteOutcome::Updated(to) => (id, moved) = (to, true),
            WriteOutcome::MovedAway => {
                let message = "tuple to be locked was already moved to another partition due to \
                               concurrent update";
                return Err(SqlError::new(states::T_R_SERIALIZATION_FAILURE, message));
            }
            WriteOutcome::Deleted if one_snapshot => return concurrent("delete"),
            WriteOutcome::Deleted | WriteOutcome::SelfModified => return Ok(None),
            other => {
                let message = format!("unexpected outcome of a lock that waits: {other:?}");
                return Err(SqlError::internal(message));
            }
        }
    }
}
