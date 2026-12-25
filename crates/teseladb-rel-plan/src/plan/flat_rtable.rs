//! Translated from `add_rtes_to_flat_rtable` of optimizer/plan/setrefs.c of the reference (see NOTICE): the range table of the
//! whole statement, with those of its subqueries one after another.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Node, Query, RTEKind, RTEPermissionInfo, RangeTblEntry, SubPlanRTInfo};

use crate::info::rel::UpperRel;
use crate::info::{Global, Planner, Relids, RootId};
use crate::path::all::is_dummy;
use crate::selfuncs::variable::permission_info;
use crate::util::relnode::fetch_upper_rel;
use crate::util::walk::{EXAMINE_RTES_BEFORE, Walk, walk_children, walk_query};

/// Adds the range table of a level. With `only_tables` its plan is not there, and only what has to be locked, or looked at for
/// permissions, is kept.
pub fn add_entries(p: &mut Planner<'_>, root: RootId, only_tables: bool) -> SqlResult<()> {
    p.s.check_stack()?;
    if !p.st.glob.finalrtable.is_empty() {
        let info = SubPlanRTInfo {
            plan_name: p.st[root].plan_name.clone(),
            rtoffset: p.st.glob.finalrtable.len() as u32,
            dummy: only_tables,
        };
        p.st.glob.subrtinfos.push(info.into());
    }
    // They go back when they are looked at.
    let parse = &mut p.st[root].parse;
    let rtable = std::mem::take(&mut parse.rtable);
    let permissions = std::mem::take(&mut parse.rteperminfos);
    for node in &rtable {
        let Node::RangeTblEntry(rte) = node else { continue };
        if !only_tables || is_table(rte) {
            add_entry(&mut p.st.glob, (**rte).clone(), &permissions)?;
        }
    }
    // Those of the subqueries whose plan is not here.
    for (i, node) in rtable.iter().enumerate() {
        let Node::RangeTblEntry(rte) = node else { continue };
        if rte.rtekind != RTEKind::RteSubquery || rte.inh {
            continue;
        }
        let Some(rel) = p.st[root].base_rel_opt(i as i32 + 1) else { continue };
        let Some(subroot) = p.st[rel].subroot else {
            if let Some(query) = &rte.subquery {
                add_unplanned(&mut p.st.glob, query)?;
            }
            continue;
        };
        let last = fetch_upper_rel(p.st, subroot, UpperRel::Final, &Relids::new());
        if only_tables || is_dummy(p.st, last) {
            add_entries(p, subroot, true)?;
        }
    }
    let parse = &mut p.st[root].parse;
    (parse.rtable, parse.rteperminfos) = (rtable, permissions);
    Ok(())
}

/// Whether an entry is a table, or a view that was changed for its query.
fn is_table(rte: &RangeTblEntry) -> bool {
    rte.rtekind == RTEKind::RteRelation
        || (rte.rtekind == RTEKind::RteSubquery && rte.relid.is_valid())
}

/// `flatten_unplanned_rtes`: a subquery that nobody planned, because it was known that it gives nothing.
fn add_unplanned(glob: &mut Global, query: &Query) -> SqlResult<()> {
    struct Add<'a> {
        glob: &'a mut Global,
        permissions: Vec<Node>,
    }
    impl Walk for Add<'_> {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            let Node::RangeTblEntry(rte) = node else { return walk_children(node, self) };
            if is_table(rte) {
                add_entry(self.glob, (**rte).clone(), &self.permissions)?;
            }
            Ok(false)
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            let around = std::mem::replace(&mut self.permissions, query.rteperminfos.clone());
            let found = walk_query(query, self, EXAMINE_RTES_BEFORE);
            self.permissions = around;
            found
        }
    }
    Add { glob, permissions: Vec::new() }.query(query).map(drop)
}

/// `add_rte_to_flat_rtable`: an entry of the range table of the whole statement, without what only the planner reads.
fn add_entry(glob: &mut Global, rte: RangeTblEntry, permissions: &[Node]) -> SqlResult<()> {
    let mut perminfoindex = 0;
    if rte.perminfoindex > 0 {
        let info: RTEPermissionInfo = permission_info(permissions, &rte)?.clone();
        glob.finalrteperminfos.push(info.into());
        perminfoindex = u32::try_from(glob.finalrteperminfos.len())
            .map_err(|_| SqlError::internal("too many permissions"))?;
    }
    let kept = RangeTblEntry {
        perminfoindex,
        tablesample: None,
        subquery: None,
        joinaliasvars: Vec::new(),
        joinleftcols: Vec::new(),
        joinrightcols: Vec::new(),
        join_using_alias: None,
        functions: Vec::new(),
        tablefunc: None,
        values_lists: Vec::new(),
        coltypes: Vec::new(),
        coltypmods: Vec::new(),
        colcollations: Vec::new(),
        groupexprs: Vec::new(),
        security_quals: Vec::new(),
        ..rte
    };
    let is_table = is_table(&kept);
    let relid = kept.relid;
    glob.finalrtable.push(kept.into());
    if is_table {
        glob.relation_oids.push(relid);
        glob.all_relids.insert(glob.finalrtable.len());
    }
    Ok(())
}
