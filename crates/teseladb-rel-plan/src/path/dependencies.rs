//! Translated from `dependencies_clauselist_selectivity` of statistics/dependencies.c of the reference (see NOTICE): what
//! some conditions of a table keep when the value of a column says that of another.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_rel_core::SqlResult;
use teseladb_rel_core::extended_stats::Dependency;
use teseladb_rel_core::functions::F_EQSEL;
use teseladb_rel_core::ids::pg_statistic_ext::STATS_EXT_DEPENDENCIES;
use teseladb_rel_nodes::{BoolExprType, Node};

use super::clausesel::{Condition, Within, all_of};
use super::extended_sel::without_relabel;
use crate::info::rel::StatisticExtInfo;
use crate::info::{Planner, RelId, RootId};
use crate::selfuncs::clamp_probability;
use crate::stats::extended::dependencies;
use crate::util::clauses::is_pseudo_constant;
use crate::util::make::args_of;
use crate::util::opfamily::restriction_estimator;

/// What a condition says the value of. An expression has the number -1, -2 and so on, by its place among those found.
type Attribute = i16;

/// The expression a condition compares with a value: `=` or `= ANY` with something that is the same in every row, or a
/// boolean one.
fn compared<'n>(p: &mut Planner<'_>, clause: &'n Node) -> SqlResult<Option<&'n Node>> {
    let (operator, expr) = match clause {
        Node::OpExpr(e) => {
            let [left, right] = &e.args[..] else { return Ok(None) };
            let expr = if is_pseudo_constant(p.s, right)? {
                left
            } else if is_pseudo_constant(p.s, left)? {
                right
            } else {
                return Ok(None);
            };
            (e.opno, expr)
        }
        Node::ScalarArrayOpExpr(e) => {
            let [left, right] = &e.args[..] else { return Ok(None) };
            if !e.use_or || !is_pseudo_constant(p.s, right)? {
                return Ok(None);
            }
            (e.opno, left)
        }
        Node::BoolExpr(e) if e.boolop == BoolExprType::NotExpr => {
            return Ok(e.args.first().map(without_relabel));
        }
        other => return Ok(Some(without_relabel(other))),
    };
    let equality = restriction_estimator(p.s, operator)? == F_EQSEL;
    Ok(equality.then(|| without_relabel(expr)))
}

/// The arms of an `OR`.
fn arms(clause: &Node) -> Option<&[Node]> {
    args_of(clause, BoolExprType::OrExpr)
}

/// `dependency_is_compatible_clause`: the column a condition says the value of.
fn column_of(p: &mut Planner<'_>, relid: i32, clause: &Node) -> SqlResult<Option<Attribute>> {
    if let Some(arms) = arms(clause) {
        let mut only = None;
        for arm in arms {
            let Some(column) = column_of(p, relid, arm)? else { return Ok(None) };
            if *only.get_or_insert(column) != column {
                return Ok(None);
            }
        }
        return Ok(only);
    }
    Ok(match compared(p, clause)? {
        Some(Node::Var(v)) if v.varno == relid && v.varlevelsup == 0 && v.varattno > 0 => {
            Some(v.varattno)
        }
        _ => None,
    })
}

/// `dependency_is_compatible_expression`: the expression of some statistics a condition says the value of.
fn expression_of(
    p: &mut Planner<'_>,
    all: &[Rc<StatisticExtInfo>],
    clause: &Node,
) -> SqlResult<Option<Node>> {
    if let Some(arms) = arms(clause) {
        let mut only = None;
        for arm in arms {
            let Some(expr) = expression_of(p, all, arm)? else { return Ok(None) };
            if only.as_ref().is_some_and(|only| *only != expr) {
                return Ok(None);
            }
            only = Some(expr);
        }
        return Ok(only);
    }
    let Some(expr) = compared(p, clause)? else { return Ok(None) };
    let of_kind = all.iter().filter(|info| info.kind == STATS_EXT_DEPENDENCIES);
    Ok(of_kind.flat_map(|info| &info.exprs).find(|of| *of == expr).cloned())
}

/// The expression of a condition of one table alone.
fn alone(p: &Planner<'_>, of: &Condition) -> Option<Node> {
    match of {
        Condition::Known(rinfo) => {
            let r = &p.st[*rinfo];
            let alone = !r.pseudoconstant && r.clause_relids.single().is_some();
            alone.then(|| r.clause.clone())
        }
        Condition::Plain(node) => Some(node.clone()),
        Condition::And(_) | Condition::Or(_) => None,
    }
}

/// `dependencies_clauselist_selectivity`. The conditions whose place is in `estimated` are left out, and those it speaks of
/// are added to them.
pub(super) fn dependencies_selectivity(
    p: &mut Planner<'_>,
    root: RootId,
    conditions: &[Condition],
    (rel, within): (RelId, Within<'_>),
    estimated: &mut BTreeSet<usize>,
) -> SqlResult<f64> {
    let all = p.st[rel].statlist.clone();
    if !all.iter().any(|info| info.kind == STATS_EXT_DEPENDENCIES) {
        return Ok(1.0);
    }
    let relid = p.st[rel].relid;
    let inherit = p.st[root].rte(relid)?.inh;
    let mut exprs: Vec<Node> = Vec::new();
    let mut attributes = vec![None; conditions.len()];
    for (place, one) in conditions.iter().enumerate() {
        if estimated.contains(&place) {
            continue;
        }
        let Some(clause) = alone(p, one) else { continue };
        attributes[place] = column_of(p, relid, &clause)?;
        if attributes[place].is_none()
            && let Some(expr) = expression_of(p, &all, &clause)?
        {
            let known = exprs.iter().position(|of| *of == expr);
            let number = known.unwrap_or(exprs.len());
            if known.is_none() {
                exprs.push(expr);
            }
            attributes[place] = Some(-(number as Attribute) - 1);
        }
    }
    let mut left: BTreeSet<Attribute> = attributes.iter().copied().flatten().collect();
    if left.len() < 2 {
        return Ok(1.0);
    }
    let mut known = Vec::new();
    for info in all.iter() {
        if info.kind != STATS_EXT_DEPENDENCIES || info.inherit != inherit {
            continue;
        }
        let columns = info.keys.iter().filter(|key| left.contains(&(*key as Attribute))).count();
        let expressions = exprs.iter().filter(|expr| info.exprs.contains(expr)).count();
        if columns + expressions < 2 {
            continue;
        }
        for mut dependency in dependencies(p.s, info.stat_oid, inherit)?.0 {
            if renumber(&mut dependency, info, &exprs) {
                known.push(dependency);
            }
        }
    }
    // The strongest first, each for the last of its columns.
    let mut chosen = Vec::new();
    while let Some(dependency) = strongest(&known, &left) {
        if let Some(last) = dependency.columns.last() {
            left.remove(last);
        }
        chosen.push(dependency.clone());
    }
    if chosen.is_empty() {
        return Ok(1.0);
    }
    let within = Within { extended: false, ..within };
    apply(p, root, (conditions, &attributes), &chosen, (within, estimated))
}

/// Gives the expressions of a dependency the numbers they have among those of the conditions; false if one is of none.
fn renumber(dependency: &mut Dependency, info: &StatisticExtInfo, exprs: &[Node]) -> bool {
    dependency.columns.iter_mut().filter(|column| **column < 0).all(|column| {
        let expr = info.exprs.get(-(i32::from(*column) + 1) as usize);
        let place = expr.and_then(|expr| exprs.iter().position(|of| of == expr));
        *column = place.map_or(0, |place| -(place as Attribute) - 1);
        place.is_some()
    })
}

/// `find_strongest_dependency`: the one of the most columns, all of them of the conditions, and of the highest degree.
fn strongest<'a>(all: &'a [Dependency], left: &BTreeSet<Attribute>) -> Option<&'a Dependency> {
    let mut best: Option<&Dependency> = None;
    for dependency in all {
        let better = best.is_none_or(|best| {
            let (now, known) = (dependency.columns.len(), best.columns.len());
            now > known || (now == known && best.degree <= dependency.degree)
        });
        if better && dependency.columns.iter().all(|column| left.contains(column)) {
            best = Some(dependency);
        }
    }
    best
}

/// `clauselist_apply_dependencies`: P(a, b) = f * Min(P(a), P(b)) + (1 - f) * P(a) * P(b).
fn apply(
    p: &mut Planner<'_>,
    root: RootId,
    (conditions, attributes): (&[Condition], &[Option<Attribute>]),
    dependencies: &[Dependency],
    (within, estimated): (Within<'_>, &mut BTreeSet<usize>),
) -> SqlResult<f64> {
    let used: BTreeSet<_> = dependencies.iter().flat_map(|d| d.columns.iter().copied()).collect();
    let mut each = BTreeMap::new();
    for attribute in used {
        let of = |(_, one): &(usize, &Option<Attribute>)| **one == Some(attribute);
        let places: Vec<_> = attributes.iter().enumerate().filter(of).map(|(i, _)| i).collect();
        let these: Vec<_> = places.iter().map(|place| conditions[*place].clone()).collect();
        estimated.extend(places);
        each.insert(attribute, all_of(p, root, &these, within)?);
    }
    for dependency in dependencies.iter().rev() {
        let Some((last, others)) = dependency.columns.split_last() else { continue };
        let before: f64 = others.iter().filter_map(|column| each.get(column)).product();
        let Some(kept) = each.get_mut(last) else { continue };
        let degree = dependency.degree;
        *kept = if before <= *kept {
            degree + (1.0 - degree) * *kept
        } else {
            degree * *kept / before + (1.0 - degree) * *kept
        };
    }
    Ok(clamp_probability(each.values().product()))
}
