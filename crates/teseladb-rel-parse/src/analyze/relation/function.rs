//! Translated from addRangeTableEntryForFunction of parser/parse_relation.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::result_type::{ResultClass, result_name};
use teseladb_rel_core::{Attribute, Oid, Session, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    Alias, ColumnDef, Node, RTEKind, RangeTblEntry, RangeTblFunction, expr_location,
};

use super::add::{append, desc_types, relation_aliases, too_many_function_columns};
use crate::analyze::attribute_type::{ANY_RECORD, check_attributes};
use crate::analyze::result::expr_result_type;
use crate::analyze::state::{MAX_COLUMNS, MAX_TARGETS, NsItem, ParseState};
use crate::analyze::type_name::{column_def_collation, typename_type_id_and_mod};

/// A function in `FROM`.
#[derive(Debug)]
pub struct FromFunction {
    /// The name it was written with.
    pub name: String,
    /// The call.
    pub expr: Node,
    /// The columns its `AS` declares.
    pub columns: Vec<ColumnDef>,
}

/// Adds some functions, whose rows go side by side.
pub fn add_function(
    s: &mut Session,
    p: &mut ParseState<'_>,
    functions: Vec<FromFunction>,
    mut alias: Option<Alias>,
    ordinality: bool,
    lateral: bool,
    in_from: bool,
) -> SqlResult<NsItem> {
    let count = functions.len();
    let first = functions.first().map(|f| f.name.clone()).unwrap_or_default();
    let name = alias.as_ref().map_or(Some(first), |a| a.aliasname.clone()).unwrap_or_default();
    let location = functions.iter().map(|f| expr_location(&f.expr)).find(|l| *l >= 0);
    let only = alias.as_ref().filter(|_| count == 1).map(|_| name.as_str());
    let mut entries = Vec::with_capacity(count);
    let mut all = Vec::new();
    for function in functions {
        let mut entry = RangeTblFunction::default();
        let desc = function_columns(s, p, &function, only, &mut entry)?;
        entry.funccolcount = desc.len() as i32;
        entry.funcexpr = Some(function.expr);
        entries.push(Node::from(entry));
        all.extend(desc.attributes);
    }
    if count > 1 || ordinality {
        if ordinality {
            all.push(Attribute::new("ordinality", t::INT8OID, -1, Oid::INVALID));
        }
        if all.len() > MAX_TARGETS {
            return Err(too_many_function_columns(p, location.unwrap_or(-1)));
        }
    }
    let desc = TupleDesc::new(all);
    let names = relation_aliases(&desc, alias.as_mut(), &name)?;
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteFunction,
        functions: entries,
        funcordinality: ordinality,
        alias: alias.map(Box::new),
        eref: Some(Box::new(names)),
        lateral,
        in_from_cl: in_from,
        ..RangeTblEntry::default()
    };
    Ok(append(p, entry, &desc_types(&desc)))
}

fn function_columns(
    s: &mut Session,
    p: &mut ParseState<'_>,
    function: &FromFunction,
    alias: Option<&str>,
    entry: &mut RangeTblFunction,
) -> SqlResult<TupleDesc> {
    let found = expr_result_type(s, &function.expr)?;
    let written = expr_location(&function.expr);
    let syntax = |p: &ParseState<'_>, message: &str, at: i32| {
        Err(p.error(states::SYNTAX_ERROR, message, at))
    };
    if !function.columns.is_empty() {
        let at = function.columns.iter().map(|c| c.location).find(|l| *l >= 0).unwrap_or(-1);
        match found.class {
            ResultClass::Record => {}
            ResultClass::Composite | ResultClass::CompositeDomain => {
                let message = if expr_type(s, &function.expr)? == t::RECORDOID {
                    "a column definition list is redundant for a function with OUT parameters"
                } else {
                    "a column definition list is redundant for a function returning a named composite type"
                };
                return syntax(p, message, at);
            }
            _ => {
                let message =
                    "a column definition list is only allowed for functions returning \"record\"";
                return syntax(p, message, at);
            }
        }
    } else if found.class == ResultClass::Record {
        let message = "a column definition list is required for functions returning \"record\"";
        return syntax(p, message, written);
    }
    match (found.class, found.desc) {
        (ResultClass::Composite | ResultClass::CompositeDomain, Some(desc)) => Ok((*desc).clone()),
        (ResultClass::Scalar, _) => {
            let is = describe(s, &function.expr)?;
            let name = scalar_name(s, function, alias)?;
            Ok(TupleDesc::new(vec![Attribute::new(name, found.oid, is.modifier, is.collation)]))
        }
        (ResultClass::Record, _) => declared_columns(s, p, &function.columns, entry),
        _ => {
            let message = format!(
                "function \"{}\" in FROM has unsupported return type {}",
                function.name,
                format_type_be(s, found.oid)?
            );
            Err(p.error(states::DATATYPE_MISMATCH, message, written))
        }
    }
}

/// The name of the column of a function that gives one value: that of its argument of output, the alias of the only
/// function or its own.
fn scalar_name(s: &mut Session, function: &FromFunction, alias: Option<&str>) -> SqlResult<String> {
    if let Node::FuncExpr(f) = &function.expr
        && let Some(name) = result_name(s, f.funcid)?
    {
        return Ok(name);
    }
    Ok(alias.unwrap_or(&function.name).to_owned())
}

fn declared_columns(
    s: &mut Session,
    p: &ParseState<'_>,
    columns: &[ColumnDef],
    entry: &mut RangeTblFunction,
) -> SqlResult<TupleDesc> {
    if columns.len() > MAX_COLUMNS {
        let message = format!("column definition lists can have at most {MAX_COLUMNS} entries");
        let at = columns.iter().map(|c| c.location).find(|l| *l >= 0).unwrap_or(-1);
        return Err(p.error(states::TOO_MANY_COLUMNS, message, at));
    }
    let mut found = Vec::with_capacity(columns.len());
    for column in columns {
        let name = column.colname.as_deref().unwrap_or_default();
        let written = column.type_name.as_deref().cloned().unwrap_or_default();
        if written.setof {
            let message = format!("column \"{name}\" cannot be declared SETOF");
            return Err(p.error(states::INVALID_TABLE_DEFINITION, message, column.location));
        }
        let (oid, typmod) = typename_type_id_and_mod(s, &written, p.text)?;
        let collation = column_def_collation(s, column, oid, p.text)?;
        found.push(Attribute::new(name, oid, typmod, collation));
        entry.funccolnames.push(Node::string(name));
        entry.funccoltypes.push(Node::OidItem(oid));
        entry.funccoltypmods.push(Node::IntItem(typmod));
        entry.funccolcollations.push(Node::OidItem(collation));
    }
    let desc = TupleDesc::new(found);
    check_attributes(s, &desc, false, ANY_RECORD)?;
    Ok(desc)
}
