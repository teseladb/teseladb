//! Translated from CheckAttributeNamesTypes and CheckAttributeType of catalog/heap.c of the reference (see NOTICE).

use teseladb_rel_catalog::bootstrap::FIRST_UNPINNED;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_base_type, get_element_type, get_multirange_range, get_range_collation,
    get_range_subtype, get_typ_typrelid, get_typtype, type_is_collatable,
};
use teseladb_rel_core::ids::{pg_attribute, pg_type as t};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc, states};

use super::relation::system_column;
use super::state::MAX_COLUMNS;

/// A column can be of type `anyarray`: those of the statistics of the catalogs.
pub const ANY_ARRAY: u32 = 1;
/// A column can be of type `record`.
pub const ANY_RECORD: u32 = 2;
/// It is an expression of the key of a partitioned table, and the name is its number.
pub const PARTITION_KEY: u32 = 4;
/// It is a generated column that is not stored.
pub const VIRTUAL: u32 = 8;

fn definition(message: String) -> SqlError {
    SqlError::new(states::INVALID_TABLE_DEFINITION, message)
}

/// Checks the names and the types of the columns of a relation. `of_table` refuses the names of the system columns.
pub fn check_attributes(
    s: &mut Session,
    desc: &TupleDesc,
    of_table: bool,
    flags: u32,
) -> SqlResult<()> {
    if desc.len() > MAX_COLUMNS {
        let message = format!("tables can have at most {MAX_COLUMNS} columns");
        return Err(SqlError::new(states::TOO_MANY_COLUMNS, message));
    }
    let duplicate = |message| Err(SqlError::new(states::DUPLICATE_COLUMN, message));
    let all = &desc.attributes;
    if of_table && let Some(a) = all.iter().find(|a| system_column(&a.name).is_some()) {
        return duplicate(format!(
            "column name \"{}\" conflicts with a system column name",
            a.name
        ));
    }
    for (n, a) in all.iter().enumerate() {
        if all[..n].iter().any(|b| b.name == a.name) {
            return duplicate(format!("column name \"{}\" specified more than once", a.name));
        }
    }
    for a in all.iter().filter(|a| !a.dropped) {
        let is_virtual = a.generated == pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
        let flags = flags | if is_virtual { VIRTUAL } else { 0 };
        check_attribute_type(s, Some(&a.name), a.type_oid, a.collation, &mut Vec::new(), flags)?;
    }
    Ok(())
}

/// Checks that a type can be that of a column. `within` are the types of rows it is inside of; without a name it is an
/// expression.
pub fn check_attribute_type(
    s: &mut Session,
    name: Option<&str>,
    oid: Oid,
    collation: Oid,
    within: &mut Vec<Oid>,
    flags: u32,
) -> SqlResult<()> {
    s.check_stack()?;
    let shown = name.unwrap_or_default();
    match get_typtype(s, oid)? {
        t::TYPTYPE_PSEUDO => {
            let allowed = (oid == t::ANYARRAYOID && flags & ANY_ARRAY != 0)
                || (matches!(oid, t::RECORDOID | t::RECORDARRAYOID) && flags & ANY_RECORD != 0);
            if !allowed {
                let of = format_type_be(s, oid)?;
                return Err(definition(match name {
                    Some(name) if flags & PARTITION_KEY != 0 => {
                        format!("partition key column {name} has pseudo-type {of}")
                    }
                    Some(name) => format!("column \"{name}\" has pseudo-type {of}"),
                    None => format!("expression has pseudo-type {of}"),
                }));
            }
        }
        t::TYPTYPE_DOMAIN => {
            if flags & VIRTUAL != 0 {
                return Err(SqlError::unsupported(format!(
                    "virtual generated column \"{shown}\" cannot have a domain type"
                )));
            }
            let base = get_base_type(s, oid)?;
            check_attribute_type(s, name, base, collation, within, flags)?;
        }
        t::TYPTYPE_COMPOSITE => {
            if within.contains(&oid) {
                let of = format_type_be(s, oid)?;
                return Err(definition(format!(
                    "composite type {of} cannot be made a member of itself"
                )));
            }
            within.push(oid);
            let relation = get_typ_typrelid(s, oid)?;
            let desc = s.relation(relation)?.desc.clone();
            for a in desc.attributes.iter().filter(|a| !a.dropped) {
                let flags = flags & !PARTITION_KEY;
                check_attribute_type(s, Some(&a.name), a.type_oid, a.collation, within, flags)?;
            }
            within.pop();
        }
        t::TYPTYPE_RANGE => {
            let (of, collation) = (get_range_subtype(s, oid)?, get_range_collation(s, oid)?);
            check_attribute_type(s, name, of, collation, within, flags)?;
        }
        t::TYPTYPE_MULTIRANGE => {
            let of = get_multirange_range(s, oid)?;
            check_attribute_type(s, name, of, Oid::INVALID, within, flags)?;
        }
        _ => {
            let element = get_element_type(s, oid)?;
            if element.is_valid() {
                check_attribute_type(s, name, element, collation, within, flags)?;
            }
        }
    }
    if flags & VIRTUAL != 0 && oid >= FIRST_UNPINNED {
        return Err(SqlError::unsupported(format!(
            "virtual generated column \"{shown}\" cannot have a user-defined type"
        ))
        .detail(
            "Virtual generated columns that make use of user-defined types are not yet supported.",
        ));
    }
    if !collation.is_valid() && type_is_collatable(s, oid)? {
        let of = format_type_be(s, oid)?;
        let what = match name {
            Some(name) if flags & PARTITION_KEY != 0 => format!("partition key column {name}"),
            Some(name) => format!("column \"{name}\""),
            None => "expression".to_owned(),
        };
        let message = format!("no collation was derived for {what} with collatable type {of}");
        return Err(
            definition(message).hint("Use the COLLATE clause to set the collation explicitly.")
        );
    }
    Ok(())
}
