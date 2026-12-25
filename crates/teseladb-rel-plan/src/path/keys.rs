//! Translated from optimizer/path/pathkeys.c of the reference (see NOTICE): the order of the rows of a path.

use std::cmp::Ordering;

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{CompareType, Node, SortGroupClause};

use super::equivclass::{SortItem, class_for_sort};
use super::index_match::is_bool_constant;
use super::merge_keys::useful_for_merge;
use crate::info::clause::PathKey;
use crate::info::rel::IndexOptInfo;
use crate::info::target::entry;
use crate::info::{Planner, RelId, Relids, RootId, State};
use crate::util::expr::expr_collation;
use crate::util::opfamily::{EQUAL, merge_families, ordering_op};
use crate::util::typcache::opfamily_member;

/// `compare_pathkeys`: which order says more; `None` when neither is the start of the other.
pub fn compare_pathkeys(a: &[PathKey], b: &[PathKey]) -> Option<Ordering> {
    let same = a.iter().zip(b).all(|(a, b)| a == b);
    same.then(|| a.len().cmp(&b.len()))
}

/// `pathkeys_contained_in`: whether rows in the order of `b` are in that of `a`.
pub fn pathkeys_contained_in(a: &[PathKey], b: &[PathKey]) -> bool {
    b.starts_with(a)
}

/// `pathkeys_count_contained_in`: how many keys of `a` the rows in the order of `b` have.
pub fn pathkeys_count_contained_in(a: &[PathKey], b: &[PathKey]) -> usize {
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}

/// `count_common_leading_pathkeys_unordered`: how many of the first keys of `b` are in `a`, wherever they are.
fn count_unordered(a: &[PathKey], b: &[PathKey]) -> usize {
    b.iter().take_while(|k| a.contains(k)).count()
}

/// `make_canonical_pathkey`, whose class is the one that others were joined to.
pub fn canonical(st: &State, root: RootId, mut key: PathKey) -> SqlResult<PathKey> {
    if !st[root].ec_merging_done {
        return Err(SqlError::internal("too soon to build canonical pathkeys"));
    }
    while let Some(ec) = st[key.ec].merged {
        key.ec = ec;
    }
    Ok(key)
}

/// `pathkey_is_redundant`: whether the order so far leaves nothing for a key to say.
pub fn is_redundant(st: &State, key: &PathKey, keys: &[PathKey]) -> bool {
    st[key.ec].must_be_redundant() || keys.iter().any(|k| k.ec == key.ec)
}

/// How a column is ordered.
#[derive(Clone, Copy, Debug)]
#[allow(missing_docs)]
pub struct SortInfo {
    pub opfamily: Oid,
    pub opcintype: Oid,
    pub collation: Oid,
    pub reverse: bool,
    pub nulls_first: bool,
    pub sortref: u32,
}

/// `make_pathkey_from_sortinfo`; `None` when no class has the expression and `create` does not ask for one.
pub fn pathkey_from_sortinfo(
    p: &mut Planner<'_>,
    root: RootId,
    expr: &Node,
    info: SortInfo,
    rel: &Relids,
    create: bool,
) -> SqlResult<Option<PathKey>> {
    let SortInfo { opfamily, opcintype, .. } = info;
    let equality = opfamily_member(p.s, opfamily, opcintype, opcintype, EQUAL)?;
    if !equality.is_valid() {
        return Err(SqlError::internal(format!(
            "missing operator {EQUAL}({opcintype},{opcintype}) in opfamily {opfamily}"
        )));
    }
    let opfamilies = merge_families(p.s, equality)?;
    if opfamilies.is_empty() {
        return Err(SqlError::internal(format!(
            "could not find opfamilies for equality operator {equality}"
        )));
    }
    let item = SortItem {
        opfamilies: &opfamilies,
        opcintype,
        collation: info.collation,
        sortref: info.sortref,
    };
    let Some(ec) = class_for_sort(p, root, expr, item, rel, create)? else { return Ok(None) };
    let cmptype = if info.reverse { CompareType::CompareGt } else { CompareType::CompareLt };
    let key = PathKey { ec, opfamily, cmptype, nulls_first: info.nulls_first };
    canonical(p.st, root, key).map(Some)
}

/// `build_index_pathkeys`: the order an index gives, as far as something in the query asks for it.
pub fn build_index_pathkeys(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    index: &IndexOptInfo,
    backward: bool,
) -> SqlResult<Vec<PathKey>> {
    let mut keys = Vec::new();
    if index.sortopfamily.is_empty() {
        return Ok(keys);
    }
    let relids = p.st[rel].relids.clone();
    for (i, node) in index.indextlist.iter().take(index.nkeycolumns).enumerate() {
        let Some(expr) = entry(node).and_then(|e| e.expr.as_ref()) else { break };
        let info = SortInfo {
            opfamily: index.sortopfamily[i],
            opcintype: index.opcintype[i],
            collation: index.indexcollations[i],
            reverse: index.reverse_sort[i] != backward,
            nulls_first: index.nulls_first[i] != backward,
            sortref: 0,
        };
        match pathkey_from_sortinfo(p, root, expr, info, &relids, false)? {
            Some(key) if !is_redundant(p.st, &key, &keys) => keys.push(key),
            Some(_) => {}
            // The columns after one that nobody asks for say nothing, but a boolean one can have a single value.
            None if is_bool_constant(p, rel, index, i)? => {}
            None => break,
        }
    }
    Ok(keys)
}

/// `make_pathkeys_for_sortclauses`: the order some clauses ask for.
pub fn pathkeys_for_sortclauses(
    p: &mut Planner<'_>,
    root: RootId,
    clauses: &[Node],
    tlist: &[Node],
) -> SqlResult<Vec<PathKey>> {
    let (keys, _) = pathkeys_for_grouping(p, root, clauses, tlist, false)?;
    keys.ok_or_else(|| SqlError::internal("an ORDER BY without an ordering operator"))
}

/// `make_pathkeys_for_sortclauses_extended`: the same with the clauses that add something to the order or that have
/// none, in which case there are no keys. With `mark` each class knows which clause it is of.
pub fn pathkeys_for_grouping(
    p: &mut Planner<'_>,
    root: RootId,
    clauses: &[Node],
    tlist: &[Node],
    mark: bool,
) -> SqlResult<(Option<Vec<PathKey>>, Vec<Node>)> {
    let mut keys = Vec::new();
    let mut kept = Vec::new();
    let mut sortable = true;
    for node in clauses {
        let clause = group_clause(node)?;
        let expr = sortgroupref_expr(clause.tle_sort_group_ref, tlist)?;
        if !clause.sortop.is_valid() {
            sortable = false;
            kept.push(node.clone());
            continue;
        }
        let order = ordering_op(p.s, clause.sortop)?.ok_or_else(|| {
            SqlError::internal(format!(
                "operator {} is not a valid ordering operator",
                clause.sortop
            ))
        })?;
        let info = SortInfo {
            opfamily: order.family,
            opcintype: order.left,
            collation: expr_collation(expr)?,
            reverse: clause.reverse_sort,
            nulls_first: clause.nulls_first,
            sortref: clause.tle_sort_group_ref,
        };
        let made = pathkey_from_sortinfo(p, root, expr, info, &Relids::new(), true)?;
        let Some(key) = made else { continue };
        if mark && p.st[key.ec].sortref == 0 {
            p.st[key.ec].sortref = clause.tle_sort_group_ref;
        }
        if !is_redundant(p.st, &key, &keys) {
            keys.push(key);
            kept.push(node.clone());
        }
    }
    Ok((sortable.then_some(keys), kept))
}

/// A clause of an `ORDER BY`, a `GROUP BY` or a `DISTINCT`.
pub fn group_clause(node: &Node) -> SqlResult<&SortGroupClause> {
    match node {
        Node::SortGroupClause(clause) => Ok(clause),
        other => Err(SqlError::internal(format!("unrecognized node type: {}", other.tag()))),
    }
}

/// `get_sortgroupref_tle`: the expression of a target list with a reference.
pub fn sortgroupref_expr(sortref: u32, tlist: &[Node]) -> SqlResult<&Node> {
    tlist
        .iter()
        .filter_map(entry)
        .find(|e| e.ressortgroupref == sortref)
        .and_then(|e| e.expr.as_ref())
        .ok_or_else(|| SqlError::internal("ORDER/GROUP BY expression not found in targetlist"))
}

/// `truncate_useless_pathkeys`: the part of an order that serves for something.
pub fn truncate_useless(st: &State, root: RootId, rel: RelId, keys: Vec<PathKey>) -> Vec<PathKey> {
    let r = &st[root];
    let ordered = [&r.sort_pathkeys, &r.window_pathkeys, &r.setop_pathkeys];
    let unordered = [&r.group_pathkeys, &r.distinct_pathkeys];
    let ordered = ordered.map(|wanted| pathkeys_count_contained_in(wanted, &keys));
    let unordered = unordered.map(|wanted| count_unordered(wanted, &keys));
    let mut useful = ordered.into_iter().chain(unordered).max().unwrap_or(0);
    if useful < keys.len() {
        useful = useful.max(useful_for_merge(st, root, rel, &keys));
    }
    let mut keys = keys;
    keys.truncate(useful);
    keys
}
