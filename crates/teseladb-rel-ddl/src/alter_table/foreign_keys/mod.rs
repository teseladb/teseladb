//! Translated from `ATAddForeignKeyConstraint`, `validateForeignKeyConstraint` and `QueueFKConstraintValidation` of
//! commands/tablecmds.c of the reference (see NOTICE): the foreign keys.

mod alter;
mod checks;
mod clone;
mod write;

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::acl::{AclResult, attribute_check, class_check, denied, relation_kind};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgConstraint};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::get_rel_relkind;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::catalog_data::functions::F_RI_FKEY_CHECK_INS;
use teseladb_rel_core::ids::pg_class::{RELKIND_PARTITIONED_TABLE, RELKIND_RELATION};
use teseladb_rel_core::ids::pg_constraint;
use teseladb_rel_core::services::{Direction, ScanSpec};
use teseladb_rel_core::trigger::{Trigger, TriggerData, TriggerOp, TriggerPlaces, TriggerWhen};
use teseladb_rel_core::{FnCall, FnState, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::foreign_key::initial_check;
use teseladb_rel_lang::tables::{open, open_oid};
use teseladb_rel_nodes::{ACL_REFERENCES, Constraint};

use super::{Work, debug};
use crate::rows::{forms, save};
pub(super) use alter::alter;
pub(crate) use clone::{Waiting, clone_keys, detach_keys, queue_clones};
use write::Side;

/// The rows of a table that have to be looked for in another at the end of the command.
#[derive(Clone, Debug)]
pub(crate) struct KeyCheck {
    table: Oid,
    name: String,
    constraint: Oid,
    other: Oid,
    index: Oid,
    period: bool,
}

impl KeyCheck {
    fn of(key: &PgConstraint, period: bool) -> KeyCheck {
        KeyCheck {
            table: key.conrelid,
            name: key.conname.clone(),
            constraint: key.oid,
            other: key.confrelid,
            index: key.conindid,
            period,
        }
    }
}

fn invalid_key(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_FOREIGN_KEY, text)
}

/// Puts what has to be looked for in the queue of the command, each with its table.
pub(super) fn enqueue(s: &mut Session, work: &mut Work<'_>, found: Vec<KeyCheck>) -> SqlResult<()> {
    for key in found {
        let table = s.relation(key.table)?;
        let at = work.entry(s, &table)?;
        work.tables[at].keys.push(key);
    }
    Ok(())
}

/// `checkFkeyPermissions`
fn check_permission(s: &mut Session, pk: &Relation, columns: &[PgAttribute]) -> SqlResult<()> {
    let user = s.user;
    if class_check(s, pk.oid, user, ACL_REFERENCES)? == AclResult::Ok {
        return Ok(());
    }
    for column in columns {
        let result = attribute_check(s, pk.oid, column.attnum, user, ACL_REFERENCES)?;
        if result != AclResult::Ok {
            return Err(denied(result, relation_kind(pk.kind), &pk.name));
        }
    }
    Ok(())
}

/// Makes a foreign key, which has a name already.
pub(super) fn add(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Relation,
    key: &Constraint,
    recurse: bool,
) -> SqlResult<ObjectAddress> {
    let pk = match &key.pktable {
        _ if key.old_pktable_oid.is_valid() => {
            open_oid(s, key.old_pktable_oid, lock::SHARE_ROW_EXCLUSIVE)?
        }
        Some(name) => open(s, name, lock::SHARE_ROW_EXCLUSIVE)?,
        None => return Err(SqlError::internal("a foreign key has no table")),
    };
    checks::tables(s, of, &pk, recurse)?;
    let own = checks::columns(s, of.oid, &key.fk_attrs)?;
    let period = key.fk_with_period || key.pk_with_period;
    const ONLY_REFERENCED: &str =
        "foreign key uses PERIOD on the referenced table but not the referencing table";
    if period && !key.fk_with_period {
        return Err(invalid_key(ONLY_REFERENCED));
    }
    let set = checks::set_columns(s, of.oid, &own, &key.fk_del_set_cols)?;
    let target = if key.pk_attrs.is_empty() {
        let target = checks::primary_key(s, &pk)?;
        if target.overlaps && !key.fk_with_period {
            return Err(invalid_key(ONLY_REFERENCED));
        }
        target
    } else {
        let columns = checks::columns(s, pk.oid, &key.pk_attrs)?;
        if period && !key.pk_with_period {
            return Err(invalid_key(
                "foreign key uses PERIOD on the referencing table but not the referenced table",
            ));
        }
        checks::unique_key(s, &pk, columns, period)?
    };
    if target.overlaps && !period {
        return Err(invalid_key(
            "foreign key must use PERIOD when referencing a primary key using WITHOUT OVERLAPS",
        ));
    }
    check_permission(s, &pk, &target.columns)?;
    checks::actions(key, &own)?;
    if own.len() != target.columns.len() {
        return Err(invalid_key(
            "number of referencing and referenced columns for foreign key disagree",
        ));
    }
    let old = &work.tables[at].old_columns;
    let found = checks::operators(s, key, &own, &target, period, old)?;
    if period && let Some(class) = target.classes.last() {
        checks::period_operators(s, *class)?;
    }
    let numbers = |of: &[PgAttribute]| Some(of.iter().map(|c| c.attnum).collect::<Vec<_>>());
    let form = PgConstraint {
        conname: key.conname.clone().unwrap_or_default(),
        contype: pg_constraint::CONSTRAINT_FOREIGN,
        condeferrable: key.deferrable,
        condeferred: key.initdeferred,
        conenforced: key.is_enforced,
        convalidated: key.initially_valid,
        conrelid: of.oid,
        conindid: target.index,
        confrelid: pk.oid,
        confupdtype: key.fk_upd_action,
        confdeltype: key.fk_del_action,
        confmatchtype: key.fk_matchtype,
        conperiod: period,
        conkey: numbers(&own),
        confkey: numbers(&target.columns),
        conpfeqop: Some(found.to_key),
        conppeqop: Some(found.of_key),
        conffeqop: Some(found.of_own),
        confdelsetcols: Some(set),
        ..PgConstraint::default()
    };
    let made = write::write(s, &form, Side::Both, Oid::INVALID)?;
    let none = [Oid::INVALID; 2];
    write::referenced(s, &form, made.oid, none)?;
    let mut waiting = Vec::new();
    let check = !found.checked && !key.skip_validation;
    write::referencing(s, &mut waiting, &form, made.oid, check, work.mode, none)?;
    enqueue(s, work, waiting)?;
    Ok(ObjectAddress::new(PgConstraint::CATALOG, made.oid))
}

/// Marks a foreign key and its copies as valid, and queues the tables whose rows have to be looked for. The key is that of
/// `other`, the table the first of them points to.
fn queue_validation(
    s: &mut Session,
    waiting: &mut Vec<KeyCheck>,
    key: PgConstraint,
    other: Oid,
    mode: i32,
) -> SqlResult<()> {
    s.check_stack()?;
    let kind = s.relation(key.conrelid)?.kind;
    if kind == RELKIND_RELATION && key.confrelid == other {
        // The reference does not say here that the key has a period, so its rows are looked for as those of the others.
        waiting.push(KeyCheck::of(&key, false));
    }
    if kind == RELKIND_PARTITIONED_TABLE
        || get_rel_relkind(s, key.confrelid)? == RELKIND_PARTITIONED_TABLE
    {
        for copy in write::copies(s, key.oid)? {
            if !copy.convalidated {
                open_oid(s, copy.conrelid, mode)?;
                queue_validation(s, waiting, copy, other, mode)?;
            }
        }
    }
    save(s, &PgConstraint { convalidated: true, ..key })
}

/// `VALIDATE CONSTRAINT` of a foreign key.
pub(super) fn validate(s: &mut Session, work: &mut Work<'_>, key: PgConstraint) -> SqlResult<()> {
    let (mut waiting, other) = (Vec::new(), key.confrelid);
    queue_validation(s, &mut waiting, key, other, work.mode)?;
    enqueue(s, work, waiting)
}

/// Looks for the keys of the rows, at the end of the command.
pub(super) fn check_rows(s: &mut Session, work: &Work<'_>) -> SqlResult<()> {
    for key in work.tables.iter().flat_map(|t| &t.keys) {
        let pk = open_oid(s, key.other, lock::ROW_SHARE)?;
        check_key(s, key, &pk)?;
    }
    Ok(())
}

fn check_key(s: &mut Session, key: &KeyCheck, pk: &Rc<Relation>) -> SqlResult<()> {
    debug(s, format!("validating foreign key constraint \"{}\"", key.name));
    let table = s.relation(key.table)?;
    let trigger = Rc::new(Trigger {
        name: key.name.clone(),
        function: F_RI_FKEY_CHECK_INS,
        enabled: b'O',
        internal: true,
        constraint_relation: pk.oid,
        constraint_index: key.index,
        constraint: key.constraint,
        ..Trigger::default()
    });
    let snapshot = s.txn().statement_snapshot(s)?;
    s.txn().push_snapshot(s, snapshot);
    let result = if key.period { Ok(false) } else { initial_check(s, &trigger, &table, pk) };
    let result = match result {
        Ok(false) => fire_each(s, &trigger, &table),
        other => other.map(|_| ()),
    };
    s.txn().pop_snapshot(s);
    result
}

/// Runs the trigger as if each row had just been inserted.
fn fire_each(s: &mut Session, trigger: &Rc<Trigger>, table: &Rc<Relation>) -> SqlResult<()> {
    let info = s.function(trigger.function)?;
    let mut scan = s.store().scan(s, table, ScanSpec::default())?;
    while let Some(found) = scan.next(s, Direction::Forward)? {
        s.check()?;
        *s.slot::<TriggerPlaces>() = TriggerPlaces { old: Some(found.id), new: None };
        let data = TriggerData {
            op: TriggerOp::Insert,
            when: TriggerWhen::After,
            for_each_row: true,
            relation: table.clone(),
            row: Some(found.row),
            new_row: None,
            trigger: trigger.clone(),
            old_rows: None,
            new_rows: None,
            result: RefCell::default(),
        };
        let state = &mut FnState { context: Some(Rc::new(data)), ..FnState::default() };
        s.invoke(&mut FnCall { args: &[], collation: Oid::INVALID, info: &info, state })?;
    }
    Ok(())
}

/// The foreign keys that point to a table.
fn pointing_to(s: &mut Session, table: Oid) -> SqlResult<Vec<PgConstraint>> {
    let kind = pg_constraint::CONSTRAINT_FOREIGN;
    forms(s, &[(pg_constraint::CONFRELID, table.into()), (pg_constraint::CONTYPE, kind.into())])
}
