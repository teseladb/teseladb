//! Translated from transformSetOperationStmt of parser/analyze.c of the reference (see NOTICE): `UNION`, `INTERSECT` and
//! `EXCEPT`.

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{Typed, expr_type, need};
use teseladb_rel_nodes::{
    CmdType, Node, Query, RangeTblRef, SelectStmt, SetOperation, SetOperationStmt, SetToDefault,
    SortGroupClause, TargetEntry, Var, expr_location,
};

use super::select::refuse_into;
use super::{columns, finish, found, leftmost, lock_name, missing_side, nodes, start, sub_analyze};
use crate::analyze::agg::check_aggregates;
use crate::analyze::clause::{transform_limit, transform_sort};
use crate::analyze::coerce::{coerce_to_common_type, select_common_type, select_common_typmod};
use crate::analyze::collate::{assign_query_collations, select_common_collation};
use crate::analyze::cte;
use crate::analyze::kind::ExprKind;
use crate::analyze::oper::sort_group_operators;
use crate::analyze::relation::{
    JoinColumns, add_item, add_join, add_subquery, list_types, shown_columns,
};
use crate::analyze::state::{NsColumn, ParseState};
use crate::analyze::walk::{contain_vars_of_level, locate_var_of_level};

/// Fails for `FOR UPDATE` and the like in a set operation.
fn refuse_locking(clauses: &[Node]) -> SqlResult<()> {
    let Some(Node::LockingClause(clause)) = clauses.first() else { return Ok(()) };
    let name = lock_name(clause.strength);
    let message = format!("{name} is not allowed with UNION/INTERSECT/EXCEPT");
    Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message))
}

/// The entry of the first query of a tree of set operations.
fn first_entry(mut node: &Node) -> SqlResult<i32> {
    loop {
        match node {
            Node::RangeTblRef(r) => return Ok(r.rtindex),
            Node::SetOperationStmt(op) => node = op.larg.as_ref().ok_or_else(missing_side)?,
            _ => return Err(SqlError::internal("unexpected node in a set operation")),
        }
    }
}

/// The columns of the query of an entry.
fn entry_list<'p>(p: &'p ParseState<'_>, rtindex: i32) -> SqlResult<&'p [Node]> {
    let query = p.top.entry(rtindex)?.subquery.as_deref();
    let query =
        query.ok_or_else(|| SqlError::internal("a side of a set operation has no query"))?;
    Ok(&query.target_list)
}

pub(super) fn transform_set_operation(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut stmt: SelectStmt,
) -> SqlResult<Query> {
    let into = leftmost(&stmt).into_clause.as_deref();
    refuse_into(p, into, "SELECT ... INTO is not allowed here")?;
    // These are of the whole; what is left is only the operation.
    let sort = std::mem::take(&mut stmt.sort_clause);
    let (offset, count) = (stmt.limit_offset.take(), stmt.limit_count.take());
    refuse_locking(&stmt.locking_clause)?;
    let with = stmt.with_clause.take();
    let option = stmt.limit_option;
    let mut query = start(s, p, CmdType::CmdSelect, with)?;
    let (tree, _) = transform_tree(s, p, stmt, true)?;
    let Node::SetOperationStmt(operation) = &tree else {
        return Err(SqlError::internal("a set operation is not one"));
    };
    let first = first_entry(&tree)?;
    let types = list_types(&operation.col_types, &operation.col_typmods, &operation.col_collations);
    let shown: Vec<TargetEntry> = shown_columns(entry_list(p, first)?).cloned().collect();
    let mut list = Vec::with_capacity(types.len());
    let mut join = JoinColumns::default();
    for (column, is) in shown.into_iter().zip(&types) {
        let var = Var {
            varno: first,
            varattno: column.resno,
            vartype: is.oid,
            vartypmod: is.modifier,
            varcollid: is.collation,
            varnosyn: first as u32,
            varattnosyn: column.resno,
            location: column.expr.as_ref().map_or(-1, expr_location),
            ..Var::default()
        };
        join.names.push(Node::String(column.resname.clone().unwrap_or_default()));
        join.columns.push(NsColumn {
            varno: first,
            attno: column.resno,
            type_oid: is.oid,
            typmod: is.modifier,
            collation: is.collation,
            varno_syn: first as u32,
            attno_syn: column.resno,
            ..NsColumn::default()
        });
        join.vars.push(var.clone().into());
        let (expr, resname) = (Some(var.into()), column.resname);
        list.push(TargetEntry { expr, resno: p.take_resno(), resname, ..TargetEntry::default() });
    }
    // `ORDER BY` sees only the names of the columns: those of an entry that is taken out after it.
    let item = add_join(p, join, None, false)?;
    let around = std::mem::take(&mut p.top.namespace);
    add_item(p, &item, false, false, true);
    let width = list.len();
    let sort = transform_sort(s, p, sort, &mut list, ExprKind::OrderBy, false)?;
    p.top.namespace = around;
    p.top.rtable.pop();
    if let Some(added) = list.get(width) {
        let location = added.expr.as_ref().map_or(-1, expr_location);
        let message = "invalid UNION/INTERSECT/EXCEPT ORDER BY clause";
        let error = p.error(states::FEATURE_NOT_SUPPORTED, message, location);
        return Err(error
            .detail("Only result column names can be used, not expressions or functions.")
            .hint(
                "Add the expression/function to every SELECT, or move the UNION into a FROM clause.",
            ));
    }
    query.limit_offset = transform_limit(s, p, offset, ExprKind::Offset, "OFFSET", option)?;
    query.limit_count = transform_limit(s, p, count, ExprKind::Limit, "LIMIT", option)?;
    query.limit_option = option;
    query.target_list = columns(list);
    query.sort_clause = nodes(sort);
    query.set_operations = Some(tree);
    found(p, &mut query, None);
    assign_query_collations(s, p, &mut query)?;
    if p.top.has_aggs {
        check_aggregates(s, p, &mut query)?;
    }
    finish(p, &mut query);
    Ok(query)
}

/// How a set operation compares a column of a type. `require_hash` is for a recursive one, which only hashes.
pub fn set_operation_clause(
    s: &mut Session,
    oid: Oid,
    require_hash: bool,
) -> SqlResult<SortGroupClause> {
    let found = sort_group_operators(s, oid, false, true)?;
    // Whether a row can be hashed is known when it runs.
    let row = matches!(oid, t::RECORDOID | t::RECORDARRAYOID);
    Ok(SortGroupClause {
        eqop: found.equal,
        sortop: found.less,
        hashable: found.hashable || (require_hash && row),
        ..SortGroupClause::default()
    })
}

/// The columns of a side of a set operation.
struct Side {
    /// The entry of its query; `None` when it is another operation.
    query: Option<i32>,
    columns: Vec<TargetEntry>,
}

impl Side {
    fn expr(&self, n: usize) -> SqlResult<Node> {
        Ok(need(self.columns[n].expr.as_ref())?.clone())
    }

    /// Converts a column to the type of the operation. The conversion is made when it runs, but a constant without a type
    /// is converted here.
    fn convert(
        &self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        n: usize,
        to: Oid,
        context: &str,
    ) -> SqlResult<Node> {
        let expr = self.expr(n)?;
        if expr_type(s, &expr)? != t::UNKNOWNOID {
            return coerce_to_common_type(s, p, expr, to, context);
        }
        if !matches!(expr, Node::Const(_) | Node::Param(_)) {
            return Ok(expr);
        }
        let expr = coerce_to_common_type(s, p, expr, to, context)?;
        if let Some(rtindex) = self.query
            && let Some(query) = p.top.entry_mut(rtindex)?.subquery.as_deref_mut()
        {
            let number = self.columns[n].resno;
            let is = |c: &&mut Node| matches!(c, Node::TargetEntry(c) if c.resno == number);
            if let Some(Node::TargetEntry(column)) = query.target_list.iter_mut().find(is) {
                column.expr = Some(expr.clone());
            }
        }
        Ok(expr)
    }
}

/// The analysis of a tree of set operations. Its queries go to the range table.
fn transform_tree(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: SelectStmt,
    top: bool,
) -> SqlResult<(Node, Side)> {
    s.check_stack()?;
    let message = "INTO is only allowed on first SELECT of UNION/INTERSECT/EXCEPT";
    refuse_into(p, stmt.into_clause.as_deref(), message)?;
    refuse_locking(&stmt.locking_clause)?;
    let is_query = stmt.op == SetOperation::SetopNone
        || !stmt.sort_clause.is_empty()
        || stmt.limit_offset.is_some()
        || stmt.limit_count.is_some()
        || stmt.with_clause.is_some();
    if is_query {
        return transform_side(s, p, stmt);
    }
    let SelectStmt { op, all, larg, rarg, .. } = stmt;
    let context = match op {
        SetOperation::SetopUnion => "UNION",
        SetOperation::SetopIntersect => "INTERSECT",
        _ => "EXCEPT",
    };
    let around = p.outer.last().map(|level| &level.ctes);
    let recursive = p
        .top
        .parent_cte
        .and_then(|n| around.and_then(|ctes| ctes.get(n)))
        .is_some_and(|cte| cte.cterecursive);
    let (larg, left) = transform_tree(s, p, *larg.ok_or_else(missing_side)?, false)?;
    if top && recursive {
        // The recursive part needs the columns of the query, which are those of this one.
        set_recursive_columns(s, p, &larg, &left)?;
    }
    let (rarg, right) = transform_tree(s, p, *rarg.ok_or_else(missing_side)?, false)?;
    let mut made = SetOperationStmt { op, all, ..SetOperationStmt::default() };
    let columns = join_columns(s, p, &mut made, (&left, &right), context, recursive)?;
    made.larg = Some(larg);
    made.rarg = Some(rarg);
    Ok((made.into(), Side { query: None, columns }))
}

fn transform_side(
    s: &mut Session,
    p: &mut ParseState<'_>,
    stmt: SelectStmt,
) -> SqlResult<(Node, Side)> {
    let query = Node::from(sub_analyze(s, p, stmt.into(), None, false, false)?);
    // In a rule the names of the old and the new row are there, but a side cannot use them.
    if !p.top.namespace.is_empty() && contain_vars_of_level(&query, 0) {
        let message = "UNION/INTERSECT/EXCEPT member statement cannot refer to other relations of same query level";
        let location = locate_var_of_level(&query, 0);
        return Err(p.error(states::INVALID_COLUMN_REFERENCE, message, location));
    }
    let Node::Query(query) = query else { return Err(missing_side()) };
    let columns = shown_columns(&query.target_list).cloned().collect();
    let item = add_subquery(s, p, *query, None, false, false)?;
    let node = RangeTblRef { rtindex: item.rtindex }.into();
    Ok((node, Side { query: Some(item.rtindex), columns }))
}

/// Finds the types of the columns of a set operation and how they are compared.
fn join_columns(
    s: &mut Session,
    p: &mut ParseState<'_>,
    made: &mut SetOperationStmt,
    (left, right): (&Side, &Side),
    context: &str,
    recursive: bool,
) -> SqlResult<Vec<TargetEntry>> {
    if left.columns.len() != right.columns.len() {
        let message = format!("each {context} query must have the same number of columns");
        let exprs = right.columns.iter().filter_map(|c| c.expr.as_ref());
        let location = exprs.map(expr_location).find(|l| *l >= 0).unwrap_or(-1);
        return Err(p.error(states::SYNTAX_ERROR, message, location));
    }
    let keeps_all = made.op == SetOperation::SetopUnion && made.all;
    let mut columns = Vec::with_capacity(left.columns.len());
    for n in 0..left.columns.len() {
        let written = [left.expr(n)?, right.expr(n)?];
        let (oid, best) = select_common_type(s, p, &written, context)?;
        let location = expr_location(&written[best]);
        let mut both =
            [left.convert(s, p, n, oid, context)?, right.convert(s, p, n, oid, context)?];
        let modifier = select_common_typmod(s, &both, oid)?;
        let collation = select_common_collation(s, p, &mut both, keeps_all)?;
        let is = Typed { oid, modifier, collation };
        made.col_types.push(Node::OidItem(is.oid));
        made.col_typmods.push(Node::IntItem(is.modifier));
        made.col_collations.push(Node::OidItem(is.collation));
        if !keeps_all {
            let clause = set_operation_clause(s, oid, recursive);
            made.group_clauses.push(clause.map_err(|e| p.called_at(e, location))?.into());
        }
        // Only its type is of use for the operation around.
        let value = SetToDefault {
            type_id: is.oid,
            type_mod: is.modifier,
            collation: is.collation,
            location,
        };
        columns.push(TargetEntry { expr: Some(value.into()), ..TargetEntry::default() });
    }
    Ok(columns)
}

fn set_recursive_columns(
    s: &mut Session,
    p: &mut ParseState<'_>,
    larg: &Node,
    left: &Side,
) -> SqlResult<()> {
    let first = shown_columns(entry_list(p, first_entry(larg)?)?);
    let column = |(from, named): (&TargetEntry, &TargetEntry)| TargetEntry {
        expr: from.expr.clone(),
        resname: named.resname.clone(),
        ..TargetEntry::default()
    };
    let columns: Vec<TargetEntry> = left.columns.iter().zip(first).map(column).collect();
    let place = p.top.parent_cte.unwrap_or_default();
    let lost = || SqlError::internal("a recursive query has no place in its WITH");
    let mut cte = p.level(1).and_then(|l| l.ctes.get(place)).cloned().ok_or_else(lost)?;
    cte::set_columns(s, p, &mut cte, &columns)?;
    *p.level_mut(1)?.ctes.get_mut(place).ok_or_else(lost)? = cte;
    Ok(())
}
