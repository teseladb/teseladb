//! Translated from transformRangeTableFunc of parser/parse_clause.c of the reference (see NOTICE): `XMLTABLE`.

use teseladb_rel_catalog::lsyscache::get_typcollation;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, RangeTableFunc, RangeTableFuncCol, TableFunc, TableFuncType};

use crate::analyze::coerce::coerce_to_specific_type_typmod;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::expr::{needed, transform_expr};
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::add_table_function;
use crate::analyze::state::{NsItem, ParseState};
use crate::analyze::type_name::typename_type_id_and_mod;
use crate::analyze::walk::contain_vars_of_level;

const CONSTRUCT: &str = "XMLTABLE";

/// The analysis of one of its expressions, which has to be of a type.
fn part(s: &mut Session, p: &mut ParseState<'_>, node: Node, to: (Oid, i32)) -> SqlResult<Node> {
    let node = transform_expr(s, p, node, ExprKind::FromFunction)?;
    let mut node = coerce_to_specific_type_typmod(s, p, node, to, CONSTRUCT)?;
    assign_expr_collations(s, p, &mut node)?;
    Ok(node)
}

fn optional(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Option<Node>,
    to: (Oid, i32),
) -> SqlResult<Node> {
    node.map_or(Ok(Node::Null), |node| part(s, p, node, to))
}

fn add_column(
    s: &mut Session,
    p: &mut ParseState<'_>,
    made: &mut TableFunc,
    column: RangeTableFuncCol,
) -> SqlResult<()> {
    let name = column.colname.unwrap_or_default();
    let number = made.colnames.len();
    let to = if column.for_ordinality {
        if made.ordinalitycol != -1 {
            let message = "only one FOR ORDINALITY column is allowed";
            return Err(p.error(states::SYNTAX_ERROR, message, column.location));
        }
        made.ordinalitycol = number as i32;
        (t::INT4OID, -1)
    } else {
        let of = column.type_name.ok_or_else(|| SqlError::internal("a column has no type"))?;
        if of.setof {
            let message = format!("column \"{name}\" cannot be declared SETOF");
            return Err(p.error(states::INVALID_TABLE_DEFINITION, message, column.location));
        }
        typename_type_id_and_mod(s, &of, p.text)?
    };
    made.coltypes.push(Node::OidItem(to.0));
    made.coltypmods.push(Node::IntItem(to.1));
    made.colcollations.push(Node::OidItem(get_typcollation(s, to.0)?));
    made.colexprs.push(optional(s, p, column.colexpr, (t::TEXTOID, -1))?);
    made.coldefexprs.push(optional(s, p, column.coldefexpr, to)?);
    if column.is_not_null {
        made.notnulls.insert(number);
    }
    if made.colnames.iter().any(|n| n.as_string() == Some(&name)) {
        let message = format!("column name \"{name}\" is not unique");
        return Err(p.error(states::SYNTAX_ERROR, message, column.location));
    }
    made.colnames.push(Node::String(name));
    Ok(())
}

pub(super) fn transform_table_function(
    s: &mut Session,
    p: &mut ParseState<'_>,
    function: RangeTableFunc,
) -> SqlResult<NsItem> {
    p.top.lateral_active = true;
    let text = (t::TEXTOID, -1);
    let mut made = TableFunc {
        functype: TableFuncType::TftXmltable,
        rowexpr: Some(part(s, p, needed(function.rowexpr)?, text)?),
        docexpr: Some(part(s, p, needed(function.docexpr)?, (t::XMLOID, -1))?),
        ordinalitycol: -1,
        location: function.location,
        ..TableFunc::default()
    };
    for column in function.columns {
        let Node::RangeTableFuncCol(column) = column else {
            return Err(SqlError::internal("a column of XMLTABLE is not one"));
        };
        add_column(s, p, &mut made, *column)?;
    }
    for space in function.namespaces {
        let Node::ResTarget(space) = space else {
            return Err(SqlError::internal("a namespace of XMLTABLE is not one"));
        };
        made.ns_uris.push(part(s, p, needed(space.val)?, text)?);
        let message = match &space.name {
            Some(name) if made.ns_names.iter().any(|n| n.as_string() == Some(name)) => {
                Some(format!("namespace name \"{name}\" is not unique"))
            }
            None if made.ns_names.contains(&Node::Null) => {
                Some("only one default namespace is allowed".to_owned())
            }
            _ => None,
        };
        if let Some(message) = message {
            return Err(p.error(states::SYNTAX_ERROR, message, space.location));
        }
        made.ns_names.push(space.name.map_or(Node::Null, Node::String));
    }
    p.top.lateral_active = false;
    let made = Node::from(made);
    let lateral = function.lateral || contain_vars_of_level(&made, 0);
    let Node::TableFunc(made) = made else {
        return Err(SqlError::internal("a function that gives a table is not one"));
    };
    add_table_function(p, *made, function.alias.map(|a| *a), lateral, true)
}
