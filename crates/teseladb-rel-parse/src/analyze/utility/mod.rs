//! Translated from parser/parse_utilcmd.c of the reference (see NOTICE): the commands that define objects, from what the user
//! wrote to what is run. `Definitions` gives these functions to the crates that run them.

mod alter;
mod attributes;
mod clone;
mod column;
mod existing_index;
mod expression;
mod key;
pub(crate) mod like;
mod rule;
mod schema;
#[cfg(test)]
mod schema_tests;
mod table;
#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod tests;

use teseladb_rel_catalog::forms::{Form, PgDescription};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_description as d;
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::definitions::Definitions;
use teseladb_rel_nodes::{
    ColumnDef, CommentStmt, ConstrType, Constraint, DefElem, Node, ObjectType, RangeVar, TypeName,
    hooks,
};

use super::func::lookup_function_with_args;
use super::oper::lookup_operator_with_args;

pub use table::check_of_type;

/// Leaves in a session what the commands take from the analysis.
pub(crate) fn install(s: &mut Session) {
    let slot = s.slot::<Definitions>();
    slot.find_function = lookup_function_with_args;
    slot.find_operator = lookup_operator_with_args;
    slot.expression = expression::expression;
    slot.create_table = table::create_table;
    slot.create_foreign_table = table::create_foreign_table;
    slot.alter_table = alter::alter_table;
    slot.schema_elements = schema::schema_elements;
    slot.table_like = like::table_like;
    slot.clone_index = clone::clone_index;
    slot.index = expression::index;
    slot.statistics = expression::statistics;
    slot.rule = rule::rule;
    slot.define_rule = crate::rewrite::define_rule;
    slot.not_updatable = crate::rewrite::not_updatable;
    *s.slot::<hooks::Definitions>() = hooks::Definitions(expression::define);
}

/// `makeTypeNameFromOid`.
fn type_name_of(type_oid: Oid, typemod: i32) -> TypeName {
    TypeName { type_oid, typemod, location: -1, ..TypeName::default() }
}

/// `makeColumnDef`.
fn column_def(name: &str, type_oid: Oid, typmod: i32, coll_oid: Oid) -> ColumnDef {
    ColumnDef {
        colname: Some(name.to_owned()),
        type_name: Some(Box::new(type_name_of(type_oid, typmod))),
        is_local: true,
        coll_oid,
        location: -1,
        ..ColumnDef::default()
    }
}

/// `makeNotNullConstraint`.
fn not_null(column: &str) -> Constraint {
    Constraint {
        contype: ConstrType::ConstrNotnull,
        location: -1,
        keys: vec![Node::string(column)],
        is_enforced: true,
        initially_valid: true,
        ..Constraint::default()
    }
}

/// `makeDefElem`, for an option nobody wrote.
fn option(name: &str, arg: Node) -> Node {
    let defname = Some(name.to_owned());
    DefElem { defname, arg: Some(arg), location: -1, ..DefElem::default() }.into()
}

/// `COMMENT ON` a column or a constraint of a table.
fn comment(objtype: ObjectType, table: &RangeVar, name: &str, text: String) -> Node {
    let names = [table.schemaname.as_deref(), table.relname.as_deref(), Some(name)];
    let object = names.into_iter().flatten().map(Node::string).collect();
    CommentStmt { objtype, object: Some(Node::List(object)), comment: Some(text) }.into()
}

/// `GetComment`: the comment an object has.
fn comment_of(s: &mut Session, of: ObjectAddress) -> SqlResult<Option<String>> {
    let filter = [
        (d::OBJOID, of.object.into()),
        (d::CLASSOID, of.catalog.into()),
        (d::OBJSUBID, of.sub.into()),
    ];
    let rows = s.catalog().scan(s, d::DESCRIPTION_RELATION_ID, &filter)?;
    rows.first().map(|row| PgDescription::of(row).map(|form| form.description)).transpose()
}
