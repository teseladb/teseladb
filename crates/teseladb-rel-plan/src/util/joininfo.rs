//! Translated from optimizer/util/joininfo.c of the reference (see NOTICE): the conditions between several relations.

use teseladb_rel_core::SqlResult;

use crate::info::{Planner, RelId, Relids, RinfoId, RootId};
use crate::path::ec_join::have_relevant_eclass_joinclause;
use crate::plan::initsplan::{always, false_if_never};

/// `have_relevant_joinclause`: whether some condition joins two relations.
pub fn have_relevant_joinclause(p: &Planner<'_>, root: RootId, a: RelId, b: RelId) -> bool {
    let (a_rel, b_rel) = (&p.st[a], &p.st[b]);
    let (conditions, other) = if a_rel.joininfo.len() <= b_rel.joininfo.len() {
        (&a_rel.joininfo, &b_rel.relids)
    } else {
        (&b_rel.joininfo, &a_rel.relids)
    };
    conditions.iter().any(|r| p.st[*r].required_relids.overlaps(other))
        || (a_rel.has_eclass_joins
            && b_rel.has_eclass_joins
            && have_relevant_eclass_joinclause(p, root, a, b))
}

/// `add_join_clause_to_rels`: gives a condition to each of the relations it needs.
pub fn add_join_clause_to_rels(
    p: &mut Planner<'_>,
    root: RootId,
    rinfo: RinfoId,
    relids: &Relids,
) -> SqlResult<()> {
    if always(p, root, rinfo, true)? {
        return Ok(());
    }
    let rinfo = false_if_never(p, root, rinfo)?;
    for relid in relids.iter() {
        // An outer join has a number too, and no relation.
        if let Some(rel) = p.st[root].base_rel_opt(relid as i32) {
            p.st[rel].joininfo.push(rinfo);
        }
    }
    Ok(())
}
