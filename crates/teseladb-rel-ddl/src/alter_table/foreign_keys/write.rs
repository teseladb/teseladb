//! Writes a foreign key, its triggers and its copies for the partitions of both tables. Translated from `addFkConstraint`,
//! `addFkRecurseReferenced`, `addFkRecurseReferencing` and `tryAttachPartitionForeignKey` of commands/tablecmds.c of the
//! reference (see NOTICE).
//!
//! What the reference takes in many arguments is a row of `pg_constraint` here, not written yet.

use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, delete_records_on, drop_object, drop_objects, record,
};
use teseladb_rel_catalog::forms::{Form, PgClass, PgConstraint, PgTrigger};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::index_partition;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::get_rel_relkind;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
};
use teseladb_rel_core::ids::pg_trigger::{
    TRIGGER_TYPE_AFTER, TRIGGER_TYPE_DELETE, TRIGGER_TYPE_INSERT, TRIGGER_TYPE_UPDATE,
};
use teseladb_rel_core::ids::{pg_constraint, pg_trigger};
use teseladb_rel_core::table_use::TablesInUse;
use teseladb_rel_core::trigger::KeySide;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::tables::open_oid;
use teseladb_rel_lang::trigger_ddl::{Firing, create, set_parent};
use teseladb_rel_nodes::partition::{map_by_name, partition_desc};
use teseladb_rel_nodes::{
    CreateTrigStmt, FKCONSTR_ACTION_CASCADE, FKCONSTR_ACTION_NOACTION, FKCONSTR_ACTION_RESTRICT,
    FKCONSTR_ACTION_SETDEFAULT, FKCONSTR_ACTION_SETNULL, Node,
};

use super::super::{check_free, wrong_kind};
use super::{KeyCheck, queue_validation};
use crate::rows::{constraint as read, forms};
use crate::table::{
    ConstraintOwner, NewConstraint, choose_constraint_name, constraint_name_is_used,
    create_constraint, set_parent_constraint,
};

/// The table whose partition a copy is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    /// It is not a copy.
    Both,
    Referenced,
    Referencing,
}

/// The identifier in an item of a list of them.
pub(super) fn oid_of(node: &Node) -> Option<Oid> {
    match node {
        Node::OidItem(oid) => Some(*oid),
        _ => None,
    }
}

/// Writes the row of a foreign key, or of a copy of `parent`, and gives it with the name it got.
pub(super) fn write(
    s: &mut Session,
    given: &PgConstraint,
    side: Side,
    parent: Oid,
) -> SqlResult<PgConstraint> {
    let (table, pk) = (s.relation(given.conrelid)?, s.relation(given.confrelid)?);
    if !matches!(pk.kind, RELKIND_RELATION | RELKIND_PARTITIONED_TABLE) {
        return Err(wrong_kind(format!("referenced relation \"{}\" is not a table", pk.name)));
    }
    let owner = ConstraintOwner::Relation(table.oid);
    let mut form = given.clone();
    if constraint_name_is_used(s, owner, &given.conname)? {
        form.conname = choose_constraint_name(s, &given.conname, None, "", table.namespace, &[])?;
    }
    form.connamespace = table.namespace;
    form.conparentid = parent;
    form.conislocal = !parent.is_valid();
    form.coninhcount = i16::from(parent.is_valid());
    form.connoinherit = !parent.is_valid() && table.kind != RELKIND_PARTITIONED_TABLE;
    let new = NewConstraint { form: form.clone(), included: Vec::new(), expr: None };
    form.oid = create_constraint(s, new)?;
    if parent.is_valid() {
        let own = ObjectAddress::new(PgConstraint::CATALOG, form.oid);
        let on = ObjectAddress::new(PgConstraint::CATALOG, parent);
        if side == Side::Referenced {
            record(s, own, on, DependencyType::Internal)?;
        } else {
            record(s, own, on, DependencyType::PartitionPrimary)?;
            let table = ObjectAddress::new(PgClass::CATALOG, table.oid);
            record(s, own, table, DependencyType::PartitionSecondary)?;
        }
    }
    increment(s)?;
    Ok(form)
}

/// The copies of a foreign key.
pub(super) fn copies(s: &mut Session, key: Oid) -> SqlResult<Vec<PgConstraint>> {
    forms(s, &[(pg_constraint::CONPARENTID, key.into())])
}

/// One of the triggers of a foreign key.
struct KeyTrigger<'a> {
    side: KeySide,
    function: &'a str,
    event: i32,
    /// Whether it waits as the key says. What an action does to the other rows never waits.
    waits: bool,
    parent: Oid,
}

fn trigger(
    s: &mut Session,
    key: &PgConstraint,
    constraint: Oid,
    how: KeyTrigger<'_>,
) -> SqlResult<Oid> {
    let (name, relation, other) = match how.side {
        KeySide::Referenced => ("RI_ConstraintTrigger_a", key.confrelid, key.conrelid),
        KeySide::Referencing => ("RI_ConstraintTrigger_c", key.conrelid, key.confrelid),
    };
    let stmt = CreateTrigStmt {
        isconstraint: true,
        trigname: Some(name.to_owned()),
        funcname: ["pg_catalog", how.function].map(Node::string).into(),
        row: true,
        timing: TRIGGER_TYPE_AFTER as i16,
        events: how.event as i16,
        deferrable: how.waits && key.condeferrable,
        initdeferred: how.waits && key.condeferred,
        ..CreateTrigStmt::default()
    };
    let with = Firing {
        relation,
        other,
        constraint,
        index: key.conindid,
        parent: how.parent,
        internal: true,
        ..Firing::default()
    };
    let made = create(s, &stmt, "", &with)?.object;
    increment(s)?;
    Ok(made)
}

/// The triggers of the table a key points to, for a row that goes and for one that changes.
pub(super) fn action_triggers(
    s: &mut Session,
    key: &PgConstraint,
    constraint: Oid,
    parents: [Oid; 2],
) -> SqlResult<[Oid; 2]> {
    let mut made = [Oid::INVALID; 2];
    let events = [
        (TRIGGER_TYPE_DELETE, key.confdeltype, "del"),
        (TRIGGER_TYPE_UPDATE, key.confupdtype, "upd"),
    ];
    for (i, (event, action, of)) in events.into_iter().enumerate() {
        let does = match action {
            FKCONSTR_ACTION_NOACTION => "noaction",
            FKCONSTR_ACTION_RESTRICT => "restrict",
            FKCONSTR_ACTION_CASCADE => "cascade",
            FKCONSTR_ACTION_SETNULL => "setnull",
            FKCONSTR_ACTION_SETDEFAULT => "setdefault",
            _ => {
                return Err(SqlError::internal(format!("unrecognized FK action type: {action}")));
            }
        };
        let how = KeyTrigger {
            side: KeySide::Referenced,
            function: &format!("RI_FKey_{does}_{of}"),
            event,
            waits: action == FKCONSTR_ACTION_NOACTION,
            parent: parents[i],
        };
        made[i] = trigger(s, key, constraint, how)?;
    }
    Ok(made)
}

/// The triggers of the table that has the key, for a new row and for one that changes.
pub(super) fn check_triggers(
    s: &mut Session,
    key: &PgConstraint,
    constraint: Oid,
    parents: [Oid; 2],
) -> SqlResult<[Oid; 2]> {
    let mut made = [Oid::INVALID; 2];
    let events =
        [(TRIGGER_TYPE_INSERT, "RI_FKey_check_ins"), (TRIGGER_TYPE_UPDATE, "RI_FKey_check_upd")];
    for (i, (event, function)) in events.into_iter().enumerate() {
        let parent = parents[i];
        let how = KeyTrigger { side: KeySide::Referencing, function, event, waits: true, parent };
        made[i] = trigger(s, key, constraint, how)?;
    }
    Ok(made)
}

/// The triggers a foreign key has on one of its sides, in the order of the two functions above.
pub(super) fn triggers_of(
    s: &mut Session,
    key: &PgConstraint,
    side: KeySide,
) -> SqlResult<[Oid; 2]> {
    let (relation, other, first, what) = match side {
        KeySide::Referenced => (key.confrelid, key.conrelid, TRIGGER_TYPE_DELETE, "action trigger"),
        KeySide::Referencing => {
            (key.conrelid, key.confrelid, TRIGGER_TYPE_INSERT, "check triggers")
        }
    };
    let mut found = [Oid::INVALID; 2];
    for row in key_triggers(s, key.oid)? {
        if row.tgconstrrelid != other
            || row.tgrelid != relation
            || KeySide::of(row.tgfoid) != Some(side)
        {
            continue;
        }
        let kind = i32::from(row.tgtype);
        if kind & first != 0 {
            found[0] = row.oid;
        } else if kind & TRIGGER_TYPE_UPDATE != 0 {
            found[1] = row.oid;
        }
    }
    for (oid, event) in found.iter().zip([first, TRIGGER_TYPE_UPDATE]) {
        if !oid.is_valid() {
            let event = match event {
                TRIGGER_TYPE_DELETE => "DELETE",
                TRIGGER_TYPE_INSERT => "INSERT",
                _ => "UPDATE",
            };
            return Err(SqlError::internal(format!(
                "could not find ON {event} {what} of foreign key constraint {}",
                key.oid
            )));
        }
    }
    Ok(found)
}

pub(super) fn key_triggers(s: &mut Session, constraint: Oid) -> SqlResult<Vec<PgTrigger>> {
    forms(s, &[(pg_trigger::TGCONSTRAINT, constraint.into())])
}

/// The numbers the columns of a table have in a partition.
fn in_partition(
    s: &mut Session,
    whole: &Relation,
    partition: &Relation,
    columns: Option<&[i16]>,
) -> SqlResult<Option<Vec<i16>>> {
    let map = map_by_name(s, &partition.desc, &whole.desc, false)?;
    let place = |c: &i16| map[*c as usize - 1];
    Ok(columns.map(|c| c.iter().map(place).collect()))
}

/// A key as it is for a partition of the table it points to.
pub(super) fn to_partition(
    s: &mut Session,
    given: &PgConstraint,
    pk: &Relation,
    partition: &Relation,
) -> SqlResult<PgConstraint> {
    let confkey = in_partition(s, pk, partition, given.confkey.as_deref())?;
    let conindid = index_partition(s, partition.oid, given.conindid)?;
    if !conindid.is_valid() {
        return Err(SqlError::internal(format!(
            "index for {} not found in partition {}",
            given.conindid, partition.name
        )));
    }
    Ok(PgConstraint { confrelid: partition.oid, conindid, confkey, ..given.clone() })
}

/// The triggers of the table a key points to, and its copies for the partitions of that table.
pub(super) fn referenced(
    s: &mut Session,
    given: &PgConstraint,
    constraint: Oid,
    parents: [Oid; 2],
) -> SqlResult<()> {
    s.check_stack()?;
    let mut made = [Oid::INVALID; 2];
    if given.conenforced {
        made = action_triggers(s, given, constraint, parents)?;
    }
    let pk = s.relation(given.confrelid)?;
    if pk.kind != RELKIND_PARTITIONED_TABLE {
        return Ok(());
    }
    for partition in partition_desc(s, pk.oid, true)?.oids.clone() {
        let partition = open_oid(s, partition, lock::SHARE_ROW_EXCLUSIVE)?;
        let own = to_partition(s, given, &pk, &partition)?;
        let copy = write(s, &own, Side::Referenced, constraint)?;
        referenced(s, &own, copy.oid, made)?;
    }
    Ok(())
}

/// The triggers of the table that has the key, and its copies for the partitions of that table. With `check` the rows are
/// looked for at the end.
pub(super) fn referencing(
    s: &mut Session,
    waiting: &mut Vec<KeyCheck>,
    given: &PgConstraint,
    constraint: Oid,
    check: bool,
    mode: i32,
    parents: [Oid; 2],
) -> SqlResult<()> {
    s.check_stack()?;
    let table = s.relation(given.conrelid)?;
    if table.kind == RELKIND_FOREIGN_TABLE {
        return Err(no_foreign_tables());
    }
    let mut made = [Oid::INVALID; 2];
    if given.conenforced {
        made = check_triggers(s, given, constraint, parents)?;
    }
    if table.kind == RELKIND_RELATION {
        if check && given.conenforced {
            let written = read(s, constraint)?;
            waiting.push(KeyCheck::of(&written, given.conperiod));
        }
        return Ok(());
    }
    if table.kind != RELKIND_PARTITIONED_TABLE {
        return Ok(());
    }
    for partition in partition_desc(s, table.oid, true)?.oids.clone() {
        let partition = open_oid(s, partition, mode)?;
        // The command has open the table the key points to, which may be this one.
        s.slot::<TablesInUse>().open(given.confrelid);
        let free = check_free(s, &partition);
        s.slot::<TablesInUse>().close(given.confrelid);
        free?;
        let conkey = in_partition(s, &table, &partition, given.conkey.as_deref())?;
        let own = PgConstraint { conrelid: partition.oid, conkey, ..given.clone() };
        if attach_one_of(s, waiting, &partition, constraint, &own, made)? {
            continue;
        }
        let copy = write(s, &own, Side::Referencing, constraint)?;
        referencing(s, waiting, &own, copy.oid, check, mode, made)?;
    }
    Ok(())
}

pub(super) fn no_foreign_tables() -> SqlError {
    wrong_kind("foreign key constraints are not supported on foreign tables")
}

/// Makes a key the partition has already the copy of that of its table, if one is the same. `wanted` is how it would be.
pub(super) fn attach_one_of(
    s: &mut Session,
    waiting: &mut Vec<KeyCheck>,
    partition: &Relation,
    parent: Oid,
    wanted: &PgConstraint,
    parents: [Oid; 2],
) -> SqlResult<bool> {
    let keys = teseladb_rel_catalog::relcache::foreign_keys(s, partition.oid)?;
    for own in keys {
        let of = read(s, parent)?;
        if own.confrelid != of.confrelid
            || own.conkey != wanted.conkey
            || own.confkey != wanted.confkey
            || own.conpfeqop != wanted.conpfeqop
        {
            continue;
        }
        if own.conenforced != of.conenforced {
            let text = format!(
                "constraint \"{}\" enforceability conflicts with constraint \"{}\" on relation \"{}\"",
                of.conname, own.conname, partition.name
            );
            return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text));
        }
        if !own.conparentid.is_valid()
            && own.condeferrable == of.condeferrable
            && own.condeferred == of.condeferred
            && own.confupdtype == of.confupdtype
            && own.confdeltype == of.confdeltype
            && own.confmatchtype == of.confmatchtype
        {
            attach(s, waiting, partition, own, &of, parents)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// `AttachPartitionForeignKey`
fn attach(
    s: &mut Session,
    waiting: &mut Vec<KeyCheck>,
    partition: &Relation,
    own: PgConstraint,
    parent: &PgConstraint,
    parents: [Oid; 2],
) -> SqlResult<()> {
    if get_rel_relkind(s, own.confrelid)? == RELKIND_PARTITIONED_TABLE {
        remove_copies(s, &own)?;
    }
    // Its rows are watched from the table it points to by the triggers of the parent.
    drop_triggers(s, own.oid, Some((own.confrelid, own.conrelid)))?;
    set_parent_constraint(s, own.oid, Some(parent.oid), partition.oid)?;
    if parent.conenforced {
        let made = triggers_of(s, &own, KeySide::Referencing)?;
        for (trigger, parent) in made.into_iter().zip(parents) {
            set_parent(s, trigger, Some((parent, partition.oid)))?;
        }
    }
    increment(s)?;
    if parent.convalidated && !own.convalidated {
        let own = read(s, own.oid)?;
        let other = own.confrelid;
        queue_validation(s, waiting, own, other, lock::SHARE_UPDATE_EXCLUSIVE)?;
    }
    Ok(())
}

/// Takes away the copies of a key for the partitions of the table it points to: `RemoveInheritedConstraint`.
fn remove_copies(s: &mut Session, own: &PgConstraint) -> SqlResult<()> {
    let catalog = PgConstraint::CATALOG;
    let mut gone = Vec::new();
    for copy in crate::table::relation_constraints(s, own.conrelid)? {
        if copy.conparentid != own.oid {
            continue;
        }
        gone.push(ObjectAddress::new(catalog, copy.oid));
        let on = ObjectAddress::new(catalog, own.oid);
        delete_records_on(s, catalog, copy.oid, DependencyType::Internal, on)?;
        for trigger in key_triggers(s, copy.oid)? {
            gone.push(ObjectAddress::new(PgTrigger::CATALOG, trigger.oid));
        }
    }
    increment(s)?;
    drop_objects(s, &gone, Deletion { internal: true, ..Deletion::default() })
}

/// Drops the triggers of a key: all of them, or those on the first relation because of the second.
pub(super) fn drop_triggers(
    s: &mut Session,
    constraint: Oid,
    only: Option<(Oid, Oid)>,
) -> SqlResult<()> {
    for row in key_triggers(s, constraint)? {
        if !row.tgconstrrelid.is_valid()
            || only.is_some_and(|only| only != (row.tgrelid, row.tgconstrrelid))
        {
            continue;
        }
        let catalog = PgTrigger::CATALOG;
        teseladb_rel_catalog::dependency::delete_records(s, catalog, row.oid, false)?;
        increment(s)?;
        drop_object(s, ObjectAddress::new(catalog, row.oid), Deletion::default())?;
        increment(s)?;
    }
    Ok(())
}
