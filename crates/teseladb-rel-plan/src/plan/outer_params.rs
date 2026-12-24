//! Translated from the parameters of the outer queries of optimizer/util/paramassign.c and from `SS_replace_correlation_vars` of
//! optimizer/plan/subselect.c of the reference (see NOTICE): what a subquery uses of the queries around it is a parameter that
//! they give.

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{CmdType, Node, Param, ParamKind};

use crate::info::{OuterParam, Planner, PlannerParamItem, RootId, State};
use crate::util::expr::{expr_collation, expr_type, expr_typmod};
use crate::util::manip::increment_levels;
use crate::util::placeholder;
use crate::util::walk::{Mutate, mutate, mutate_children};

/// `SS_replace_correlation_vars`: changes what is of the queries around for parameters.
pub fn replace_correlation_vars(
    p: &mut Planner<'_>,
    root: RootId,
    node: &mut Node,
) -> SqlResult<()> {
    if p.st[root].parent_root.is_none() {
        return Ok(());
    }
    mutate(node, &mut Correlation { p, root })
}

struct Correlation<'a, 'p> {
    p: &'a mut Planner<'p>,
    root: RootId,
}

/// How many levels out what a node names is.
fn levels_up(node: &Node) -> u32 {
    match node {
        Node::Var(e) => e.varlevelsup,
        Node::PlaceHolderVar(e) => e.phlevelsup,
        Node::Aggref(e) => e.agglevelsup,
        Node::GroupingFunc(e) => e.agglevelsup,
        Node::ReturningExpr(e) => u32::try_from(e.retlevelsup).unwrap_or(0),
        _ => 0,
    }
}

/// Whether two things an outer query gives are the same one, and so have the same parameter.
fn is_same(a: &Node, b: &Node) -> bool {
    match (a, b) {
        (Node::Var(a), Node::Var(b)) => {
            (a.varno, a.varattno, a.vartype, a.vartypmod, a.varcollid, a.varreturningtype)
                == (b.varno, b.varattno, b.vartype, b.vartypmod, b.varcollid, b.varreturningtype)
                && a.varnullingrels == b.varnullingrels
        }
        (Node::PlaceHolderVar(a), Node::PlaceHolderVar(b)) => a.phid == b.phid,
        _ => false,
    }
}

impl Correlation<'_, '_> {
    /// The parameter of something the query `owner` gives, whose levels count from it.
    fn given(&mut self, owner: RootId, item: Node) -> SqlResult<Param> {
        let s = &mut *self.p.s;
        let (of, typmod, collation, location) = match &item {
            Node::Var(e) => (e.vartype, e.vartypmod, e.varcollid, e.location),
            Node::Aggref(e) => (e.aggtype, -1, e.aggcollid, e.location),
            Node::GroupingFunc(e) => (expr_type(s, &item)?, -1, Oid::INVALID, e.location),
            Node::MergeSupportFunc(e) => (expr_type(s, &item)?, -1, Oid::INVALID, e.location),
            Node::PlaceHolderVar(e) => {
                let expr = e.phexpr.as_ref().unwrap_or(&Node::Null);
                (expr_type(s, expr)?, expr_typmod(s, expr)?, expr_collation(expr)?, -1)
            }
            Node::ReturningExpr(e) => {
                let expr = e.retexpr.as_ref().unwrap_or(&Node::Null);
                (expr_type(s, expr)?, expr_typmod(s, expr)?, expr_collation(expr)?, -1)
            }
            other => {
                return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
            }
        };
        let known = self.p.st[owner].plan_params.iter().find(|known| is_same(&known.item, &item));
        let paramid = match known.map(|known| known.param_id) {
            Some(known) => known,
            None => {
                let types = &mut self.p.st.glob.param_exec_types;
                types.push(of);
                let param_id = types.len() as i32 - 1;
                self.p.st[owner].plan_params.push(PlannerParamItem { item, param_id });
                param_id
            }
        };
        Ok(Param {
            paramkind: ParamKind::ParamExec,
            paramid,
            paramtype: of,
            paramtypmod: typmod,
            paramcollid: collation,
            location,
        })
    }
}

/// The query some levels out of another.
pub fn ancestor(st: &State, root: RootId, levels: u32) -> SqlResult<RootId> {
    let mut found = root;
    for _ in 0..levels {
        let parent = st[found].parent_root;
        found =
            parent.ok_or_else(|| SqlError::internal("a level of the query that is not there"))?;
    }
    Ok(found)
}

impl Mutate for Correlation<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        let is_merge = |st: &State, root: RootId| st[root].parse.command_type == CmdType::CmdMerge;
        if matches!(node, Node::MergeSupportFunc(_)) && !is_merge(self.p.st, self.root) {
            let mut owner = self.root;
            while !is_merge(self.p.st, owner) {
                owner = self.p.st[owner]
                    .parent_root
                    .ok_or_else(|| SqlError::internal("MergeSupportFunc found outside MERGE"))?;
            }
            *node = self.given(owner, node.clone())?.into();
            return Ok(());
        }
        let levels = levels_up(node);
        if levels == 0 {
            return mutate_children(node, self);
        }
        let owner = ancestor(self.p.st, self.root, levels)?;
        let mut item = std::mem::take(node);
        increment_levels(&mut item, -(levels as i32), 0)?;
        *node = self.given(owner, item)?.into();
        Ok(())
    }
}

/// `process_subquery_nestloop_params`: a loop around has to give what a subquery of the `FROM` uses of its other relations.
pub fn process_subquery_params(
    p: &mut Planner<'_>,
    root: RootId,
    params: &[PlannerParamItem],
) -> SqlResult<()> {
    for param in params {
        let outside = &p.st[root].cur_outer_rels;
        let is_there = match &param.item {
            Node::Var(v) => outside.contains(v.varno as usize),
            Node::PlaceHolderVar(phv) => {
                placeholder::find(p.st, root, phv)?.ph_eval_at.is_subset(outside)
            }
            _ => return Err(SqlError::internal("unexpected type of subquery parameter")),
        };
        if !is_there {
            return Err(SqlError::internal("non-LATERAL parameter required by subquery"));
        }
        let given = &mut p.st[root].cur_outer_params;
        if given.iter().all(|known| known.paramno != param.param_id) {
            given.push(OuterParam { paramno: param.param_id, paramval: param.item.clone() });
        }
    }
    Ok(())
}
