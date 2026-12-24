//! Translated from transformColumnRef and unknown_attribute of parser/parse_expr.c and from ExpandColumnRefStar of
//! parser/parse_target.c of the reference (see NOTICE): what a name with dots is.

use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_core::ids::{CacheId, pg_database, pg_type as t};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{ColumnRef, Node};

use crate::analyze::coerce::is_complex;
use crate::analyze::func::column_of;
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{
    expand_item, find_column, find_item, find_item_column, missing_column, missing_relation,
    whole_row_ref,
};
use crate::analyze::state::{NsItem, ParseState, RowSource};
use crate::analyze::target_list::expand_row;

/// The error of `*` where it is not of a row of the statement.
pub(crate) fn wrong_star(p: &ParseState<'_>, location: i32) -> SqlError {
    let message = "row expansion via \"*\" is not supported here";
    p.error(states::FEATURE_NOT_SUPPORTED, message, location)
}

/// Why a name was not found.
enum Missing {
    Column,
    Relation,
    Database,
    TooMany,
}

/// The names of a table: its schema and its name.
#[derive(Clone, Copy, Default)]
struct Names<'a> {
    schema: Option<&'a str>,
    table: Option<&'a str>,
}

fn is_this_database(s: &mut Session, name: &str) -> SqlResult<bool> {
    let row = s.lookup(CacheId::Databaseoid, &[s.database.into()])?;
    Ok(match row {
        Some(row) => row.str(pg_database::DATNAME)? == name,
        None => false,
    })
}

/// The table a name with dots is of. `fields` are the names before that of the column.
fn table_of<'a>(
    s: &mut Session,
    p: &ParseState<'_>,
    fields: &'a [Node],
    location: i32,
) -> SqlResult<(Names<'a>, Result<(NsItem, u32), Missing>)> {
    let name = |n: usize| fields.get(n).and_then(Node::as_string);
    let names = match fields.len() {
        1 => Names { schema: None, table: name(0) },
        2 => Names { schema: name(0), table: name(1) },
        3 => {
            if !is_this_database(s, name(0).unwrap_or_default())? {
                return Ok((Names::default(), Err(Missing::Database)));
            }
            Names { schema: name(1), table: name(2) }
        }
        _ => return Ok((Names::default(), Err(Missing::TooMany))),
    };
    let found = find_item(s, p, names.schema, names.table.unwrap_or_default(), location)?;
    Ok((names, found.ok_or(Missing::Relation)))
}

fn not_found(
    s: &mut Session,
    p: &ParseState<'_>,
    column: &ColumnRef,
    names: Names<'_>,
    why: Missing,
) -> SqlResult<SqlError> {
    let location = column.location;
    let written = || name_list_to_string(&column.fields);
    match why {
        Missing::Column => {
            let last = column.fields.last().and_then(Node::as_string).unwrap_or_default();
            missing_column(s, p, names.table, last, location)
        }
        Missing::Relation => {
            missing_relation(s, p, names.schema, names.table.unwrap_or_default(), location)
        }
        Missing::Database => {
            let message = format!("cross-database references are not implemented: {}", written());
            Ok(p.error(states::FEATURE_NOT_SUPPORTED, message, location))
        }
        Missing::TooMany => {
            let written = written();
            let message = format!("improper qualified name (too many dotted names): {written}");
            Ok(p.error(states::SYNTAX_ERROR, message, location))
        }
    }
}

fn ambiguous(p: &ParseState<'_>, column: &ColumnRef) -> SqlError {
    let message =
        format!("column reference \"{}\" is ambiguous", name_list_to_string(&column.fields));
    p.error(states::AMBIGUOUS_COLUMN, message, column.location)
}

/// The expression of a name with dots.
pub(super) fn transform_column_ref(
    s: &mut Session,
    p: &mut ParseState<'_>,
    column: ColumnRef,
) -> SqlResult<Node> {
    let location = column.location;
    let place = match p.top.expr_kind {
        ExprKind::ColumnDefault => Some("DEFAULT expression"),
        ExprKind::PartitionBound => Some("partition bound expression"),
        _ => None,
    };
    if let Some(place) = place {
        let message = format!("cannot use column reference in {place}");
        return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
    }
    let hooks = p.hooks.clone();
    if let Some(hooks) = &hooks
        && let Some(node) = hooks.pre_column_ref(s, &column)?
    {
        return Ok(node);
    }
    let (names, found) = match &column.fields[..] {
        [] => return Err(SqlError::internal("a name is empty")),
        [name] => (Names::default(), alone(s, p, name, location)?.ok_or(Missing::Column)),
        [before @ .., last] => {
            let (names, item) = table_of(s, p, before, location)?;
            let found = match item {
                Err(why) => Err(why),
                Ok((item, up)) => member(s, p, &item, up, last, location)?.ok_or(Missing::Column),
            };
            (names, found)
        }
    };
    let Some(hooks) = &hooks else {
        return match found {
            Ok(node) => Ok(node),
            Err(why) => Err(not_found(s, p, &column, names, why)?),
        };
    };
    let other = hooks.post_column_ref(s, &column, found.as_ref().ok())?;
    match (found, other) {
        (Ok(_), Some(_)) => Err(ambiguous(p, &column)),
        (Ok(node), None) | (Err(_), Some(node)) => Ok(node),
        (Err(why), None) => Err(not_found(s, p, &column, names, why)?),
    }
}

/// A name alone is of a column or, failing that, of a table.
fn alone(
    s: &mut Session,
    p: &mut ParseState<'_>,
    name: &Node,
    location: i32,
) -> SqlResult<Option<Node>> {
    let name = name.as_string().unwrap_or_default();
    if let Some(var) = find_column(s, p, name, false, location)? {
        return Ok(Some(var.into()));
    }
    match find_item(s, p, None, name, location)? {
        Some((item, up)) => whole_row_ref(s, p, &item, up, location).map(Some),
        None => Ok(None),
    }
}

/// A column of a table, or a function over its row.
fn member(
    s: &mut Session,
    p: &mut ParseState<'_>,
    item: &NsItem,
    up: u32,
    name: &Node,
    location: i32,
) -> SqlResult<Option<Node>> {
    let Some(written) = name.as_string() else {
        return whole_row_ref(s, p, item, up, location).map(Some);
    };
    if let Some(var) = find_item_column(s, p, item, up, written, location)? {
        return Ok(Some(var.into()));
    }
    let row = whole_row_ref(s, p, item, up, location)?;
    let before = p.top.last_set;
    column_of(s, p, written, row, before, location)
}

/// The field of a value, or a function over it: `(value).name`.
pub fn member_of(
    s: &mut Session,
    p: &mut ParseState<'_>,
    value: Node,
    name: &str,
    before: Option<RowSource>,
    location: i32,
) -> SqlResult<Node> {
    if let Some(found) = column_of(s, p, name, value.clone(), before, location)? {
        return Ok(found);
    }
    if let Node::Var(v) = &value
        && v.varattno == 0
    {
        let entry = p.entry(v.varno, v.varlevelsup)?;
        let table = entry.eref.as_deref().and_then(|a| a.aliasname.as_deref()).unwrap_or_default();
        let message = format!("column {table}.{name} does not exist");
        return Err(p.error(states::UNDEFINED_COLUMN, message, location));
    }
    let of = expr_type(s, &value)?;
    let (code, message) = if is_complex(s, of)? {
        let of = format_type_be(s, of)?;
        (states::UNDEFINED_COLUMN, format!("column \"{name}\" not found in data type {of}"))
    } else if of == t::RECORDOID {
        let message = format!("could not identify column \"{name}\" in record data type");
        (states::UNDEFINED_COLUMN, message)
    } else {
        let of = format_type_be(s, of)?;
        let message =
            format!("column notation .{name} applied to type {of}, which is not a composite type");
        (states::WRONG_OBJECT_TYPE, message)
    };
    Err(p.error(code, message, location))
}

/// The columns of `table.*`, with their names.
pub fn expand_star(
    s: &mut Session,
    p: &mut ParseState<'_>,
    column: ColumnRef,
) -> SqlResult<Vec<(String, Node)>> {
    let location = column.location;
    let before = match &column.fields[..] {
        [_] | [] => return expand_all(p, location),
        [before @ .., _] => before,
    };
    let hooks = p.hooks.clone();
    if let Some(hooks) = &hooks
        && let Some(node) = hooks.pre_column_ref(s, &column)?
    {
        return expand_row(s, p, node);
    }
    let (names, item) = table_of(s, p, before, location)?;
    if let Some(hooks) = &hooks {
        let entry = match &item {
            Ok((item, up)) => Some(p.entry(item.rtindex, *up)?.clone().into()),
            Err(_) => None,
        };
        if let Some(node) = hooks.post_column_ref(s, &column, entry.as_ref())? {
            if item.is_ok() {
                return Err(ambiguous(p, &column));
            }
            return expand_row(s, p, node);
        }
    }
    match item {
        Ok((item, up)) => {
            let columns = expand_item(p, &item, up, location)?;
            Ok(columns.into_iter().map(|(name, var)| (name, var.into())).collect())
        }
        Err(why) => Err(not_found(s, p, &column, names, why)?),
    }
}

/// The columns of all the tables.
fn expand_all(p: &mut ParseState<'_>, location: i32) -> SqlResult<Vec<(String, Node)>> {
    let items: Vec<_> = p.top.namespace.iter().filter(|i| i.cols_visible).cloned().collect();
    if items.is_empty() {
        let message = "SELECT * with no tables specified is not valid";
        return Err(p.error(states::SYNTAX_ERROR, message, location));
    }
    let mut found = Vec::new();
    for item in &items {
        let columns = expand_item(p, item, 0, location)?;
        found.extend(columns.into_iter().map(|(name, var)| (name, var.into())));
    }
    Ok(found)
}
