//! Translated from `convert_EXISTS_to_ANY` of optimizer/plan/subselect.c of the reference (see NOTICE): `EXISTS` over what is
//! equal to something outside is a search of that something among the rows.

use teseladb_rel_core::ids::pg_type::BOOLOID;
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::{Node, OpExpr, Query, TargetEntry};

use super::params::new_exec_param;
use super::subplans::is_hash_operator;
use crate::info::{Planner, Root, RootId};
use crate::prep::qual::canonicalize_qual;
use crate::util::catalog::commutator;
use crate::util::clauses::{contain_subplans, contain_volatile_functions};
use crate::util::const_fold::eval_const_expressions;
use crate::util::expr::{expr_collation, expr_type, expr_typmod};
use crate::util::make::{ands_explicit, ands_implicit};
use crate::util::manip::increment_levels;
use crate::util::var::contain_vars_of_level;
use crate::util::walk::{Walk, walk, walk_children, walk_query};

/// `contain_aggs_of_level`.
fn contain_aggs_of_level(node: &Node, level: u32) -> SqlResult<bool> {
    struct Find(u32);
    impl Walk for Find {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::Aggref(e) if e.agglevelsup == self.0 => Ok(true),
                Node::GroupingFunc(e) if e.agglevelsup == self.0 => Ok(true),
                node => walk_children(node, self),
            }
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            self.0 += 1;
            let found = walk_query(query, self, 0);
            self.0 -= 1;
            found
        }
    }
    walk(node, &mut Find(level))
}

fn any(nodes: &[Node], is: impl Fn(&Node) -> SqlResult<bool>) -> SqlResult<bool> {
    for node in nodes {
        if is(node)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A comparison of something outside with something of the subquery.
struct Match {
    outer: Node,
    inner: Node,
    operator: Oid,
    collation: Oid,
}

/// The comparisons of a condition with what is outside, with the outer side on the left, and the rest of it. `None` when it
/// cannot be told apart.
fn split(p: &mut Planner<'_>, quals: Vec<Node>) -> SqlResult<Option<(Vec<Match>, Vec<Node>)>> {
    let (mut matches, mut rest) = (Vec::new(), Vec::new());
    for qual in quals {
        if let Node::OpExpr(op) = &qual
            && is_hash_operator(p, op)?
            && let [left, right] = &op.args[..]
        {
            let is_left = contain_vars_of_level(left, 1)?;
            if is_left || contain_vars_of_level(right, 1)? {
                let mut operator = op.opno;
                let (mut outer, mut inner) = (left.clone(), right.clone());
                if !is_left {
                    operator = commutator(p.s, op.opno)?;
                    let turned = OpExpr { opno: operator, ..(**op).clone() };
                    if !operator.is_valid() || !is_hash_operator(p, &turned)? {
                        return Ok(None);
                    }
                    std::mem::swap(&mut outer, &mut inner);
                }
                matches.push(Match { outer, inner, operator, collation: op.inputcollid });
                continue;
            }
        }
        rest.push(qual);
    }
    Ok(Some((matches, rest)))
}

/// The query with what is compared as its columns, the comparison, and the parameters that stand for them in it. `None` when it
/// cannot be done.
pub(super) fn exists_to_any(
    p: &mut Planner<'_>,
    root: RootId,
    mut query: Query,
) -> SqlResult<Option<(Query, Node, Vec<i32>)>> {
    let quals = query.jointree.as_mut().and_then(|from| from.quals.take());
    let whole = Node::Query(Box::new(query));
    // Only the condition can use what is outside.
    if contain_vars_of_level(&whole, 1)? {
        return Ok(None);
    }
    let Node::Query(query) = whole else { return Ok(None) };
    let mut query = *query;
    let Some(quals) = quals else { return Ok(None) };
    if contain_volatile_functions(p.s, &quals)? {
        return Ok(None);
    }
    // Only to fold its constants, as it will be done when the query is planned.
    let level = Root { parse: query.clone(), wt_param_id: -1, ..Root::default() };
    let subroot = p.st.add_root(level);
    let params = p.st.glob.bound_params.clone();
    let quals = eval_const_expressions(p.s, Some(&mut p.st.view(subroot)), params.as_ref(), quals)?;
    let quals = ands_implicit(Some(canonicalize_qual(p.s, quals, false)?));
    let Some((mut matches, rest)) = split(p, quals)? else { return Ok(None) };
    if matches.is_empty() {
        return Ok(None);
    }
    let inner: Vec<Node> = matches.iter().map(|m| m.inner.clone()).collect();
    let is_outside = |node: &Node| contain_vars_of_level(node, 1);
    if any(&rest, is_outside)? || any(&inner, is_outside)? {
        return Ok(None);
    }
    let is_agg = |node: &Node| contain_aggs_of_level(node, 1);
    if p.st[root].parse.has_aggs && (any(&rest, is_agg)? || any(&inner, is_agg)?) {
        return Ok(None);
    }
    for one in &mut matches {
        if contain_vars_of_level(&one.outer, 0)? || contain_subplans(&one.outer)? {
            return Ok(None);
        }
        increment_levels(&mut one.outer, -1, 1)?;
    }
    if !rest.is_empty() {
        query.jointree.get_or_insert_default().quals = Some(ands_explicit(rest));
    }
    let (mut tests, mut ids) = (Vec::new(), Vec::new());
    for (i, one) in matches.into_iter().enumerate() {
        let (of, typmod) = (expr_type(p.s, &one.inner)?, expr_typmod(p.s, &one.inner)?);
        let param = new_exec_param(p.st, of, typmod, expr_collation(&one.inner)?);
        ids.push(param.paramid);
        let column =
            TargetEntry { expr: Some(one.inner), resno: i as i16 + 1, ..TargetEntry::default() };
        query.target_list.push(column.into());
        let test = OpExpr {
            opno: one.operator,
            opresulttype: BOOLOID,
            inputcollid: one.collation,
            args: vec![one.outer, param.into()],
            location: -1,
            ..OpExpr::default()
        };
        tests.push(test.into());
    }
    Ok(Some((query, ands_explicit(tests), ids)))
}
