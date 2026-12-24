//! Translated from the joins of parser/parse_clause.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{
    A_Expr, A_Expr_Kind, Alias, BoolExpr, BoolExprType, CoalesceExpr, CoercionContext,
    CoercionForm, JoinExpr, JoinType, Node, Var,
};

use super::from::{Item, set_lateral, transform_item};
use super::transform_condition;
use crate::analyze::build::relabel;
use crate::analyze::coerce::{
    Coercion, coerce_to_boolean, coerce_type, select_common_type, select_common_typmod,
};
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::expr::{needed, transform_expr};
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{JoinColumns, add_join, check_conflicts, mark_read};
use crate::analyze::state::{NsColumn, NsItem, ParseState};

fn text(node: &Node) -> &str {
    node.as_string().unwrap_or_default()
}

/// A column of one of the sides as an expression.
fn column_var(p: &ParseState<'_>, column: &NsColumn) -> Var {
    Var { varnullingrels: p.nulling_rels(column.varno, 0), ..column.var() }
}

fn rtindex(node: &Node) -> SqlResult<i32> {
    match node {
        Node::RangeTblRef(r) => Ok(r.rtindex),
        Node::JoinExpr(j) => Ok(j.rtindex),
        _ => Err(SqlError::internal("unrecognized node type in a join")),
    }
}

/// Remembers that an outer join can make the entries of one of its sides null.
fn mark_nulled(p: &mut ParseState<'_>, node: &Node, by: usize) -> SqlResult<()> {
    if let Node::JoinExpr(join) = node {
        for side in [&join.larg, &join.rarg].into_iter().flatten() {
            mark_nulled(p, side, by)?;
        }
    }
    let varno = rtindex(node)? as usize;
    let rels = &mut p.top.nulling_rels;
    if rels.len() < varno {
        rels.resize_with(varno, Default::default);
    }
    rels[varno - 1].insert(by);
    Ok(())
}

/// The place of a column of `USING` in one of the sides.
fn using_column(item: &NsItem, name: &str, side: &str) -> SqlResult<usize> {
    let mut found = item.names.colnames.iter().enumerate().filter(|(_, n)| text(n) == name);
    let Some((place, _)) = found.next() else {
        let message =
            format!("column \"{name}\" specified in USING clause does not exist in {side} table");
        return Err(SqlError::new(states::UNDEFINED_COLUMN, message));
    };
    if found.next().is_some() {
        let message =
            format!("common column name \"{name}\" appears more than once in {side} table");
        return Err(SqlError::new(states::AMBIGUOUS_COLUMN, message));
    }
    Ok(place)
}

/// The condition of `USING`.
fn transform_using(
    s: &mut Session,
    p: &mut ParseState<'_>,
    pairs: Vec<(Var, Var)>,
) -> SqlResult<Node> {
    let mut args = Vec::with_capacity(pairs.len());
    for (left, right) in pairs {
        mark_read(p, &left)?;
        mark_read(p, &right)?;
        let equal = A_Expr {
            kind: A_Expr_Kind::AexprOp,
            name: vec![Node::string("=")],
            lexpr: Some(left.into()),
            rexpr: Some(right.into()),
            location: -1,
            ..A_Expr::default()
        };
        args.push(Node::from(equal));
    }
    let condition = match args.len() {
        1 => args.remove(0),
        _ => BoolExpr { boolop: BoolExprType::AndExpr, args, location: -1 }.into(),
    };
    let condition = transform_expr(s, p, condition, ExprKind::JoinUsing)?;
    coerce_to_boolean(s, p, condition, "JOIN/USING")
}

/// A column that is one for the two sides.
enum Merged {
    Left(Var),
    Right(Var),
    Made(Node),
}

/// One of the sides of a merged column, with the type of both. Whether it is still the column.
fn side(
    s: &mut Session,
    p: &mut ParseState<'_>,
    var: &Var,
    (oid, typmod): (teseladb_rel_core::Oid, i32),
) -> SqlResult<(Node, bool)> {
    let node = Node::from(var.clone());
    if var.vartype != oid {
        let how = Coercion::unwritten(CoercionContext::CoercionImplicit, typmod);
        return Ok((coerce_type(s, p, node, var.vartype, oid, how)?, false));
    }
    if var.vartypmod != typmod {
        let mut made = relabel(node, oid, CoercionForm::CoerceImplicitCast, -1);
        made.resulttypmod = typmod;
        return Ok((made.into(), false));
    }
    Ok((node, true))
}

fn merge(
    s: &mut Session,
    p: &mut ParseState<'_>,
    jointype: JoinType,
    left: Var,
    right: Var,
) -> SqlResult<Merged> {
    let both = [Node::from(left.clone()), Node::from(right.clone())];
    let (oid, _) = select_common_type(s, p, &both, "JOIN/USING")?;
    let typmod = select_common_typmod(s, &both, oid)?;
    let (l, l_same) = side(s, p, &left, (oid, typmod))?;
    let (r, r_same) = side(s, p, &right, (oid, typmod))?;
    let mut made = match jointype {
        JoinType::JoinInner | JoinType::JoinLeft if l_same => return Ok(Merged::Left(left)),
        JoinType::JoinInner | JoinType::JoinRight if r_same => return Ok(Merged::Right(right)),
        JoinType::JoinInner | JoinType::JoinLeft => l,
        JoinType::JoinRight => r,
        _ => {
            let args = vec![l, r];
            CoalesceExpr { coalescetype: oid, args, location: -1, ..CoalesceExpr::default() }.into()
        }
    };
    assign_expr_collations(s, p, &mut made)?;
    Ok(Merged::Made(made))
}

/// Adds the columns of a side that are not in `USING`, and gives the numbers of all of them.
fn remaining(
    p: &ParseState<'_>,
    item: &NsItem,
    used: &[usize],
    join: &mut JoinColumns,
) -> Vec<Node> {
    let mut numbers: Vec<Node> = used.iter().map(|n| Node::IntItem(*n as i32 + 1)).collect();
    for (n, (name, column)) in item.names.colnames.iter().zip(item.columns.iter()).enumerate() {
        // A dropped column has no name.
        if text(name).is_empty() || used.contains(&n) {
            continue;
        }
        numbers.push(Node::IntItem(n as i32 + 1));
        join.names.push(name.clone());
        join.vars.push(column_var(p, column).into());
        join.columns.push(column.clone());
    }
    numbers
}

pub(super) fn transform_join(
    s: &mut Session,
    p: &mut ParseState<'_>,
    mut j: JoinExpr,
) -> SqlResult<Item> {
    let mut left = transform_item(s, p, needed(j.larg.take())?)?;
    // The right side sees the left one from a `LATERAL`, if the join allows it.
    let lateral_ok = matches!(j.jointype, JoinType::JoinInner | JoinType::JoinLeft);
    set_lateral(&mut left.namespace, true, lateral_ok);
    let before = p.top.namespace.len();
    p.top.namespace.extend_from_slice(&left.namespace);
    let right = transform_item(s, p, needed(j.rarg.take())?)?;
    p.top.namespace.truncate(before);
    check_conflicts(p, &left.namespace, &right.namespace)?;
    let mut namespace = left.namespace;
    namespace.extend(right.namespace);
    let (l, r) = (left.top, right.top);
    if j.is_natural {
        let common = |name: &&Node| {
            !text(name).is_empty() && r.names.colnames.iter().any(|n| text(n) == text(name))
        };
        j.using_clause = l.names.colnames.iter().filter(common).cloned().collect();
    }
    if let Some(alias) = &mut j.join_using_alias {
        alias.colnames.clone_from(&j.using_clause);
    }
    let mut join = JoinColumns { jointype: j.jointype, ..JoinColumns::default() };
    let (mut l_used, mut r_used) = (Vec::new(), Vec::new());
    if !j.using_clause.is_empty() {
        let mut pairs = Vec::with_capacity(j.using_clause.len());
        for name in &j.using_clause {
            if join.names.iter().any(|n| text(n) == text(name)) {
                let name = text(name);
                let message =
                    format!("column name \"{name}\" appears more than once in USING clause");
                return Err(SqlError::new(states::DUPLICATE_COLUMN, message));
            }
            let place = using_column(&l, text(name), "left")?;
            l_used.push(place);
            let left = column_var(p, &l.columns[place]);
            let place = using_column(&r, text(name), "right")?;
            r_used.push(place);
            pairs.push((left, column_var(p, &r.columns[place])));
            join.names.push(name.clone());
        }
        j.quals = Some(transform_using(s, p, pairs)?);
    } else if j.quals.is_some() {
        // The condition sees only the two sides.
        set_lateral(&mut namespace, false, true);
        let around = std::mem::replace(&mut p.top.namespace, namespace);
        let quals = transform_condition(s, p, j.quals.take(), ExprKind::JoinOn, "JOIN/ON");
        namespace = std::mem::replace(&mut p.top.namespace, around);
        j.quals = quals?;
    }
    j.rtindex = p.top.rtable.len() as i32 + 1;
    let by = j.rtindex as usize;
    match j.jointype {
        JoinType::JoinInner => {}
        JoinType::JoinLeft => mark_nulled(p, &right.node, by)?,
        JoinType::JoinRight => mark_nulled(p, &left.node, by)?,
        JoinType::JoinFull => {
            mark_nulled(p, &left.node, by)?;
            mark_nulled(p, &right.node, by)?;
        }
        _ => return Err(SqlError::internal("unrecognized join type")),
    }
    join.merged = l_used.len();
    for (l_place, r_place) in l_used.iter().zip(&r_used) {
        let (l_column, r_column) = (&l.columns[*l_place], &r.columns[*r_place]);
        let (l_var, r_var) = (column_var(p, l_column), column_var(p, r_column));
        let (var, column) = match merge(s, p, j.jointype, l_var, r_var)? {
            Merged::Left(var) => (var.into(), l_column.clone()),
            Merged::Right(var) => (var.into(), r_column.clone()),
            Merged::Made(node) => {
                let is = describe(s, &node)?;
                let attno = join.columns.len() as i16 + 1;
                let column = NsColumn {
                    varno: j.rtindex,
                    attno,
                    type_oid: is.oid,
                    typmod: is.modifier,
                    collation: is.collation,
                    varno_syn: j.rtindex as u32,
                    attno_syn: attno,
                    ..NsColumn::default()
                };
                (node, column)
            }
        };
        join.vars.push(var);
        join.columns.push(column);
    }
    join.left = remaining(p, &l, &l_used, &mut join);
    join.right = remaining(p, &r, &r_used, &mut join);
    if j.alias.is_some() {
        for (column, n) in join.columns.iter_mut().zip(1..) {
            column.varno_syn = j.rtindex as u32;
            column.attno_syn = n;
        }
    }
    let using_alias: Option<Alias> = j.join_using_alias.as_deref().cloned();
    join.using_alias.clone_from(&using_alias);
    let mut top = add_join(p, join, j.alias.as_deref().cloned(), true)?;
    let sides = (rtindex(&left.node)?, rtindex(&right.node)?);
    p.top.joins.resize(by, None);
    p.top.joins[by - 1] = Some(sides);
    if let Some(alias) = using_alias {
        let item = NsItem {
            names: Rc::new(alias),
            rtindex: top.rtindex,
            columns: top.columns.clone(),
            rel_visible: true,
            cols_visible: true,
            lateral_ok: true,
            partial: true,
            ..NsItem::default()
        };
        check_conflicts(p, std::slice::from_ref(&item), &namespace)?;
        namespace.push(item);
    }
    if j.alias.is_some() {
        // An alias hides the names of the sides.
        namespace.clear();
    } else {
        namespace.iter_mut().for_each(|item| item.cols_visible = false);
    }
    top.rel_visible = j.alias.is_some();
    top.cols_visible = true;
    top.lateral_only = false;
    top.lateral_ok = true;
    namespace.push(top.clone());
    j.larg = Some(left.node);
    j.rarg = Some(right.node);
    Ok(Item { node: j.into(), top, namespace })
}
