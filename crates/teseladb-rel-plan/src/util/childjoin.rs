//! Translated from optimizer/util/relnode.c of the reference (see NOTICE): the joins whose rows are in partitions, as those of
//! their sides, and the relation of each of these partitions.

use std::rc::Rc;

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::partition::PARTITION_STRATEGY_HASH;
use teseladb_rel_nodes::{AppendRelInfo, CoalesceExpr, JoinType, Node, RTEKind};

use super::appendinfo::{adjust_all, adjust_rinfo, child_relids};
use super::catalog::op_strict;
use super::expr::{expr_collation, expr_type};
use super::manip::remove_nulling_relids;
use super::opfamily::{merge_families, op_in_family};
use super::relnode::NO_SECURITY;
use super::typcache::{HASH_EQUAL, opfamily_member};
use crate::foreign;
use crate::info::clause::SpecialJoinInfo;
use crate::info::rel::{PartKeys, RelKind, RelOptInfo};
use crate::info::target::PathTarget;
use crate::info::{Planner, RelId, Relids, RinfoId, RootId};
use crate::path::cost::pgs;
use crate::path::cost_join::{is_outer_join, join_size};
use crate::path::ec_join::exprs_known_equal;
use crate::path::equivclass::add_child_join_equivalences;
use crate::path::merge_keys::has_useful_keys;
use crate::plan::deconstruct::two_args;

/// `build_child_join_rel`: the join of a partition of each side, as a partition of the join of both.
pub fn build_child_join_rel(
    p: &mut Planner<'_>,
    root: RootId,
    (outer, inner): (RelId, RelId),
    parent: RelId,
    (sj, restrictlist): (&SpecialJoinInfo, &[RinfoId]),
    infos: &[Rc<AppendRelInfo>],
) -> SqlResult<RelId> {
    let of = p.st[parent].clone();
    let top = of.top_parent.unwrap_or(parent);
    let exprs = adjust_all(p, root, infos, &of.reltarget.exprs)?;
    let mut joininfo = Vec::with_capacity(of.joininfo.len());
    for rinfo in &of.joininfo {
        joininfo.push(adjust_rinfo(p, root, infos, *rinfo)?);
    }
    let rel = RelOptInfo {
        kind: RelKind::OtherJoin,
        relids: child_relids(&of.relids, infos),
        consider_startup: p.st[root].tuple_fraction > 0.0,
        consider_parallel: of.consider_parallel,
        pgs_mask: p.st.glob.default_pgs_mask,
        reltarget: Rc::new(PathTarget { exprs, ..(*of.reltarget).clone() }),
        direct_lateral_relids: of.direct_lateral_relids,
        lateral_relids: of.lateral_relids,
        rtekind: RTEKind::RteJoin,
        rel_parallel_workers: -1,
        baserestrict_min_security: NO_SECURITY,
        joininfo,
        has_eclass_joins: of.has_eclass_joins,
        parent: Some(parent),
        top_parent: Some(top),
        top_parent_relids: p.st[top].relids.clone(),
        ..RelOptInfo::default()
    };
    let relids = rel.relids.clone();
    let rel = p.st.add_rel(rel);
    foreign::set_join(p, rel, (outer, inner));
    let rows = (p.st[outer].rows, p.st[inner].rows);
    p.st[rel].rows = join_size(p, root, (rel, outer, inner), rows, sj, restrictlist)?;
    set_join_partitions(p, root, rel, (outer, inner), sj.jointype, restrictlist)?;
    let r = &mut p.st[root];
    r.join_rels.push(rel);
    r.join_rel_by_relids.insert(relids, rel);
    if of.has_eclass_joins || has_useful_keys(p.st, root, parent) {
        add_child_join_equivalences(p, root, infos, parent, rel)?;
    }
    Ok(rel)
}

/// `build_joinrel_partition_info`: whether the rows of a join are in partitions as those of its sides, and by what.
pub fn set_join_partitions(
    p: &mut Planner<'_>,
    root: RootId,
    joinrel: RelId,
    (outer, inner): (RelId, RelId),
    jointype: JoinType,
    restrictlist: &[RinfoId],
) -> SqlResult<()> {
    if p.st[joinrel].pgs_mask & pgs::CONSIDER_PARTITIONWISE == 0 {
        return Ok(());
    }
    let keys = |rel: RelId| {
        let rel = &p.st[rel];
        rel.part_keys.clone().filter(|_| rel.consider_partitionwise_join)
    };
    let (Some(left), Some(right)) = (keys(outer), keys(inner)) else { return Ok(()) };
    if !left.is_alike(&right)
        || !joins_keys(p, root, joinrel, (outer, inner), (&left, &right), jointype, restrictlist)?
    {
        return Ok(());
    }
    let made = keys_of_join(p, &left, &right, jointype)?;
    p.st[joinrel].part_keys = Some(Rc::new(made));
    p.st[joinrel].consider_partitionwise_join = true;
    Ok(())
}

/// `have_partkey_equi_join`: whether two rows only join when all the columns of their keys are equal.
fn joins_keys(
    p: &mut Planner<'_>,
    root: RootId,
    joinrel: RelId,
    (rel1, rel2): (RelId, RelId),
    (keys1, keys2): (&PartKeys, &PartKeys),
    jointype: JoinType,
    restrictlist: &[RinfoId],
) -> SqlResult<bool> {
    let columns = &keys1.key.columns;
    let by_hash = keys1.key.strategy == PARTITION_STRATEGY_HASH;
    let mut known = vec![false; columns.len()];
    let relids = p.st[joinrel].relids.clone();
    let (left, right) = (p.st[rel1].relids.clone(), p.st[rel2].relids.clone());
    let outer_joins = p.st[root].outer_join_rels.clone();
    for rinfo in restrictlist.iter().copied() {
        let r = &p.st[rinfo];
        if (is_outer_join(jointype) && r.is_pushed_down_in(&relids))
            || !r.can_join
            || (r.mergeopfamilies.is_empty() && !r.hashjoinoperator.is_valid())
        {
            continue;
        }
        let Some((op, a, b)) = two_args(&r.clause) else { continue };
        let (mut expr1, mut expr2) =
            if r.left_relids.is_subset(&left) && r.right_relids.is_subset(&right) {
                (a.clone(), b.clone())
            } else if r.left_relids.is_subset(&right) && r.right_relids.is_subset(&left) {
                (b.clone(), a.clone())
            } else {
                continue;
            };
        let (opno, collation) = (op.opno, op.inputcollid);
        let (hash_op, families) = (r.hashjoinoperator, r.mergeopfamilies.clone());
        let is_strict = op_strict(p.s, opno)?;
        if is_strict {
            // The nulls an outer join makes join nothing.
            for (expr, relids) in [(&mut expr1, &left), (&mut expr2, &right)] {
                if relids.overlaps(&outer_joins) {
                    remove_nulling_relids(expr, &outer_joins, &Relids::new())?;
                }
            }
        }
        let Some(at) = keys1.column_of(&expr1, is_strict) else { continue };
        if keys2.column_of(&expr2, is_strict) != Some(at) || known[at] {
            continue;
        }
        if columns[at].collation != collation {
            return Ok(false);
        }
        let family = columns[at].family;
        let agrees = if by_hash {
            hash_op.is_valid() && op_in_family(p.s, hash_op, family)?
        } else {
            families.contains(&family)
        };
        if agrees {
            known[at] = true;
            if known.iter().all(|known| *known) {
                return Ok(true);
            }
        }
    }
    // A condition both sides look at already, as a column equal to a constant, joins them too.
    for (at, column) in columns.iter().enumerate().filter(|(at, _)| !known[*at]) {
        let family = if by_hash {
            let of = column.input_type;
            let op = opfamily_member(p.s, column.family, of, of, HASH_EQUAL)?;
            let families = if op.is_valid() { merge_families(p.s, op)? } else { Vec::new() };
            let Some(family) = families.first() else { return Ok(false) };
            *family
        } else {
            column.family
        };
        if !are_equal(p, root, (&keys1.exprs[at], &keys2.exprs[at]), column.collation, family)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether some expression of one list is equal to some of the other.
fn are_equal(
    p: &Planner<'_>,
    root: RootId,
    (left, right): (&[Node], &[Node]),
    collation: Oid,
    family: Oid,
) -> SqlResult<bool> {
    for a in left {
        if expr_collation(a)? == collation
            && right.iter().any(|b| exprs_known_equal(p.st, root, a, b, family))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

impl PartKeys {
    /// Whether two tables are partitioned by the same kinds of columns in the same way: `find_partition_scheme`.
    pub fn is_alike(&self, other: &PartKeys) -> bool {
        let (a, b) = (&self.key, &other.key);
        a.strategy == b.strategy
            && a.columns.len() == b.columns.len()
            && a.columns.iter().zip(&b.columns).all(|(a, b)| {
                (a.family, a.input_type, a.collation) == (b.family, b.input_type, b.collation)
            })
    }

    /// `match_expr_to_partition_keys`: the column of the key an expression is.
    fn column_of(&self, mut expr: &Node, is_strict: bool) -> Option<usize> {
        while let Node::RelabelType(relabel) = expr {
            expr = relabel.arg.as_ref()?;
        }
        (0..self.exprs.len()).find(|at| {
            self.exprs[*at].contains(expr) || (is_strict && self.nullable[*at].contains(expr))
        })
    }
}

/// `set_joinrel_partition_key_exprs`.
fn keys_of_join(
    p: &mut Planner<'_>,
    outer: &PartKeys,
    inner: &PartKeys,
    jointype: JoinType,
) -> SqlResult<PartKeys> {
    let (mut exprs, mut nullable) = (Vec::new(), Vec::new());
    for at in 0..outer.exprs.len() {
        let (left, left_null) = (&outer.exprs[at], &outer.nullable[at]);
        let (right, right_null) = (&inner.exprs[at], &inner.nullable[at]);
        let (all, nulls) = match jointype {
            JoinType::JoinInner => {
                ([&left[..], right].concat(), [&left_null[..], right_null].concat())
            }
            JoinType::JoinSemi | JoinType::JoinAnti => (left.clone(), left_null.clone()),
            JoinType::JoinLeft => (left.clone(), [&right[..], left_null, right_null].concat()),
            JoinType::JoinFull => {
                let mut nulls = [&left[..], right, left_null, right_null].concat();
                // The column `USING` gives of both.
                for a in left.iter().chain(left_null) {
                    for b in right.iter().chain(right_null) {
                        nulls.push(either(p, a, b)?);
                    }
                }
                (Vec::new(), nulls)
            }
            other => {
                return Err(SqlError::internal(format!("unrecognized join type: {other:?}")));
            }
        };
        exprs.push(all);
        nullable.push(nulls);
    }
    Ok(PartKeys { key: outer.key.clone(), exprs, nullable })
}

fn either(p: &mut Planner<'_>, a: &Node, b: &Node) -> SqlResult<Node> {
    Ok(CoalesceExpr {
        coalescetype: expr_type(p.s, a)?,
        coalescecollid: expr_collation(a)?,
        args: vec![a.clone(), b.clone()],
        location: -1,
    }
    .into())
}
