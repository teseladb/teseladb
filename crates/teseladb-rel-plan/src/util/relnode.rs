//! Translated from optimizer/util/relnode.c of the reference (see NOTICE): what is known of the relations of a query.

use std::rc::Rc;

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::RTEKind;

use super::inherit::apply_child_basequals;
use super::plancat::get_relation_info;
use crate::info::rel::{RelKind, RelOptInfo, UpperRel};
use crate::info::{Planner, RelId, Relids, RootId, State};
use crate::path::all::set_dummy;
use crate::selfuncs::variable::permission_info;

/// The number a condition of security has when there is none.
pub const NO_SECURITY: u32 = u32::MAX;

/// `build_simple_rel`: a relation the query names, or a child of another one.
pub fn build_simple_rel(
    p: &mut Planner<'_>,
    root: RootId,
    relid: i32,
    parent: Option<RelId>,
) -> SqlResult<RelId> {
    if p.st[root].base_rel_opt(relid).is_some() {
        return Err(SqlError::internal(format!("rel {relid} already exists")));
    }
    let rte = p.st[root].rte(relid)?;
    let (rtekind, table, inh) = (rte.rtekind, rte.relid, rte.inh);
    let columns = rte.eref.as_ref().map_or(0, |e| e.colnames.len());
    let mut rel = RelOptInfo {
        kind: RelKind::Base,
        relids: Relids::singleton(relid as usize),
        relid,
        rtekind,
        consider_startup: p.st[root].tuple_fraction > 0.0,
        pgs_mask: p.st.glob.default_pgs_mask,
        rel_parallel_workers: -1,
        baserestrict_min_security: NO_SECURITY,
        ..RelOptInfo::default()
    };
    if let Some(parent) = parent {
        let of = &p.st[parent];
        rel.kind = RelKind::OtherMember;
        rel.parent = Some(parent);
        rel.top_parent = of.top_parent.or(rel.parent);
        rel.top_parent_relids =
            if of.top_parent.is_some() { &of.top_parent_relids } else { &of.relids }.clone();
        rel.nulling_relids = of.nulling_relids.clone();
        rel.direct_lateral_relids = of.direct_lateral_relids.clone();
        rel.lateral_relids = of.lateral_relids.clone();
        rel.lateral_referencers = of.lateral_referencers.clone();
    }
    match rtekind {
        RTEKind::RteRelation => {
            let above = parent.filter(|up| p.st[*up].rtekind != RTEKind::RteSubquery);
            rel.userid = match above {
                Some(parent) => p.st[parent].userid,
                None => {
                    let r = &p.st[root];
                    permission_info(&r.parse.rteperminfos, r.rte(relid)?)?.check_as_user
                }
            };
            get_relation_info(p, root, table, inh, &mut rel)?;
        }
        RTEKind::RteResult => rel.max_attr = -1,
        RTEKind::RteJoin | RTEKind::RteGroup => {
            return Err(SqlError::internal(format!("unrecognized RTE kind: {rtekind:?}")));
        }
        _ => {
            rel.max_attr = columns as i16;
            rel.attr_needed = vec![Relids::new(); rel.max_attr as usize + 1];
            rel.attr_widths = vec![0; rel.max_attr as usize + 1];
        }
    }
    let id = p.st.add_rel(rel);
    let rels = &mut p.st[root].simple_rels;
    let at = relid as usize;
    if rels.len() <= at {
        rels.resize(at + 1, None);
    }
    rels[at] = Some(id);
    if let Some(parent) = parent {
        let known = p.st[root].append_rels.get(at).cloned().flatten();
        let info = known.ok_or_else(|| {
            SqlError::internal(format!("child rel {relid} not found in append_rel_array"))
        })?;
        if !apply_child_basequals(p, root, parent, id, &info)? {
            // Some condition never holds with its columns.
            set_dummy(p, id)?;
        }
    }
    Ok(id)
}

/// `fetch_upper_rel`: the relation of a step after the joins, made the first time.
pub fn fetch_upper_rel(st: &mut State, root: RootId, kind: UpperRel, relids: &Relids) -> RelId {
    let known = st[root].upper_rels[kind as usize].iter().copied();
    if let Some(found) = known.into_iter().find(|r| st[*r].relids == *relids) {
        return found;
    }
    let rel = RelOptInfo {
        kind: RelKind::Upper,
        relids: relids.clone(),
        consider_startup: st[root].tuple_fraction > 0.0,
        pgs_mask: st.glob.default_pgs_mask,
        reltarget: Rc::default(),
        ..RelOptInfo::default()
    };
    let id = st.add_rel(rel);
    st[root].upper_rels[kind as usize].push(id);
    id
}
