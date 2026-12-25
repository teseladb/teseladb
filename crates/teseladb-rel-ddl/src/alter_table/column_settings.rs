//! Translated from `ATExecSetStatistics`, `ATExecSetOptions`, `ATExecSetStorage`, `ATExecSetCompression` and
//! `ATExecAlterColumnGenericOptions` of commands/tablecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::forms::{Form, PgAttribute};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::{RELKIND_INDEX, RELKIND_PARTITIONED_INDEX};
use teseladb_rel_core::{CacheId, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterTableCmd, AlterTableType, Node};

use super::options::{generic, list, wrapper_validator};
use super::{debug, malformed, named, user_column};
use crate::define;
use crate::reloptions;
use crate::rows::save;
use crate::table::{COLUMN_VERSION, compression_method, storage_mode};

/// The most rows of a histogram: `MAX_STATISTICS_TARGET`.
const MAX_TARGET: i32 = 10000;

/// The rows of the histograms that a command asks for, or none for the default.
pub(crate) fn target(s: &mut Session, value: Option<&Node>) -> SqlResult<Option<i16>> {
    let value = match value {
        None => return Ok(None),
        Some(Node::Integer(-1)) => return Ok(None),
        Some(Node::Integer(value)) => *value,
        Some(node) => {
            return Err(SqlError::internal(format!("unrecognized node type: {}", node.tag())));
        }
    };
    let state = states::INVALID_PARAMETER_VALUE;
    if value < 0 {
        return Err(SqlError::new(state, format!("statistics target {value} is too low")));
    }
    if value > MAX_TARGET {
        let text = format!("lowering statistics target to {MAX_TARGET}");
        s.notice(SqlError::message(Severity::Warning, state, text));
    }
    Ok(Some(value.min(MAX_TARGET) as i16))
}

/// `ALTER COLUMN … SET STATISTICS`.
pub(super) fn set_statistics(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let is_index = matches!(of.kind, RELKIND_INDEX | RELKIND_PARTITIONED_INDEX);
    if !is_index && step.name.is_none() {
        return Err(SqlError::unsupported("cannot refer to non-index column by number"));
    }
    let target = target(s, step.def.as_ref())?;
    let mut column = match &step.name {
        Some(name) => user_column(s, of, name)?,
        None => {
            let row = s.lookup(CacheId::Attnum, &[of.oid.into(), step.num.into()])?;
            let row = row.ok_or_else(|| {
                let text = format!(
                    "column number {} of relation \"{}\" does not exist",
                    step.num, of.name
                );
                SqlError::new(states::UNDEFINED_COLUMN, text)
            })?;
            PgAttribute::of(&row)?
        }
    };
    let name = &column.attname;
    if column.attgenerated == ATTRIBUTE_GENERATED_VIRTUAL {
        return Err(SqlError::unsupported(format!(
            "cannot alter statistics on virtual generated column \"{name}\""
        )));
    }
    if let Some(index) = of.index.as_ref().filter(|_| is_index) {
        let at = column.attnum as usize - 1;
        if at >= index.key_columns {
            return Err(SqlError::unsupported(format!(
                "cannot alter statistics on included column \"{name}\" of index \"{}\"",
                of.name
            )));
        }
        if index.columns[at] != 0 {
            return Err(SqlError::unsupported(format!(
                "cannot alter statistics on non-expression column \"{name}\" of index \"{}\"",
                of.name
            ))
            .hint("Alter statistics on table column instead."));
        }
    }
    column.attstattarget = target;
    save(s, &column)?;
    Ok(ObjectAddress::column(of.oid, column.attnum))
}

/// `ALTER COLUMN … SET ( … )` and `RESET ( … )`.
pub(super) fn set_options(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let mut column = user_column(s, of, named(step)?)?;
    let reset = step.subtype == AlterTableType::AtResetOptions;
    let given = list(step.def.as_ref())?;
    let mut options = Vec::with_capacity(given.len());
    for option in define::options(given)? {
        if option.defnamespace.is_some() || define::name(option) != COLUMN_VERSION {
            options.push(Node::from(option.clone()));
        }
    }
    if options.len() != given.len() {
        debug(s, format!("ignoring reserved attribute option \"{COLUMN_VERSION}\""));
    }
    let old = column.attoptions.take().unwrap_or_default();
    let new = reloptions::changed(s, old, &options, None, &[], false, reset)?;
    reloptions::check_column(s, &new)?;
    column.attoptions = (!new.is_empty()).then_some(new);
    save(s, &column)?;
    Ok(ObjectAddress::column(of.oid, column.attnum))
}

/// Gives the columns of the indexes the way of keeping values of their column: `SetIndexStorageProperties`.
fn copy_to_indexes(
    s: &mut Session,
    of: &Relation,
    number: i16,
    change: impl Fn(&mut PgAttribute),
) -> SqlResult<()> {
    for index in &of.indexes {
        let relation = s.relation(*index)?;
        let Some(info) = &relation.index else { continue };
        let Some(at) = info.columns.iter().position(|c| *c == number) else { continue };
        let keys = [(*index).into(), (at as i16 + 1).into()];
        if let Some(row) = s.lookup(CacheId::Attnum, &keys)? {
            let mut column = PgAttribute::of(&row)?;
            change(&mut column);
            save(s, &column)?;
        }
    }
    Ok(())
}

fn word(step: &AlterTableCmd) -> SqlResult<&str> {
    step.def.as_ref().and_then(Node::as_string).ok_or_else(|| malformed(step.subtype))
}

/// `ALTER COLUMN … SET STORAGE`.
pub(super) fn set_storage(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let mut column = user_column(s, of, named(step)?)?;
    let storage = storage_mode(s, column.atttypid, word(step)?)?;
    column.attstorage = storage;
    save(s, &column)?;
    copy_to_indexes(s, of, column.attnum, |c| c.attstorage = storage)?;
    Ok(ObjectAddress::column(of.oid, column.attnum))
}

/// `ALTER COLUMN … SET COMPRESSION`.
pub(super) fn set_compression(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let mut column = user_column(s, of, named(step)?)?;
    let method = compression_method(s, column.atttypid, Some(word(step)?))?;
    column.attcompression = method;
    save(s, &column)?;
    copy_to_indexes(s, of, column.attnum, |c| c.attcompression = method)?;
    increment(s)?;
    Ok(ObjectAddress::column(of.oid, column.attnum))
}

/// `ALTER COLUMN … OPTIONS`, of a foreign table.
pub(super) fn set_generic_options(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    let given = list(step.def.as_ref())?;
    if given.is_empty() {
        return Ok(ObjectAddress::default());
    }
    let (_, validator) = wrapper_validator(s, of)?;
    let mut column = user_column(s, of, named(step)?)?;
    let old = column.attfdwoptions.take();
    column.attfdwoptions = generic(s, PgAttribute::CATALOG, old, given, validator)?;
    save(s, &column)?;
    Ok(ObjectAddress::column(of.oid, column.attnum))
}
