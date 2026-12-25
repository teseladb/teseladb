//! Translated from `statext_clauselist_selectivity` of statistics/extended_stats.c and from what statistics/mcv.c of the
//! reference (see NOTICE) estimates: what some conditions of a table keep, from the statistics of several of its
//! columns together.

use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::extended_stats::{McvItem, McvList};
use teseladb_rel_core::functions::{
    F_EQSEL, F_NEQSEL, F_SCALARGESEL, F_SCALARGTSEL, F_SCALARLESEL, F_SCALARLTSEL,
};
use teseladb_rel_core::ids::pg_statistic_ext::STATS_EXT_MCV;
use teseladb_rel_core::{Datum, Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, BoolExprType, Const, Node, NullTestType};

use super::clausesel::{Condition, Within, all_of, condition};
use super::dependencies::dependencies_selectivity;
use crate::info::rel::StatisticExtInfo;
use crate::info::{Planner, RelId, RootId};
use crate::selfuncs::array::base_element_type;
use crate::selfuncs::clamp_probability;
use crate::selfuncs::variable::all_rows_selectable;
use crate::stats::extended::mcv_list;
use crate::util::catalog::{func_leakproof, opcode};
use crate::util::expr::expr_collation;
use crate::util::make::{and_clause, or_clause};
use crate::util::opfamily::restriction_estimator;
use crate::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varattnos};

/// What a condition looks at: columns and expressions.
#[derive(Clone, Debug, Default)]
struct Uses {
    columns: Bitmapset,
    exprs: Vec<Node>,
}

impl Uses {
    fn is_empty(&self) -> bool {
        self.columns.is_empty() && self.exprs.is_empty()
    }

    /// Whether some statistics are of all of it; the places of its expressions in them go to `places`.
    fn covered_by(&self, info: &StatisticExtInfo, places: &mut BTreeSet<usize>) -> bool {
        if !self.columns.is_subset(&info.keys) {
            return false;
        }
        let place = |expr: &Node| info.exprs.iter().position(|of| of == expr);
        let found: Option<Vec<_>> = self.exprs.iter().map(place).collect();
        let covered = found.is_some();
        places.extend(found.into_iter().flatten());
        covered
    }

    fn is_simple(&self) -> bool {
        (self.columns.is_empty() && self.exprs.len() == 1)
            || (self.exprs.is_empty() && self.columns.len() == 1)
    }
}

/// `find_single_rel_for_clauses`: the only relation some conditions are of.
pub(super) fn single_rel(
    p: &Planner<'_>,
    root: RootId,
    conditions: &[Condition],
) -> SqlResult<Option<RelId>> {
    let relid = single_relid(p, conditions);
    relid.filter(|r| *r != 0).map(|relid| p.st[root].base_rel(relid)).transpose()
}

/// The number of that relation, 0 when they are of none.
fn single_relid(p: &Planner<'_>, conditions: &[Condition]) -> Option<i32> {
    let mut last = 0;
    for one in conditions {
        let relid = match one {
            Condition::And(parts) => single_relid(p, parts).filter(|relid| *relid != 0)?,
            Condition::Known(rinfo) if p.st[*rinfo].clause_relids.is_empty() => continue,
            Condition::Known(rinfo) => p.st[*rinfo].clause_relids.single()? as i32,
            Condition::Plain(_) | Condition::Or(_) => return None,
        };
        if last != 0 && last != relid {
            return None;
        }
        last = relid;
    }
    Some(last)
}

/// `examine_opclause_args`: the expression and the constant of a comparison, and whether the expression is on the left.
pub(super) fn with_constant(args: &[Node]) -> Option<(&Node, &Const, bool)> {
    let [left, right] = args else { return None };
    match (without_relabel(left), without_relabel(right)) {
        (left, Node::Const(value)) => Some((left, value, true)),
        (Node::Const(value), right) => Some((right, value, false)),
        _ => None,
    }
}

/// The argument of a change of type that does not touch the value.
pub(super) fn without_relabel(node: &Node) -> &Node {
    match node {
        Node::RelabelType(r) => r.arg.as_ref().unwrap_or(&Node::Null),
        node => node,
    }
}

/// `statext_is_compatible_clause_internal`: whether the statistics can say what an expression keeps, and what it uses. `safe`
/// ends as false when a function of it can tell what the values are.
fn uses_of(
    p: &mut Planner<'_>,
    relid: i32,
    clause: &Node,
    (uses, safe): (&mut Uses, &mut bool),
) -> SqlResult<bool> {
    let (operator, args) = match without_relabel(clause) {
        Node::Var(v) => {
            let ours = v.varno == relid && v.varlevelsup == 0 && v.varattno > 0;
            if ours {
                uses.columns.insert(v.varattno as usize);
            }
            return Ok(ours);
        }
        Node::BoolExpr(e) => {
            for arg in &e.args {
                if !uses_of(p, relid, arg, (&mut *uses, &mut *safe))? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        Node::NullTest(e) => {
            let arg = e.arg.as_ref().unwrap_or(&Node::Null);
            return used_whole(p, relid, arg, (uses, safe));
        }
        Node::OpExpr(e) => (e.opno, &e.args),
        Node::ScalarArrayOpExpr(e) => (e.opno, &e.args),
        other => {
            uses.exprs.push(other.clone());
            return Ok(true);
        }
    };
    let Some((expr, _, on_left)) = with_constant(args) else { return Ok(false) };
    if !on_left && matches!(without_relabel(clause), Node::ScalarArrayOpExpr(_)) {
        return Ok(false);
    }
    let known = matches!(
        restriction_estimator(p.s, operator)?,
        F_EQSEL | F_NEQSEL | F_SCALARLTSEL | F_SCALARLESEL | F_SCALARGTSEL | F_SCALARGESEL
    );
    if !known {
        return Ok(false);
    }
    let function = opcode(p.s, operator)?;
    *safe = *safe && func_leakproof(p.s, function)?;
    let expr = expr.clone();
    used_whole(p, relid, &expr, (uses, safe))
}

/// An expression that is a column of the table, or that some statistics can be of.
fn used_whole(
    p: &mut Planner<'_>,
    relid: i32,
    expr: &Node,
    (uses, safe): (&mut Uses, &mut bool),
) -> SqlResult<bool> {
    if matches!(expr, Node::Var(_)) {
        return uses_of(p, relid, expr, (uses, safe));
    }
    uses.exprs.push(expr.clone());
    Ok(true)
}

/// `statext_is_compatible_clause`.
fn is_compatible(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Condition,
    relid: i32,
    uses: &mut Uses,
) -> SqlResult<bool> {
    let rinfo = match of {
        Condition::And(parts) => {
            for part in parts {
                if !is_compatible(p, root, part, relid, uses)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        Condition::Known(rinfo) => *rinfo,
        Condition::Plain(_) | Condition::Or(_) => return Ok(false),
    };
    let r = &p.st[rinfo];
    if r.pseudoconstant || r.clause_relids.single() != Some(relid as usize) {
        return Ok(false);
    }
    let clause = r.clause.clone();
    let mut safe = true;
    if !uses_of(p, relid, &clause, (&mut *uses, &mut safe))? {
        return Ok(false);
    }
    if safe {
        return Ok(true);
    }
    let shift = |column: usize| (column as i32 - FIRST_LOW_INVALID_ATTRIBUTE) as usize;
    let mut columns: Bitmapset = Bitmapset::new();
    for column in uses.columns.iter() {
        columns.insert(shift(column));
    }
    for expr in &uses.exprs {
        pull_varattnos(expr, relid, &mut columns)?;
    }
    all_rows_selectable(p, root, relid, &columns)
}

/// `choose_best_statistics`: those of a kind that are of the most columns of the conditions, and of the fewest others.
fn choose<'a>(
    all: &'a [Rc<StatisticExtInfo>],
    kind: u8,
    inherit: bool,
    uses: &[Uses],
) -> Option<&'a StatisticExtInfo> {
    let mut best = None;
    let (mut most, mut fewest) = (2, usize::MAX);
    for info in all.iter().filter(|info| info.kind == kind && info.inherit == inherit) {
        let mut columns = Bitmapset::new();
        let mut places = BTreeSet::new();
        for one in uses.iter().filter(|one| !one.is_empty()) {
            let mut those = BTreeSet::new();
            if one.covered_by(info, &mut those) {
                columns = columns.union(&one.columns);
                places.extend(those);
            }
        }
        let matched = columns.len() + places.len();
        let size = info.keys.len() + info.exprs.len();
        if matched > most || (matched == most && size < fewest) {
            (best, most, fewest) = (Some(&**info), matched, size);
        }
    }
    best
}

/// `statext_clauselist_selectivity`: what the conditions the statistics speak of keep. The places of those are added to
/// `estimated`.
pub(super) fn extended_selectivity(
    p: &mut Planner<'_>,
    root: RootId,
    conditions: &[Condition],
    (rel, within): (RelId, Within<'_>),
    (estimated, is_or): (&mut BTreeSet<usize>, bool),
) -> SqlResult<f64> {
    let of = (rel, within);
    let kept = by_common_values(p, root, conditions, of, (&mut *estimated, is_or))?;
    if is_or {
        // How the columns depend on others says nothing of conditions any of which is enough.
        return Ok(kept);
    }
    Ok(kept * dependencies_selectivity(p, root, conditions, of, estimated)?)
}

/// `statext_mcv_clauselist_selectivity`.
fn by_common_values(
    p: &mut Planner<'_>,
    root: RootId,
    conditions: &[Condition],
    (rel, within): (RelId, Within<'_>),
    (estimated, is_or): (&mut BTreeSet<usize>, bool),
) -> SqlResult<f64> {
    let mut kept = if is_or { 0.0 } else { 1.0 };
    let all = p.st[rel].statlist.clone();
    if !all.iter().any(|info| info.kind == STATS_EXT_MCV) {
        return Ok(kept);
    }
    let relid = p.st[rel].relid;
    let inherit = p.st[root].rte(relid)?.inh;
    let within = Within { extended: false, ..within };
    let mut uses = Vec::with_capacity(conditions.len());
    for (place, one) in conditions.iter().enumerate() {
        let mut of = Uses::default();
        let usable = !estimated.contains(&place) && is_compatible(p, root, one, relid, &mut of)?;
        uses.push(if usable { of } else { Uses::default() });
    }
    while let Some(info) = choose(&all, STATS_EXT_MCV, inherit, &uses) {
        let mut chosen = Vec::new();
        for (place, of) in uses.iter_mut().enumerate() {
            if of.is_empty() || !of.covered_by(info, &mut BTreeSet::new()) {
                continue;
            }
            chosen.push((&conditions[place], of.is_simple()));
            estimated.insert(place);
            *of = Uses::default();
        }
        let list = mcv_list(p.s, info.stat_oid, inherit)?;
        if is_or {
            let any = any_of(p, root, (info, &list), &chosen, within)?;
            kept = kept + any - kept * any;
        } else {
            let these: Vec<_> = chosen.iter().map(|(one, _)| (*one).clone()).collect();
            let simple = all_of(p, root, &these, within)?;
            let nodes: Vec<_> = these.iter().map(|one| node_of(p, one)).collect();
            let matches = matches(p, (info, &list), &nodes, false)?;
            let (common, base) = sums(&list, &matches);
            kept *= combine(simple, common, base, total(&list));
        }
    }
    Ok(kept)
}

/// What conditions any of which is enough keep: each adds what it keeps less what the ones before it kept already.
fn any_of(
    p: &mut Planner<'_>,
    root: RootId,
    (info, list): (&StatisticExtInfo, &McvList),
    conditions: &[(&Condition, bool)],
    within: Within<'_>,
) -> SqlResult<f64> {
    let total = total(list);
    let mut before = vec![false; list.items.len()];
    let (mut kept, mut simple_kept) = (0.0, 0.0);
    for (one, is_simple) in conditions {
        let simple = condition(p, root, one, within)?;
        let simple_overlap = simple_kept * simple;
        simple_kept = clamp_probability(simple_kept + simple - simple_overlap);
        let node = node_of(p, one);
        let matches = matches(p, (info, list), std::slice::from_ref(&node), false)?;
        let (common, base) = sums(list, &matches);
        let both: Vec<_> = matches.iter().zip(&before).map(|(a, b)| *a && *b).collect();
        let (common_overlap, base_overlap) = sums(list, &both);
        for (before, now) in before.iter_mut().zip(&matches) {
            *before |= now;
        }
        // The statistics of a column alone know more of it.
        let one = if *is_simple { simple } else { combine(simple, common, base, total) };
        let overlap = combine(simple_overlap, common_overlap, base_overlap, total);
        kept = clamp_probability(kept + (one - overlap));
    }
    Ok(kept)
}

/// The condition as an expression alone.
fn node_of(p: &Planner<'_>, of: &Condition) -> Node {
    let all = |of: &[Condition]| of.iter().map(|one| node_of(p, one)).collect();
    match of {
        Condition::Known(rinfo) => p.st[*rinfo].clause.clone(),
        Condition::Plain(node) => node.clone(),
        Condition::And(parts) => and_clause(all(parts)),
        Condition::Or(arms) => or_clause(all(arms)),
    }
}

/// The part of the rows that has some of the common values, and the part it would be with columns that have nothing to do
/// with each other.
fn sums(list: &McvList, matches: &[bool]) -> (f64, f64) {
    let mut sums = (0.0, 0.0);
    for (item, _) in list.items.iter().zip(matches).filter(|(_, matches)| **matches) {
        sums.0 += item.frequency;
        sums.1 += item.base_frequency;
    }
    sums
}

fn total(list: &McvList) -> f64 {
    list.items.iter().fold(0.0, |sum, item| sum + item.frequency)
}

/// `mcv_combine_selectivities`: what the common values keep and what is estimated of the rest.
fn combine(simple: f64, common: f64, base: f64, total: f64) -> f64 {
    let other = clamp_probability(simple - base);
    let other = if other > 1.0 - total { 1.0 - total } else { other };
    clamp_probability(common + other)
}

/// `RESULT_MERGE`.
fn merge(so_far: bool, is_or: bool, now: bool) -> bool {
    if is_or { so_far || now } else { so_far && now }
}

/// `mcv_match_expression`: which dimension of the statistics an expression is, and its collation.
fn dimension(info: &StatisticExtInfo, expr: &Node) -> SqlResult<(usize, Oid)> {
    let missing = |what: &str| SqlError::internal(format!("{what} not found in statistics object"));
    if let Node::Var(v) = expr {
        let place = info.keys.iter().position(|key| key as i64 == i64::from(v.varattno));
        return Ok((place.ok_or_else(|| missing("variable"))?, v.varcollid));
    }
    let place = info.exprs.iter().position(|of| of == expr);
    let place = place.ok_or_else(|| missing("expression"))?;
    Ok((info.keys.len() + place, expr_collation(expr)?))
}

/// The value of a dimension in an item; `None` if it is null.
fn value(item: &McvItem, dimension: usize) -> Option<&Datum> {
    item.values.get(dimension).and_then(Option::as_ref)
}

/// `mcv_get_match_bitmap`: which of the common values some conditions keep, all of them or any.
fn matches(
    p: &mut Planner<'_>,
    of: (&StatisticExtInfo, &McvList),
    clauses: &[Node],
    is_or: bool,
) -> SqlResult<Vec<bool>> {
    p.s.check_stack()?;
    let mut matches = vec![!is_or; of.1.items.len()];
    for clause in clauses {
        one_matches(p, of, clause, (&mut matches, is_or))?;
    }
    Ok(matches)
}

fn one_matches(
    p: &mut Planner<'_>,
    of: (&StatisticExtInfo, &McvList),
    clause: &Node,
    (matches, is_or): (&mut [bool], bool),
) -> SqlResult<()> {
    let (info, list) = of;
    let incompatible = || SqlError::internal("incompatible clause");
    let items = || list.items.iter();
    match clause {
        Node::OpExpr(e) => {
            let (expr, constant, on_left) = with_constant(&e.args).ok_or_else(incompatible)?;
            let (place, collation) = dimension(info, expr)?;
            let function = opcode(p.s, e.opno)?;
            for (so_far, item) in matches.iter_mut().zip(items()) {
                let (Some(value), Some(constant)) = (value(item, place), &constant.constvalue)
                else {
                    *so_far = merge(*so_far, is_or, false);
                    continue;
                };
                if *so_far == is_or {
                    continue;
                }
                let (left, right) = if on_left { (value, constant) } else { (constant, value) };
                *so_far = merge(*so_far, is_or, holds(p, function, collation, left, right)?);
            }
        }
        Node::ScalarArrayOpExpr(e) => {
            let found = with_constant(&e.args).filter(|(_, _, on_left)| *on_left);
            let (expr, constant, _) = found.ok_or_else(incompatible)?;
            let (place, collation) = dimension(info, expr)?;
            let function = opcode(p.s, e.opno)?;
            let elements = match &constant.constvalue {
                Some(array) => Some(elements(p, constant.consttype, array)?),
                None => None,
            };
            for (so_far, item) in matches.iter_mut().zip(items()) {
                let (Some(value), Some(elements)) = (value(item, place), &elements) else {
                    *so_far = merge(*so_far, is_or, false);
                    continue;
                };
                if *so_far == is_or {
                    continue;
                }
                let mut now = !e.use_or;
                for element in elements {
                    if now == e.use_or {
                        break;
                    }
                    let with = match element {
                        Some(element) => holds(p, function, collation, value, element)?,
                        None => false,
                    };
                    now = merge(now, e.use_or, with);
                }
                *so_far = merge(*so_far, is_or, now);
            }
        }
        Node::NullTest(e) => {
            let (place, _) = dimension(info, e.arg.as_ref().unwrap_or(&Node::Null))?;
            let wants_null = e.nulltesttype == NullTestType::IsNull;
            for (so_far, item) in matches.iter_mut().zip(items()) {
                *so_far = merge(*so_far, is_or, value(item, place).is_none() == wants_null);
            }
        }
        Node::BoolExpr(e) => {
            let not = e.boolop == BoolExprType::NotExpr;
            let any = e.boolop == BoolExprType::OrExpr;
            let inside = self::matches(p, of, &e.args, any)?;
            for (so_far, now) in matches.iter_mut().zip(inside) {
                *so_far = merge(*so_far, is_or, now != not);
            }
        }
        other => {
            let (place, _) = dimension(info, other)?;
            for (so_far, item) in matches.iter_mut().zip(items()) {
                let now = value(item, place).map_or(Ok(false), Datum::as_bool)?;
                *so_far = merge(*so_far, is_or, now);
            }
        }
    }
    Ok(())
}

/// The elements of an array of a type.
fn elements(p: &mut Planner<'_>, of: Oid, array: &Datum) -> SqlResult<Vec<Option<Datum>>> {
    let element = base_element_type(p.s, of)?;
    let layout = p.s.type_info(element)?.layout;
    Ok(Array::from_datum(array, layout)?.values)
}

/// Whether a comparison holds.
fn holds(
    p: &mut Planner<'_>,
    function: Oid,
    collation: Oid,
    left: &Datum,
    right: &Datum,
) -> SqlResult<bool> {
    let answer = p.s.call(function, collation, &[Some(left.clone()), Some(right.clone())])?;
    answer.map_or(Ok(false), |answer| answer.as_bool())
}
