//! Translated from optimizer/util/restrictinfo.c of the reference (see NOTICE): a condition with what is known of it.

use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::{BoolExpr, BoolExprType, Node};

use super::clauses::{contain_leaked_vars, contain_volatile_functions};
use super::cost::{QualCost, cost_qual_eval};
use super::var::pull_varnos;
use crate::info::clause::{OrClause, RestrictInfo};
use crate::info::rel::RelOptInfo;
use crate::info::{Planner, Relids, RinfoId, RootId, Seen, State};

/// Where a condition comes from and where it can go: the arguments of `make_restrictinfo`.
#[derive(Clone, Debug, Default)]
#[allow(missing_docs)]
pub struct RestrictPlace {
    pub is_pushed_down: bool,
    pub has_clone: bool,
    pub is_clone: bool,
    pub pseudoconstant: bool,
    pub security_level: u32,
    /// Those it names, when it is not given.
    pub required_relids: Option<Relids>,
    pub incompatible_relids: Relids,
    pub outer_relids: Relids,
}

/// `make_restrictinfo`.
pub fn make_restrictinfo(
    p: &mut Planner<'_>,
    root: RootId,
    clause: Node,
    place: &RestrictPlace,
) -> SqlResult<RinfoId> {
    if !matches!(&clause, Node::BoolExpr(e) if e.boolop == BoolExprType::OrExpr) {
        return plain(p, root, clause, None, place);
    }
    match sub(p, root, &clause, place)? {
        OrClause::Rinfo(rinfo) => Ok(rinfo),
        orclause => plain(p, root, clause, Some(orclause), place),
    }
}

/// The conditions inside an `OR`, each with what is known of it.
fn sub(
    p: &mut Planner<'_>,
    root: RootId,
    clause: &Node,
    place: &RestrictPlace,
) -> SqlResult<OrClause> {
    p.s.check_stack()?;
    let Node::BoolExpr(e) = clause else {
        return Ok(OrClause::Rinfo(plain(p, root, clause.clone(), None, place)?));
    };
    let BoolExpr { boolop, args, .. } = &**e;
    match boolop {
        BoolExprType::OrExpr => {
            // An arm needs only what it names.
            let within = RestrictPlace { required_relids: None, ..place.clone() };
            let arms: SqlResult<Vec<_>> = args.iter().map(|a| sub(p, root, a, &within)).collect();
            let arms = OrClause::Or(arms?);
            Ok(OrClause::Rinfo(plain(p, root, clause.clone(), Some(arms), place)?))
        }
        BoolExprType::AndExpr => {
            let parts: SqlResult<Vec<_>> = args.iter().map(|a| sub(p, root, a, place)).collect();
            Ok(OrClause::And(parts?))
        }
        BoolExprType::NotExpr => Ok(OrClause::Rinfo(plain(p, root, clause.clone(), None, place)?)),
    }
}

/// `make_plain_restrictinfo`.
pub(crate) fn plain(
    p: &mut Planner<'_>,
    root: RootId,
    clause: Node,
    orclause: Option<OrClause>,
    place: &RestrictPlace,
) -> SqlResult<RinfoId> {
    let leakproof = place.security_level > 0 && !contain_leaked_vars(p.s, &clause)?;
    let seen = Seen { st: p.st, root };
    let (left_relids, right_relids, clause_relids) = match &clause {
        Node::OpExpr(e) if e.args.len() == 2 => {
            let left = pull_varnos(Some(&seen), &e.args[0])?;
            let right = pull_varnos(Some(&seen), &e.args[1])?;
            let both = left.union(&right);
            (left, right, both)
        }
        _ => (Relids::new(), Relids::new(), pull_varnos(Some(&seen), &clause)?),
    };
    let can_join =
        !left_relids.is_empty() && !right_relids.is_empty() && !left_relids.overlaps(&right_relids);
    let r = &mut p.st[root];
    r.last_rinfo_serial += 1;
    let rinfo = RestrictInfo {
        is_pushed_down: place.is_pushed_down,
        can_join,
        pseudoconstant: place.pseudoconstant,
        has_clone: place.has_clone,
        is_clone: place.is_clone,
        leakproof,
        has_volatile: None,
        security_level: place.security_level,
        num_base_rels: r.without_outer_joins(&clause_relids).len(),
        required_relids: place.required_relids.clone().unwrap_or_else(|| clause_relids.clone()),
        incompatible_relids: place.incompatible_relids.clone(),
        outer_relids: place.outer_relids.clone(),
        clause_relids,
        left_relids,
        right_relids,
        rinfo_serial: r.last_rinfo_serial,
        ..RestrictInfo::of(clause, orclause)
    };
    Ok(p.st.add_rinfo(rinfo))
}

/// Whether a condition is the constant `true`.
fn is_constant_true(clause: &Node) -> bool {
    matches!(clause, Node::Const(c) if c.constvalue.as_ref().is_some_and(|v| v.as_bool() == Ok(true)))
}

/// `extract_actual_clauses`: the conditions as the plan has them; the ones that use no column of the query, or the others.
pub fn extract_actual_clauses(st: &State, rinfos: &[RinfoId], pseudoconstant: bool) -> Vec<Node> {
    let wanted = rinfos.iter().map(|r| &st[*r]);
    wanted
        .filter(|r| r.pseudoconstant == pseudoconstant && !is_constant_true(&r.clause))
        .map(|r| r.clause.clone())
        .collect()
}

/// `extract_actual_join_clauses`: the conditions of an outer join itself, and those that are looked at after it.
pub fn extract_actual_join_clauses(
    st: &State,
    rinfos: &[RinfoId],
    joinrelids: &Relids,
) -> (Vec<Node>, Vec<Node>) {
    let known = rinfos.iter().map(|r| &st[*r]);
    let (others, own): (Vec<_>, Vec<_>) = known
        .filter(|r| !r.pseudoconstant && !is_constant_true(&r.clause))
        .partition(|r| r.is_pushed_down_in(joinrelids));
    let clauses = |list: Vec<&RestrictInfo>| list.into_iter().map(|r| r.clause.clone()).collect();
    (clauses(own), clauses(others))
}

/// `restriction_is_securely_promotable`: whether a condition can run before the others without showing what a user cannot see.
pub fn is_securely_promotable(rinfo: &RestrictInfo, rel: &RelOptInfo) -> bool {
    rinfo.security_level <= rel.baserestrict_min_security || rinfo.leakproof
}

/// What a condition costs, which is worked out once.
pub fn rinfo_cost(p: &mut Planner<'_>, root: RootId, rinfo: RinfoId) -> SqlResult<QualCost> {
    if let Some(cost) = p.st[rinfo].eval_cost {
        return Ok(cost);
    }
    let clause = p.st[rinfo].clause.clone();
    let mut cost = cost_qual_eval(p.s, Some(&mut p.st.view(root)), [&clause])?;
    // One that does not depend on the rows is worked out once.
    if p.st[rinfo].pseudoconstant {
        cost = QualCost { startup: cost.startup + cost.per_tuple, per_tuple: 0.0 };
    }
    p.st[rinfo].eval_cost = Some(cost);
    Ok(cost)
}

/// What some conditions cost.
pub fn rinfos_cost(p: &mut Planner<'_>, root: RootId, rinfos: &[RinfoId]) -> SqlResult<QualCost> {
    let mut total = QualCost::default();
    for rinfo in rinfos {
        let cost = rinfo_cost(p, root, *rinfo)?;
        total.startup += cost.startup;
        total.per_tuple += cost.per_tuple;
    }
    Ok(total)
}

/// Whether a condition can change without its row changing, which is looked at once.
pub fn is_volatile(p: &mut Planner<'_>, rinfo: RinfoId) -> SqlResult<bool> {
    if let Some(known) = p.st[rinfo].has_volatile {
        return Ok(known);
    }
    let volatile = contain_volatile_functions(p.s, &p.st[rinfo].clause)?;
    p.st[rinfo].has_volatile = Some(volatile);
    Ok(volatile)
}

/// `join_clause_is_movable_to`: whether a condition of a join can be looked at in the scan of a relation, with the columns of
/// the others as parameters.
pub fn is_movable_to(rinfo: &RestrictInfo, rel: &RelOptInfo) -> bool {
    let relid = rel.relid as usize;
    rinfo.clause_relids.contains(relid)
        && !rinfo.outer_relids.contains(relid)
        && !rinfo.clause_relids.overlaps(&rel.nulling_relids)
        && !rel.lateral_referencers.overlaps(&rinfo.clause_relids)
        && !rinfo.is_clone
}

/// `join_clause_is_movable_into`: whether it is looked at in some relations, when they are given these others.
pub fn is_movable_into(rinfo: &RestrictInfo, relids: &Relids, and_outer: &Relids) -> bool {
    rinfo.clause_relids.is_subset(and_outer)
        && relids.overlaps(&rinfo.clause_relids)
        && !relids.overlaps(&rinfo.outer_relids)
}

/// `clause_sides_match_join`: whether each side of a condition is of a side of the join, and it notes which.
pub fn sides_match(rinfo: &mut RestrictInfo, outer: &Relids, inner: &Relids) -> bool {
    let of = |left: &Relids, right: &Relids| {
        rinfo.left_relids.is_subset(left) && rinfo.right_relids.is_subset(right)
    };
    let outer_is_left = of(outer, inner);
    let matches = outer_is_left || of(inner, outer);
    if matches {
        rinfo.outer_is_left = outer_is_left;
    }
    matches
}
