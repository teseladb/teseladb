//! Translated from `ATExecAddIdentity`, `ATExecSetIdentity` and `ATExecDropIdentity` of commands/tablecmds.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, delete_records_of_class, drop_object, identity_sequence,
};
use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::children;
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_TABLE;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::AlterTableCmd;

use super::add_column::definition;
use super::{invalid_table, named, not_now, notice, user_column, without_only};
use crate::define;
use crate::rows::save;
use crate::table::not_null_of;

/// An identity is of all of a partitioned table or of none of it.
fn check_whole(of: &Relation, recurse: bool, recursing: bool, what: [&str; 2]) -> SqlResult<()> {
    if of.kind == RELKIND_PARTITIONED_TABLE && !recurse {
        return Err(without_only(invalid_table(format!("{} only the partitioned table", what[0]))));
    }
    if PgClass::of(&of.row)?.relispartition && !recursing {
        return Err(invalid_table(format!("{} a partition", what[1])));
    }
    Ok(())
}

fn partitions(s: &mut Session, of: &Relation, recurse: bool, mode: i32) -> SqlResult<Vec<Oid>> {
    if recurse && of.kind == RELKIND_PARTITIONED_TABLE {
        children(s, of.oid, true, mode)
    } else {
        Ok(Vec::new())
    }
}

/// `ALTER COLUMN … ADD GENERATED … AS IDENTITY`. Its sequence is made already.
pub(super) fn add(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
    mode: i32,
    recursing: bool,
) -> SqlResult<ObjectAddress> {
    let what = "cannot add identity to a column of";
    check_whole(of, step.recurse, recursing, [what, what])?;
    let name = named(step)?;
    let mut column = user_column(s, of, name)?;
    let called = format!("column \"{name}\" of relation \"{}\"", of.name);
    if !column.attnotnull {
        let text = format!("{called} must be declared NOT NULL before identity can be added");
        return Err(not_now(text));
    }
    let rule = not_null_of(s, of.oid, column.attnum)?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for not-null constraint on {called}"))
    })?;
    if !rule.convalidated {
        let text = format!(
            "incompatible NOT VALID constraint \"{}\" on relation \"{}\"",
            rule.conname, of.name
        );
        return Err(not_now(text)
            .hint("You might need to validate it using ALTER TABLE ... VALIDATE CONSTRAINT."));
    }
    if column.attidentity != 0 {
        return Err(not_now(format!("{called} is already an identity column")));
    }
    if column.atthasdef {
        return Err(not_now(format!("{called} already has a default value")));
    }
    column.attidentity = definition(step)?.identity;
    save(s, &column)?;
    for part in partitions(s, of, step.recurse, mode)? {
        let part = s.relation(part)?;
        add(s, &part, step, mode, true)?;
    }
    Ok(ObjectAddress::column(of.oid, column.attnum))
}

/// `ALTER COLUMN … SET GENERATED`. What is of the sequence is a command of its own.
pub(super) fn change(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
    mode: i32,
    recursing: bool,
) -> SqlResult<ObjectAddress> {
    let what = "cannot change identity column of";
    check_whole(of, step.recurse, recursing, [what, what])?;
    let mut generated = None;
    for option in define::options(super::options::list(step.def.as_ref())?)? {
        if define::name(option) != "generated" {
            let text = format!("option \"{}\" not recognized", define::name(option));
            return Err(SqlError::internal(text));
        }
        define::once(&mut generated, option, "")?;
    }
    let name = named(step)?;
    let mut column = user_column(s, of, name)?;
    if column.attidentity == 0 {
        let text =
            format!("column \"{name}\" of relation \"{}\" is not an identity column", of.name);
        return Err(not_now(text));
    }
    let Some(generated) = generated else { return Ok(ObjectAddress::default()) };
    column.attidentity = define::int32(generated)? as u8;
    save(s, &column)?;
    for part in partitions(s, of, step.recurse, mode)? {
        let part = s.relation(part)?;
        change(s, &part, step, mode, true)?;
    }
    Ok(ObjectAddress::column(of.oid, column.attnum))
}

/// `ALTER COLUMN … DROP IDENTITY`. A partition keeps its values and loses the sequence, which is that of the whole.
pub(super) fn remove(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
    mode: i32,
    recursing: bool,
) -> SqlResult<ObjectAddress> {
    let what = "cannot drop identity from a column of";
    check_whole(of, step.recurse, recursing, [what, what])?;
    let name = named(step)?;
    let mut column = user_column(s, of, name)?;
    if column.attidentity == 0 {
        let text =
            format!("column \"{name}\" of relation \"{}\" is not an identity column", of.name);
        if !step.missing_ok || recursing {
            return Err(not_now(text));
        }
        notice(s, format!("{text}, skipping"));
        return Ok(ObjectAddress::default());
    }
    column.attidentity = 0;
    save(s, &column)?;
    for part in partitions(s, of, step.recurse, mode)? {
        let part = s.relation(part)?;
        remove(s, &part, step, mode, true)?;
    }
    if !recursing {
        let sequence = identity_sequence(s, of.oid, column.attnum, false)?;
        let on = PgClass::CATALOG;
        delete_records_of_class(s, on, sequence, on, DependencyType::Internal)?;
        increment(s)?;
        let how = Deletion { internal: true, ..Deletion::default() };
        drop_object(s, ObjectAddress::new(on, sequence), how)?;
    }
    Ok(ObjectAddress::column(of.oid, column.attnum))
}

/// Takes the identity out of a column of what was a partition: 035.
pub(crate) fn remove_from_part(s: &mut Session, table: Oid, column: i16) -> SqlResult<()> {
    let of = s.relation(table)?;
    let name = Some(crate::rows::column(s, table, column)?.attname);
    let step = AlterTableCmd { name, recurse: true, ..AlterTableCmd::default() };
    remove(s, &of, &step, ACCESS_EXCLUSIVE, true).map(|_| ())
}
