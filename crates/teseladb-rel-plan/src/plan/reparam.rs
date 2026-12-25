//! Translated from `reparameterize_path_by_child` of optimizer/util/pathnode.c of the reference (see NOTICE): the paths of a
//! join by partitions are made with the columns of the whole table, and those of the chosen one are changed for the ones of the
//! partition once the plan is written.

use std::rc::Rc;

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use crate::info::path::{IndexPath, JoinPath, ParamPathInfo, Path, PathKind, PlainScan};
use crate::info::target::PathTarget;
use crate::info::{PathId, Planner, RelId, RinfoId, RootId, State};
use crate::util::appendinfo::{
    adjust_attrs_multilevel, adjust_rinfo_multilevel, child_relids_multilevel,
};

/// Whether a path needs columns of the table a partition is of.
fn needs(st: &State, id: PathId, child: RelId) -> bool {
    let of_top = &st[child].top_parent_relids;
    st[id].param_info.as_ref().is_some_and(|info| info.req_outer.overlaps(of_top))
}

/// `path_is_reparameterizable_by_child`: whether `by_child` can be done.
pub fn can_be_by_child(st: &State, id: PathId, child: RelId) -> bool {
    if !needs(st, id, child) {
        return true;
    }
    let can = |id: &PathId| can_be_by_child(st, *id, child);
    match &st[id].kind {
        PathKind::Scan(_) | PathKind::Index(_) => true,
        PathKind::BitmapHeap { qual } => can(qual),
        PathKind::BitmapAnd { quals, .. } | PathKind::BitmapOr { quals, .. } => {
            quals.iter().all(can)
        }
        PathKind::Foreign(path) => path.outer.as_ref().is_none_or(can),
        PathKind::Nest(join) | PathKind::Merge { join, .. } | PathKind::Hash { join, .. } => {
            can(&join.outer) && can(&join.inner)
        }
        PathKind::Append { subpaths, .. } => subpaths.iter().all(can),
        PathKind::Material { subpath }
        | PathKind::Memoize { subpath, .. }
        | PathKind::Gather { subpath, .. } => can(subpath),
        _ => false,
    }
}

/// `reparameterize_path_by_child`: a path that needs columns of a table as one that needs those of a partition of it.
pub fn by_child(p: &mut Planner<'_>, root: RootId, id: PathId, child: RelId) -> SqlResult<PathId> {
    let Some(top) = p.st[child].top_parent.filter(|_| needs(p.st, id, child)) else {
        return Ok(id);
    };
    Change { p, root, child, top }.path(id)
}

struct Change<'a, 'b> {
    p: &'a mut Planner<'b>,
    root: RootId,
    child: RelId,
    top: RelId,
}

impl Change<'_, '_> {
    fn path(&mut self, id: PathId) -> SqlResult<PathId> {
        if !needs(self.p.st, id, self.child) {
            return Ok(id);
        }
        let mut path = self.p.st[id].clone();
        self.kind(&mut path)?;
        if let Some(info) = &path.param_info {
            path.param_info = Some(self.info(path.parent, &info.clone())?);
        }
        // Its own columns can be of the other side when it sees them.
        let of_top = &self.p.st[self.child].top_parent_relids;
        if self.p.st[path.parent].lateral_relids.overlaps(of_top) {
            let mut exprs = path.target.exprs.clone();
            self.nodes(&mut exprs)?;
            path.target = Rc::new(PathTarget { exprs, ..(*path.target).clone() });
        }
        Ok(self.p.st.add_path_node(path))
    }

    fn paths(&mut self, ids: &mut [PathId]) -> SqlResult<()> {
        for id in ids {
            *id = self.path(*id)?;
        }
        Ok(())
    }

    fn nodes(&mut self, nodes: &mut [Node]) -> SqlResult<()> {
        for node in nodes {
            adjust_attrs_multilevel(self.p, self.root, node, self.child, self.top)?;
        }
        Ok(())
    }

    fn rinfos(&mut self, rinfos: &mut [RinfoId]) -> SqlResult<()> {
        for rinfo in rinfos {
            *rinfo = adjust_rinfo_multilevel(self.p, self.root, *rinfo, self.child, self.top)?;
        }
        Ok(())
    }

    /// The conditions of a relation, of which no other path is read any more.
    fn conditions(&mut self, rel: RelId) -> SqlResult<()> {
        let mut own = self.p.st[rel].baserestrictinfo.clone();
        self.rinfos(&mut own)?;
        self.p.st[rel].baserestrictinfo = own;
        Ok(())
    }

    fn kind(&mut self, path: &mut Path) -> SqlResult<()> {
        let rel = path.parent;
        match &mut path.kind {
            PathKind::Scan(scan) => {
                self.conditions(rel)?;
                if *scan == PlainScan::Sample {
                    self.sample(rel)?;
                }
            }
            PathKind::Index(scan) => self.index(scan)?,
            PathKind::BitmapHeap { qual } => {
                self.conditions(rel)?;
                *qual = self.path(*qual)?;
            }
            PathKind::BitmapAnd { quals, .. } | PathKind::BitmapOr { quals, .. } => {
                self.paths(quals)?;
            }
            PathKind::Foreign(scan) => {
                self.conditions(rel)?;
                if let Some(outer) = &mut scan.outer {
                    *outer = self.path(*outer)?;
                }
                self.rinfos(&mut scan.restrictinfo)?;
            }
            PathKind::Nest(join) => self.join(join)?,
            PathKind::Merge { join, clauses, .. } | PathKind::Hash { join, clauses, .. } => {
                self.join(join)?;
                self.rinfos(clauses)?;
            }
            PathKind::Append { subpaths, .. } => self.paths(subpaths)?,
            PathKind::Memoize { subpath, param_exprs, .. } => {
                *subpath = self.path(*subpath)?;
                self.nodes(param_exprs)?;
            }
            PathKind::Material { subpath } | PathKind::Gather { subpath, .. } => {
                *subpath = self.path(*subpath)?;
            }
            _ => return Err(SqlError::internal("a path that cannot be of a partition")),
        }
        Ok(())
    }

    fn join(&mut self, join: &mut JoinPath) -> SqlResult<()> {
        join.outer = self.path(join.outer)?;
        join.inner = self.path(join.inner)?;
        self.rinfos(&mut join.restrictinfo)
    }

    fn index(&mut self, scan: &mut IndexPath) -> SqlResult<()> {
        self.rinfos(&mut Rc::make_mut(&mut scan.index).indrestrictinfo)?;
        for clause in &mut scan.clauses {
            self.rinfos(std::slice::from_mut(&mut clause.rinfo))?;
            self.rinfos(&mut clause.indexquals)?;
        }
        Ok(())
    }

    /// The arguments of a `TABLESAMPLE`.
    fn sample(&mut self, rel: RelId) -> SqlResult<()> {
        let relid = self.p.st[rel].relid;
        let Some(sample) = self.p.st[self.root].rte(relid)?.tablesample.clone() else {
            return Ok(());
        };
        let mut node = Node::TableSampleClause(sample);
        self.nodes(std::slice::from_mut(&mut node))?;
        if let Node::TableSampleClause(sample) = node {
            self.p.st[self.root].rte_mut(relid)?.tablesample = Some(sample);
        }
        Ok(())
    }

    fn info(&mut self, rel: RelId, old: &ParamPathInfo) -> SqlResult<Rc<ParamPathInfo>> {
        let req_outer =
            child_relids_multilevel(self.p.st, self.root, &old.req_outer, self.child, self.top)?;
        let known = self.p.st[rel].ppilist.iter().find(|info| info.req_outer == req_outer);
        if let Some(known) = known {
            return Ok(known.clone());
        }
        let mut clauses = old.clauses.clone();
        self.rinfos(&mut clauses)?;
        let info = Rc::new(ParamPathInfo { req_outer, clauses, ..old.clone() });
        self.p.st[rel].ppilist.push(info.clone());
        Ok(info)
    }
}
