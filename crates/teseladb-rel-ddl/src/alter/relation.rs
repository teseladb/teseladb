//! Translated from the renames and the changes of schema of commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check, relation_kind};
use teseladb_rel_catalog::dependency::{
    DependencyType, change_reference, index_constraint, rows_on, sequence_owner,
};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgConstraint, PgNamespace, PgType};
use teseladb_rel_catalog::inherit::{all_inheritors, children};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_namespace_name, get_rel_name, get_rel_relkind, get_relname_relid,
};
use teseladb_rel_catalog::namespace::{
    Lookup, check_creation_namespace, check_set_namespace, range_var_relid,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::{domain_constraint, relation_constraint};
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::{pg_constraint as c, pg_type};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterObjectSchemaStmt, DropBehavior, ObjectType, RangeVar, RenameStmt};

use super::{incomplete, node, skipped, text, types};
use crate::alter_table::{Intent, can_alter, column_named, name_is_free, typed_tables};
use crate::rows::{class, constraint, save};
use crate::table::{ConstraintOwner, move_constraints, not_a_system_catalog};
use crate::types::rename_type;

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_TABLE_DEFINITION, text)
}

fn wrong_kind(text: String) -> SqlError {
    SqlError::new(states::WRONG_OBJECT_TYPE, text)
}

/// Fails for a relation whose columns the user cannot rename: `renameatt_check`.
fn can_rename_columns(s: &mut Session, relation: Oid, recursing: bool) -> SqlResult<()> {
    let form = class(s, relation)?;
    let name = &form.relname;
    if form.reloftype.is_valid() && !recursing {
        return Err(wrong_kind("cannot rename column of typed table".to_owned()));
    }
    if !matches!(
        form.relkind,
        RELKIND_RELATION
            | RELKIND_VIEW
            | RELKIND_MATVIEW
            | RELKIND_COMPOSITE_TYPE
            | RELKIND_INDEX
            | RELKIND_PARTITIONED_INDEX
            | RELKIND_FOREIGN_TABLE
            | RELKIND_PARTITIONED_TABLE
    ) {
        let text = format!("cannot rename columns of relation \"{name}\"");
        let detail = teseladb_rel_catalog::object::address::relkind_not_supported(form.relkind);
        return Err(wrong_kind(text).detail(detail));
    }
    let user = s.user;
    if !owner_check(s, PgClass::CATALOG, relation, user)? {
        return Err(denied(AclResult::NotOwner, relation_kind(form.relkind), name));
    }
    not_a_system_catalog(s, &form, name)
}

/// The relation of a command that renames something in it; 0 when it is not there and may not be.
fn relation_of(s: &mut Session, stmt: &RenameStmt) -> SqlResult<Oid> {
    let var = stmt.relation.as_deref().ok_or_else(|| incomplete("relation"))?;
    let how =
        Lookup { lock: lock::ACCESS_EXCLUSIVE, missing_ok: stmt.missing_ok, ..Lookup::default() };
    let mut check = |s: &mut Session, _: &RangeVar, oid: Oid, _: Oid| {
        if oid.is_valid() { can_rename_columns(s, oid, false) } else { Ok(()) }
    };
    let found = range_var_relid(s, var, how, Some(&mut check))?;
    if !found.is_valid() {
        skipped(s, var);
    }
    Ok(found)
}

/// How a rename reaches a relation.
#[derive(Clone, Copy)]
struct Reach {
    /// Whether it goes on with the children.
    recurse: bool,
    /// Whether it came from another relation.
    recursing: bool,
    /// How many parents rename it too.
    parents: i32,
}

struct Names<'a> {
    old: &'a str,
    new: &'a str,
}

/// `renameatt_internal`.
fn rename_in(
    s: &mut Session,
    relation: Oid,
    names: &Names<'_>,
    how: Reach,
    behavior: DropBehavior,
) -> SqlResult<i16> {
    s.check_stack()?;
    s.txn().lock_table(s, relation, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    let of = s.relation(relation)?;
    can_rename_columns(s, relation, how.recursing)?;
    let old = names.old;
    if how.recurse {
        for (child, parents) in all_inheritors(s, relation, lock::ACCESS_EXCLUSIVE)? {
            if child != relation {
                let how = Reach { recurse: false, recursing: true, parents };
                rename_in(s, child, names, how, behavior)?;
            }
        }
    } else if how.parents == 0 && !children(s, relation, true, 0)?.is_empty() {
        let text = format!("inherited column \"{old}\" must be renamed in child tables too");
        return Err(invalid(text));
    }
    if of.kind == RELKIND_COMPOSITE_TYPE {
        for table in typed_tables(s, &of, behavior)? {
            let how = Reach { recurse: true, recursing: true, parents: 0 };
            rename_in(s, table, names, how, behavior)?;
        }
    }
    let column = column_named(s, relation, old)?.ok_or_else(|| {
        let text = format!("column \"{old}\" does not exist");
        SqlError::new(states::UNDEFINED_COLUMN, text)
    })?;
    if column.attnum <= 0 {
        return Err(SqlError::unsupported(format!("cannot rename system column \"{old}\"")));
    }
    if i32::from(column.attinhcount) > how.parents {
        return Err(invalid(format!("cannot rename inherited column \"{old}\"")));
    }
    name_is_free(s, &of, names.new, false)?;
    let number = column.attnum;
    save(s, &PgAttribute { attname: names.new.to_owned(), ..column })?;
    Ok(number)
}

/// `RENAME COLUMN` and `RENAME ATTRIBUTE`: `renameatt`.
pub(super) fn rename_column(s: &mut Session, stmt: &RenameStmt) -> SqlResult<ObjectAddress> {
    let relation = relation_of(s, stmt)?;
    if !relation.is_valid() {
        return Ok(ObjectAddress::default());
    }
    let names = Names {
        old: text(stmt.subname.as_ref(), "old name")?,
        new: text(stmt.newname.as_ref(), "new name")?,
    };
    let recurse = stmt.relation.as_deref().is_some_and(|r| r.inh);
    let how = Reach { recurse, recursing: false, parents: 0 };
    let number = rename_in(s, relation, &names, how, stmt.behavior)?;
    Ok(ObjectAddress::column(relation, number))
}

/// `rename_constraint_internal` of a table.
fn rename_constraint_in(
    s: &mut Session,
    relation: Oid,
    names: &Names<'_>,
    how: Reach,
) -> SqlResult<Oid> {
    s.check_stack()?;
    s.txn().lock_table(s, relation, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    can_rename_columns(s, relation, false)?;
    let old = names.old;
    let oid = relation_constraint(s, relation, old, false)?;
    let form = constraint(s, oid)?;
    if matches!(form.contype, c::CONSTRAINT_CHECK | c::CONSTRAINT_NOTNULL) && !form.connoinherit {
        if how.recurse {
            for (child, parents) in all_inheritors(s, relation, lock::ACCESS_EXCLUSIVE)? {
                if child != relation {
                    let how = Reach { recurse: false, recursing: true, parents };
                    rename_constraint_in(s, child, names, how)?;
                }
            }
        } else if how.parents == 0 && !children(s, relation, true, 0)?.is_empty() {
            let text =
                format!("inherited constraint \"{old}\" must be renamed in child tables too");
            return Err(invalid(text));
        }
        if i32::from(form.coninhcount) > how.parents {
            return Err(invalid(format!("cannot rename inherited constraint \"{old}\"")));
        }
    }
    let of_index = matches!(
        form.contype,
        c::CONSTRAINT_PRIMARY | c::CONSTRAINT_UNIQUE | c::CONSTRAINT_EXCLUSION
    );
    if form.conindid.is_valid() && of_index {
        // The constraint goes with its index.
        rename_to(s, form.conindid, names.new, true)?;
    } else {
        crate::table::rename_constraint(s, oid, names.new)?;
    }
    Ok(oid)
}

/// Fails unless a type is a domain of the user: `checkDomainOwner`.
pub(crate) fn check_domain(s: &mut Session, form: &PgType) -> SqlResult<()> {
    if form.typtype != pg_type::TYPTYPE_DOMAIN {
        return Err(wrong_kind(format!("{} is not a domain", format_type_be(s, form.oid)?)));
    }
    types::own(s, form.oid)
}

/// `RENAME CONSTRAINT`: `RenameConstraint`.
pub(super) fn rename_constraint(s: &mut Session, stmt: &RenameStmt) -> SqlResult<ObjectAddress> {
    let names = Names {
        old: text(stmt.subname.as_ref(), "old name")?,
        new: text(stmt.newname.as_ref(), "new name")?,
    };
    let oid = if stmt.rename_type == ObjectType::ObjectDomconstraint {
        let form = types::named(s, node(stmt.object.as_ref())?)?;
        check_domain(s, &form)?;
        let oid = domain_constraint(s, form.oid, names.old, false)?;
        crate::table::rename_constraint(s, oid, names.new)?;
        oid
    } else {
        let relation = relation_of(s, stmt)?;
        if !relation.is_valid() {
            return Ok(ObjectAddress::default());
        }
        let recurse = stmt.relation.as_deref().is_some_and(|r| r.inh);
        rename_constraint_in(s, relation, &names, Reach { recurse, recursing: false, parents: 0 })?
    };
    Ok(ObjectAddress::new(PgConstraint::CATALOG, oid))
}

fn is_index(kind: u8) -> bool {
    matches!(kind, RELKIND_INDEX | RELKIND_PARTITIONED_INDEX)
}

/// `RENAME TO` of a relation: `RenameRelation`.
pub(super) fn rename_relation(s: &mut Session, stmt: &RenameStmt) -> SqlResult<ObjectAddress> {
    let var = stmt.relation.as_deref().ok_or_else(|| incomplete("relation"))?;
    let new = text(stmt.newname.as_ref(), "new name")?;
    let wanted = stmt.rename_type;
    let mut as_index = wanted == ObjectType::ObjectIndex;
    // `ALTER TABLE` can name an index and the other way round, and an index asks for less.
    let relation = loop {
        let mode = if as_index { lock::SHARE_UPDATE_EXCLUSIVE } else { lock::ACCESS_EXCLUSIVE };
        let how = Lookup { lock: mode, missing_ok: stmt.missing_ok, ..Lookup::default() };
        let mut check = |s: &mut Session, var: &RangeVar, oid: Oid, _: Oid| {
            can_alter(s, var, oid, wanted, Intent::Rename)
        };
        let relation = range_var_relid(s, var, how, Some(&mut check))?;
        if !relation.is_valid() {
            return Ok(skipped(s, var));
        }
        let found = is_index(get_rel_relkind(s, relation)?);
        if found || as_index == found {
            break relation;
        }
        s.txn().unlock_table(s, relation, mode);
        as_index = found;
    };
    rename_to(s, relation, new, as_index)?;
    Ok(ObjectAddress::new(PgClass::CATALOG, relation))
}

/// Gives a relation, its type and its constraint another name: `RenameRelationInternal`. With `as_index` it takes the lock
/// that is enough for an index.
pub(crate) fn rename_to(
    s: &mut Session,
    relation: Oid,
    name: &str,
    as_index: bool,
) -> SqlResult<()> {
    let mut form = class(s, relation)?;
    let index = is_index(form.relkind);
    let mode = if as_index { lock::SHARE_UPDATE_EXCLUSIVE } else { lock::ACCESS_EXCLUSIVE };
    s.txn().lock_table(s, relation, mode, WaitPolicy::Block)?;
    if get_relname_relid(s, name, form.relnamespace)?.is_valid() {
        let text = format!("relation \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_TABLE, text));
    }
    form.relname = name.to_owned();
    save(s, &form)?;
    if form.reltype.is_valid() {
        rename_type(s, form.reltype, name)?;
    }
    if index {
        let constraint = index_constraint(s, relation)?;
        if constraint.is_valid() {
            crate::table::rename_constraint(s, constraint, name)?;
        }
    }
    Ok(())
}

/// `SET SCHEMA` of a relation: `AlterTableNamespace`. It gives the schema it was in too.
pub(super) fn set_schema(
    s: &mut Session,
    stmt: &AlterObjectSchemaStmt,
    new: &str,
) -> SqlResult<(ObjectAddress, Oid)> {
    let var = stmt.relation.as_deref().ok_or_else(|| incomplete("relation"))?;
    let how =
        Lookup { lock: lock::ACCESS_EXCLUSIVE, missing_ok: stmt.missing_ok, ..Lookup::default() };
    let wanted = stmt.object_type;
    let mut check = |s: &mut Session, var: &RangeVar, oid: Oid, _: Oid| {
        can_alter(s, var, oid, wanted, Intent::Move)
    };
    let relation = range_var_relid(s, var, how, Some(&mut check))?;
    if !relation.is_valid() {
        return Ok((skipped(s, var), Oid::INVALID));
    }
    let of = class(s, relation)?;
    if of.relkind == RELKIND_SEQUENCE {
        for how in [DependencyType::Auto, DependencyType::Internal] {
            if let Some((table, _)) = sequence_owner(s, relation, how)? {
                let table = get_rel_name(s, table)?.unwrap_or_default();
                let text = "cannot move an owned sequence into another schema";
                let detail = format!("Sequence \"{}\" is linked to table \"{table}\".", of.relname);
                return Err(SqlError::unsupported(text).detail(detail));
            }
        }
    }
    let mut var = RangeVar {
        schemaname: Some(new.to_owned()),
        relname: Some(of.relname.clone()),
        relpersistence: RELPERSISTENCE_PERMANENT,
        ..RangeVar::default()
    };
    let (to, _) = check_creation_namespace(s, &mut var, 0)?;
    check_set_namespace(s, of.relnamespace, to)?;
    move_relation(s, relation, to, &mut Vec::new())?;
    Ok((ObjectAddress::new(PgClass::CATALOG, relation), of.relnamespace))
}

/// Takes a relation to another schema with its type, its indexes, its sequences and its constraints:
/// `AlterTableNamespaceInternal`. `moved` keeps what went already.
pub(super) fn move_relation(
    s: &mut Session,
    relation: Oid,
    to: Oid,
    moved: &mut Vec<ObjectAddress>,
) -> SqlResult<()> {
    let of = class(s, relation)?;
    let from = of.relnamespace;
    move_row(s, relation, to, true, moved)?;
    if of.reltype.is_valid() {
        types::move_type(s, of.reltype, to, types::Move::WithRelation, moved)?;
    }
    for index in s.relation(relation)?.indexes.clone() {
        move_row(s, index, to, false, moved)?;
    }
    let how = [DependencyType::Auto, DependencyType::Internal].map(DependencyType::letter);
    for row in rows_on(s, ObjectAddress::new(PgClass::CATALOG, relation))? {
        if row.refobjsubid == 0
            || row.classid != PgClass::CATALOG
            || row.objsubid != 0
            || !how.contains(&row.deptype)
        {
            continue;
        }
        s.txn().lock_table(s, row.objid, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
        if get_rel_relkind(s, row.objid)? == RELKIND_SEQUENCE {
            move_row(s, row.objid, to, true, moved)?;
        } else {
            s.txn().unlock_table(s, row.objid, lock::ACCESS_EXCLUSIVE);
        }
    }
    move_constraints(s, ConstraintOwner::Relation(relation), from, to, moved)
}

/// `AlterRelationNamespaceInternal`. `depends` says whether it depends on its schema by itself.
pub(super) fn move_row(
    s: &mut Session,
    relation: Oid,
    to: Oid,
    depends: bool,
    moved: &mut Vec<ObjectAddress>,
) -> SqlResult<()> {
    let own = ObjectAddress::new(PgClass::CATALOG, relation);
    if moved.contains(&own) {
        return Ok(());
    }
    let mut form = class(s, relation)?;
    let from = form.relnamespace;
    if from != to {
        let name = form.relname.clone();
        if get_relname_relid(s, &name, to)?.is_valid() {
            let schema = get_namespace_name(s, to)?.unwrap_or_default();
            let text = format!("relation \"{name}\" already exists in schema \"{schema}\"");
            return Err(SqlError::new(states::DUPLICATE_TABLE, text));
        }
        form.relnamespace = to;
        save(s, &form)?;
        if depends && change_reference(s, own, PgNamespace::CATALOG, from, to)? != 1 {
            let text = format!("could not change schema dependency for relation \"{name}\"");
            return Err(SqlError::internal(text));
        }
    }
    moved.push(own);
    Ok(())
}
