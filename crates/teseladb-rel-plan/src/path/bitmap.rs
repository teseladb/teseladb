//! Translated from the bitmaps of optimizer/path/indxpath.c of the reference (see NOTICE), and from
//! `create_bitmap_heap_path`, `create_bitmap_and_path` and `create_bitmap_or_path` of optimizer/util/pathnode.c: the scans of a
//! table by the rows that several indexes say.

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use super::cost::{bitmap_cost, cost_bitmap_heap_scan};
use super::index::{ClauseSet, IndexUse, build_paths, loop_count, match_clause};
use super::index_match::{match_operand, without_relabel};
use super::make::{offer, path};
use crate::distributed::partial::offer_bitmap;
use crate::info::clause::{OrClause, RestrictInfo};
use crate::info::path::{Path, PathKind};
use crate::info::{PathId, Planner, RelId, Relids, RinfoId, RootId};
use crate::util::catalog::commutator;
use crate::util::clauses::contain_volatile_functions;
use crate::util::cost::cpu_operator_cost;
use crate::util::joinrel::baserel_param_info;
use crate::util::make::or_clause;
use crate::util::predtest::implied_by;
use crate::util::restrict::{RestrictPlace, plain};

/// With more conditions than these it is not worth telling which ones a bitmap has.
const MAX_CONDITIONS: usize = 100;

/// What it costs to put a bitmap together with another, in operators.
const TOGETHER: f64 = 100.0;

/// The last steps of `create_index_paths`: a scan by the bitmaps of the indexes, and one for each set of relations whose columns
/// some of them need.
pub(super) fn offer_bitmaps(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    (mut own, mut joined): (Vec<PathId>, Vec<PathId>),
    join_ors: &[RinfoId],
) -> SqlResult<()> {
    let conditions = p.st[rel].baserestrictinfo.clone();
    own.extend(or_paths(p, root, rel, &conditions, &[])?);
    joined.extend(or_paths(p, root, rel, join_ors, &conditions)?);
    if !own.is_empty() {
        let qual = choose_and(p, root, rel, &own)?;
        let outer = p.st[rel].lateral_relids.clone();
        let path = heap_path(p, root, rel, qual, &outer, 1.0)?;
        offer(p.st, path);
        offer_bitmap(p, root, rel, qual)?;
    }
    let mut outers: Vec<Relids> = Vec::new();
    for path in &joined {
        let outer = p.st[*path].req_outer();
        if !outers.contains(&outer) {
            outers.push(outer);
        }
    }
    for most in outers {
        let within = joined.iter().filter(|path| p.st[**path].req_outer().is_subset(&most));
        let set: Vec<_> = within.chain(&own).copied().collect();
        let qual = choose_and(p, root, rel, &set)?;
        // The one that was chosen may need less.
        let outer = p.st[qual].req_outer();
        let count = loop_count(p, root, p.st[rel].relid, &outer)?;
        let path = heap_path(p, root, rel, qual, &outer, count)?;
        offer(p.st, path);
    }
    Ok(())
}

/// `create_bitmap_heap_path`.
pub fn heap_path(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    qual: PathId,
    outer: &Relids,
    loop_count: f64,
) -> SqlResult<Path> {
    let info = baserel_param_info(p, root, rel, outer)?;
    let mut made = path(p, rel, p.st[rel].reltarget.clone(), PathKind::BitmapHeap { qual });
    made.param_info = info;
    cost_bitmap_heap_scan(p, root, &mut made, qual, loop_count)?;
    Ok(made)
}

/// `create_bitmap_and_path` and `create_bitmap_or_path`.
fn together(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    quals: Vec<PathId>,
    all: bool,
) -> SqlResult<PathId> {
    let (mut outer, mut total) = (Relids::new(), 0.0);
    let mut selectivity = if all { 1.0 } else { 0.0 };
    for (i, qual) in quals.iter().enumerate() {
        outer = outer.union(&p.st[*qual].req_outer());
        let (cost, part) = bitmap_cost(p, *qual);
        selectivity = if all { selectivity * part } else { selectivity + part };
        total += cost;
        // In an `OR` an index puts its rows in the bitmap there is already.
        if i > 0 && (all || !matches!(p.st[*qual].kind, PathKind::Index(_))) {
            total += TOGETHER * cpu_operator_cost(p.s);
        }
    }
    let selectivity = selectivity.min(1.0);
    let kind = if all {
        PathKind::BitmapAnd { quals, selectivity }
    } else {
        PathKind::BitmapOr { quals, selectivity }
    };
    let info = baserel_param_info(p, root, rel, &outer)?;
    let mut made = path(p, rel, p.st[rel].reltarget.clone(), kind);
    (made.param_info, made.rows) = (info, 0.0);
    (made.startup_cost, made.total_cost) = (total, total);
    Ok(p.st.add_path_node(made))
}

fn clauses_of(p: &Planner<'_>, rinfos: &[RinfoId]) -> Vec<Node> {
    rinfos.iter().map(|r| p.st[*r].clause.clone()).collect()
}

/// `build_paths_for_OR`: the bitmaps of the indexes that answer some of `clauses`, with what `others` say too.
fn paths_for_arm(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    clauses: &[RinfoId],
    others: &[RinfoId],
) -> SqlResult<Vec<PathId>> {
    let mut result = Vec::new();
    for index in p.st[rel].indexlist.clone() {
        if !index.am.has_getbitmap {
            continue;
        }
        let mut useful_predicate = false;
        if !index.indpred.is_empty() && !index.pred_ok {
            let known = clauses_of(p, others);
            let mut all = clauses_of(p, clauses);
            all.extend(known.iter().cloned());
            if !implied_by(p.s, &index.indpred, &all, false)? {
                continue;
            }
            useful_predicate = !implied_by(p.s, &index.indpred, &known, false)?;
        }
        let mut set: ClauseSet = vec![Vec::new(); index.nkeycolumns];
        for rinfo in clauses {
            match_clause(p, root, rel, *rinfo, &index, &mut set)?;
        }
        if set.iter().all(Vec::is_empty) && !useful_predicate {
            continue;
        }
        for rinfo in others {
            match_clause(p, root, rel, *rinfo, &index, &mut set)?;
        }
        let of = IndexUse { useful_predicate, only_bitmap: true };
        let (paths, _) = build_paths(p, root, rel, &index, &set, of)?;
        result.extend(paths.into_iter().map(|path| p.st.add_path_node(path)));
    }
    Ok(result)
}

/// Which column of which index an arm of an `OR` is of, and with which operator and collation.
type ArmMatch = (usize, usize, Oid, Oid);

/// The part of `group_similar_or_args` that looks at an arm.
fn match_arm(p: &mut Planner<'_>, rel: RelId, arm: &OrClause) -> SqlResult<Option<ArmMatch>> {
    let OrClause::Rinfo(id) = arm else { return Ok(None) };
    let r = &p.st[*id];
    let Node::OpExpr(op) = &r.clause else { return Ok(None) };
    let [left, right] = &op.args[..] else { return Ok(None) };
    let relid = p.st[rel].relid as usize;
    let (of_left, of_right) = (r.left_relids.contains(relid), r.right_relids.contains(relid));
    let (left, right) = (without_relabel(left), without_relabel(right));
    let (mut opno, collation) = (op.opno, op.inputcollid);
    let ours = if of_right && !of_left && !contain_volatile_functions(p.s, left)? {
        opno = commutator(p.s, opno)?;
        if !opno.is_valid() {
            return Ok(None);
        }
        right
    } else if of_left && !of_right && !contain_volatile_functions(p.s, right)? {
        left
    } else {
        return Ok(None);
    };
    for (i, index) in p.st[rel].indexlist.iter().enumerate() {
        if !index.am.has_getbitmap || !index.am.search_array {
            continue;
        }
        let mut columns = 0..index.nkeycolumns;
        let column = columns.find(|column| match_operand(p.st, rel, ours, *column, index));
        if let Some(column) = column {
            return Ok(Some((i, column, opno, collation)));
        }
    }
    Ok(None)
}

/// `group_similar_or_args`: the arms of an `OR`, with those that compare the same column of an index in the same way made one.
/// `None` when no index has any.
fn group_arms(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    whole: RinfoId,
    arms: &[OrClause],
) -> SqlResult<Option<Vec<OrClause>>> {
    let mut groups: Vec<(Option<ArmMatch>, Vec<OrClause>)> = Vec::new();
    for arm in arms {
        let found = match_arm(p, rel, arm)?;
        match groups.iter_mut().find(|(of, _)| found.is_some() && *of == found) {
            Some((_, group)) => group.push(arm.clone()),
            None => groups.push((found, vec![arm.clone()])),
        }
    }
    if groups.iter().all(|(of, _)| of.is_none()) {
        return Ok(None);
    }
    let mut result = Vec::new();
    for (_, mut group) in groups {
        if group.len() == 1 {
            result.append(&mut group);
            continue;
        }
        let clauses = group.iter().filter_map(|arm| match arm {
            OrClause::Rinfo(rinfo) => Some(p.st[*rinfo].clause.clone()),
            _ => None,
        });
        let clause = or_clause(clauses.collect());
        let place = place_of(&p.st[whole]);
        let made = plain(p, root, clause, Some(OrClause::Or(group)), &place)?;
        result.push(OrClause::Rinfo(made));
    }
    Ok(Some(result))
}

/// Where a condition is, for one that is made of a part of it.
fn place_of(r: &RestrictInfo) -> RestrictPlace {
    RestrictPlace {
        is_pushed_down: r.is_pushed_down,
        has_clone: r.has_clone,
        is_clone: r.is_clone,
        pseudoconstant: r.pseudoconstant,
        security_level: r.security_level,
        required_relids: Some(r.required_relids.clone()),
        incompatible_relids: r.incompatible_relids.clone(),
        outer_relids: r.outer_relids.clone(),
    }
}

/// The arms of a condition that is an `OR`.
fn arms_of(p: &Planner<'_>, rinfo: RinfoId) -> Option<Vec<OrClause>> {
    match &p.st[rinfo].orclause {
        Some(OrClause::Or(arms)) => Some(arms.clone()),
        _ => None,
    }
}

/// `make_bitmap_paths_for_or_group`: the bitmaps of several arms that are alike, as one condition or each on its own, whichever
/// costs less. Without any when some arm has no index.
fn paths_for_group(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    group: RinfoId,
    others: &[RinfoId],
) -> SqlResult<Vec<PathId>> {
    let mut joint = None;
    let found = paths_for_arm(p, root, rel, &[group], others)?;
    if !found.is_empty() {
        joint = Some(choose_and(p, root, rel, &found)?);
    }
    // Without other conditions one alone is always better.
    if let Some(joint) = joint
        && others.is_empty()
    {
        return Ok(vec![joint]);
    }
    let (mut split, mut cost) = (Vec::new(), 0.0);
    for arm in arms_of(p, group).unwrap_or_default() {
        let OrClause::Rinfo(arm) = arm else { return Err(not_a_condition()) };
        let found = paths_for_arm(p, root, rel, &[arm], others)?;
        if found.is_empty() {
            split.clear();
            break;
        }
        let chosen = choose_and(p, root, rel, &found)?;
        cost += p.st[chosen].total_cost;
        split.push(chosen);
    }
    Ok(match joint {
        Some(joint) if split.is_empty() || p.st[joint].total_cost < cost => vec![joint],
        _ => split,
    })
}

fn not_a_condition() -> SqlError {
    SqlError::internal("an arm of an OR that is not a condition")
}

/// `generate_bitmap_or_paths`: a bitmap for each `OR` of `clauses` whose arms have an index each, with what `others` say too.
fn or_paths(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    clauses: &[RinfoId],
    others: &[RinfoId],
) -> SqlResult<Vec<PathId>> {
    p.s.check_stack()?;
    let mut result = Vec::new();
    let all: Vec<_> = clauses.iter().chain(others).copied().collect();
    for clause in clauses {
        let Some(arms) = arms_of(p, *clause) else { continue };
        let quals = match group_arms(p, root, rel, *clause, &arms)? {
            Some(groups) => {
                let besides: Vec<_> = all.iter().filter(|r| *r != clause).copied().collect();
                quals_of_arms(p, root, rel, groups, (&all, &besides))?
            }
            None => quals_of_arms(p, root, rel, arms, (&all, &[]))?,
        };
        if !quals.is_empty() {
            result.push(together(p, root, rel, quals, false)?);
        }
    }
    Ok(result)
}

/// The best bitmap of each arm of an `OR`. Without any when some arm has no index, because then the whole table has to be read.
fn quals_of_arms(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    arms: Vec<OrClause>,
    (all, besides): (&[RinfoId], &[RinfoId]),
) -> SqlResult<Vec<PathId>> {
    let mut quals = Vec::new();
    for arm in arms {
        let found = match arm {
            OrClause::And(parts) => {
                let mut rinfos = Vec::with_capacity(parts.len());
                for part in parts {
                    let OrClause::Rinfo(rinfo) = part else { return Err(not_a_condition()) };
                    rinfos.push(rinfo);
                }
                let mut found = paths_for_arm(p, root, rel, &rinfos, all)?;
                found.extend(or_paths(p, root, rel, &rinfos, all)?);
                found
            }
            OrClause::Rinfo(group) if p.st[group].orclause.is_some() => {
                let mut found = paths_for_group(p, root, rel, group, besides)?;
                if found.is_empty() {
                    return Ok(found);
                }
                quals.append(&mut found);
                continue;
            }
            OrClause::Rinfo(arm) => paths_for_arm(p, root, rel, &[arm], all)?,
            OrClause::Or(_) => return Err(not_a_condition()),
        };
        if found.is_empty() {
            return Ok(found);
        }
        quals.push(choose_and(p, root, rel, &found)?);
    }
    Ok(quals)
}

/// What a bitmap answers: `PathClauseUsage`.
struct Usage {
    path: PathId,
    quals: Vec<Node>,
    preds: Vec<Node>,
    /// Its conditions by their place among those of all, or `None` when they are too many.
    clauses: Option<Relids>,
}

/// `classify_index_clause_usage`.
fn usage(p: &Planner<'_>, path: PathId, known: &mut Vec<Node>) -> SqlResult<Usage> {
    let (mut quals, mut preds) = (Vec::new(), Vec::new());
    find_quals(p, path, &mut quals, &mut preds)?;
    if quals.len() + preds.len() > MAX_CONDITIONS {
        return Ok(Usage { path, quals, preds, clauses: None });
    }
    let mut clauses = Relids::new();
    for node in quals.iter().chain(&preds) {
        let at = known.iter().position(|old| old == node).unwrap_or_else(|| {
            known.push(node.clone());
            known.len() - 1
        });
        clauses.insert(at);
    }
    Ok(Usage { path, quals, preds, clauses: Some(clauses) })
}

/// `find_indexpath_quals`.
fn find_quals(
    p: &Planner<'_>,
    path: PathId,
    quals: &mut Vec<Node>,
    preds: &mut Vec<Node>,
) -> SqlResult<()> {
    match &p.st[path].kind {
        PathKind::BitmapAnd { quals: below, .. } | PathKind::BitmapOr { quals: below, .. } => {
            for path in below {
                find_quals(p, *path, quals, preds)?;
            }
        }
        PathKind::Index(scan) => {
            quals.extend(scan.clauses.iter().map(|c| p.st[c.rinfo].clause.clone()));
            preds.extend(scan.index.indpred.iter().cloned());
        }
        _ => return Err(SqlError::internal("a path that gives no bitmap")),
    }
    Ok(())
}

/// `bitmap_scan_cost_est`: what the scan of the table by a bitmap costs.
fn cost_of(p: &mut Planner<'_>, root: RootId, rel: RelId, qual: PathId) -> SqlResult<f64> {
    let info = p.st[qual].param_info.clone();
    let outer = p.st[qual].req_outer();
    let count = loop_count(p, root, p.st[rel].relid, &outer)?;
    let mut made = path(p, rel, p.st[rel].reltarget.clone(), PathKind::BitmapHeap { qual });
    made.param_info = info;
    cost_bitmap_heap_scan(p, root, &mut made, qual, count)?;
    Ok(made.total_cost)
}

/// `choose_bitmap_and`: the best of some bitmaps, or those that are better together.
fn choose_and(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    paths: &[PathId],
) -> SqlResult<PathId> {
    if let [only] = paths {
        return Ok(*only);
    }
    let (mut known, mut usages): (Vec<Node>, Vec<Usage>) = (Vec::new(), Vec::new());
    for path in paths {
        let new = usage(p, *path, &mut known)?;
        // Of those that answer the same, the cheapest.
        let same = |old: &&mut Usage| new.clauses.is_some() && old.clauses == new.clauses;
        match usages.iter_mut().find(same) {
            Some(old) if bitmap_cost(p, *path).0 < bitmap_cost(p, old.path).0 => *old = new,
            Some(_) => {}
            None => usages.push(new),
        }
    }
    if let [only] = &usages[..] {
        return Ok(only.path);
    }
    usages.sort_by(|a, b| {
        let (a, b) = (bitmap_cost(p, a.path), bitmap_cost(p, b.path));
        a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
    });
    let mut best: Option<(f64, Vec<PathId>)> = None;
    for i in 0..usages.len() {
        let (cost, chosen) = add_better(p, root, rel, &usages[i..])?;
        if best.as_ref().is_none_or(|(least, _)| cost < *least) {
            best = Some((cost, chosen));
        }
    }
    match best {
        Some((_, chosen)) if chosen.len() == 1 => Ok(chosen[0]),
        Some((_, chosen)) => together(p, root, rel, chosen, true),
        None => Err(SqlError::internal("no bitmap to choose from")),
    }
}

/// The first of some bitmaps with each of the others that makes the scan cheaper, and what it costs.
fn add_better(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    usages: &[Usage],
) -> SqlResult<(f64, Vec<PathId>)> {
    let Some((first, others)) = usages.split_first() else {
        return Err(SqlError::internal("no bitmap to choose from"));
    };
    let mut chosen = vec![first.path];
    let mut cost = cost_of(p, root, rel, first.path)?;
    let mut quals: Vec<Node> = first.quals.iter().chain(&first.preds).cloned().collect();
    let mut clauses = first.clauses.clone().unwrap_or_default();
    for next in others {
        let its = next.clauses.clone().unwrap_or_default();
        if its.overlaps(&clauses) {
            continue;
        }
        let mut redundant = false;
        for pred in &next.preds {
            redundant |= implied_by(p.s, std::slice::from_ref(pred), &quals, false)?;
        }
        if redundant {
            continue;
        }
        chosen.push(next.path);
        let both = together(p, root, rel, chosen.clone(), true)?;
        let new = cost_of(p, root, rel, both)?;
        if new < cost {
            cost = new;
            quals.extend(next.quals.iter().chain(&next.preds).cloned());
            clauses = clauses.union(&its);
        } else {
            chosen.pop();
        }
    }
    Ok((cost, chosen))
}
