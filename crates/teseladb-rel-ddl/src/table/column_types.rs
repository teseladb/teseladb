//! Translated from `CheckAttributeNamesTypes` and `CheckAttributeType` of catalog/heap.c of the reference (see NOTICE).

use teseladb_rel_catalog::bootstrap::{FIRST_UNPINNED, SYSTEM_COLUMNS};
use teseladb_rel_catalog::forms::PgAttribute;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_base_type, get_element_type, get_multirange_range, get_range_collation,
    get_range_subtype, get_typ_typrelid, get_typtype, type_is_collatable,
};
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::pg_class::{RELKIND_COMPOSITE_TYPE, RELKIND_VIEW};
use teseladb_rel_core::ids::pg_type::*;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{HashSet, Oid, Session, SqlError, SqlResult, states};

/// The most columns a table can have.
const MAX_COLUMNS: usize = 1600;

/// What a column is for, which decides the types it can have.
#[derive(Clone, Copy, Debug, Default)]
pub struct ColumnUse {
    /// It can be `anyarray`, as in some catalogs.
    pub any_array: bool,
    /// It can be a row of no known type.
    pub any_record: bool,
    /// It is a column of the key of a partitioned table.
    pub partition_key: bool,
    /// It is generated when it is read.
    pub virtual_column: bool,
    /// The type of the rows of its relation, when there is one already, which it cannot hold.
    pub row: Oid,
}

/// Checks the names and the types of the columns of a new relation.
pub fn check_columns(
    s: &mut Session,
    columns: &[PgAttribute],
    kind: u8,
    of: ColumnUse,
) -> SqlResult<()> {
    if columns.len() > MAX_COLUMNS {
        let text = format!("tables can have at most {MAX_COLUMNS} columns");
        return Err(SqlError::new(states::TOO_MANY_COLUMNS, text));
    }
    let duplicate = |text: String| Err(SqlError::new(states::DUPLICATE_COLUMN, text));
    if kind != RELKIND_VIEW && kind != RELKIND_COMPOSITE_TYPE {
        for column in columns {
            let name = &column.attname;
            if SYSTEM_COLUMNS.iter().any(|(system, ..)| system == name) {
                return duplicate(format!(
                    "column name \"{name}\" conflicts with a system column name"
                ));
            }
        }
    }
    let mut names: HashSet<&String> = HashSet::default();
    for column in columns {
        if !names.insert(&column.attname) {
            let name = &column.attname;
            return duplicate(format!("column name \"{name}\" specified more than once"));
        }
    }
    for column in columns.iter().filter(|c| !c.attisdropped) {
        let of =
            ColumnUse { virtual_column: column.attgenerated == ATTRIBUTE_GENERATED_VIRTUAL, ..of };
        check_column_type(s, Some(&column.attname), column.atttypid, column.attcollation, of)?;
    }
    Ok(())
}

/// Checks that a column, or an expression when it has no name, can be of a type.
pub fn check_column_type(
    s: &mut Session,
    name: Option<&str>,
    type_oid: Oid,
    collation: Oid,
    of: ColumnUse,
) -> SqlResult<()> {
    let mut inside = Vec::new();
    if of.row.is_valid() {
        inside.push(of.row);
    }
    check(s, name, type_oid, collation, &mut inside, of)
}

/// How a message calls a column.
fn called(name: Option<&str>, of: ColumnUse) -> String {
    match name {
        Some(name) if of.partition_key => format!("partition key column {name}"),
        Some(name) => format!("column \"{name}\""),
        None => "expression".to_owned(),
    }
}

fn check(
    s: &mut Session,
    name: Option<&str>,
    type_oid: Oid,
    collation: Oid,
    inside: &mut Vec<Oid>,
    of: ColumnUse,
) -> SqlResult<()> {
    s.check_stack()?;
    let invalid = |text: String| SqlError::new(states::INVALID_TABLE_DEFINITION, text);
    let unsupported = |text: String| SqlError::new(states::FEATURE_NOT_SUPPORTED, text);
    let shown = name.unwrap_or_default();
    match get_typtype(s, type_oid)? {
        TYPTYPE_PSEUDO => {
            let allowed = (type_oid == ANYARRAYOID && of.any_array)
                || ((type_oid == RECORDOID || type_oid == RECORDARRAYOID) && of.any_record);
            if !allowed {
                let type_name = format_type_be(s, type_oid)?;
                return Err(invalid(format!("{} has pseudo-type {type_name}", called(name, of))));
            }
        }
        TYPTYPE_DOMAIN => {
            if of.virtual_column {
                return Err(unsupported(format!(
                    "virtual generated column \"{shown}\" cannot have a domain type"
                )));
            }
            let base = get_base_type(s, type_oid)?;
            check(s, name, base, collation, inside, of)?;
        }
        TYPTYPE_COMPOSITE => {
            // A row that holds itself would have no end.
            if inside.contains(&type_oid) {
                let type_name = format_type_be(s, type_oid)?;
                let text = format!("composite type {type_name} cannot be made a member of itself");
                return Err(invalid(text));
            }
            inside.push(type_oid);
            let relation = get_typ_typrelid(s, type_oid)?;
            // Its columns stay as they are until the transaction that depends on them ends.
            s.txn().lock_table(s, relation, lock::ACCESS_SHARE, WaitPolicy::Block)?;
            let desc = s.relation(relation)?.desc.clone();
            let of = ColumnUse { partition_key: false, ..of };
            for column in desc.attributes.iter().filter(|c| !c.dropped) {
                let (type_oid, collation) = (column.type_oid, column.collation);
                check(s, Some(&column.name), type_oid, collation, inside, of)?;
            }
            inside.pop();
        }
        TYPTYPE_RANGE => {
            let subtype = get_range_subtype(s, type_oid)?;
            let collation = get_range_collation(s, type_oid)?;
            check(s, name, subtype, collation, inside, of)?;
        }
        TYPTYPE_MULTIRANGE => {
            // Its range has the collation.
            let range = get_multirange_range(s, type_oid)?;
            check(s, name, range, Oid::INVALID, inside, of)?;
        }
        _ => {
            let element = get_element_type(s, type_oid)?;
            if element.is_valid() {
                check(s, name, element, collation, inside, of)?;
            }
        }
    }
    if of.virtual_column && type_oid >= FIRST_UNPINNED {
        let text = format!("virtual generated column \"{shown}\" cannot have a user-defined type");
        return Err(unsupported(text).detail(
            "Virtual generated columns that make use of user-defined types are not yet supported.",
        ));
    }
    if !collation.is_valid() && type_is_collatable(s, type_oid)? {
        let text = format!(
            "no collation was derived for {} with collatable type {}",
            called(name, of),
            format_type_be(s, type_oid)?
        );
        return Err(invalid(text).hint("Use the COLLATE clause to set the collation explicitly."));
    }
    Ok(())
}
