//! The names of the tables and of the columns in the other server.

use teseladb_rel_catalog::foreign::{column_options, table};
use teseladb_rel_catalog::lsyscache::{get_attname, get_namespace_name};
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::Bitmapset;
use teseladb_rel_plan::util::var::FIRST_LOW_INVALID_ATTRIBUTE;

use super::expr::Deparser;
use super::ship::ROW_ID;

/// `tableoid`.
const TABLE_OID: i16 = -6;

/// Where a column is in a set of them.
pub fn column_place(number: i16) -> usize {
    (i32::from(number) - FIRST_LOW_INVALID_ATTRIBUTE).unsigned_abs() as usize
}

/// `deparseRelation`: the name of a table there.
pub fn relation_name(s: &mut Session, relation: &Relation) -> SqlResult<String> {
    let options = table(s, relation.oid)?.options;
    let given = |name: &str| options.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v.clone());
    let schema = match given("schema_name") {
        Some(schema) => schema,
        None => get_namespace_name(s, relation.namespace)?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for schema {}", relation.namespace))
        })?,
    };
    let name = given("table_name").unwrap_or_else(|| relation.name.clone());
    Ok(format!("{}.{}", quote_identifier(s, &schema), quote_identifier(s, &name)))
}

/// The name of a column there, as it is written.
pub(super) fn column_name(s: &mut Session, table: Oid, number: i16) -> SqlResult<String> {
    let options = column_options(s, table, number)?;
    let given = options.into_iter().find(|(name, _)| name == "column_name");
    let name = match given {
        Some((_, name)) => name,
        None => get_attname(s, table, number, false)?.unwrap_or_default(),
    };
    Ok(quote_identifier(s, &name))
}

/// `deparseColumnRef`, with the name of the table before it when `alias` says so.
pub(super) fn column(
    s: &mut Session,
    sql: &mut String,
    (varno, number): (i32, i16),
    table: Oid,
    alias: bool,
) -> SqlResult<()> {
    let prefix = if alias { format!("r{varno}.") } else { String::new() };
    // What is of the row whole is null when an outer join has no row of the table.
    let when_there = |value: &str| {
        if alias {
            format!("CASE WHEN ({prefix}*)::text IS NOT NULL THEN {value} END")
        } else {
            value.to_owned()
        }
    };
    match number {
        ROW_ID => sql.push_str(&format!("{prefix}ctid")),
        TABLE_OID => sql.push_str(&when_there(&table.to_string())),
        i16::MIN..0 => sql.push_str(&when_there("0")),
        0 => {
            // The table there can have other columns, or the same ones in another order.
            let relation = s.relation(table)?;
            let whole = Bitmapset::singleton(column_place(0));
            let mut row = "ROW(".to_owned();
            target_list(s, &mut row, varno, &relation, &whole, List::Row(alias))?;
            row.push(')');
            sql.push_str(&when_there(&row));
        }
        number => {
            let name = column_name(s, table, number)?;
            sql.push_str(&prefix);
            sql.push_str(&name);
        }
    }
    Ok(())
}

/// What a list of columns is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum List {
    /// `SELECT`
    Select,
    /// The columns of a row, with the name of the table before each one or without it.
    Row(bool),
    /// `RETURNING`
    Returning,
}

/// `deparseTargetList`: the columns that are used, and their numbers. The other server needs at least a null in a `SELECT`.
pub(super) fn target_list(
    s: &mut Session,
    sql: &mut String,
    varno: i32,
    relation: &Relation,
    used: &Bitmapset,
    list: List,
) -> SqlResult<Vec<i32>> {
    let alias = list == List::Row(true);
    let is_whole = used.contains(column_place(0));
    let mut numbers: Vec<i16> = Vec::new();
    for (number, column) in (1i16..).zip(&relation.desc.attributes) {
        if !column.dropped && (is_whole || used.contains(column_place(number))) {
            numbers.push(number);
        }
    }
    if used.contains(column_place(ROW_ID)) {
        numbers.push(ROW_ID);
    }
    for (i, number) in numbers.iter().enumerate() {
        match (i, list) {
            (0, List::Returning) => sql.push_str(" RETURNING "),
            (0, _) => {}
            _ => sql.push_str(", "),
        }
        column(s, sql, (varno, *number), relation.oid, alias)?;
    }
    if numbers.is_empty() && list != List::Returning {
        sql.push_str("NULL");
    }
    Ok(numbers.into_iter().map(i32::from).collect())
}

impl Deparser<'_, '_> {
    pub(super) fn column(
        &mut self,
        varno: i32,
        number: i16,
        table: Oid,
        alias: bool,
    ) -> SqlResult<()> {
        column(self.p.s, &mut self.sql, (varno, number), table, alias)
    }
}
