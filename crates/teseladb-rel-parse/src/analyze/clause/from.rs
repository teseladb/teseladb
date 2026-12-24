//! Translated from parser/parse_clause.c of the reference (see NOTICE): what a query reads.

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::trigger::TransitionTables;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    CmdType, CoercionForm, ColumnDef, FuncCall, NO_NULLTREATMENT, Node, RTEKind, RangeFunction,
    RangeSubselect, RangeTblRef, RangeVar, expr_location, list_location,
};

use super::join::transform_join;
use super::sample::transform_sample;
use super::table::transform_table_function;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::expr::{needed, transform_expr};
use crate::analyze::json::transform_json_table;
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{
    FromFunction, ROW_EXCLUSIVE, add_cte, add_function, add_item, add_relation, add_subquery,
    add_table, add_transition, check_conflicts, find_cte, is_locked_name, open_table,
};
use crate::analyze::state::{NsItem, ParseState};
use crate::analyze::statement::sub_analyze;
use crate::analyze::target_list::figure_name;
use crate::analyze::walk::contain_vars_of_level;

/// An item of `FROM` after its analysis.
pub(super) struct Item {
    /// Its node in the tree of joins.
    pub node: Node,
    /// The entry of the whole item.
    pub top: NsItem,
    /// The names it lets be used.
    pub namespace: Vec<NsItem>,
}

/// Says of some entries whether only a `LATERAL` sees them, and whether it can.
pub(super) fn set_lateral(items: &mut [NsItem], only: bool, ok: bool) {
    for item in items {
        item.lateral_only = only;
        item.lateral_ok = ok;
    }
}

/// The analysis of `FROM`: its items go to the range table, to the list of joins and to the names of the query.
pub fn transform_from(s: &mut Session, p: &mut ParseState<'_>, list: Vec<Node>) -> SqlResult<()> {
    for node in list {
        let mut item = transform_item(s, p, node)?;
        check_conflicts(p, &p.top.namespace, &item.namespace)?;
        // The items after it see it from a `LATERAL`.
        set_lateral(&mut item.namespace, true, true);
        p.top.join_list.push(item.node);
        p.top.namespace.append(&mut item.namespace);
    }
    set_lateral(&mut p.top.namespace, false, true);
    Ok(())
}

/// Opens the table a statement changes, which is its first entry of the range table, and gives its place.
pub fn set_target_table(
    s: &mut Session,
    p: &mut ParseState<'_>,
    var: &RangeVar,
    inh: bool,
    also_source: bool,
    privileges: u64,
) -> SqlResult<i32> {
    let name = var.relname.as_deref().unwrap_or_default();
    if var.schemaname.is_none()
        && s.slot::<TransitionTables>().0.iter().any(|table| table.name == name)
    {
        let message = format!("relation \"{name}\" cannot be the target of a modifying statement");
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
    }
    let relation = open_table(s, p, var, ROW_EXCLUSIVE)?;
    let alias = var.alias.as_deref().cloned();
    let item = add_relation(p, &relation, ROW_EXCLUSIVE, alias, inh, false)?;
    p.top.target_relation = Some(relation);
    // The columns that are read are marked later.
    p.top.permission(item.rtindex)?.required_perms = privileges;
    if also_source {
        add_item(p, &item, true, true, true);
    }
    let place = item.rtindex;
    p.top.target_item = Some(item);
    Ok(place)
}

pub(super) fn transform_item(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
) -> SqlResult<Item> {
    s.check_stack()?;
    let top = match node {
        Node::RangeVar(var) => match transform_special(s, p, &var)? {
            Some(item) => item,
            None => add_table(s, p, &var, var.alias.as_deref().cloned(), var.inh, true)?,
        },
        Node::RangeSubselect(r) => transform_subselect(s, p, *r)?,
        Node::RangeFunction(r) => transform_functions(s, p, *r)?,
        Node::JsonTable(table) => transform_json_table(s, p, *table)?,
        Node::RangeTableFunc(function) => transform_table_function(s, p, *function)?,
        Node::RangeTableSample(mut sample) => {
            let relation = needed(sample.relation.take())?;
            let location = expr_location(&relation);
            let item = transform_item(s, p, relation)?;
            let entry = p.top.entry(item.top.rtindex)?;
            let stored = matches!(
                entry.relkind,
                pg_class::RELKIND_RELATION
                    | pg_class::RELKIND_MATVIEW
                    | pg_class::RELKIND_PARTITIONED_TABLE
            );
            if entry.rtekind != RTEKind::RteRelation || !stored {
                let message =
                    "TABLESAMPLE clause can only be applied to tables and materialized views";
                return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, location));
            }
            let clause = transform_sample(s, p, *sample)?;
            p.top.entry_mut(item.top.rtindex)?.tablesample = Some(Box::new(clause));
            return Ok(item);
        }
        Node::JoinExpr(join) => return transform_join(s, p, *join),
        _ => return Err(SqlError::internal("unrecognized node type in FROM")),
    };
    Ok(Item {
        node: RangeTblRef { rtindex: top.rtindex }.into(),
        namespace: vec![top.clone()],
        top,
    })
}

/// The entry of a name that is of a query of `WITH` or of the rows of a trigger.
fn transform_special(
    s: &mut Session,
    p: &mut ParseState<'_>,
    var: &RangeVar,
) -> SqlResult<Option<NsItem>> {
    if var.schemaname.is_some() {
        return Ok(None);
    }
    match find_cte(p, var.relname.as_deref().unwrap_or_default()) {
        Some(place) => add_cte(p, place, var, true).map(Some),
        None => add_transition(s, p, var, true),
    }
}

fn transform_subselect(
    s: &mut Session,
    p: &mut ParseState<'_>,
    r: RangeSubselect,
) -> SqlResult<NsItem> {
    p.top.expr_kind = ExprKind::FromSubselect;
    p.top.lateral_active = r.lateral;
    let alias = r.alias.map(|a| *a);
    let locked = is_locked_name(p, alias.as_ref().and_then(|a| a.aliasname.as_deref()));
    let query = sub_analyze(s, p, needed(r.subquery)?, None, locked, true)?;
    p.top.lateral_active = false;
    p.top.expr_kind = ExprKind::None;
    if query.command_type != CmdType::CmdSelect {
        return Err(SqlError::internal("unexpected non-SELECT command in subquery in FROM"));
    }
    add_subquery(s, p, query, alias, r.lateral, true)
}

/// Whether a call is an `unnest` of several arrays, which is one for each of them.
fn is_multiple_unnest(call: &FuncCall) -> bool {
    matches!(call.funcname.as_slice(), [name] if name.as_string() == Some("unnest"))
        && call.args.len() > 1
        && call.agg_order.is_empty()
        && call.agg_filter.is_none()
        && call.over.is_none()
        && !call.agg_star
        && !call.agg_distinct
        && !call.func_variadic
}

/// The analysis of a call in `FROM`. Those inside its arguments cannot give rows.
fn transform_from_call(
    s: &mut Session,
    p: &mut ParseState<'_>,
    call: Node,
    columns: Vec<ColumnDef>,
) -> SqlResult<FromFunction> {
    let before = p.top.last_set;
    // The name of a query used as a value is known after its analysis.
    let written = call.clone();
    let expr = transform_expr(s, p, call, ExprKind::FromFunction)?;
    let is_set = match &expr {
        Node::FuncExpr(f) => f.funcretset,
        Node::OpExpr(o) => o.opretset,
        _ => false,
    };
    if let Some(last) = p.top.last_set.filter(|last| Some(*last) != before && !is_set) {
        let message = "set-returning functions must appear at top level of FROM";
        return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, last.location));
    }
    Ok(FromFunction { name: figure_name(p, &written), expr, columns })
}

fn definitions(list: Vec<Node>) -> SqlResult<Vec<ColumnDef>> {
    let column = |node| match node {
        Node::ColumnDef(column) => Ok(*column),
        _ => Err(SqlError::internal("a list of columns has something else")),
    };
    list.into_iter().map(column).collect()
}

fn transform_functions(
    s: &mut Session,
    p: &mut ParseState<'_>,
    r: RangeFunction,
) -> SqlResult<NsItem> {
    let syntax = |p: &ParseState<'_>, message: &str| {
        p.error(states::SYNTAX_ERROR, message, list_location(&r.coldeflist))
    };
    // A function is always `LATERAL`, also when nobody writes it.
    p.top.lateral_active = true;
    let mut functions = Vec::with_capacity(r.functions.len());
    for pair in r.functions {
        let Node::List(pair) = pair else {
            return Err(SqlError::internal("a function is not one"));
        };
        let mut pair = pair.into_iter();
        let call = needed(pair.next())?;
        let columns = match pair.next() {
            Some(Node::List(list)) => list,
            _ => Vec::new(),
        };
        if let Node::FuncCall(call) = &call
            && columns.is_empty()
            && is_multiple_unnest(call)
        {
            for arg in &call.args {
                let one = FuncCall {
                    funcname: vec![Node::string("pg_catalog"), Node::string("unnest")],
                    args: vec![arg.clone()],
                    funcformat: CoercionForm::CoerceExplicitCall,
                    ignore_nulls: NO_NULLTREATMENT,
                    location: call.location,
                    ..FuncCall::default()
                };
                functions.push(transform_from_call(s, p, one.into(), Vec::new())?);
            }
            continue;
        }
        let several = !columns.is_empty() && !r.coldeflist.is_empty();
        functions.push(transform_from_call(s, p, call, definitions(columns)?)?);
        if several {
            let message = "multiple column definition lists are not allowed for the same function";
            return Err(syntax(p, message));
        }
    }
    p.top.lateral_active = false;
    for function in &mut functions {
        assign_expr_collations(s, p, &mut function.expr)?;
    }
    if !r.coldeflist.is_empty() {
        if functions.len() != 1 {
            return Err(if r.is_rowsfrom {
                let message =
                    "ROWS FROM() with multiple functions cannot have a column definition list";
                syntax(p, message).hint(
                    "Put a separate column definition list for each function inside ROWS FROM().",
                )
            } else {
                let message =
                    "UNNEST() with multiple arguments cannot have a column definition list";
                syntax(p, message).hint("Use separate UNNEST() calls inside ROWS FROM(), and attach a column definition list to each one.")
            });
        }
        if r.ordinality {
            let message = "WITH ORDINALITY cannot be used with a column definition list";
            let error = syntax(p, message);
            return Err(error.hint("Put the column definition list inside ROWS FROM()."));
        }
        functions[0].columns = definitions(r.coldeflist)?;
    }
    let lateral = r.lateral || functions.iter().any(|f| contain_vars_of_level(&f.expr, 0));
    add_function(s, p, functions, r.alias.map(|a| *a), r.ordinality, lateral, true)
}
