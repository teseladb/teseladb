//! Translated from `ChooseRelationName`, `ChooseIndexName` and `ChooseIndexColumnNames` of commands/indexcmds.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::forms::PgClass;
use teseladb_rel_core::ids::pg_class::{RELNAME, RELNAMESPACE};
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::{IndexElem, IndexStmt};

use crate::names::{NAME_MAX, clip, make_object_name};
use crate::rows::forms;
use crate::table::constraint_name_exists;

/// A free name for a relation of a schema, and for a constraint if it is for one.
pub fn choose_relation_name(
    s: &mut Session,
    first: &str,
    second: Option<&str>,
    label: &str,
    schema: Oid,
    for_constraint: bool,
) -> SqlResult<String> {
    let mut pass = 0u32;
    loop {
        let numbered = if pass == 0 { label.to_owned() } else { format!("{label}{pass}") };
        let name = make_object_name(first, second, Some(&numbered));
        let filter = [(RELNAME, name.as_str().into()), (RELNAMESPACE, schema.into())];
        let free = forms::<PgClass>(s, &filter)?.is_empty();
        if free && !(for_constraint && constraint_name_exists(s, &name, schema)?) {
            return Ok(name);
        }
        pass += 1;
    }
}

/// The names of the columns, as much as a name can need of them.
fn addition(columns: &[String]) -> String {
    let mut out = String::new();
    for name in columns {
        if !out.is_empty() {
            out.push('_');
        }
        out += name;
        if out.len() > NAME_MAX {
            break;
        }
    }
    out
}

pub(super) fn choose_index_name(
    s: &mut Session,
    table: &str,
    schema: Oid,
    columns: &[String],
    stmt: &IndexStmt,
) -> SqlResult<String> {
    if stmt.primary {
        return choose_relation_name(s, table, None, "pkey", schema, true);
    }
    let (label, for_constraint) = match (stmt.exclude_op_names.is_empty(), stmt.isconstraint) {
        (false, _) => ("excl", true),
        (true, true) => ("key", true),
        (true, false) => ("idx", false),
    };
    choose_relation_name(s, table, Some(&addition(columns)), label, schema, for_constraint)
}

/// The names of the columns of an index, all of them different.
pub(super) fn column_names(columns: &[IndexElem]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(columns.len());
    for column in columns {
        let given = column.indexcolname.as_deref().or(column.name.as_deref()).unwrap_or("expr");
        let mut name = given.to_owned();
        let mut pass = 0u32;
        while out.contains(&name) {
            pass += 1;
            let number = pass.to_string();
            name = format!("{}{number}", clip(given, NAME_MAX - number.len()));
        }
        out.push(name);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_columns_of_an_index_have_different_names() {
        let long = "x".repeat(63);
        let named = |name: &str| IndexElem { name: Some(name.to_owned()), ..IndexElem::default() };
        let expression = IndexElem::default();
        let of =
            [named("a"), expression.clone(), named("a"), expression, named(&long), named(&long)];
        let cut = format!("{}1", "x".repeat(62));
        assert_eq!(column_names(&of), ["a", "expr", "a1", "expr1", long.as_str(), cut.as_str()]);
    }
}
