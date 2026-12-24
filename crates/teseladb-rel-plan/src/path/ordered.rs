//! Translated from `make_ordered_path` of optimizer/plan/planner.c of the reference (see NOTICE): a path with its rows in an
//! order.

use teseladb_rel_core::SqlResult;

use super::keys::pathkeys_count_contained_in;
use super::make::{incremental_sort, sort};
use crate::info::clause::PathKey;
use crate::info::{PathId, Planner, RelId, RootId};

/// The path with its rows in an order. Of those that have no part of it only the cheapest one is worth sorting.
pub fn ordered(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    (path, cheapest): (PathId, Option<PathId>),
    keys: &[PathKey],
    limit_tuples: f64,
) -> SqlResult<Option<PathId>> {
    let presorted = pathkeys_count_contained_in(keys, &p.st[path].pathkeys);
    if presorted == keys.len() {
        return Ok(Some(path));
    }
    let by_parts = presorted > 0 && p.s.guc.on("enable_incremental_sort", true);
    if Some(path) != cheapest && !by_parts {
        return Ok(None);
    }
    let sorted = if by_parts {
        incremental_sort(p, root, rel, path, (keys.to_vec(), presorted), limit_tuples)?
    } else {
        sort(p, rel, path, keys.to_vec(), limit_tuples)
    };
    Ok(Some(p.st.add_path_node(sorted)))
}
