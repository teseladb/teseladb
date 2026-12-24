//! Translated from optimizer/plan/initsplan.c of the reference (see NOTICE): what each outer join and each semijoin allows,
//! and the references to the sides of a `LATERAL`.

use teseladb_rel_core::states;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{JoinType, Node, RTEKind};

use super::deconstruct::{lock_name, two_args};
use super::initsplan::add_vars_to_targetlist;
use crate::info::clause::SpecialJoinInfo;
use crate::info::rel::RelKind;
use crate::info::{Planner, Relids, RootId, Seen};
use crate::path::equivclass::canonical;
use crate::util::catalog::commutator;
use crate::util::clauses::contain_volatile_functions;
use crate::util::expr::expr_type;
use crate::util::manip::increment_levels;
use crate::util::nonnull::find_nonnullable_rels;
use crate::util::opfamily::{can_hash, can_merge, merge_families};
use crate::util::placeholder::{find, has_reference_to};
use crate::util::var::{pull_varnos, pull_vars_of_level};

fn varnos(p: &Planner<'_>, root: RootId, nodes: &[Node]) -> SqlResult<Relids> {
    let seen = Seen { st: p.st, root };
    nodes.iter().try_fold(Relids::new(), |all, n| Ok(all.union(&pull_varnos(Some(&seen), n)?)))
}

fn add_whole(set: &mut Relids, of: &SpecialJoinInfo) {
    *set = set.union(&of.syn_lefthand).union(&of.syn_righthand);
    if of.ojrelid != 0 {
        set.insert(of.ojrelid as usize);
    }
}

/// `make_outerjoininfo`: what a join that is not an inner one needs on each side, from the relations of its left, its right
/// and those that inner joins below it have.
pub fn make_outerjoininfo(
    p: &mut Planner<'_>,
    root: RootId,
    (left, right, inner): (&Relids, &Relids, &Relids),
    (jointype, ojrelid): (JoinType, i32),
    clause: &[Node],
) -> SqlResult<SpecialJoinInfo> {
    let full = jointype == JoinType::JoinFull;
    for mark in &p.st[root].parse.row_marks {
        let Node::RowMarkClause(mark) = mark else { continue };
        let rti = mark.rti as usize;
        if right.contains(rti) || (full && left.contains(rti)) {
            let message = format!(
                "{} cannot be applied to the nullable side of an outer join",
                lock_name(mark.strength)
            );
            return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message));
        }
    }
    let mut sj = SpecialJoinInfo {
        syn_lefthand: left.clone(),
        syn_righthand: right.clone(),
        jointype,
        ojrelid,
        ..SpecialJoinInfo::default()
    };
    compute_semijoin_info(p, root, &mut sj, clause)?;
    if full {
        (sj.min_lefthand, sj.min_righthand) = (left.clone(), right.clone());
        return Ok(sj);
    }
    let clause_relids = varnos(p, root, clause)?;
    let strict = find_nonnullable_rels(p.s, clause)?.intersect(&clause_relids);
    sj.lhs_strict = strict.overlaps(left);
    let mut min_left = clause_relids.intersect(left);
    let mut min_right = clause_relids.union(inner).intersect(right);
    let anti = matches!(jointype, JoinType::JoinSemi | JoinType::JoinAnti);
    let others = p.st[root].join_info_list.clone();
    for id in &others {
        let other = p.st[*id].clone();
        let ojrelid = other.ojrelid as usize;
        if other.jointype == JoinType::JoinFull {
            // Nothing goes into it.
            let touches =
                |s: &Relids| s.overlaps(&other.syn_lefthand) || s.overlaps(&other.syn_righthand);
            if touches(left) {
                add_whole(&mut min_left, &other);
            }
            if touches(right) {
                add_whole(&mut min_right, &other);
            }
            continue;
        }
        let mut unsafe_phvs = false;
        if other.ojrelid != 0 {
            for node in clause {
                unsafe_phvs |= has_reference_to(p.st, node, other.ojrelid)?;
            }
        }
        let both_left = jointype == JoinType::JoinLeft && other.jointype == JoinType::JoinLeft;
        if left.overlaps(&other.syn_righthand) {
            let strict_there = strict.overlaps(&other.min_righthand);
            if clause_relids.overlaps(&other.syn_righthand)
                && (unsafe_phvs || anti || !strict_there)
            {
                add_whole(&mut min_left, &other);
            } else if both_left && strict_there && !clause_relids.overlaps(&other.syn_lefthand) {
                min_left.remove(ojrelid);
                sj.commute_below_l.insert(ojrelid);
            }
        }
        if right.overlaps(&other.syn_righthand) {
            if clause_relids.overlaps(&other.syn_righthand)
                || !clause_relids.overlaps(&other.min_lefthand)
                || unsafe_phvs
                || anti
                || matches!(other.jointype, JoinType::JoinSemi | JoinType::JoinAnti)
                || !other.lhs_strict
            {
                add_whole(&mut min_right, &other);
            } else if both_left && other.lhs_strict {
                min_right.remove(ojrelid);
                sj.commute_below_r.insert(ojrelid);
            }
        }
    }
    for info in &p.st[root].placeholder_list {
        if info.ph_var.phrels.is_subset(right) {
            min_right = min_right.union(&info.ph_eval_at);
        }
    }
    if min_left.is_empty() {
        min_left = left.clone();
    }
    if min_right.is_empty() {
        min_right = right.clone();
    }
    sj.commute_below_l = sj.commute_below_l.difference(&min_left);
    sj.commute_below_r = sj.commute_below_r.difference(&min_right);
    for id in others {
        let other = p.st[id].ojrelid as usize;
        if sj.commute_below_l.contains(other) {
            p.st[id].commute_above_l.insert(ojrelid as usize);
        } else if sj.commute_below_r.contains(other) {
            p.st[id].commute_above_r.insert(ojrelid as usize);
        }
    }
    (sj.min_lefthand, sj.min_righthand) = (min_left, min_right);
    Ok(sj)
}

/// `compute_semijoin_info`: whether the right side of a semijoin can be made to have no repeated rows and then joined as any
/// other.
fn compute_semijoin_info(
    p: &mut Planner<'_>,
    root: RootId,
    sj: &mut SpecialJoinInfo,
    clause: &[Node],
) -> SqlResult<()> {
    if sj.jointype != JoinType::JoinSemi {
        return Ok(());
    }
    let right = sj.syn_righthand.clone();
    let (mut btree, mut hash) = (true, p.s.guc.on("enable_hashagg", true));
    let (mut operators, mut exprs) = (Vec::new(), Vec::new());
    for node in clause {
        let all = varnos(p, root, std::slice::from_ref(node))?;
        let one_side = !all.overlaps(&right) || all.is_subset(&right);
        if one_side {
            if contain_volatile_functions(p.s, node)? {
                return Ok(());
            }
            continue;
        }
        let Some((op, on_left, on_right)) = two_args(node) else { return Ok(()) };
        let of_left = varnos(p, root, std::slice::from_ref(on_left))?;
        let of_right = varnos(p, root, std::slice::from_ref(on_right))?;
        let input = expr_type(p.s, on_left)?;
        let mut opno = op.opno;
        let inside =
            |a: &Relids, b: &Relids| !a.is_empty() && a.is_subset(&right) && !b.overlaps(&right);
        let expr = if inside(&of_right, &of_left) {
            on_right
        } else if inside(&of_left, &of_right) {
            opno = commutator(p.s, opno)?;
            if !opno.is_valid() {
                return Ok(());
            }
            on_left
        } else {
            return Ok(());
        };
        btree = btree && can_merge(p.s, opno, input)? && !merge_families(p.s, opno)?.is_empty();
        hash = hash && can_hash(p.s, opno, input)?;
        if !btree && !hash {
            return Ok(());
        }
        let of = expr_type(p.s, expr)?;
        exprs.push(canonical(p, expr.clone(), of, op.inputcollid)?);
        operators.push(opno);
    }
    for expr in &exprs {
        if contain_volatile_functions(p.s, expr)? {
            return Ok(());
        }
    }
    if !exprs.is_empty() {
        (sj.semi_can_btree, sj.semi_can_hash) = (btree, hash);
        (sj.semi_operators, sj.semi_rhs_exprs) = (operators, exprs);
    }
    Ok(())
}

/// `find_lateral_references`: the columns of other relations each `LATERAL` uses.
pub fn find_lateral_references(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    if !p.st[root].has_lateral_rtes {
        return Ok(());
    }
    for rel in p.st[root].base_rels().collect::<Vec<_>>() {
        let relid = p.st[rel].relid;
        if p.st[rel].kind != RelKind::Base || !p.st[root].rte(relid)?.lateral {
            continue;
        }
        let rte = p.st[root].rte(relid)?;
        let lists = |lists: &[Node]| -> SqlResult<Vec<Node>> {
            let mut all = Vec::new();
            for node in lists {
                all.extend(pull_vars_of_level(node, 0)?);
            }
            Ok(all)
        };
        let mut vars = match rte.rtekind {
            RTEKind::RteRelation => match &rte.tablesample {
                Some(sample) => pull_vars_of_level(&Node::TableSampleClause(sample.clone()), 0)?,
                None => Vec::new(),
            },
            RTEKind::RteSubquery => match &rte.subquery {
                Some(query) => pull_vars_of_level(&Node::Query(query.clone()), 1)?,
                None => Vec::new(),
            },
            RTEKind::RteFunction => lists(&rte.functions)?,
            RTEKind::RteTablefunc => match &rte.tablefunc {
                Some(function) => pull_vars_of_level(&Node::TableFunc(function.clone()), 0)?,
                None => Vec::new(),
            },
            RTEKind::RteValues => lists(&rte.values_lists)?,
            _ => Vec::new(),
        };
        if vars.is_empty() {
            continue;
        }
        for var in &mut vars {
            match var {
                Node::Var(v) => v.varlevelsup = 0,
                Node::PlaceHolderVar(phv) if phv.phlevelsup != 0 => {
                    let up = phv.phlevelsup as i32;
                    increment_levels(var, -up, 0)?;
                }
                _ => {}
            }
        }
        add_vars_to_targetlist(p, root, &vars, &Relids::singleton(relid as usize))?;
        p.st[rel].lateral_vars = vars;
    }
    Ok(())
}

/// `create_lateral_join_info`: which relations each one needs at its left.
pub fn create_lateral_join_info(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    if !p.st[root].has_lateral_rtes {
        return Ok(());
    }
    let of_query = |p: &Planner<'_>| -> Vec<_> {
        let rels = p.st[root].base_rels();
        rels.filter(|r| p.st[*r].kind == RelKind::Base).collect()
    };
    let rels = of_query(p);
    let mut found = false;
    for rel in &rels {
        let mut needs = Relids::new();
        for node in &p.st[*rel].lateral_vars {
            found = true;
            match node {
                Node::Var(v) => _ = needs.insert(v.varno as usize),
                Node::PlaceHolderVar(phv) => {
                    needs = needs.union(&find(p.st, root, phv)?.ph_eval_at);
                }
                _ => {}
            }
        }
        p.st[*rel].direct_lateral_relids = needs.clone();
        p.st[*rel].lateral_relids = needs;
    }
    for info in p.st[root].placeholder_list.clone() {
        if info.ph_lateral.is_empty() {
            continue;
        }
        found = true;
        let needs = info.ph_lateral.intersect(&p.st[root].all_baserels);
        let alone = info.ph_eval_at.single().is_some();
        for relid in info.ph_eval_at.iter() {
            let Some(rel) = p.st[root].base_rel_opt(relid as i32) else { continue };
            let rel = &mut p.st[rel];
            if alone {
                rel.direct_lateral_relids = rel.direct_lateral_relids.union(&needs);
            }
            rel.lateral_relids = rel.lateral_relids.union(&needs);
        }
    }
    if !found {
        p.st[root].has_lateral_rtes = false;
        return Ok(());
    }
    // What one needs, those that need it need too.
    for rel in &rels {
        let (relid, needs) = (p.st[*rel].relid as usize, p.st[*rel].lateral_relids.clone());
        if needs.is_empty() {
            continue;
        }
        for other in &rels {
            if p.st[*other].lateral_relids.contains(relid) {
                p.st[*other].lateral_relids = p.st[*other].lateral_relids.union(&needs);
            }
        }
    }
    for rel in &rels {
        let relid = p.st[*rel].relid as usize;
        for needed in p.st[*rel].lateral_relids.clone().iter() {
            if let Some(other) = p.st[root].base_rel_opt(needed as i32) {
                p.st[other].lateral_referencers.insert(relid);
            }
        }
    }
    Ok(())
}
