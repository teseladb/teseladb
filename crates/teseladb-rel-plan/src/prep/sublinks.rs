//! Translated from `pull_up_sublinks` of optimizer/prep/prepjointree.c and the conversions of optimizer/plan/subselect.c of the
//! reference (see NOTICE): `IN` and `EXISTS` over a subquery are joins.

use teseladb_rel_catalog::lsyscache::op_is_safe_index_member;
use teseladb_rel_core::ids::pg_type::INT8OID;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    Alias, BoolExprType, CmdType, FromExpr, JoinExpr, JoinType, Node, ParamKind, Query, RTEKind,
    RangeTblEntry, RangeTblRef, SubLink, SubLinkType, Var,
};

use super::jointree::unknown;
use crate::info::{Planner, Relids, Root, RootId, Seen};
use crate::plan::planner::{preprocess_relations, replace_empty_jointree};
use crate::util::clauses::contain_volatile_functions;
use crate::util::const_fold::eval_const_expressions;
use crate::util::expr::{expr_collation, expr_type, expr_typmod};
use crate::util::flatten::{flatten_join_alias_vars, query_outputs_are_not_nullable};
use crate::util::make::{and_clause, args_of};
use crate::util::manip::{increment_levels, offset_var_nodes};
use crate::util::nonnull::expr_is_nonnullable;
use crate::util::replace::combine_range_tables;
use crate::util::saop::make_saop_expr;
use crate::util::var::{contain_vars_of_level, pull_varnos, pull_varnos_of_level};
use crate::util::walk::{Mutate, mutate, mutate_children};

/// `pull_up_sublinks`.
pub fn pull_up_sublinks(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let from = p.st[root].parse.jointree.take().unwrap_or_default();
    let (node, _) = in_jointree(p, root, Node::FromExpr(from))?;
    p.st[root].parse.jointree = Some(match node {
        Node::FromExpr(from) => from,
        node => Box::new(FromExpr { fromlist: vec![node], quals: None }),
    });
    Ok(())
}

/// A place of the tree where a join can go over what there is, and the relations that are there.
struct Link<'a>(&'a mut Node, &'a Relids);

/// Puts a part of the tree where the joins over it have left its place.
fn fill(mut link: &mut Node, node: Node) {
    while let Node::JoinExpr(join) = link {
        link = join.larg.get_or_insert_default();
    }
    *link = node;
}

/// `pull_up_sublinks_jointree_recurse`: the new part of the tree and its relations, without those that come in.
fn in_jointree(p: &mut Planner<'_>, root: RootId, node: Node) -> SqlResult<(Node, Relids)> {
    p.s.check_stack()?;
    match node {
        Node::Null => Ok((node, Relids::new())),
        Node::RangeTblRef(rel) => {
            let relids = Relids::singleton(rel.rtindex as usize);
            Ok((Node::RangeTblRef(rel), relids))
        }
        Node::FromExpr(mut from) => {
            let mut relids = Relids::new();
            for node in &mut from.fromlist {
                let (new, own) = in_jointree(p, root, std::mem::take(node))?;
                *node = new;
                relids = relids.union(&own);
            }
            let mut link = Node::Null;
            if let Some(quals) = from.quals.take() {
                from.quals = in_qual(p, root, quals, Link(&mut link, &relids), None)?;
            }
            fill(&mut link, Node::FromExpr(from));
            Ok((link, relids))
        }
        Node::JoinExpr(mut join) => {
            let (left, left_relids) = in_jointree(p, root, join.larg.take().unwrap_or_default())?;
            let (right, right_relids) = in_jointree(p, root, join.rarg.take().unwrap_or_default())?;
            (join.larg, join.rarg) = (Some(left), Some(right));
            let mut relids = left_relids.union(&right_relids);
            let mut link = Node::Null;
            if let Some(quals) = join.quals.take() {
                // A condition of an outer join only looks at its inner side, so the join goes there.
                join.quals = match join.jointype {
                    JoinType::JoinInner => in_qual(p, root, quals, Link(&mut link, &relids), None)?,
                    JoinType::JoinLeft => {
                        let side = join.rarg.get_or_insert_default();
                        in_qual(p, root, quals, Link(side, &right_relids), None)?
                    }
                    JoinType::JoinRight => {
                        let side = join.larg.get_or_insert_default();
                        in_qual(p, root, quals, Link(side, &left_relids), None)?
                    }
                    JoinType::JoinFull => Some(quals),
                    other => {
                        let message = format!("unrecognized join type: {}", other as i32);
                        return Err(SqlError::internal(message));
                    }
                };
            }
            if join.rtindex != 0 {
                relids.insert(join.rtindex as usize);
            }
            fill(&mut link, Node::JoinExpr(join));
            Ok((link, relids))
        }
        other => Err(unknown(&other)),
    }
}

/// `pull_up_sublinks_qual_recurse`: the condition without what is now a join, that goes in one of the places.
fn in_qual(
    p: &mut Planner<'_>,
    root: RootId,
    node: Node,
    first: Link<'_>,
    mut second: Option<Link<'_>>,
) -> SqlResult<Option<Node>> {
    p.s.check_stack()?;
    let (link, under_not) = match &node {
        Node::SubLink(link) => (&**link, false),
        Node::BoolExpr(e) => match (&e.boolop, &e.args[..]) {
            (BoolExprType::NotExpr, [Node::SubLink(link)]) => (&**link, true),
            (BoolExprType::AndExpr, args) => {
                let mut kept = Vec::new();
                for arg in args {
                    let one = Link(&mut *first.0, first.1);
                    let two = second.as_mut().map(|link| Link(&mut *link.0, link.1));
                    kept.extend(in_qual(p, root, arg.clone(), one, two)?);
                }
                return Ok(match kept.len() {
                    0 | 1 => kept.pop(),
                    _ => Some(and_clause(kept)),
                });
            }
            _ => return Ok(Some(node)),
        },
        _ => return Ok(Some(node)),
    };
    if link.sub_link_type == SubLinkType::AnySublink
        && !under_not
        && let Some(array) = values_to_any(p, root, link)?
    {
        return Ok(Some(array));
    }
    let mut places = vec![Link(first.0, first.1)];
    places.extend(second.map(|link| Link(link.0, link.1)));
    for place in places {
        let join = match link.sub_link_type {
            SubLinkType::AnySublink => any_to_join(p, root, link, under_not, place.1)?,
            SubLinkType::ExistsSublink => exists_to_join(p, root, link, under_not, place.1)?,
            _ => None,
        };
        let Some(mut join) = join else { continue };
        let mut outer = std::mem::take(place.0);
        let inner = join.rarg.take().unwrap_or_default();
        let (mut inner, inner_relids) = in_jointree(p, root, inner)?;
        if let Some(quals) = join.quals.take() {
            // Under a NOT a join over the outer side would take rows out.
            let over_inner = Link(&mut inner, &inner_relids);
            join.quals = if under_not {
                in_qual(p, root, quals, over_inner, None)?
            } else {
                in_qual(p, root, quals, Link(&mut outer, place.1), Some(over_inner))?
            };
        }
        (join.larg, join.rarg) = (Some(outer), Some(inner));
        *place.0 = join.into();
        return Ok(None);
    }
    Ok(Some(node))
}

/// `generate_subquery_vars`: the columns a subquery gives.
pub fn subquery_vars(p: &mut Planner<'_>, targets: &[Node], varno: i32) -> SqlResult<Vec<Node>> {
    let mut vars = Vec::with_capacity(targets.len());
    for node in targets {
        let Node::TargetEntry(entry) = node else { continue };
        if entry.resjunk {
            continue;
        }
        let expr = entry.expr.as_ref().unwrap_or(&Node::Null);
        vars.push(
            Var {
                varno,
                varattno: entry.resno,
                vartype: expr_type(p.s, expr)?,
                vartypmod: expr_typmod(p.s, expr)?,
                varcollid: expr_collation(expr)?,
                varnosyn: varno as u32,
                varattnosyn: entry.resno,
                location: -1,
                ..Var::default()
            }
            .into(),
        );
    }
    Ok(vars)
}

/// `convert_testexpr`: puts expressions in the place of the columns of a subquery in the condition over it.
pub fn convert_testexpr(node: &mut Node, exprs: &[Node]) -> SqlResult<()> {
    struct Convert<'a>(&'a [Node]);
    impl Mutate for Convert<'_> {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            match node {
                Node::Param(param) if param.paramkind == ParamKind::ParamSublink => {
                    let place = usize::try_from(param.paramid - 1).ok();
                    let expr = place.and_then(|place| self.0.get(place)).ok_or_else(|| {
                        let message = format!("unexpected PARAM_SUBLINK ID: {}", param.paramid);
                        SqlError::internal(message)
                    })?;
                    *node = expr.clone();
                    Ok(())
                }
                // Its own subqueries have others.
                Node::SubLink(_) => Ok(()),
                node => mutate_children(node, self),
            }
        }
    }
    mutate(node, &mut Convert(exprs))
}

/// The query of a subquery in an expression.
pub fn query_of(link: &SubLink) -> SqlResult<&Query> {
    match &link.subselect {
        Some(Node::Query(query)) => Ok(query),
        _ => Err(SqlError::internal("subquery is bogus")),
    }
}

/// `convert_VALUES_to_ANY`: `x IN (VALUES …)` with constants is a comparison with an array.
fn values_to_any(p: &mut Planner<'_>, root: RootId, link: &SubLink) -> SqlResult<Option<Node>> {
    let values = query_of(link)?;
    let Some(Node::OpExpr(op)) = &link.testexpr else { return Ok(None) };
    let ([left, right], [Node::RangeTblEntry(rte)]) = (&op.args[..], &values.rtable[..]) else {
        return Ok(None);
    };
    if values.target_list.len() > 1
        || values.limit_count.is_some()
        || values.limit_offset.is_some()
        || !values.sort_clause.is_empty()
        || rte.rtekind != RTEKind::RteValues
        || rte.values_lists.len() < 2
    {
        return Ok(None);
    }
    for row in &rte.values_lists {
        if contain_volatile_functions(p.s, row)? {
            return Ok(None);
        }
    }
    let params = p.st.glob.bound_params.clone();
    let mut exprs = Vec::with_capacity(rte.values_lists.len());
    for row in &rte.values_lists {
        let Node::List(row) = row else { return Ok(None) };
        let mut value = right.clone();
        convert_testexpr(&mut value, &row[..row.len().min(1)])?;
        let value =
            eval_const_expressions(p.s, Some(&mut p.st.view(root)), params.as_ref(), value)?;
        if !matches!(value, Node::Const(_)) {
            return Ok(None);
        }
        exprs.push(value);
    }
    let Some(Node::OidItem(collation)) = rte.colcollations.first() else { return Ok(None) };
    let of = expr_type(p.s, right)?;
    let collations = (*collation, op.inputcollid);
    let array = make_saop_expr(p.s, op.opno, left.clone(), of, collations, exprs)?;
    Ok(array.map(Node::from))
}

/// `convert_ANY_sublink_to_join`.
fn any_to_join(
    p: &mut Planner<'_>,
    root: RootId,
    link: &SubLink,
    under_not: bool,
    available: &Relids,
) -> SqlResult<Option<JoinExpr>> {
    let query = query_of(link)?;
    // With a null `NOT IN` is not true nor false, which an antijoin does not know.
    if under_not
        && (!is_testexpr_not_nullable(p, root, link)?
            || !query_outputs_are_not_nullable(p.s, query)?)
    {
        return Ok(None);
    }
    let whole = Node::Query(Box::new(query.clone()));
    let outside = pull_varnos_of_level(None, &whole, 1)?;
    let mut test = link.testexpr.clone().unwrap_or_default();
    let upper = pull_varnos(Some(&Seen { st: p.st, root }), &test)?;
    if !outside.is_subset(available)
        || upper.is_empty()
        || !upper.is_subset(available)
        || contain_volatile_functions(p.s, &test)?
    {
        return Ok(None);
    }
    let names = query.target_list.iter().filter_map(|node| match node {
        Node::TargetEntry(entry) if !entry.resjunk => {
            Some(Node::String(entry.resname.clone().unwrap_or_default()))
        }
        _ => None,
    });
    let name = Alias { aliasname: Some("unnamed_subquery".into()), colnames: names.collect() };
    let rte = RangeTblEntry {
        rtekind: RTEKind::RteSubquery,
        subquery: Some(Box::new(query.clone())),
        eref: Some(Box::new(name)),
        lateral: !outside.is_empty(),
        ..RangeTblEntry::default()
    };
    p.st[root].parse.rtable.push(rte.into());
    let rtindex = p.st[root].parse.rtable.len() as i32;
    let vars = subquery_vars(p, &query.target_list, rtindex)?;
    convert_testexpr(&mut test, &vars)?;
    Ok(Some(join_of(p, root, under_not, RangeTblRef { rtindex }.into(), test)))
}

fn join_of(
    p: &mut Planner<'_>,
    root: RootId,
    under_not: bool,
    inner: Node,
    quals: Node,
) -> JoinExpr {
    let mut join = JoinExpr {
        jointype: JoinType::JoinSemi,
        rarg: Some(inner),
        quals: Some(quals),
        ..JoinExpr::default()
    };
    if under_not {
        join.jointype = JoinType::JoinAnti;
        // `add_antijoin_rte`: it makes null the columns of the inner side, so it needs a number.
        let name = Alias { aliasname: Some("*ANTI*".into()), ..Alias::default() };
        let rte = RangeTblEntry {
            rtekind: RTEKind::RteJoin,
            jointype: JoinType::JoinAnti,
            eref: Some(Box::new(name)),
            ..RangeTblEntry::default()
        };
        p.st[root].parse.rtable.push(rte.into());
        join.rtindex = p.st[root].parse.rtable.len() as i32;
    }
    join
}

/// `sublink_testexpr_is_not_nullable`: whether no comparison with the subquery can give a null because of the outer side.
fn is_testexpr_not_nullable(p: &mut Planner<'_>, root: RootId, link: &SubLink) -> SqlResult<bool> {
    let Some(test) = &link.testexpr else { return Ok(false) };
    let either = args_of(test, BoolExprType::AndExpr).or(args_of(test, BoolExprType::OrExpr));
    let (mut outer, mut inner) = (Vec::new(), Vec::new());
    if let Node::RowCompareExpr(row) = test {
        for op in &row.opnos {
            let Node::OidItem(op) = op else { return Ok(false) };
            if !op_is_safe_index_member(p.s, *op)? {
                return Ok(false);
            }
        }
        outer.extend(row.largs.clone());
        inner.extend(row.rargs.clone());
    } else {
        for node in either.unwrap_or(std::slice::from_ref(test)) {
            let Node::OpExpr(op) = node else { return Ok(false) };
            let [left, right] = &op.args[..] else { return Ok(false) };
            if !op_is_safe_index_member(p.s, op.opno)? {
                return Ok(false);
            }
            outer.push(left.clone());
            inner.push(right.clone());
        }
    }
    for mut expr in &inner {
        while let Node::RelabelType(relabel) = expr {
            expr = relabel.arg.as_ref().unwrap_or(&Node::Null);
        }
        if !matches!(expr, Node::Param(param) if param.paramkind == ParamKind::ParamSublink) {
            return Ok(false);
        }
    }
    let whole = p.st[root].parse.clone();
    for mut expr in outer {
        flatten_join_alias_vars(p.s, Some(&mut p.st.view(root)), &whole, &mut expr)?;
        if !expr_is_nonnullable(p.s, Some(&mut p.st.view(root)), &expr)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `convert_EXISTS_sublink_to_join`.
fn exists_to_join(
    p: &mut Planner<'_>,
    root: RootId,
    link: &SubLink,
    under_not: bool,
    available: &Relids,
) -> SqlResult<Option<JoinExpr>> {
    let mut query = query_of(link)?.clone();
    if !query.cte_list.is_empty() || !simplify_exists(p, root, &mut query)? {
        return Ok(None);
    }
    let quals = query.jointree.as_mut().and_then(|from| from.quals.take());
    // Only the condition can use the outer relations, and it has to.
    let mut whole = Node::Query(Box::new(query));
    let Some(mut quals) = quals else { return Ok(None) };
    if contain_vars_of_level(&whole, 1)?
        || !contain_vars_of_level(&quals, 1)?
        || contain_volatile_functions(p.s, &quals)?
    {
        return Ok(None);
    }
    if let Node::Query(query) = whole {
        let mut query = *query;
        query.jointree.get_or_insert_default().quals = Some(quals);
        let subroot = p.st.add_root(Root { parse: query, wt_param_id: -1, ..Root::default() });
        preprocess_relations(p, subroot)?;
        let mut query = std::mem::take(&mut p.st[subroot].parse);
        quals = query.jointree.as_mut().and_then(|from| from.quals.take()).unwrap_or_default();
        replace_empty_jointree(&mut query);
        whole = Node::Query(Box::new(query));
    }
    let offset = p.st[root].parse.rtable.len();
    for node in [&mut whole, &mut quals] {
        offset_var_nodes(node, offset as i32, 0)?;
        increment_levels(node, -1, 1)?;
    }
    let varnos = pull_varnos(Some(&Seen { st: p.st, root }), &quals)?;
    if varnos.iter().any(|varno| varno <= offset && !available.contains(varno)) {
        return Ok(None);
    }
    let Node::Query(mut query) = whole else { return Ok(None) };
    combine_range_tables(&mut p.st[root].parse, query.rtable, query.rteperminfos);
    let mut from = query.jointree.take().unwrap_or_default();
    let inner = match from.fromlist.len() {
        1 => from.fromlist.pop().unwrap_or_default(),
        _ => Node::FromExpr(from),
    };
    Ok(Some(join_of(p, root, under_not, inner, quals)))
}

/// `simplify_EXISTS_query`: takes out what does not change whether there are rows. False when the query is not a simple one.
pub fn simplify_exists(p: &mut Planner<'_>, root: RootId, query: &mut Query) -> SqlResult<bool> {
    if query.command_type != CmdType::CmdSelect
        || query.set_operations.is_some()
        || query.has_aggs
        || !query.grouping_sets.is_empty()
        || query.has_window_funcs
        || query.has_target_sr_fs
        || query.has_modifying_cte
        || query.having_qual.is_some()
        || query.limit_offset.is_some()
        || !query.row_marks.is_empty()
    {
        return Ok(false);
    }
    if let Some(limit) = query.limit_count.take() {
        let params = p.st.glob.bound_params.clone();
        let limit =
            eval_const_expressions(p.s, Some(&mut p.st.view(root)), params.as_ref(), limit)?;
        // A limit of one or more, or without a number, does not matter.
        let is_none = match &limit {
            Node::Const(c) if c.consttype == INT8OID => {
                c.constvalue.as_ref().map(|v| v.as_i64()).transpose()?.is_some_and(|n| n <= 0)
            }
            _ => true,
        };
        if is_none {
            query.limit_count = Some(limit);
            return Ok(false);
        }
    }
    query.target_list = Vec::new();
    query.group_clause = Vec::new();
    query.window_clause = Vec::new();
    query.distinct_clause = Vec::new();
    query.sort_clause = Vec::new();
    query.has_distinct_on = false;
    if query.has_group_rte {
        for node in &mut query.rtable {
            if let Node::RangeTblEntry(rte) = node
                && rte.rtekind == RTEKind::RteGroup
            {
                rte.rtekind = RTEKind::RteResult;
                rte.groupexprs = Vec::new();
                break;
            }
        }
        query.has_group_rte = false;
    }
    Ok(true)
}
