//! The short way of a statement that looks for its row by a whole key (034 FR-008): only the index of the key is looked at,
//! and the search among the others is left out. The table read in order stays, as it is cheaper when it is very small.
//!
//! It is taken only where the others could not give a better path, so the plan is that of the whole search.

#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_rel_core::SqlResult;

use crate::info::rel::{IndexOptInfo, RelKind};
use crate::info::{Planner, RelId, Relids, RootId};
use crate::path::cost::pgs;
use crate::path::unique::unique_index_for;
use crate::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varattnos};

/// The unique index whose columns are all compared with values, when no other index can be better.
pub fn key_index(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
) -> SqlResult<Option<Rc<IndexOptInfo>>> {
    let r = &p.st[rel];
    let is_alone = r.kind == RelKind::Base
        && p.st[root].base_rels().count() == 1
        && r.joininfo.is_empty()
        && r.lateral_relids.is_empty();
    // Another index could give the rows in the order that is asked for.
    let is_free = p.st[root].query_pathkeys.is_empty() && r.pgs_mask & pgs::INDEXSCAN != 0;
    if !is_alone || !is_free || r.indexlist.len() < 2 || r.baserestrictinfo.is_empty() {
        return Ok(None);
    }
    let Some((index, _)) = unique_index_for(p, rel, &[])? else { return Ok(None) };
    let r = &p.st[rel];
    let mut compared = Relids::new();
    for rinfo in &r.baserestrictinfo {
        pull_varattnos(&p.st[*rinfo].clause, r.relid, &mut compared)?;
    }
    // One without a column of the conditions cannot answer them, nor give the rows without the table.
    let says_nothing = |other: &IndexOptInfo| {
        let is_compared = |attno: &i16| {
            compared.contains((i32::from(*attno) - FIRST_LOW_INVALID_ATTRIBUTE) as usize)
        };
        other.indexprs.is_empty()
            && other.indpred.is_empty()
            && !other.indexkeys.iter().any(is_compared)
    };
    let mut others = r.indexlist.iter().filter(|other| other.indexoid != index.indexoid);
    Ok(others.all(|other| says_nothing(other)).then_some(index))
}
