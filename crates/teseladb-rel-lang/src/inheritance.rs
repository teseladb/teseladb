//! Translated from the part of commands/tablecmds.c of the reference (see NOTICE) about `INHERIT`, `NO INHERIT` and what a
//! partition shares with it: the columns and the constraints of a table that come from another (037 FR-006).

use std::rc::Rc;

use teseladb_rel_catalog::dependency::{DependencyType, delete_records_on, record};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgConstraint, PgInherits, PgTrigger};
use teseladb_rel_catalog::inherit::{all_inheritors, forget, parents, set_has_subclass, store};
use teseladb_rel_catalog::lock::{ACCESS_SHARE, SHARE_UPDATE_EXCLUSIVE};
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_rel_name};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::relcache::constraints;
use teseladb_rel_core::ids::{
    pg_attribute as att, pg_class, pg_constraint as con, pg_inherits, pg_trigger,
};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::partition::map_by_name;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, RangeVar, from_text};

use crate::tables::{TABLES, address, is_other_temp, open, permit};
use crate::trigger_ddl::triggers;

pub(crate) fn too_many_parents() -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "too many inheritance parents")
}

fn wrong_kind(message: impl Into<String>) -> SqlError {
    SqlError::new(states::WRONG_OBJECT_TYPE, message)
}

fn mismatch(message: String) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, message)
}

/// How a table depends on the one it comes from.
fn dependency(is_partition: bool) -> DependencyType {
    if is_partition { DependencyType::Auto } else { DependencyType::Normal }
}

/// Fails if a table cannot change what it inherits from: `ATPrepChangeInherit`.
pub fn check_can_change(table: &Relation) -> SqlResult<()> {
    if table.row.oid(pg_class::RELOFTYPE)?.is_valid() {
        return Err(wrong_kind("cannot change inheritance of typed table"));
    }
    if table.row.bool(pg_class::RELISPARTITION)? {
        return Err(wrong_kind("cannot change inheritance of a partition"));
    }
    Ok(())
}

/// Notes in the catalogs that a table comes from another. It checks nothing.
pub fn store_parent(
    s: &mut Session,
    table: Oid,
    parent: Oid,
    number: i32,
    is_partition: bool,
) -> SqlResult<()> {
    store(s, table, parent, number)?;
    record(s, address(table), address(parent), dependency(is_partition))?;
    set_has_subclass(s, parent, true)
}

/// Notes in the catalogs that a new table comes from others, in their order.
pub fn store_parents(
    s: &mut Session,
    table: Oid,
    parents: &[Oid],
    is_partition: bool,
) -> SqlResult<()> {
    for (number, parent) in (1..).zip(parents) {
        store_parent(s, table, *parent, number, is_partition)?;
    }
    Ok(())
}

/// The first trigger of a table that it cannot have if its rows are of another too: one for each row that names its rows.
pub fn incompatible_trigger(s: &mut Session, table: Oid) -> SqlResult<Option<String>> {
    let found = triggers(s, table)?.into_iter().find(|t: &PgTrigger| {
        i32::from(t.tgtype) & pg_trigger::TRIGGER_TYPE_ROW != 0
            && (t.tgoldtable.is_some() || t.tgnewtable.is_some())
    });
    Ok(found.map(|t| t.tgname))
}

/// `ALTER TABLE … INHERIT`. Gives the parent.
pub fn add_parent(s: &mut Session, table: &Relation, name: &RangeVar) -> SqlResult<ObjectAddress> {
    let parent = open(s, name, SHARE_UPDATE_EXCLUSIVE)?;
    let written = name.relname.as_deref().unwrap_or_default();
    permit(s, "INHERIT", &parent, &TABLES)?;
    let temp = pg_class::RELPERSISTENCE_TEMP;
    if parent.persistence == temp && table.persistence != temp {
        let message = format!("cannot inherit from temporary relation \"{}\"", parent.name);
        return Err(wrong_kind(message));
    }
    if is_other_temp(s, &parent)? {
        return Err(wrong_kind("cannot inherit from temporary relation of another session"));
    }
    if is_other_temp(s, table)? {
        return Err(wrong_kind("cannot inherit to temporary relation of another session"));
    }
    if parent.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        return Err(wrong_kind(format!("cannot inherit from partitioned table \"{written}\"")));
    }
    if parent.row.bool(pg_class::RELISPARTITION)? {
        return Err(wrong_kind("cannot inherit from a partition"));
    }
    if all_inheritors(s, table.oid, ACCESS_SHARE)?.iter().any(|c| c.0 == parent.oid) {
        return Err(circular(written, &table.name));
    }
    if let Some(trigger) = incompatible_trigger(s, table.oid)? {
        let message = format!(
            "trigger \"{trigger}\" prevents table \"{}\" from becoming an inheritance child",
            table.name
        );
        return Err(SqlError::unsupported(message).detail(
            "ROW triggers with transition tables are not supported in inheritance hierarchies.",
        ));
    }
    create(s, table, &parent, false)?;
    Ok(address(parent.oid))
}

/// The error of a table that would come from itself.
pub(crate) fn circular(child: &str, parent: &str) -> SqlError {
    SqlError::new(states::DUPLICATE_TABLE, "circular inheritance not allowed")
        .detail(format!("\"{child}\" is already a child of \"{parent}\"."))
}

/// Makes a table come from another, once it is known that it can.
pub fn create(
    s: &mut Session,
    table: &Relation,
    parent: &Rc<Relation>,
    is_partition: bool,
) -> SqlResult<()> {
    let before = parents(s, table.oid)?;
    if before.iter().any(|r| r.inhparent == parent.oid) {
        let name = &parent.name;
        let message = format!("relation \"{name}\" would be inherited from more than once");
        return Err(SqlError::new(states::DUPLICATE_TABLE, message));
    }
    let last = before.iter().map(|r| r.inhseqno).max().unwrap_or(0);
    merge_columns(s, table, parent, is_partition)?;
    merge_constraints(s, table, parent)?;
    let partitioned = parent.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    store_parent(s, table.oid, parent.oid, last + 1, partitioned)
}

/// The constraints of a table, in the order of their names.
fn ordered_constraints(s: &mut Session, table: Oid) -> SqlResult<Vec<PgConstraint>> {
    let mut found = constraints(s, table)?;
    found.sort_by(|a, b| (a.contypid, &a.conname).cmp(&(b.contypid, &b.conname)));
    Ok(found)
}

/// The column of a `NOT NULL` constraint.
fn not_null_column(constraint: &PgConstraint) -> SqlResult<i16> {
    match constraint.conkey.as_deref() {
        Some([number]) => Ok(*number),
        _ => Err(SqlError::internal("conkey is not a 1-D smallint array")),
    }
}

fn merge_columns(
    s: &mut Session,
    table: &Relation,
    parent: &Relation,
    is_partition: bool,
) -> SqlResult<()> {
    for (number, theirs) in (1i16..).zip(&parent.desc.attributes) {
        if theirs.dropped {
            continue;
        }
        let column = &theirs.name;
        let row = s.lookup(CacheId::Attname, &[table.oid.into(), column.as_ref().into()])?;
        let Some(row) = row else {
            return Err(mismatch(format!("child table is missing column \"{column}\"")));
        };
        let mut own = PgAttribute::of(&row)?;
        check_column(s, table, parent, number, &own)?;
        if is_partition {
            own.attidentity = theirs.identity;
        }
        own.attinhcount = own.attinhcount.checked_add(1).ok_or_else(too_many_parents)?;
        if parent.kind == pg_class::RELKIND_PARTITIONED_TABLE {
            own.attislocal = false;
        }
        s.catalog().update(s, PgAttribute::CATALOG, own.row())?;
    }
    Ok(())
}

fn check_column(
    s: &mut Session,
    table: &Relation,
    parent: &Relation,
    number: i16,
    own: &PgAttribute,
) -> SqlResult<()> {
    let theirs = &parent.desc.attributes[number as usize - 1];
    let (name, column) = (&table.name, &theirs.name);
    if theirs.type_oid != own.atttypid || theirs.type_mod != own.atttypmod {
        return Err(mismatch(format!(
            "child table \"{name}\" has different type for column \"{column}\""
        )));
    }
    if theirs.collation != own.attcollation {
        let message =
            format!("child table \"{name}\" has different collation for column \"{column}\"");
        return Err(SqlError::new(states::COLLATION_MISMATCH, message));
    }
    if theirs.not_null && !own.attnotnull {
        for constraint in ordered_constraints(s, parent.oid)? {
            if constraint.contype != con::CONSTRAINT_NOTNULL
                || not_null_column(&constraint)? != number
            {
                continue;
            }
            if !constraint.connoinherit {
                return Err(must_be_not_null(column, name));
            }
            break;
        }
    }
    match (theirs.generated, own.attgenerated) {
        (a, b) if a == b => Ok(()),
        (_, 0) => {
            Err(mismatch(format!("column \"{column}\" in child table must be a generated column")))
        }
        (0, _) => Err(mismatch(format!(
            "column \"{column}\" in child table must not be a generated column"
        ))),
        (a, b) => {
            let kind = |g| if g == att::ATTRIBUTE_GENERATED_STORED { "STORED" } else { "VIRTUAL" };
            let message =
                format!("column \"{column}\" inherits from generated column of different kind");
            Err(mismatch(message).detail(format!(
                "Parent column is {}, child column is {}.",
                kind(a),
                kind(b)
            )))
        }
    }
}

fn must_be_not_null(column: &str, table: &str) -> SqlError {
    mismatch(format!("column \"{column}\" in child table \"{table}\" must be marked NOT NULL"))
}

/// The text of the condition of a constraint.
fn condition_text(s: &mut Session, constraint: &PgConstraint) -> SqlResult<String> {
    let Some(text) = &constraint.conbin else {
        let message = format!("null conbin for constraint {}", constraint.oid);
        return Err(SqlError::internal(message));
    };
    let node = from_text::<Node>(text).map_err(|e| SqlError::internal(e.to_string()))?;
    let deparse = s.slot::<Pipeline>().deparse;
    deparse(s, &node, constraint.conrelid, false)
}

fn merge_constraints(s: &mut Session, table: &Relation, parent: &Relation) -> SqlResult<()> {
    let map = map_by_name(s, &parent.desc, &table.desc, true)?;
    for theirs in ordered_constraints(s, parent.oid)? {
        let not_null = theirs.contype == con::CONSTRAINT_NOTNULL;
        if (theirs.contype != con::CONSTRAINT_CHECK && !not_null) || theirs.connoinherit {
            continue;
        }
        let column = if not_null { not_null_column(&theirs)? } else { 0 };
        let mut like = None;
        for own in ordered_constraints(s, table.oid)? {
            let same = own.contype == theirs.contype
                && if not_null {
                    map.get(not_null_column(&own)? as usize - 1) == Some(&column)
                } else {
                    own.conname == theirs.conname
                };
            if same {
                like = Some(own);
                break;
            }
        }
        let Some(mut own) = like else {
            if not_null {
                let column = &parent.desc.attributes[column as usize - 1].name;
                return Err(must_be_not_null(column, &table.name));
            }
            let name = &theirs.conname;
            return Err(mismatch(format!("child table is missing constraint \"{name}\"")));
        };
        check_constraint(s, table, &theirs, &own)?;
        own.coninhcount = own.coninhcount.checked_add(1).ok_or_else(too_many_parents)?;
        if parent.kind == pg_class::RELKIND_PARTITIONED_TABLE {
            own.conislocal = false;
        }
        s.catalog().update(s, PgConstraint::CATALOG, own.row())?;
    }
    Ok(())
}

fn check_constraint(
    s: &mut Session,
    table: &Relation,
    theirs: &PgConstraint,
    own: &PgConstraint,
) -> SqlResult<()> {
    let name = &table.name;
    if own.contype == con::CONSTRAINT_CHECK
        && (theirs.condeferrable != own.condeferrable
            || theirs.condeferred != own.condeferred
            || condition_text(s, theirs)? != condition_text(s, own)?)
    {
        return Err(mismatch(format!(
            "child table \"{name}\" has different definition for check constraint \"{}\"",
            theirs.conname
        )));
    }
    let kind = if own.connoinherit {
        "non-inherited"
    } else if theirs.convalidated && own.conenforced && !own.convalidated {
        "NOT VALID"
    } else if theirs.conenforced && !own.conenforced {
        "NOT ENFORCED"
    } else {
        return Ok(());
    };
    let message = format!(
        "constraint \"{}\" conflicts with {kind} constraint on child table \"{name}\"",
        own.conname
    );
    Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message))
}

/// `ALTER TABLE … NO INHERIT`. Gives the parent.
pub fn drop_parent(s: &mut Session, table: &Relation, name: &RangeVar) -> SqlResult<ObjectAddress> {
    let parent = open(s, name, ACCESS_SHARE)?;
    remove(s, table, &parent, false)?;
    Ok(address(parent.oid))
}

fn not_a_partition(table: &str, parent: &str) -> SqlError {
    let message = format!("relation \"{table}\" is not a partition of relation \"{parent}\"");
    SqlError::new(states::UNDEFINED_TABLE, message)
}

/// Marks a partition as one that is being detached, which the new queries do not read.
pub fn mark_detached(s: &mut Session, table: &Relation, parent: &Relation) -> SqlResult<()> {
    let filter = [(pg_inherits::INHPARENT, parent.oid.into())];
    let mut found = None;
    for row in s.catalog().scan(s, PgInherits::CATALOG, &filter)? {
        let row = PgInherits::of(&row)?;
        if row.inhdetachpending {
            let partition = get_rel_name(s, row.inhrelid)?.unwrap_or_default();
            let schema = get_namespace_name(s, parent.namespace)?.unwrap_or_default();
            let message = format!(
                "partition \"{partition}\" already pending detach in partitioned table \"{schema}.{}\"",
                parent.name
            );
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message).hint(
                "Use ALTER TABLE ... DETACH PARTITION ... FINALIZE to complete the pending detach operation.",
            ));
        }
        if row.inhrelid == table.oid {
            found = Some(row);
        }
    }
    let row = found.ok_or_else(|| not_a_partition(&table.name, &parent.name))?;
    let row = PgInherits { inhdetachpending: true, ..row };
    s.catalog().update(s, PgInherits::CATALOG, row.row())
}

/// Makes a table stop coming from another: its columns and constraints become its own.
pub fn remove(
    s: &mut Session,
    table: &Relation,
    parent: &Relation,
    expect_pending: bool,
) -> SqlResult<()> {
    let partitioned = parent.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    if !forget(s, table.oid, Some(parent.oid), expect_pending, Some(&table.name))? {
        if partitioned {
            return Err(not_a_partition(&table.name, &parent.name));
        }
        let (name, of) = (&parent.name, &table.name);
        let message = format!("relation \"{name}\" is not a parent of relation \"{of}\"");
        return Err(SqlError::new(states::UNDEFINED_TABLE, message));
    }
    let filter = [(att::ATTRELID, table.oid.into())];
    for row in s.catalog().scan(s, PgAttribute::CATALOG, &filter)? {
        let mut own = PgAttribute::of(&row)?;
        if own.attisdropped || own.attinhcount <= 0 {
            continue;
        }
        let keys = [parent.oid.into(), own.attname.as_str().into()];
        if s.lookup(CacheId::Attname, &keys)?.is_some() {
            own.attinhcount -= 1;
            own.attislocal |= own.attinhcount == 0;
            s.catalog().update(s, PgAttribute::CATALOG, own.row())?;
        }
    }
    release_constraints(s, table, parent)?;
    let catalog = pg_class::RELATION_RELATION_ID;
    delete_records_on(s, catalog, table.oid, dependency(partitioned), address(parent.oid))?;
    Ok(())
}

fn release_constraints(s: &mut Session, table: &Relation, parent: &Relation) -> SqlResult<()> {
    let map = map_by_name(s, &table.desc, &parent.desc, false)?;
    let (mut names, mut columns) = (Vec::new(), Vec::new());
    for theirs in ordered_constraints(s, parent.oid)?.iter().filter(|c| !c.connoinherit) {
        if theirs.contype == con::CONSTRAINT_CHECK {
            names.push(theirs.conname.clone());
        } else if theirs.contype == con::CONSTRAINT_NOTNULL {
            columns.push(map[not_null_column(theirs)? as usize - 1]);
        }
    }
    for mut own in ordered_constraints(s, table.oid)? {
        let matched = if own.contype == con::CONSTRAINT_CHECK {
            take(&mut names, &own.conname)
        } else if own.contype == con::CONSTRAINT_NOTNULL {
            take(&mut columns, &not_null_column(&own)?)
        } else {
            false
        };
        if !matched {
            continue;
        }
        if own.coninhcount <= 0 {
            let message =
                format!("relation {} has non-inherited constraint \"{}\"", table.oid, own.conname);
            return Err(SqlError::internal(message));
        }
        own.coninhcount -= 1;
        own.conislocal |= own.coninhcount == 0;
        s.catalog().update(s, PgConstraint::CATALOG, own.row())?;
    }
    let left = names.len() + columns.len();
    if left > 0 {
        return Err(SqlError::internal(format!(
            "{left} unmatched constraints while removing inheritance from \"{}\" to \"{}\"",
            table.name, parent.name
        )));
    }
    Ok(())
}

fn take<T: PartialEq>(list: &mut Vec<T>, wanted: &T) -> bool {
    let at = list.iter().position(|v| v == wanted);
    at.map(|at| list.remove(at)).is_some()
}
