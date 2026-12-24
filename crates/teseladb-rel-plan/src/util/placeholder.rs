//! Translated from optimizer/util/placeholder.c of the reference (see NOTICE): the expressions that have to be worked out
//! under an outer join, and where that is.

use std::rc::Rc;

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{FromExpr, Node, PlaceHolderVar, Query};

use super::cost::cost_qual_eval;
use super::expr::{expr_type, expr_typmod};
use super::var::{pull_var_clause, pull_varnos};
use super::walk::{Mutate, Walk, mutate, mutate_children, walk, walk_children, walk_query};
use super::width::{clamp_width_est, type_average_width};
use crate::info::clause::PlaceHolderInfo;
use crate::info::{Planner, RelId, Relids, RootId, Seen, State};
use crate::plan::initsplan::{ALL_VARS, add_vars_to_targetlist};

/// `find_placeholder_info`, for one that was seen already.
pub fn find<'a>(
    st: &'a State,
    root: RootId,
    phv: &PlaceHolderVar,
) -> SqlResult<&'a PlaceHolderInfo> {
    st.placeholder(root, phv.phid)
        .ok_or_else(|| SqlError::internal("too late to create a new PlaceHolderInfo"))
}

/// `find_placeholder_info`: the place in the list of the level of a placeholder, that is added if it is new.
pub fn find_or_make(p: &mut Planner<'_>, root: RootId, phv: &PlaceHolderVar) -> SqlResult<usize> {
    let known = p.st[root].placeholder_list.iter().position(|i| i.ph_var.phid == phv.phid);
    if let Some(place) = known {
        return Ok(place);
    }
    if p.st[root].placeholders_frozen {
        return Err(SqlError::internal("too late to create a new PlaceHolderInfo"));
    }
    let expr = phv.phexpr.clone().unwrap_or_default();
    let used = pull_varnos(Some(&Seen { st: p.st, root }), &expr)?;
    let mut ph_eval_at = used.intersect(&phv.phrels);
    // Without columns of its own it can wait until its whole join is done.
    if ph_eval_at.is_empty() {
        ph_eval_at = phv.phrels.clone();
    }
    let (of, typmod) = (expr_type(p.s, &expr)?, expr_typmod(p.s, &expr)?);
    let info = PlaceHolderInfo {
        ph_var: PlaceHolderVar { phnullingrels: Relids::new(), ..phv.clone() },
        ph_eval_at,
        ph_lateral: used.difference(&phv.phrels),
        ph_needed: Relids::new(),
        ph_width: type_average_width(p.s, of, typmod)?,
    };
    let place = p.st[root].placeholder_list.len();
    p.st[root].placeholder_list.push(info);
    find_in_expr(p, root, &expr)?;
    Ok(place)
}

/// `find_placeholders_in_jointree`: adds to the list those of the conditions of the `FROM`.
pub fn find_in_jointree(p: &mut Planner<'_>, root: RootId, from: &FromExpr) -> SqlResult<()> {
    if p.st.glob.last_ph_id == 0 {
        return Ok(());
    }
    find_in_from(p, root, from)
}

fn find_in_from(p: &mut Planner<'_>, root: RootId, from: &FromExpr) -> SqlResult<()> {
    for node in &from.fromlist {
        find_in_tree(p, root, node)?;
    }
    from.quals.as_ref().map_or(Ok(()), |quals| find_in_expr(p, root, quals))
}

fn find_in_tree(p: &mut Planner<'_>, root: RootId, node: &Node) -> SqlResult<()> {
    match node {
        Node::RangeTblRef(_) => Ok(()),
        Node::FromExpr(from) => find_in_from(p, root, from),
        Node::JoinExpr(join) => {
            for side in join.larg.iter().chain(&join.rarg) {
                find_in_tree(p, root, side)?;
            }
            join.quals.as_ref().map_or(Ok(()), |quals| find_in_expr(p, root, quals))
        }
        other => Err(SqlError::internal(format!("unrecognized node type: {}", other.tag()))),
    }
}

fn find_in_expr(p: &mut Planner<'_>, root: RootId, expr: &Node) -> SqlResult<()> {
    for node in pull_var_clause(expr, ALL_VARS)? {
        if let Node::PlaceHolderVar(phv) = node {
            find_or_make(p, root, &phv)?;
        }
    }
    Ok(())
}

/// `fix_placeholder_input_needed_levels`: the columns of a placeholder have to arrive where it is worked out.
pub fn fix_input_levels(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    for place in 0..p.st[root].placeholder_list.len() {
        let info = &p.st[root].placeholder_list[place];
        let needed = info.ph_eval_at.clone();
        let vars = pull_var_clause(info.ph_var.phexpr.as_ref().unwrap_or(&Node::Null), ALL_VARS)?;
        add_vars_to_targetlist(p, root, &vars, &needed)?;
    }
    Ok(())
}

/// `add_placeholders_to_base_rels`: a scan gives those of its relation alone that are needed above it.
pub fn add_to_base_rels(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    for info in p.st[root].placeholder_list.clone() {
        if let Some(relid) = info.ph_eval_at.single()
            && !info.ph_needed.is_subset(&info.ph_eval_at)
        {
            let rel = p.st[root].base_rel(relid as i32)?;
            Rc::make_mut(&mut p.st[rel].reltarget).exprs.push(info.ph_var.into());
        }
    }
    Ok(())
}

/// `add_placeholders_to_joinrel`: a join gives those that can be worked out in it and in none of its sides.
pub fn add_to_joinrel(
    p: &mut Planner<'_>,
    root: RootId,
    joinrel: RelId,
    sides: (RelId, RelId),
) -> SqlResult<()> {
    let relids = p.st[joinrel].relids.clone();
    let mut width = i64::from(p.st[joinrel].reltarget.width);
    for info in p.st[root].placeholder_list.clone() {
        if !info.ph_eval_at.is_subset(&relids) {
            continue;
        }
        let in_side = |rel: RelId| info.ph_eval_at.is_subset(&p.st[rel].relids);
        if !info.ph_needed.is_subset(&relids) && !in_side(sides.0) && !in_side(sides.1) {
            let expr = info.ph_var.phexpr.clone().unwrap_or_default();
            let cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), [&expr])?;
            let target = Rc::make_mut(&mut p.st[joinrel].reltarget);
            target.exprs.push(info.ph_var.into());
            target.cost.startup += cost.startup;
            target.cost.per_tuple += cost.per_tuple;
            width += i64::from(info.ph_width);
        }
        let rel = &mut p.st[joinrel];
        rel.direct_lateral_relids = rel.direct_lateral_relids.union(&info.ph_lateral);
    }
    Rc::make_mut(&mut p.st[joinrel].reltarget).width = clamp_width_est(width);
    Ok(())
}

/// `contain_placeholder_references_to`: whether an expression has a placeholder of a part of the query where a relation is.
pub fn has_reference_to(st: &State, node: &Node, relid: i32) -> SqlResult<bool> {
    struct References(usize, u32);
    impl Walk for References {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::PlaceHolderVar(phv) if phv.phlevelsup == self.1 => {
                    Ok(phv.phrels.contains(self.0))
                }
                node => walk_children(node, self),
            }
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            self.1 += 1;
            let found = walk_query(query, self, 0);
            self.1 -= 1;
            found
        }
    }
    if st.glob.last_ph_id == 0 {
        return Ok(false);
    }
    walk(node, &mut References(relid as usize, 0))
}

/// `get_placeholder_nulling_relids`: the outer joins that can make null what a placeholder needs.
pub fn nulling_relids(st: &State, root: RootId, info: &PlaceHolderInfo) -> Relids {
    let rels = info.ph_eval_at.iter().filter_map(|r| st[root].base_rel_opt(r as i32));
    let all = rels.fold(Relids::new(), |all, rel| all.union(&st[rel].nulling_relids));
    all.difference(&info.ph_eval_at)
}

/// `strip_noop_phvs`: an expression without the placeholders no outer join makes null.
pub fn strip_noop(node: &mut Node) -> SqlResult<()> {
    struct Strip;
    impl Mutate for Strip {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            while let Node::PlaceHolderVar(phv) = node {
                if !phv.phnullingrels.is_empty() {
                    break;
                }
                *node = phv.phexpr.take().unwrap_or_default();
            }
            mutate_children(node, self)
        }
    }
    mutate(node, &mut Strip)
}
