//! Translated from optimizer/path/equivclass.c of the reference (see NOTICE): the conditions the classes of equal expressions
//! give to the joins.

use teseladb_rel_core::ids::{CacheId, pg_operator};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use super::equivclass::{Equivalence, equality_operator, members_for, process_equivalence};
use crate::info::clause::{OuterJoinClause, RestrictInfo};
use crate::info::path::IndexClause;
use crate::info::{EcId, EmId, JdId, Planner, RelId, Relids, RinfoId, RootId, SjId, State};
use crate::plan::deconstruct::two_args;
use crate::plan::initsplan::{distribute_to_rels, implied_join_equality};
use crate::util::appendinfo::{adjust_rinfo_multilevel, parents_of};
use crate::util::expr::expr_type;
use crate::util::make::bool_const;
use crate::util::manip::remove_nulling_relids;
use crate::util::opfamily::{can_hash, merge_families};
use crate::util::restrict::{RestrictPlace, make_restrictinfo};

/// `get_eclass_indexes_for_relids`: the classes some relations have a part in, in their order.
pub(super) fn classes_of(st: &State, root: RootId, relids: &Relids) -> Relids {
    let rels = relids.iter().filter_map(|r| st[root].base_rel_opt(r as i32));
    rels.fold(Relids::new(), |all, rel| all.union(&st[rel].eclass_indexes))
}

fn class_at(st: &State, root: RootId, place: usize) -> EcId {
    st[root].eq_classes[place]
}

/// `generate_join_implied_equalities`: the conditions the classes say of the rows of two sides together, that neither has.
/// `with_outer` is whether an outer join is worked out there, which can make other columns null.
pub fn join_implied_equalities(
    p: &mut Planner<'_>,
    root: RootId,
    join: &Relids,
    outer: &Relids,
    inner: RelId,
    with_outer: bool,
) -> SqlResult<Vec<RinfoId>> {
    let places = if with_outer {
        // A child has the classes of the relation it comes from.
        let joined = if p.st[inner].is_other() {
            outer.union(&p.st[inner].top_parent_relids)
        } else {
            join.clone()
        };
        classes_of(p.st, root, &joined)
    } else {
        classes_of(p.st, root, nominal(p.st, inner)).intersect(&classes_of(p.st, root, outer))
    };
    let classes: Vec<_> = places.iter().map(|at| class_at(p.st, root, at)).collect();
    implied_by(p, root, &classes, join, outer, inner)
}

/// The relations the classes are of: those a child comes from.
fn nominal(st: &State, rel: RelId) -> &Relids {
    if st[rel].is_other() { &st[rel].top_parent_relids } else { &st[rel].relids }
}

/// `generate_join_implied_equalities_for_ecs`: the same for some classes.
pub fn implied_by(
    p: &mut Planner<'_>,
    root: RootId,
    classes: &[EcId],
    join: &Relids,
    outer: &Relids,
    inner_rel: RelId,
) -> SqlResult<Vec<RinfoId>> {
    let inner = p.st[inner_rel].relids.clone();
    let above = nominal(p.st, inner_rel).clone();
    let of_child = p.st[inner_rel].is_other();
    let joined = if of_child { outer.union(&above) } else { join.clone() };
    let mut result = Vec::new();
    for ec in classes.iter().copied() {
        let class = &p.st[ec];
        if class.has_const || class.members.len() <= 1 || !class.relids.overlaps(&joined) {
            continue;
        }
        if !class.broken
            && let Some(found) = implied_normal(p, root, ec, join, outer, &inner)?
        {
            result.extend(found);
            continue;
        }
        // Without an operator for every pair, the conditions go as they were written.
        let sources = p.st[ec].sources.iter().copied();
        let of_both: Vec<_> = sources
            .filter(|r| {
                let relids = &p.st[*r].required_relids;
                relids.is_subset(&joined) && !relids.is_subset(outer) && !relids.is_subset(&above)
            })
            .collect();
        for mut rinfo in of_both {
            if let Some(top) = p.st[inner_rel].top_parent {
                rinfo = adjust_rinfo_multilevel(p, root, rinfo, inner_rel, top)?;
            }
            result.push(rinfo);
        }
    }
    Ok(result)
}

fn is_column(node: &Node) -> bool {
    match node {
        Node::RelabelType(r) => matches!(r.arg, Some(Node::Var(_))),
        node => matches!(node, Node::Var(_)),
    }
}

/// `generate_join_implied_equalities_normal`; `None` when some pair has no operator, which the class notes.
fn implied_normal(
    p: &mut Planner<'_>,
    root: RootId,
    ec: EcId,
    join: &Relids,
    outer: &Relids,
    inner: &Relids,
) -> SqlResult<Option<Vec<RinfoId>>> {
    let (mut fresh, mut at_outer, mut at_inner) = (Vec::new(), Vec::new(), Vec::new());
    for em in members_for(p, ec, join) {
        let relids = &p.st[em].relids;
        if !relids.is_subset(join) {
            continue;
        }
        if relids.is_subset(outer) {
            at_outer.push(em);
        } else if relids.is_subset(inner) {
            at_inner.push(em);
        } else {
            fresh.push(em);
        }
    }
    let mut result = Vec::new();
    if !at_outer.is_empty() && !at_inner.is_empty() {
        let mut best: Option<(i32, EmId, EmId, Oid)> = None;
        'pairs: for a in &at_outer {
            for b in &at_inner {
                let (left, right) = (p.st[*a].clone(), p.st[*b].clone());
                let op = equality_operator(p, ec, left.datatype, right.datatype)?;
                if !op.is_valid() {
                    continue;
                }
                let of = expr_type(p.s, &left.expr)?;
                let score = i32::from(is_column(&left.expr))
                    + i32::from(is_column(&right.expr))
                    + i32::from(can_hash(p.s, op, of)?);
                if best.is_none_or(|(known, ..)| score > known) {
                    best = Some((score, *a, *b, op));
                    if score == 3 {
                        break 'pairs;
                    }
                }
            }
        }
        let Some((_, a, b, op)) = best else {
            p.st[ec].broken = true;
            return Ok(None);
        };
        result.push(join_clause(p, root, ec, op, (a, b), Some(ec))?);
    }
    if !fresh.is_empty() {
        fresh.extend(at_outer.first().or(at_inner.first()));
        for pair in fresh.windows(2) {
            let (left, right) = (p.st[pair[0]].datatype, p.st[pair[1]].datatype);
            let op = equality_operator(p, ec, left, right)?;
            if !op.is_valid() {
                p.st[ec].broken = true;
                return Ok(None);
            }
            result.push(join_clause(p, root, ec, op, (pair[0], pair[1]), None)?);
        }
    }
    Ok(Some(result))
}

/// `ec_search_clause_for_ems`: the condition between two members made before.
fn known_clause(
    st: &State,
    ec: EcId,
    (a, b): (EmId, EmId),
    parent: Option<EcId>,
) -> Option<RinfoId> {
    let class = &st[ec];
    let same = |r: &RestrictInfo| {
        let ems = (r.left_em, r.right_em);
        (ems == (Some(a), Some(b)) || ems == (Some(b), Some(a))) && r.parent_ec == parent
    };
    class.sources.iter().chain(&class.derives).copied().find(|r| same(&st[*r]))
}

/// `create_join_clause`: the condition that two members of a class are equal, made once.
pub fn join_clause(
    p: &mut Planner<'_>,
    root: RootId,
    ec: EcId,
    op: Oid,
    pair: (EmId, EmId),
    parent_ec: Option<EcId>,
) -> SqlResult<RinfoId> {
    if let Some(known) = known_clause(p.st, ec, pair, parent_ec) {
        return Ok(known);
    }
    let (left, right) = (p.st[pair.0].clone(), p.st[pair.1].clone());
    let of_child = left.is_child || right.is_child;
    let parents = (left.parent.unwrap_or(pair.0), right.parent.unwrap_or(pair.1));
    let of_parent =
        if of_child { Some(join_clause(p, root, ec, op, parents, parent_ec)?) } else { None };
    let both = left.relids.union(&right.relids);
    let of = (op, p.st[ec].collation);
    let level = p.st[ec].min_security;
    let made = implied_join_equality(p, root, of, (left.expr, right.expr), &both, level)?;
    if of_child {
        // An expression of a child can have none of its columns, and it is still of the child.
        p.st[made].num_base_rels = p.st[root].without_outer_joins(&both).len();
        p.st[made].clause_relids = both;
    }
    let other = parent_ec.is_none().then_some(ec);
    let twin = of_parent.or_else(|| known_clause(p.st, ec, pair, other));
    if let Some(twin) = twin {
        p.st[made].rinfo_serial = p.st[twin].rinfo_serial;
    }
    let r = &mut p.st[made];
    r.parent_ec = parent_ec;
    (r.left_ec, r.right_ec) = (Some(ec), Some(ec));
    (r.left_em, r.right_em) = (Some(pair.0), Some(pair.1));
    p.st[ec].derives.push(made);
    Ok(made)
}

/// `reconsider_outer_join_clauses`: when one side of `a = b` of an outer join is a constant, so is the other in the rows
/// that go with it.
pub fn reconsider_outer_join_clauses(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let r = &mut p.st[root];
    let mut left = std::mem::take(&mut r.left_join_clauses);
    let mut right = std::mem::take(&mut r.right_join_clauses);
    let mut full = std::mem::take(&mut r.full_join_clauses);
    loop {
        // What is known of one can say something of another that was looked at before.
        let found = [
            reconsider(p, root, &mut left, Side::Left)?,
            reconsider(p, root, &mut right, Side::Right)?,
            reconsider(p, root, &mut full, Side::Both)?,
        ];
        if !found.contains(&true) {
            break;
        }
    }
    for clause in left.into_iter().chain(right).chain(full) {
        distribute_to_rels(p, root, clause.rinfo)?;
    }
    Ok(())
}

/// The side of the condition whose rows are all kept.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Left,
    Right,
    Both,
}

fn reconsider(
    p: &mut Planner<'_>,
    root: RootId,
    clauses: &mut Vec<OuterJoinClause>,
    side: Side,
) -> SqlResult<bool> {
    let mut found = false;
    for clause in std::mem::take(clauses) {
        let known = match side {
            Side::Both => reconsider_full(p, root, clause.rinfo, clause.sjinfo)?,
            side => reconsider_one(p, root, clause.rinfo, clause.sjinfo, side == Side::Left)?,
        };
        if !known {
            clauses.push(clause);
            continue;
        }
        found = true;
        let r = &mut p.st[clause.rinfo];
        let mut rinfo = clause.rinfo;
        if side != Side::Both && (r.has_clone || r.is_clone) {
            // The copies have to go together, but this one keeps every row now.
            (r.norm_selec, r.outer_selec) = (Some(2.0), Some(1.0));
        } else {
            // There has to be a condition for the join not to look like one without any.
            let place = RestrictPlace {
                is_pushed_down: r.is_pushed_down,
                has_clone: r.has_clone,
                is_clone: r.is_clone,
                required_relids: Some(r.required_relids.clone()),
                incompatible_relids: r.incompatible_relids.clone(),
                outer_relids: r.outer_relids.clone(),
                ..RestrictPlace::default()
            };
            rinfo = make_restrictinfo(p, root, bool_const(Some(true)), &place)?;
        }
        distribute_to_rels(p, root, rinfo)?;
    }
    Ok(found)
}

/// The operator, the arguments and their declared types of a condition of an outer join.
struct Sides {
    collation: Oid,
    left: (Node, Oid),
    right: (Node, Oid),
}

fn sides(p: &mut Planner<'_>, r: &RestrictInfo) -> SqlResult<Option<Sides>> {
    let Some((op, left, right)) = two_args(&r.clause) else { return Ok(None) };
    let row = p.s.need(CacheId::Operoid, &[op.opno.into()])?;
    Ok(Some(Sides {
        collation: op.inputcollid,
        left: (left.clone(), row.oid(pg_operator::OPRLEFT)?),
        right: (right.clone(), row.oid(pg_operator::OPRRIGHT)?),
    }))
}

/// The classes with a constant that work as a condition does.
fn constant_classes(p: &Planner<'_>, root: RootId, r: &RestrictInfo, collation: Oid) -> Vec<EcId> {
    let fits = |ec: &EcId| {
        let ec = &p.st[*ec];
        ec.has_const
            && !ec.has_volatile
            && ec.collation == collation
            && ec.opfamilies == r.mergeopfamilies
    };
    p.st[root].eq_classes.iter().copied().filter(fits).collect()
}

/// Says to the classes that an expression is equal to each constant of a class, and whether any of them took it.
fn equal_to_constants(
    p: &mut Planner<'_>,
    root: RootId,
    ec: EcId,
    (expr, of): &(Node, Oid),
    relids: &Relids,
    jdomain: JdId,
) -> SqlResult<bool> {
    let mut taken = false;
    for em in p.st[ec].members.clone() {
        let member = p.st[em].clone();
        if !member.is_const {
            continue;
        }
        let op = equality_operator(p, ec, *of, member.datatype)?;
        if !op.is_valid() {
            continue;
        }
        let (of, level) = ((op, p.st[ec].collation), p.st[ec].min_security);
        let made = implied_join_equality(p, root, of, (expr.clone(), member.expr), relids, level)?;
        taken |= matches!(process_equivalence(p, root, made, jdomain)?, Equivalence::Taken);
    }
    Ok(taken)
}

/// `reconsider_outer_join_clause`.
fn reconsider_one(
    p: &mut Planner<'_>,
    root: RootId,
    rinfo: RinfoId,
    sjinfo: SjId,
    outer_on_left: bool,
) -> SqlResult<bool> {
    let r = p.st[rinfo].clone();
    let Some(s) = sides(p, &r)? else { return Ok(false) };
    let (outer, inner, relids) = if outer_on_left {
        (s.left.0, s.right, r.right_relids.clone())
    } else {
        (s.right.0, s.left, r.left_relids.clone())
    };
    for ec in constant_classes(p, root, &r, s.collation) {
        if !p.st[ec].members.iter().any(|em| p.st[*em].expr == outer) {
            continue;
        }
        let jdomain = join_domain(p.st, root, &p.st[sjinfo].syn_righthand)?;
        return equal_to_constants(p, root, ec, &inner, &relids, jdomain);
    }
    Ok(false)
}

/// `reconsider_full_join_clause`: with `coalesce(a, b)` equal to a constant, both are, as `USING` makes it.
fn reconsider_full(
    p: &mut Planner<'_>,
    root: RootId,
    rinfo: RinfoId,
    sjinfo: SjId,
) -> SqlResult<bool> {
    let (r, sj) = (p.st[rinfo].clone(), p.st[sjinfo].clone());
    let Some(s) = sides(p, &r)? else { return Ok(false) };
    let (left, right) = (&r.left_relids, &r.right_relids);
    let (of_left, of_right) =
        if left.is_subset(&sj.syn_lefthand) && right.is_subset(&sj.syn_righthand) {
            (&sj.syn_lefthand, &sj.syn_righthand)
        } else if left.is_subset(&sj.syn_righthand) && right.is_subset(&sj.syn_lefthand) {
            (&sj.syn_righthand, &sj.syn_lefthand)
        } else {
            return Ok(false);
        };
    let left_domain = join_domain(p.st, root, of_left)?;
    let right_domain = join_domain(p.st, root, of_right)?;
    let own = Relids::singleton(sj.ojrelid as usize);
    for ec in constant_classes(p, root, &r, s.collation) {
        let mut found = None;
        for (at, em) in p.st[ec].members.iter().enumerate() {
            let Node::CoalesceExpr(e) = &p.st[*em].expr else { continue };
            let [first, second] = &e.args[..] else { continue };
            let (mut first, mut second) = (first.clone(), second.clone());
            remove_nulling_relids(&mut first, &own, &Relids::new())?;
            remove_nulling_relids(&mut second, &own, &Relids::new())?;
            if first == s.left.0 && second == s.right.0 {
                found = Some(at);
                break;
            }
        }
        let Some(at) = found else { continue };
        let on_left = equal_to_constants(p, root, ec, &s.left, left, left_domain)?;
        let on_right = equal_to_constants(p, root, ec, &s.right, right, right_domain)?;
        if on_left && on_right {
            // Nothing else has to be equal to it.
            p.st[ec].members.remove(at);
        }
        return Ok(on_left && on_right);
    }
    Ok(false)
}

/// `find_join_domain`: the widest one inside some relations.
fn join_domain(st: &State, root: RootId, relids: &Relids) -> SqlResult<JdId> {
    let mut domains = st[root].join_domains.iter().copied();
    domains
        .find(|d| st[*d].relids.is_subset(relids))
        .ok_or_else(|| SqlError::internal("failed to find appropriate JoinDomain"))
}

/// `exprs_known_equal`: whether a class has two expressions, in a family if one is given.
pub fn exprs_known_equal(st: &State, root: RootId, a: &Node, b: &Node, family: Oid) -> bool {
    st[root].eq_classes.iter().map(|ec| &st[*ec]).any(|ec| {
        let has = |node: &Node| ec.members.iter().any(|em| st[*em].expr == *node);
        !ec.has_volatile
            && (!family.is_valid() || ec.opfamilies.contains(&family))
            && a != b
            && has(a)
            && has(b)
    })
}

/// `match_eclasses_to_foreign_key_col`: the class that says that two columns are equal and its member of the second.
pub fn class_of_columns(
    p: &mut Planner<'_>,
    root: RootId,
    first: (i32, i16),
    second: (i32, i16),
    eqop: Oid,
) -> SqlResult<Option<(EcId, EmId)>> {
    let (a, b) = (p.st[root].base_rel(first.0)?, p.st[root].base_rel(second.0)?);
    let places = p.st[a].eclass_indexes.intersect(&p.st[b].eclass_indexes);
    let column = |st: &State, em: EmId| {
        let mut node = &st[em].expr;
        while let Node::RelabelType(r) = node {
            node = r.arg.as_ref().unwrap_or(&Node::Null);
        }
        match node {
            Node::Var(v) => Some((v.varno, v.varattno)),
            _ => None,
        }
    };
    for place in places.iter() {
        let ec = class_at(p.st, root, place);
        if p.st[ec].has_volatile {
            continue;
        }
        let find = |of| p.st[ec].members.iter().copied().find(|em| column(p.st, *em) == Some(of));
        if let (Some(_), Some(em)) = (find(first), find(second))
            && merge_families(p.s, eqop)? == p.st[ec].opfamilies
        {
            return Ok(Some((ec, em)));
        }
    }
    Ok(None)
}

/// `find_derived_clause_for_ec_member`: the condition that a member is equal to the constant of its class.
pub fn clause_with_constant(st: &State, ec: EcId, em: EmId) -> Option<RinfoId> {
    st[ec].derives.iter().copied().find(|r| {
        st[*r].left_em == Some(em) && st[*r].right_em.is_some_and(|right| st[right].is_const)
    })
}

/// `generate_implied_equalities_for_column`: the conditions the classes say of an expression of a relation and those of
/// others, for `matches` to say which it is. Those of `prohibited` are not of interest.
pub fn implied_for_column(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    prohibited: &Relids,
    matches: &mut dyn FnMut(&mut Planner<'_>, EcId, EmId) -> SqlResult<bool>,
) -> SqlResult<Vec<RinfoId>> {
    let relids = p.st[rel].relids.clone();
    // A child has nothing to join with its own parents.
    let parents = parents_of(p.st, root, rel);
    for place in p.st[rel].eclass_indexes.clone().iter() {
        let ec = class_at(p.st, root, place);
        if p.st[ec].has_const || p.st[ec].members.len() <= 1 {
            continue;
        }
        let mut own = None;
        for em in members_for(p, ec, &relids) {
            if p.st[em].relids == relids && matches(p, ec, em)? {
                own = Some(em);
                break;
            }
        }
        let Some(own) = own else { continue };
        let mut result = Vec::new();
        for other in p.st[ec].members.clone() {
            let em = &p.st[other];
            let out = [&relids, prohibited, &parents].iter().any(|r| em.relids.overlaps(r));
            if other == own || out {
                continue;
            }
            let (left, right) = (p.st[own].datatype, em.datatype);
            let op = equality_operator(p, ec, left, right)?;
            if op.is_valid() {
                result.push(join_clause(p, root, ec, op, (own, other), Some(ec))?);
            }
        }
        // Another class would only say it again of a constant.
        if !result.is_empty() {
            return Ok(result);
        }
    }
    Ok(Vec::new())
}

/// `have_relevant_eclass_joinclause`: whether some class may join two relations.
pub fn have_relevant_eclass_joinclause(p: &Planner<'_>, root: RootId, a: RelId, b: RelId) -> bool {
    let of = |rel: RelId| classes_of(p.st, root, &p.st[rel].relids);
    of(a).intersect(&of(b)).iter().any(|at| p.st[class_at(p.st, root, at)].members.len() > 1)
}

/// `has_relevant_eclass_joinclause`: whether some class may join a relation to any other.
pub fn has_relevant_eclass_joinclause(st: &State, root: RootId, rel: RelId) -> bool {
    let relids = &st[rel].relids;
    classes_of(st, root, relids).iter().any(|at| {
        let ec = &st[class_at(st, root, at)];
        ec.members.len() > 1 && !ec.relids.is_subset(relids)
    })
}

/// `eclass_useful_for_merging`: whether the order of a class may serve to join a relation to another.
pub fn useful_for_merging(st: &State, ec: EcId, rel: RelId) -> bool {
    let class = &st[ec];
    let rel = &st[rel];
    let relids = if rel.is_other() { &rel.top_parent_relids } else { &rel.relids };
    !class.has_const
        && class.members.len() > 1
        && !class.relids.is_subset(relids)
        && class.members.iter().any(|em| !st[*em].relids.overlaps(relids))
}

/// `is_redundant_derived_clause`: whether another condition of a list says the same, as the ones of a class do.
pub fn is_redundant_derived(st: &State, rinfo: RinfoId, others: &[RinfoId]) -> bool {
    st[rinfo].parent_ec.is_some_and(|ec| others.iter().any(|o| st[*o].parent_ec == Some(ec)))
}

/// `is_redundant_with_indexclauses`: whether an index looks at a condition or at another that says the same.
pub fn is_redundant_with_index(st: &State, rinfo: RinfoId, clauses: &[IndexClause]) -> bool {
    let parent = st[rinfo].parent_ec;
    clauses
        .iter()
        .filter(|c| !c.lossy)
        .any(|c| c.rinfo == rinfo || (parent.is_some() && st[c.rinfo].parent_ec == parent))
}
