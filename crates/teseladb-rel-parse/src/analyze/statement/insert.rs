//! Translated from transformInsertStmt and transformOnConflictClause of parser/analyze.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{get_rel_type_id, get_typcollation};
use teseladb_rel_core::ids::{pg_class, pg_type as t};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{Typed, describe, need};
use teseladb_rel_nodes::{
    ACL_INSERT, ACL_UPDATE, Alias, CmdType, InsertStmt, LockClauseStrength, Node, OnConflictAction,
    OnConflictClause, OnConflictExpr, ParamKind, Query, RTEKind, ResTarget, SelectStmt,
    TargetEntry, Var, expr_location,
};

use super::returning::transform_returning;
use super::update::transform_update_list;
use super::values::{check_length, row_items};
use super::{columns, finish, found, nodes, start, transform};
use crate::analyze::build::null_const;
use crate::analyze::clause::{set_target_table, transform_arbiter, transform_condition};
use crate::analyze::collate::{assign_list_collations, assign_query_collations};
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{
    ROW_EXCLUSIVE, add_item, add_relation, add_subquery, add_values, column_member, shown_columns,
};
use crate::analyze::state::{Level, ParseState, column_nodes};
use crate::analyze::target_list::{
    Assignment, check_insert_targets, transform_assigned, transform_expression_list,
};
use crate::analyze::walk::contain_vars_of_level;

/// The columns an `INSERT` gives values to.
type Targets = Vec<(ResTarget, i16)>;

/// Whether what is inserted is more than some rows of values.
fn is_general(stmt: &SelectStmt) -> bool {
    stmt.values_lists.is_empty()
        || !stmt.sort_clause.is_empty()
        || stmt.limit_offset.is_some()
        || stmt.limit_count.is_some()
        || !stmt.locking_clause.is_empty()
        || stmt.with_clause.is_some()
}

pub(super) fn transform_insert(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: InsertStmt,
) -> SqlResult<Query> {
    let mut query = start(s, p, CmdType::CmdInsert, stmt.with_clause)?;
    query.override_ = stmt.override_;
    let source = match stmt.select_stmt {
        Some(Node::SelectStmt(source)) => Some(*source),
        Some(_) => return Err(SqlError::internal("the source of an INSERT is not a SELECT")),
        None => None,
    };
    let general = source.as_ref().is_some_and(is_general);
    // In a rule the old and the new row are for the source.
    let mut inner = Level::default();
    if general {
        inner.rtable = std::mem::take(&mut p.top.rtable);
        inner.permissions = std::mem::take(&mut p.top.permissions);
        inner.namespace = std::mem::take(&mut p.top.namespace);
        inner.resolve_unknowns = false;
    }
    let mut privileges = ACL_INSERT;
    if let Some(clause) = &stmt.on_conflict_clause
        && (clause.action == OnConflictAction::OnconflictUpdate
            || (clause.action == OnConflictAction::OnconflictSelect
                && clause.lock_strength != LockClauseStrength::LcsNone))
    {
        privileges |= ACL_UPDATE;
    }
    let relation = stmt.relation.ok_or_else(|| SqlError::internal("an INSERT has no table"))?;
    query.result_relation = set_target_table(s, p, &relation, false, false, privileges)?;
    let written = !stmt.cols.is_empty();
    let targets = check_insert_targets(p, stmt.cols)?;
    let exprs = match source {
        None => Vec::new(),
        Some(source) if general => {
            p.enter();
            p.top = inner;
            let made = transform(s, p, source.into())?;
            p.leave()?;
            let (place, exprs) = query_values(s, p, made)?;
            let exprs = transform_row(s, p, exprs, written, &targets, false)?;
            type_parameters(s, p, place)?;
            exprs
        }
        Some(source) if source.values_lists.len() > 1 => {
            let exprs = many_rows(s, p, source.values_lists, written, &targets)?;
            transform_row(s, p, exprs, written, &targets, false)?
        }
        Some(mut source) => {
            let row = source.values_lists.pop().map_or(Ok(Vec::new()), row_items)?;
            let row = transform_expression_list(s, p, row, ExprKind::ValuesSingle, true)?;
            transform_row(s, p, row, written, &targets, false)?
        }
    };
    query.target_list = columns(target_columns(p, exprs, &targets)?);
    if stmt.on_conflict_clause.is_some() || stmt.returning_clause.is_some() {
        // They see only the table.
        p.top.namespace.clear();
        let item = p.top.target_item.clone().unwrap_or_default();
        add_item(p, &item, false, true, true);
    }
    if let Some(clause) = &stmt.on_conflict_clause
        && clause.action == OnConflictAction::OnconflictSelect
        && stmt.returning_clause.is_none()
    {
        let message = "ON CONFLICT DO SELECT requires a RETURNING clause";
        return Err(p.error(states::SYNTAX_ERROR, message, clause.location));
    }
    if let Some(clause) = stmt.on_conflict_clause {
        query.on_conflict = Some(Box::new(transform_conflict(s, p, *clause)?));
    }
    transform_returning(s, p, &mut query, stmt.returning_clause, ExprKind::Returning)?;
    found(p, &mut query, None);
    (query.has_aggs, query.has_window_funcs) = (false, false);
    assign_query_collations(s, p, &mut query)?;
    finish(p, &mut query);
    Ok(query)
}

/// The columns of the table with their values, whose privilege is asked for.
pub(super) fn target_columns(
    p: &mut ParseState<'_>,
    exprs: Vec<Node>,
    targets: &Targets,
) -> SqlResult<Vec<TargetEntry>> {
    let place = p.top.target_item.as_ref().map_or(0, |item| item.rtindex);
    let permission = p.top.permission(place)?;
    let mut list = Vec::with_capacity(exprs.len());
    for (expr, (target, resno)) in exprs.into_iter().zip(targets) {
        let (expr, resname) = (Some(expr), target.name.clone());
        list.push(TargetEntry { expr, resno: *resno, resname, ..TargetEntry::default() });
        permission.inserted_cols.insert(column_member(*resno));
    }
    Ok(list)
}

/// The values of an `INSERT … SELECT`: the columns of the query, which goes to the range table.
/// The place of the query in the range table comes with them.
fn query_values(
    s: &mut Session,
    p: &mut ParseState<'_>,
    made: Query,
) -> SqlResult<(usize, Vec<Node>)> {
    if made.command_type != CmdType::CmdSelect {
        return Err(SqlError::internal("unexpected non-SELECT command in INSERT ... SELECT"));
    }
    let shown: Vec<TargetEntry> = shown_columns(&made.target_list).cloned().collect();
    let item = add_subquery(s, p, made, None, false, false)?;
    add_item(p, &item, true, false, false);
    let mut exprs = Vec::with_capacity(shown.len());
    for column in shown {
        let expr = need(column.expr.as_ref())?;
        let is = describe(s, expr)?;
        // A constant without a type takes that of its column.
        exprs.push(if matches!(expr, Node::Const(_) | Node::Param(_)) && is.oid == t::UNKNOWNOID {
            expr.clone()
        } else {
            let made = Var {
                varno: item.rtindex,
                varattno: column.resno,
                vartype: is.oid,
                vartypmod: is.modifier,
                varcollid: is.collation,
                varnosyn: item.rtindex as u32,
                varattnosyn: column.resno,
                location: expr_location(expr),
                ..Var::default()
            };
            made.into()
        });
    }
    let place = usize::try_from(item.rtindex - 1).map_err(|_| SqlError::internal("no subquery"))?;
    Ok((place, exprs))
}

/// The parameters that took the type of their column are the same nodes in the query of the `INSERT`, so they have it
/// there too.
fn type_parameters(s: &mut Session, p: &mut ParseState<'_>, place: usize) -> SqlResult<()> {
    let Some(params) = p.params.as_deref().filter(|params| !params.fixed) else { return Ok(()) };
    let query = p.top.rtable.get_mut(place).and_then(|entry| entry.subquery.as_deref_mut());
    for column in query.into_iter().flat_map(|query| &mut query.target_list) {
        let Node::TargetEntry(column) = column else { continue };
        let Some(Node::Param(param)) = column.expr.as_mut().filter(|_| !column.resjunk) else {
            continue;
        };
        if param.paramkind != ParamKind::ParamExtern || param.paramtype != t::UNKNOWNOID {
            continue;
        }
        let found = usize::try_from(param.paramid - 1).ok().and_then(|n| params.types.get(n));
        if let Some(oid) = found {
            param.paramtype = *oid;
            param.paramcollid = get_typcollation(s, *oid)?;
        }
    }
    Ok(())
}

/// The values of several rows: the columns of a `VALUES`, which goes to the range table.
fn many_rows(
    s: &mut Session,
    p: &mut ParseState<'_>,
    lists: Vec<Node>,
    written: bool,
    targets: &Targets,
) -> SqlResult<Vec<Node>> {
    let mut rows = Vec::with_capacity(lists.len());
    let mut length = None;
    for row in lists {
        let row = transform_expression_list(s, p, row_items(row)?, ExprKind::Values, true)?;
        check_length(p, &row, &mut length)?;
        // The part of a column a value is for goes in the row, not here.
        let mut row = transform_row(s, p, row, written, targets, true)?;
        assign_list_collations(s, p, &mut row)?;
        rows.push(row);
    }
    let mut types = Vec::new();
    for value in rows.first().into_iter().flatten() {
        types.push(Typed { collation: Oid::INVALID, ..describe(s, value)? });
    }
    let rows: Vec<Node> = rows.into_iter().map(Node::List).collect();
    let lateral = p.top.rtable.len() != 1 && contain_vars_of_level(&rows, 0);
    let item = add_values(p, rows, &types, None, lateral, true)?;
    add_item(p, &item, true, false, false);
    Ok(column_nodes(p.columns_of(&item, 0, -1)))
}

/// Gives the values of a row the types of the columns. `strip` leaves out the assignment to a part of a column.
pub(super) fn transform_row(
    s: &mut Session,
    p: &mut ParseState<'_>,
    exprs: Vec<Node>,
    written: bool,
    targets: &Targets,
    strip: bool,
) -> SqlResult<Vec<Node>> {
    if let Some(extra) = exprs.get(targets.len()) {
        let message = "INSERT has more expressions than target columns";
        return Err(p.error(states::SYNTAX_ERROR, message, expr_location(extra)));
    }
    if let Some((missing, _)) = targets.get(exprs.len()).filter(|_| written) {
        let message = "INSERT has more target columns than expressions";
        let error = p.error(states::SYNTAX_ERROR, message, missing.location);
        let is_row = matches!(exprs.as_slice(), [one] if row_width(p, one)? == Some(targets.len()));
        return Err(match is_row {
            true => error.hint("The insertion source is a row expression containing the same number of columns expected by the INSERT. Did you accidentally use extra parentheses?"),
            false => error,
        });
    }
    let mut result = Vec::with_capacity(exprs.len());
    for (expr, (target, number)) in exprs.into_iter().zip(targets) {
        let to = Assignment {
            name: target.name.clone().unwrap_or_default(),
            number: *number,
            indirection: target.indirection.clone(),
            location: target.location,
        };
        let expr = transform_assigned(s, p, expr, ExprKind::InsertTarget, to)?;
        result.push(if strip { strip_assignment(expr) } else { expr });
    }
    Ok(result)
}

/// The value of an assignment to a part of a column.
fn strip_assignment(mut expr: Node) -> Node {
    loop {
        let mut inner = &expr;
        while let Node::CoerceToDomain(c) = inner {
            let Some(arg) = &c.arg else { return expr };
            inner = arg;
        }
        let value = match inner {
            Node::FieldStore(store) => store.newvals.first(),
            Node::SubscriptingRef(sub) => sub.refassgnexpr.as_ref(),
            _ => None,
        };
        let Some(value) = value.cloned() else { return expr };
        expr = value;
    }
}

/// How many columns a row expression has, also one that is a column of a query.
fn row_width(p: &ParseState<'_>, expr: &Node) -> SqlResult<Option<usize>> {
    let var = match expr {
        Node::RowExpr(row) => return Ok(Some(row.args.len())),
        Node::Var(var) if var.varattno > 0 && var.vartype == t::RECORDOID => var,
        _ => return Ok(None),
    };
    let entry = p.entry(var.varno, var.varlevelsup)?;
    if entry.rtekind != RTEKind::RteSubquery {
        return Ok(None);
    }
    let list = entry.subquery.as_deref().map_or(&[][..], |q| &q.target_list);
    let column = shown_columns(list).find(|c| c.resno == var.varattno);
    Ok(match column.and_then(|c| c.expr.as_ref()) {
        Some(Node::RowExpr(row)) => Some(row.args.len()),
        _ => None,
    })
}

fn transform_conflict(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut clause: OnConflictClause,
) -> SqlResult<OnConflictExpr> {
    let sees_rows = matches!(
        clause.action,
        OnConflictAction::OnconflictUpdate | OnConflictAction::OnconflictSelect
    );
    let mut made = OnConflictExpr {
        action: clause.action,
        lock_strength: clause.lock_strength,
        ..OnConflictExpr::default()
    };
    let mut excluded = None;
    if sees_rows {
        let relation = p.top.target_relation.clone();
        let relation = relation.ok_or_else(|| SqlError::internal("an INSERT has no table"))?;
        let alias = Alias { aliasname: Some("excluded".to_owned()), colnames: Vec::new() };
        let item = add_relation(p, &relation, ROW_EXCLUSIVE, Some(alias), false, false)?;
        // It is the row that could not be inserted, so it has no system columns.
        p.top.entry_mut(item.rtindex)?.relkind = pg_class::RELKIND_COMPOSITE_TYPE;
        made.excl_rel_index = item.rtindex;
        made.excl_rel_tlist = nodes(excluded_columns(s, &relation, item.rtindex)?);
        excluded = Some(item);
    }
    let arbiter = transform_arbiter(s, p, &mut clause)?;
    made.arbiter_elems = arbiter.elems;
    made.arbiter_where = arbiter.condition;
    made.constraint = arbiter.constraint;
    if let Some(item) = excluded {
        add_item(p, &item, false, true, true);
        if clause.action == OnConflictAction::OnconflictUpdate {
            made.on_conflict_set = columns(transform_update_list(s, p, clause.target_list)?);
        }
        made.on_conflict_where =
            transform_condition(s, p, clause.where_clause, ExprKind::Where, "WHERE")?;
        // `RETURNING` does not see it.
        p.top.namespace.pop();
    }
    Ok(made)
}

/// The columns of the row that could not be inserted, by their numbers, and the row itself.
pub fn excluded_columns(
    s: &mut Session,
    relation: &Relation,
    rtindex: i32,
) -> SqlResult<Vec<TargetEntry>> {
    let mut list = Vec::with_capacity(relation.desc.len() + 1);
    let column = |attno: i16, is: Typed| Var {
        varno: rtindex,
        varattno: attno,
        vartype: is.oid,
        vartypmod: is.modifier,
        varcollid: is.collation,
        varnosyn: rtindex as u32,
        varattnosyn: attno,
        location: -1,
        ..Var::default()
    };
    for (attribute, resno) in relation.desc.attributes.iter().zip(1i16..) {
        let (expr, resname): (Node, _) = if attribute.dropped {
            (null_const(s, t::INT4OID, -1, Oid::INVALID)?.into(), None)
        } else {
            let is = Typed {
                oid: attribute.type_oid,
                modifier: attribute.type_mod,
                collation: attribute.collation,
            };
            (column(resno, is).into(), Some(attribute.name.to_string()))
        };
        list.push(TargetEntry { expr: Some(expr), resno, resname, ..TargetEntry::default() });
    }
    let oid = get_rel_type_id(s, relation.oid)?;
    let row = column(0, Typed { oid, modifier: -1, collation: Oid::INVALID });
    list.push(TargetEntry { expr: Some(row.into()), resjunk: true, ..TargetEntry::default() });
    Ok(list)
}
