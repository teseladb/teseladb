//! Translated from rewrite/rewriteSearchCycle.c of the reference (see NOTICE): `SEARCH` and `CYCLE` of a recursive query,
//! as the columns of the way to each row.

use teseladb_rel_core::functions::{F_ARRAY_CAT, F_INT8INC};
use teseladb_rel_core::ids::pg_operator::RECORD_EQ_OP;
use teseladb_rel_core::ids::pg_type::{BOOLOID, INT8OID, RECORDARRAYOID, RECORDOID};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::Typed;
use teseladb_rel_nodes::{
    Alias, ArrayExpr, CTECycleClause, CaseExpr, CaseWhen, CmdType, CoercionForm, CommonTableExpr,
    Const, FieldSelect, FromExpr, Node, OpExpr, Query, RTEKind, RangeTblEntry, RangeTblRef,
    RowExpr, ScalarArrayOpExpr, SetOperationStmt, TargetEntry, Var,
};

use super::manip::{entry, entry_mut, increment_levels, inner_query};
use crate::analyze::build::{func_expr, int4_const};
use crate::analyze::relation::list_types;
use crate::analyze::statement::set_operation_clause;

const RECORD: Typed = Typed { oid: RECORDOID, modifier: -1, collation: Oid::INVALID };
const RECORDS: Typed = Typed { oid: RECORDARRAYOID, modifier: -1, collation: Oid::INVALID };

fn column(varno: i32, number: usize, is: Typed) -> Node {
    let varattno = i16::try_from(number).unwrap_or(i16::MAX);
    Var {
        varno,
        varattno,
        vartype: is.oid,
        vartypmod: is.modifier,
        varcollid: is.collation,
        varnosyn: varno as u32,
        varattnosyn: varattno,
        location: -1,
        ..Var::default()
    }
    .into()
}

/// Puts one more column in the row of a query.
fn push(query: &mut Query, expr: Node, name: &Option<String>) {
    let resno = i16::try_from(query.target_list.len() + 1).unwrap_or(i16::MAX);
    let column =
        TargetEntry { expr: Some(expr), resno, resname: name.clone(), ..TargetEntry::default() };
    query.target_list.push(column.into());
}

/// An array with one row.
fn array_of(row: RowExpr) -> Node {
    ArrayExpr {
        array_typeid: RECORDARRAYOID,
        element_typeid: RECORDOID,
        elements: vec![row.into()],
        location: -1,
        ..ArrayExpr::default()
    }
    .into()
}

/// The way there is with one more row.
fn longer(row: RowExpr, way: usize) -> Node {
    let args = vec![column(1, way, RECORDS), array_of(row)];
    func_expr(F_ARRAY_CAT, RECORDARRAYOID, args, CoercionForm::CoerceExplicitCall).into()
}

fn name_node(name: &Option<String>) -> Node {
    Node::string(name.as_deref().unwrap_or_default())
}

/// The types of the mark of a cycle.
fn mark_of(cycle: &CTECycleClause) -> Typed {
    Typed {
        oid: cycle.cycle_mark_type,
        modifier: cycle.cycle_mark_typmod,
        collation: cycle.cycle_mark_collation,
    }
}

/// The columns the clauses add: their names, their types and their numbers.
struct Added {
    columns: Vec<(Option<String>, Typed)>,
    search: usize,
    mark: usize,
    way: usize,
}

/// The query around one of the two of a recursive one, with the columns of the `WITH` and where they come from.
fn around(cte: &CommonTableExpr, inner: Query, name: &str, names: Vec<Node>) -> SqlResult<Query> {
    let types = list_types(&cte.ctecoltypes, &cte.ctecoltypmods, &cte.ctecolcollations);
    let mut list = Vec::with_capacity(types.len());
    for (n, is) in types.into_iter().enumerate() {
        let Some(Node::TargetEntry(from)) = inner.target_list.get(n) else {
            return Err(SqlError::internal("a recursive query lacks a column"));
        };
        list.push(TargetEntry {
            expr: Some(column(1, n + 1, is)),
            resno: i16::try_from(n + 1).unwrap_or(i16::MAX),
            resname: cte.ctecolnames.get(n).and_then(Node::as_string).map(str::to_owned),
            resorigtbl: from.resorigtbl,
            resorigcol: from.resorigcol,
            ..TargetEntry::default()
        });
    }
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteSubquery,
        eref: Some(Box::new(Alias { aliasname: Some(name.to_owned()), colnames: names })),
        subquery: Some(Box::new(inner)),
        in_from_cl: true,
        ..RangeTblEntry::default()
    };
    let from = FromExpr { fromlist: vec![RangeTblRef { rtindex: 1 }.into()], quals: None };
    Ok(Query {
        command_type: CmdType::CmdSelect,
        can_set_tag: true,
        rtable: vec![entry.into()],
        jointree: Some(Box::new(from)),
        target_list: list.into_iter().map(Node::from).collect(),
        ..Query::default()
    })
}

/// The row with some columns of a query of `WITH`.
fn row_of(cte: &CommonTableExpr, names: &[Node]) -> RowExpr {
    let types = list_types(&cte.ctecoltypes, &cte.ctecoltypmods, &cte.ctecolcollations);
    let mut row = RowExpr {
        row_typeid: RECORDOID,
        row_format: CoercionForm::CoerceImplicitCast,
        location: -1,
        ..RowExpr::default()
    };
    for name in names {
        if let Some(n) = cte.ctecolnames.iter().position(|own| own == name)
            && let Some(is) = types.get(n)
        {
            row.args.push(column(1, n + 1, *is));
            row.colnames.push(name.clone());
        }
    }
    row
}

fn unexpected(what: &str) -> SqlError {
    SqlError::internal(format!("a recursive query has no {what}"))
}

/// The entries of the two queries of a recursive one.
fn sides(query: &mut Query) -> SqlResult<(&mut SetOperationStmt, i32, i32)> {
    let Some(Node::SetOperationStmt(union)) = &mut query.set_operations else {
        return Err(unexpected("UNION"));
    };
    match (&union.larg, &union.rarg) {
        (Some(Node::RangeTblRef(left)), Some(Node::RangeTblRef(right))) => {
            let (left, right) = (left.rtindex, right.rtindex);
            Ok((union, left, right))
        }
        _ => Err(unexpected("two sides")),
    }
}

/// Changes a query of `WITH` with `SEARCH` or `CYCLE` for one that gives their columns itself.
pub(super) fn expand_search_and_cycle(s: &mut Session, cte: &mut CommonTableExpr) -> SqlResult<()> {
    let (search, cycle) = (cte.search_clause.clone(), cte.cycle_clause.clone());
    let mut added = Added { columns: Vec::new(), search: 0, mark: 0, way: 0 };
    let count = cte.ctecolnames.len();
    if let Some(search) = &search {
        let is = if search.search_breadth_first { RECORD } else { RECORDS };
        added.columns.push((search.search_seq_column.clone(), is));
        added.search = count + 1;
    }
    if let Some(cycle) = &cycle {
        added.mark = count + added.columns.len() + 1;
        added.way = added.mark + 1;
        added.columns.push((cycle.cycle_mark_column.clone(), mark_of(cycle)));
        added.columns.push((cycle.cycle_path_column.clone(), RECORDS));
    }
    let new_names: Vec<Node> = added.columns.iter().map(|(name, _)| name_node(name)).collect();
    let names = [cte.ctecolnames.clone(), new_names.clone()].concat();
    let mut query = std::mem::take(inner_query(&mut cte.ctequery)?);
    let (_, left, right) = sides(&mut query)?;
    let first = first_side(cte, &mut query, left)?;
    let second = second_side(cte, &mut query, right, &added, names.clone())?;
    for (rti, side) in [(left, first), (right, second)] {
        let of = entry_mut(&mut query, rti)?;
        of.subquery = Some(Box::new(side));
        if let Some(eref) = &mut of.eref {
            eref.colnames.extend(new_names.iter().cloned());
        }
    }
    let (union, ..) = sides(&mut query)?;
    for (_, is) in &added.columns {
        union.col_types.push(Node::OidItem(is.oid));
        union.col_typmods.push(Node::IntItem(is.modifier));
        union.col_collations.push(Node::OidItem(is.collation));
        if !union.all {
            union.group_clauses.push(set_operation_clause(s, is.oid, true)?.into());
        }
    }
    for (n, (name, is)) in added.columns.iter().enumerate() {
        push(&mut query, column(1, count + n + 1, *is), name);
        cte.ctecoltypes.push(Node::OidItem(is.oid));
        cte.ctecoltypmods.push(Node::IntItem(is.modifier));
        cte.ctecolcollations.push(Node::OidItem(is.collation));
    }
    cte.ctecolnames = names;
    cte.ctequery = Some(query.into());
    Ok(())
}

/// The query of a side, one level further inside.
fn side_query(query: &mut Query, rti: i32) -> SqlResult<Query> {
    let mut inner =
        entry_mut(query, rti)?.subquery.take().ok_or_else(|| unexpected("query in a side"))?;
    increment_levels(&mut inner, 1, 0)?;
    Ok(*inner)
}

/// The depth of a row, which goes first in `BREADTH FIRST`.
fn with_depth(mut row: RowExpr, depth: Node) -> RowExpr {
    row.args.insert(0, depth);
    row.colnames.insert(0, Node::string("*DEPTH*"));
    row
}

/// The first rows: each one starts its way.
fn first_side(cte: &CommonTableExpr, query: &mut Query, rti: i32) -> SqlResult<Query> {
    let inner = side_query(query, rti)?;
    let mut made = around(cte, inner, "*TLOCRN*", cte.ctecolnames.clone())?;
    if let Some(search) = &cte.search_clause {
        let row = row_of(cte, &search.search_col_list);
        let expr = if search.search_breadth_first {
            let zero = Const {
                consttype: INT8OID,
                constlen: 8,
                constvalue: Some(0i64.into()),
                ..int4_const(0)
            };
            with_depth(row, zero.into()).into()
        } else {
            array_of(row)
        };
        push(&mut made, expr, &search.search_seq_column);
    }
    if let Some(cycle) = &cte.cycle_clause {
        let default = cycle.cycle_mark_default.clone().unwrap_or(Node::Null);
        push(&mut made, default, &cycle.cycle_mark_column);
        let row = row_of(cte, &cycle.cycle_col_list);
        push(&mut made, array_of(row), &cycle.cycle_path_column);
    }
    Ok(made)
}

/// The rows that come from others: each one goes on with the way of the other, unless it closed a cycle.
fn second_side(
    cte: &CommonTableExpr,
    query: &mut Query,
    rti: i32,
    added: &Added,
    names: Vec<Node>,
) -> SqlResult<Query> {
    let name = cte.ctename.as_deref().unwrap_or_default();
    let side = entry(query, rti)?.subquery.as_ref();
    let is_own = |node: &Node| {
        matches!(node, Node::RangeTblEntry(e) if e.rtekind == RTEKind::RteCte
            && e.ctename.as_deref() == Some(name) && e.ctelevelsup == 2)
    };
    let own = side.and_then(|q| q.rtable.iter().position(is_own)).ok_or_else(|| {
        let message = format!(
            "with a SEARCH or CYCLE clause, the recursive reference to WITH query \"{name}\" must be at the top level of its right-hand SELECT"
        );
        SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
    })?;
    let mut inner = side_query(query, rti)?;
    let count = cte.ctecolnames.len();
    for (n, (name, is)) in added.columns.iter().enumerate() {
        push(&mut inner, column(own as i32 + 1, count + n + 1, *is), name);
    }
    let mut made = around(cte, inner, "*TROCRN*", names)?;
    if let Some(search) = &cte.search_clause {
        let row = row_of(cte, &search.search_col_list);
        let expr = if search.search_breadth_first {
            let depth = FieldSelect {
                arg: Some(column(1, added.search, RECORD)),
                fieldnum: 1,
                resulttype: INT8OID,
                resulttypmod: -1,
                ..FieldSelect::default()
            };
            let call = CoercionForm::CoerceExplicitCall;
            with_depth(row, func_expr(F_INT8INC, INT8OID, vec![depth.into()], call).into()).into()
        } else {
            longer(row, added.search)
        };
        push(&mut made, expr, &search.search_seq_column);
    }
    if let Some(cycle) = &cte.cycle_clause {
        let is = mark_of(cycle);
        let value = cycle.cycle_mark_value.clone();
        let goes_on = OpExpr {
            opno: cycle.cycle_mark_neop,
            opresulttype: BOOLOID,
            inputcollid: is.collation,
            args: vec![column(1, added.mark, is), value.clone().unwrap_or(Node::Null)],
            location: -1,
            ..OpExpr::default()
        };
        if let Some(from) = &mut made.jointree {
            from.quals = Some(goes_on.into());
        }
        let row = row_of(cte, &cycle.cycle_col_list);
        let is_there = ScalarArrayOpExpr {
            opno: Oid(RECORD_EQ_OP as u32),
            use_or: true,
            args: vec![row.clone().into(), column(1, added.way, RECORDS)],
            location: -1,
            ..ScalarArrayOpExpr::default()
        };
        let when = CaseWhen { expr: Some(is_there.into()), result: value, location: -1 };
        let mark = CaseExpr {
            casetype: is.oid,
            casecollid: is.collation,
            args: vec![when.into()],
            defresult: cycle.cycle_mark_default.clone(),
            location: -1,
            ..CaseExpr::default()
        };
        push(&mut made, mark.into(), &cycle.cycle_mark_column);
        push(&mut made, longer(row, added.way), &cycle.cycle_path_column);
    }
    Ok(made)
}
