//! Translated from optimizer/geqo/geqo_eval.c of the reference (see NOTICE): what the joins of an order cost.

use teseladb_rel_core::{SqlError, SqlResult};

use super::pool::Fitness;
use crate::info::{PathId, Planner, RelId, RootId, State};
use crate::path::joinrels::{finish_join, have_order_restriction, make_join_rel};
use crate::util::joininfo::have_relevant_joinclause;

/// `geqo_eval`: how good an order is. The joins it makes are forgotten.
pub(super) fn evaluate(
    p: &mut Planner<'_>,
    root: RootId,
    initial: &[RelId],
    tour: &[usize],
) -> SqlResult<Fitness> {
    let mark = p.st.mark();
    let known = p.st[root].join_rels.len();
    let by_relids = p.st[root].join_rel_by_relids.clone();
    let before = kept(p.st, initial);
    let fitness = match tree(p, root, initial, tour)? {
        None => Fitness::INVALID,
        Some(rel) => {
            let best = p.st[rel].cheapest_total_path;
            let best = &p.st[best.ok_or_else(|| SqlError::internal("a join without paths"))?];
            Fitness { disabled_nodes: best.disabled_nodes, cost: best.total_cost }
        }
    };
    p.st[root].join_rels.truncate(known);
    p.st[root].join_rel_by_relids = by_relids;
    // When a relation keeps something that was made meanwhile, nothing is taken out of the stores.
    if kept(p.st, initial) == before {
        p.st.forget_since(mark);
    }
    Ok(fitness)
}

/// What a join can leave in its sides: the same without equal rows, and the only path of one that turns out to be empty.
fn kept(st: &State, initial: &[RelId]) -> Vec<(Option<RelId>, Vec<PathId>)> {
    initial.iter().map(|rel| (st[*rel].unique_rel, st[*rel].pathlist.clone())).collect()
}

/// Relations that are joined already.
struct Clump {
    rel: RelId,
    size: usize,
}

/// `gimme_tree`: joins the relations in an order, leaving for later those that nothing joins yet. `None` when the order
/// cannot be done.
pub(super) fn tree(
    p: &mut Planner<'_>,
    root: RootId,
    initial: &[RelId],
    tour: &[usize],
) -> SqlResult<Option<RelId>> {
    let mut clumps = Vec::new();
    for relation in tour {
        let new = Clump { rel: initial[relation - 1], size: 1 };
        merge(p, root, &mut clumps, new, false)?;
    }
    if clumps.len() > 1 {
        let mut forced = Vec::new();
        for clump in clumps {
            merge(p, root, &mut forced, clump, true)?;
        }
        clumps = forced;
    }
    Ok(match clumps[..] {
        [Clump { rel, .. }] => Some(rel),
        _ => None,
    })
}

/// `merge_clump`: joins one with the first that it can be joined with, and what comes of it with others, until there is
/// none. The biggest ones go first.
fn merge(
    p: &mut Planner<'_>,
    root: RootId,
    clumps: &mut Vec<Clump>,
    mut new: Clump,
    force: bool,
) -> SqlResult<()> {
    while let Some((at, rel)) = join_with_any(p, root, clumps, new.rel, force)? {
        let old = clumps.remove(at);
        new = Clump { rel, size: old.size + new.size };
    }
    let place = clumps.iter().position(|old| new.size > old.size);
    clumps.insert(place.unwrap_or(clumps.len()), new);
    Ok(())
}

fn join_with_any(
    p: &mut Planner<'_>,
    root: RootId,
    clumps: &[Clump],
    new: RelId,
    force: bool,
) -> SqlResult<Option<(usize, RelId)>> {
    for (at, old) in clumps.iter().enumerate() {
        let wanted = force
            || have_relevant_joinclause(p, root, old.rel, new)
            || have_order_restriction(p, root, old.rel, new)?;
        if !wanted {
            continue;
        }
        if let Some(rel) = make_join_rel(p, root, old.rel, new)? {
            finish_join(p, root, rel)?;
            return Ok(Some((at, rel)));
        }
    }
    Ok(None)
}
