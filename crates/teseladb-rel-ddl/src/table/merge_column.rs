//! Translated from `MergeInheritedAttribute` and `MergeChildAttribute` of commands/tablecmds.c of the reference (see NOTICE):
//! one column that comes from more than one place.

use teseladb_rel_catalog::lsyscache::{format_type, get_collation_name};
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_STORED;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::ColumnDef;
use teseladb_rel_parse::analyze::type_name::column_def_collation;

use super::columns::{column_type, name_of, storage_name};
use super::constraint_change::too_many_parents;

pub(super) fn invalid_column(text: String) -> SqlError {
    SqlError::new(states::INVALID_COLUMN_DEFINITION, text)
}

fn mismatch(text: String, one: &str, other: &str) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, text).detail(format!("{one} versus {other}"))
}

/// Fails if two definitions of a column are not of the same type and of the same collation.
fn check_same_type(s: &mut Session, old: &ColumnDef, new: &ColumnDef, what: &str) -> SqlResult<()> {
    let name = name_of(new);
    let (one, other) = (column_type(s, old)?, column_type(s, new)?);
    if one != other {
        let text = format!("{what} \"{name}\" has a type conflict");
        let one = format_type(s, one.0, Some(one.1), false)?;
        let other = format_type(s, other.0, Some(other.1), false)?;
        return Err(mismatch(text, &one, &other));
    }
    let one = column_def_collation(s, old, one.0, None)?;
    let other = column_def_collation(s, new, other.0, None)?;
    if one != other {
        let text = format!("{what} \"{name}\" has a collation conflict");
        let one = get_collation_name(s, one)?.unwrap_or_default();
        let other = get_collation_name(s, other)?.unwrap_or_default();
        return Err(SqlError::new(states::COLLATION_MISMATCH, text)
            .detail(format!("\"{one}\" versus \"{other}\"")));
    }
    Ok(())
}

fn join_compression(old: &mut ColumnDef, new: &ColumnDef, what: &str) -> SqlResult<()> {
    match (&old.compression, &new.compression) {
        (None, _) => old.compression.clone_from(&new.compression),
        (Some(one), Some(other)) if one != other => {
            let name = name_of(new);
            let text = format!("{what} \"{name}\" has a compression method conflict");
            return Err(mismatch(text, one, other));
        }
        _ => {}
    }
    Ok(())
}

fn storage_conflict(old: &ColumnDef, new: &ColumnDef, what: &str) -> SqlError {
    let text = format!("{what} \"{}\" has a storage parameter conflict", name_of(new));
    mismatch(text, storage_name(old.storage), storage_name(new.storage))
}

/// Joins a column of a parent with that of another before it.
pub(super) fn join_inherited(
    s: &mut Session,
    old: &mut ColumnDef,
    new: &ColumnDef,
) -> SqlResult<()> {
    const WHAT: &str = "inherited column";
    let name = name_of(new);
    let text = format!("merging multiple inherited definitions of column \"{name}\"");
    s.notice(SqlError::notice(text));
    check_same_type(s, old, new, WHAT)?;
    if old.storage == 0 {
        old.storage = new.storage;
    } else if old.storage != new.storage {
        return Err(storage_conflict(old, new, WHAT));
    }
    join_compression(old, new, WHAT)?;
    if old.generated != new.generated {
        let text = format!("{WHAT} \"{name}\" has a generation conflict");
        return Err(SqlError::new(states::DATATYPE_MISMATCH, text));
    }
    old.inhcount = old.inhcount.checked_add(1).ok_or_else(too_many_parents)?;
    Ok(())
}

/// Fails if what a command says of the values of a column does not go with what its parents say.
pub(super) fn check_generation(old: &ColumnDef, new: &ColumnDef) -> SqlResult<()> {
    let name = name_of(old);
    if old.generated == 0 {
        if new.generated == 0 {
            return Ok(());
        }
        let text = format!("child column \"{name}\" specifies generation expression");
        return Err(invalid_column(text)
            .hint("A child table column cannot be generated unless its parent column is."));
    }
    let but = |what: &str| {
        let text = format!("column \"{name}\" inherits from generated column but specifies {what}");
        Err(invalid_column(text))
    };
    if new.raw_default.is_some() && new.generated == 0 {
        return but("default");
    }
    if new.identity != 0 {
        return but("identity");
    }
    if new.generated != 0 && old.generated != new.generated {
        let kind = |g: u8| if g == ATTRIBUTE_GENERATED_STORED { "STORED" } else { "VIRTUAL" };
        let text = format!("column \"{name}\" inherits from generated column of different kind");
        let (one, other) = (kind(old.generated), kind(new.generated));
        return Err(invalid_column(text)
            .detail(format!("Parent column is {one}, child column is {other}.")));
    }
    Ok(())
}

/// Joins a column of the command with that of its parents.
pub(super) fn join_own(
    s: &mut Session,
    old: &mut ColumnDef,
    new: &ColumnDef,
    same_place: bool,
) -> SqlResult<()> {
    const WHAT: &str = "column";
    let name = name_of(new);
    s.notice(if same_place {
        SqlError::notice(format!("merging column \"{name}\" with inherited definition"))
    } else {
        SqlError::notice(format!("moving and merging column \"{name}\" with inherited definition"))
            .detail("User-specified column moved to the position of the inherited column.")
    });
    check_same_type(s, old, new, WHAT)?;
    old.identity = new.identity;
    if old.storage == 0 {
        old.storage = new.storage;
    } else if new.storage != 0 && old.storage != new.storage {
        return Err(storage_conflict(old, new, WHAT));
    }
    join_compression(old, new, WHAT)?;
    old.is_not_null |= new.is_not_null;
    check_generation(old, new)?;
    if new.raw_default.is_some() {
        old.raw_default.clone_from(&new.raw_default);
        old.cooked_default.clone_from(&new.cooked_default);
    }
    old.is_local = true;
    Ok(())
}
