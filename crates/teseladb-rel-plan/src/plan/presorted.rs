//! Translated from `adjust_group_pathkeys_for_groupagg` of optimizer/plan/planner.c of the reference (see NOTICE): the groups
//! can come with their rows in the order that some of the aggregates want, which then do not sort them.

use teseladb_rel_core::SqlResult;
use teseladb_rel_core::ids::pg_aggregate::AGGKIND_NORMAL;
use teseladb_rel_nodes::{Aggref, Bitmapset, Node};

use crate::info::clause::PathKey;
use crate::info::target::entry;
use crate::info::{Planner, RootId, State};
use crate::path::keys::{compare_pathkeys, is_redundant, pathkeys_for_sortclauses};
use crate::util::walk::{Mutate, mutate_children, mutate_list};

/// The aggregates, by their number, whose rows come in order.
struct Mark<'a>(&'a Bitmapset);

impl Mutate for Mark<'_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        if let Node::Aggref(agg) = node {
            agg.aggpresorted |= usize::try_from(agg.aggno).is_ok_and(|n| self.0.contains(n));
        }
        mutate_children(node, self)
    }
}

/// Whether the rows an aggregate reads can be sorted before its filter is looked at. The argument of one could give an error
/// for a row that the filter leaves out, unless it is a column or a constant.
fn can_be_sorted(agg: &Aggref) -> bool {
    let is_plain = |arg: &Node| {
        let mut expr = entry(arg).and_then(|e| e.expr.as_ref());
        while let Some(Node::RelabelType(relabel)) = expr {
            expr = relabel.arg.as_ref();
        }
        matches!(expr, Some(Node::Var(_) | Node::Const(_)))
    };
    agg.aggkind == AGGKIND_NORMAL
        && !(agg.aggdistinct.is_empty() && agg.aggorder.is_empty())
        && (agg.aggfilter.is_none() || agg.args.iter().all(is_plain))
}

/// `has_volatile_pathkey`.
fn has_volatile(st: &State, keys: &[PathKey]) -> bool {
    keys.iter().any(|key| st[key.ec].has_volatile)
}

/// Adds to the order of the groups the one that serves the most aggregates.
pub fn sort_for_aggregates(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    if !p.s.guc.on("enable_presorted_aggregate", true) {
        return Ok(());
    }
    let groups = p.st[root].group_pathkeys.clone();
    let mut left = Vec::new();
    for (i, info) in p.st[root].agginfos.clone().into_iter().enumerate() {
        let Some(Node::Aggref(agg)) = info.aggrefs.into_iter().next() else { continue };
        if !can_be_sorted(&agg) {
            continue;
        }
        let clauses = if agg.aggdistinct.is_empty() { &agg.aggorder } else { &agg.aggdistinct };
        let wanted = pathkeys_for_sortclauses(p, root, clauses, &agg.args)?;
        if has_volatile(p.st, &wanted) {
            continue;
        }
        // `append_pathkeys`.
        let mut keys = groups.clone();
        for key in wanted {
            if groups.is_empty() || !is_redundant(p.st, &key, &keys) {
                keys.push(key);
            }
        }
        left.push((i, keys));
    }
    let mut best = (Vec::new(), Bitmapset::new());
    while left.len() > best.1.len() {
        let mut current: Option<Vec<PathKey>> = None;
        let mut served = Bitmapset::new();
        for (i, keys) in &left {
            let known = current.get_or_insert_with(|| keys.clone());
            let Some(order) = compare_pathkeys(known, keys) else { continue };
            if order.is_lt() {
                *known = keys.clone();
            }
            served.insert(*i);
        }
        left.retain(|(i, _)| !served.contains(*i));
        if served.len() > best.1.len() {
            best = (current.unwrap_or_default(), served);
        }
    }
    if !best.0.is_empty() {
        p.st[root].group_pathkeys = best.0;
    }
    let mut mark = Mark(&best.1);
    let r = &mut p.st[root];
    mutate_list(&mut r.processed_tlist, &mut mark)?;
    mutate_list(&mut r.parse.having_qual, &mut mark)
}
