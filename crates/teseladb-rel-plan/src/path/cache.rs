//! Translated from `get_memoize_path` of optimizer/path/joinpath.c of the reference (see NOTICE): the inner side of a nested loop
//! with what it gave for each value of the outer one kept.

use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::{JoinType, Node, ParamKind};

use super::cost::pgs;
use super::cost_join::Extra;
use super::equivclass::canonical;
use super::joinpath::Sides;
use super::make::memoize;
use crate::info::path::Path;
use crate::info::{PathId, Planner, Relids, RinfoId, RootId, Seen};
use crate::plan::deconstruct::two_args;
use crate::util::clauses::{contain_volatile_functions, exec_params};
use crate::util::expr::expr_type;
use crate::util::joinrel::clause_serials;
use crate::util::placeholder;
use crate::util::restrict::{is_volatile, sides_match};
use crate::util::typcache::type_ops;
use crate::util::var::{pull_varnos, pull_vars_of_level};

/// The values a cache is looked in with, and the equality of each.
#[derive(Default)]
struct CacheKeys {
    exprs: Vec<Node>,
    operators: Vec<Oid>,
    /// Whether two values are the same only when all their bytes are.
    binary: bool,
}

impl CacheKeys {
    /// `memoize_add_cache_key`; `false` when its type has no hash.
    fn add(&mut self, p: &mut Planner<'_>, expr: Node) -> SqlResult<bool> {
        if !self.exprs.contains(&expr) {
            let of = expr_type(p.s, &expr)?;
            let ops = type_ops(p.s, of)?;
            if !ops.hash_proc.is_valid() || !ops.eq.is_valid() {
                return Ok(false);
            }
            self.operators.push(ops.eq);
            self.exprs.push(expr);
        }
        self.binary = true;
        Ok(true)
    }
}

/// `get_memoize_path`: the inner side with what it gave for each value kept, if that can be done.
pub(super) fn get_memoize_path(
    p: &mut Planner<'_>,
    sides: Sides,
    (outer, inner): (PathId, PathId),
    extra: &Extra,
) -> SqlResult<Option<Path>> {
    let Sides { root, inner: rel, jointype, .. } = sides;
    let mask = extra.pgs_mask;
    // With one row there is nothing to find twice.
    let few = p.st[p.st[outer].parent].rows < 2.0;
    if mask & pgs::NESTLOOP_MEMOIZE == 0 || (few && mask & pgs::NESTLOOP_PLAIN != 0) {
        return Ok(None);
    }
    let lateral = lateral_of_placeholders(p, root, &p.st[rel].relids)?;
    let info = p.st[inner].param_info.clone();
    let clauses = info.as_ref().map(|i| i.clauses.clone()).unwrap_or_default();
    if clauses.is_empty() && p.st[rel].lateral_vars.is_empty() && lateral.is_empty() {
        return Ok(None);
    }
    // Only an inner side that is read until its end can be kept.
    if matches!(jointype, JoinType::JoinSemi | JoinType::JoinAnti) && !extra.inner_unique {
        return Ok(None);
    }
    if extra.inner_unique {
        if info.is_none() {
            return Ok(None);
        }
        let seen = clause_serials(p.st, inner);
        if extra.restrictlist.iter().any(|r| !seen.contains(p.st[*r].rinfo_serial)) {
            return Ok(None);
        }
    }
    for expr in &p.st[rel].reltarget.clone().exprs {
        if contain_volatile_functions(p.s, expr)? {
            return Ok(None);
        }
    }
    for rinfo in p.st[rel].baserestrictinfo.clone().into_iter().chain(clauses.iter().copied()) {
        if is_volatile(p, rinfo)? {
            return Ok(None);
        }
    }
    let Some(keys) = cache_keys(p, sides, &clauses, lateral)? else { return Ok(None) };
    let calls = p.st[outer].rows;
    let CacheKeys { exprs, operators, binary } = keys;
    Ok(Some(memoize(p, rel, inner, (exprs, operators), (extra.inner_unique, binary), calls)))
}

/// `paraminfo_get_equal_hashops`; `None` when some of them has no hash.
fn cache_keys(
    p: &mut Planner<'_>,
    sides: Sides,
    clauses: &[RinfoId],
    lateral: Vec<Node>,
) -> SqlResult<Option<CacheKeys>> {
    let outer = p.st[sides.outer].of_top().clone();
    let inner = p.st[sides.inner].relids.clone();
    let mut keys = CacheKeys::default();
    for rinfo in clauses.iter().copied() {
        let r = &mut p.st[rinfo];
        if two_args(&r.clause).is_none() || !sides_match(r, &outer, &inner) {
            return Ok(None);
        }
        let Some((op, left, right)) = two_args(&r.clause) else { return Ok(None) };
        let (expr, operator) = if r.outer_is_left {
            (left.clone(), r.left_hasheqoperator)
        } else {
            (right.clone(), r.right_hasheqoperator)
        };
        let (collation, exact) = (op.inputcollid, r.hashjoinoperator.is_valid());
        if !operator.is_valid() {
            return Ok(None);
        }
        let of = expr_type(p.s, &expr)?;
        let expr = canonical(p, expr, of, collation)?;
        if !keys.exprs.contains(&expr) {
            keys.exprs.push(expr);
            keys.operators.push(operator);
        }
        keys.binary |= !exact;
    }
    for expr in lateral.into_iter().chain(p.st[sides.inner].lateral_vars.clone()) {
        if contain_volatile_functions(p.s, &expr)? || !keys.add(p, expr)? {
            return Ok(None);
        }
    }
    // The parameters of the outer levels can change between two reads, so they are part of what is looked for.
    if p.st.glob.param_exec_types.is_empty() {
        return Ok(Some(keys));
    }
    let mut outer_params = Vec::new();
    let mut level = p.st[sides.root].parent_root;
    while let Some(root) = level {
        outer_params.extend(p.st[root].plan_params.iter().map(|i| i.param_id));
        level = p.st[root].parent_root;
    }
    if outer_params.is_empty() {
        return Ok(Some(keys));
    }
    for param in exec_params(&keys.exprs)? {
        if param.paramkind == ParamKind::ParamExec && outer_params.contains(&param.paramid) {
            keys.add(p, param.into())?;
        }
    }
    Ok(Some(keys))
}

/// `extract_lateral_vars_from_PHVs`: the columns of others in the placeholders worked out in a relation.
fn lateral_of_placeholders(p: &Planner<'_>, root: RootId, relids: &Relids) -> SqlResult<Vec<Node>> {
    let mut found = Vec::new();
    if !p.st[root].has_lateral_rtes || relids.single().is_none() {
        return Ok(found);
    }
    for info in &p.st[root].placeholder_list {
        if info.ph_lateral.is_empty() || info.ph_eval_at != *relids {
            continue;
        }
        let Some(expr) = &info.ph_var.phexpr else { continue };
        if !pull_varnos(Some(&Seen { st: p.st, root }), expr)?.overlaps(relids) {
            found.push(expr.clone());
            continue;
        }
        for node in pull_vars_of_level(expr, 0)? {
            let outside = match &node {
                Node::Var(v) => info.ph_lateral.contains(v.varno as usize),
                Node::PlaceHolderVar(phv) => {
                    placeholder::find(p.st, root, phv)?.ph_eval_at.is_subset(&info.ph_lateral)
                }
                _ => false,
            };
            if outside {
                found.push(node);
            }
        }
    }
    Ok(found)
}
