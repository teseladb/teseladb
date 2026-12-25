//! Translated from optimizer/util/orclauses.c of the reference (see NOTICE): what an `OR` over several tables says of only one
//! of them.

use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::Node;

use super::make::{ands_explicit, args_of, or_clause};
use super::restrict::{RestrictPlace, is_movable_to, is_volatile, make_restrictinfo};
use crate::info::clause::OrClause;
use crate::info::rel::RelKind;
use crate::info::{Planner, RelId, RinfoId, RootId};
use crate::path::clausesel::{Within, clauselist_selectivity};
use crate::path::cost_join::plain_join;
use teseladb_rel_nodes::{BoolExprType, JoinType};

/// One that keeps more than this is not worth looking at.
const MOST_KEPT: f64 = 0.9;

/// `extract_restriction_or_clauses`.
pub fn extract_or_clauses(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let rels: Vec<_> = p.st[root].base_rels().collect();
    for rel in rels.into_iter().filter(|r| p.st[*r].kind == RelKind::Base).collect::<Vec<_>>() {
        for rinfo in p.st[rel].joininfo.clone() {
            let Some(OrClause::Or(arms)) = p.st[rinfo].orclause.clone() else { continue };
            if !is_movable_to(&p.st[rinfo], &p.st[rel]) {
                continue;
            }
            if let Some(clause) = extract(p, rel, &arms)? {
                consider(p, root, rel, clause, rinfo)?;
            }
        }
    }
    Ok(())
}

/// `is_safe_restriction_clause_for`: the condition if it is only of the relation, or what it says of it.
fn of_rel(p: &mut Planner<'_>, rel: RelId, rinfo: RinfoId) -> SqlResult<Option<Node>> {
    if let Some(OrClause::Or(arms)) = p.st[rinfo].orclause.clone() {
        return extract(p, rel, &arms);
    }
    let r = &p.st[rinfo];
    if r.pseudoconstant || r.clause_relids != p.st[rel].relids || is_volatile(p, rinfo)? {
        return Ok(None);
    }
    Ok(Some(p.st[rinfo].clause.clone()))
}

/// `extract_or_clause`: every arm has to say something of the relation.
fn extract(p: &mut Planner<'_>, rel: RelId, arms: &[OrClause]) -> SqlResult<Option<Node>> {
    let mut found = Vec::new();
    for arm in arms {
        let parts = match arm {
            OrClause::And(parts) => &parts[..],
            one => std::slice::from_ref(one),
        };
        let mut clauses = Vec::new();
        for part in parts {
            clauses.extend(match part {
                OrClause::Rinfo(rinfo) => of_rel(p, rel, *rinfo)?,
                OrClause::Or(arms) => extract(p, rel, arms)?,
                OrClause::And(_) => None,
            });
        }
        if clauses.is_empty() {
            return Ok(None);
        }
        let clause = ands_explicit(clauses);
        match args_of(&clause, BoolExprType::OrExpr) {
            Some(args) => found.extend(args.to_vec()),
            None => found.push(clause),
        }
    }
    Ok((!found.is_empty()).then(|| or_clause(found)))
}

/// `consider_new_or_clause`: adds the condition to the relation, and takes what it keeps out of what the other one keeps, so
/// that the rows of the join are the same.
fn consider(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    clause: Node,
    from: RinfoId,
) -> SqlResult<()> {
    let place = RestrictPlace {
        is_pushed_down: true,
        security_level: p.st[from].security_level,
        ..RestrictPlace::default()
    };
    let new = make_restrictinfo(p, root, clause, &place)?;
    let kept = clauselist_selectivity(p, root, &[new], Within::SCAN)?;
    if kept > MOST_KEPT {
        return Ok(());
    }
    let r = &mut p.st[rel];
    r.baserestrictinfo.push(new);
    r.baserestrict_min_security = r.baserestrict_min_security.min(place.security_level);
    if kept > 0.0 {
        let relids = p.st[rel].relids.clone();
        let sjinfo = plain_join(&p.st[from].clause_relids.difference(&relids), &relids);
        let within = Within {
            var_relid: 0,
            jointype: JoinType::JoinInner,
            sjinfo: Some(&sjinfo),
            ..Within::SCAN
        };
        let before = clauselist_selectivity(p, root, &[from], within)?;
        p.st[from].norm_selec = Some((before / kept).min(1.0));
    }
    Ok(())
}
