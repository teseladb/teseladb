//! Translated from the parameters of the nested loops of optimizer/util/paramassign.c of the reference (see NOTICE): what the
//! outer side of a loop gives to the inner one.

use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::{Node, Param, ParamKind};

use crate::info::{OuterParam, Planner, Relids, RootId, State};
use crate::util::expr::{expr_collation, expr_type, expr_typmod};
use crate::util::placeholder;
use crate::util::walk::{Mutate, mutate_children, mutate_list};

/// `generate_new_exec_param`: a parameter the plan sets while it runs.
pub fn new_exec_param(st: &mut State, of: Oid, typmod: i32, collation: Oid) -> Param {
    st.glob.param_exec_types.push(of);
    Param {
        paramkind: ParamKind::ParamExec,
        paramid: st.glob.param_exec_types.len() as i32 - 1,
        paramtype: of,
        paramtypmod: typmod,
        paramcollid: collation,
        location: -1,
    }
}

struct Replace<'a, 'p> {
    p: &'a mut Planner<'p>,
    root: RootId,
}

/// `replace_nestloop_params`: changes what the loops outside give for parameters.
pub fn replace_params(p: &mut Planner<'_>, root: RootId, nodes: &mut [Node]) -> SqlResult<()> {
    if p.st[root].cur_outer_rels.is_empty() {
        return Ok(());
    }
    mutate_list(nodes, &mut Replace { p, root })
}

impl Replace<'_, '_> {
    /// `replace_nestloop_param_var` and `replace_nestloop_param_placeholdervar`: the parameter of a value, which is the same
    /// each time it is asked for.
    fn param(&mut self, value: &Node) -> SqlResult<Param> {
        let (s, of) = (
            &mut *self.p.s,
            match value {
                Node::PlaceHolderVar(phv) => phv.phexpr.clone().unwrap_or_default(),
                value => value.clone(),
            },
        );
        let (paramtype, typmod) = (expr_type(s, &of)?, expr_typmod(s, &of)?);
        let collation = expr_collation(&of)?;
        let known = self.p.st[self.root].cur_outer_params.iter().find(|o| o.paramval == *value);
        if let Some(known) = known {
            return Ok(Param {
                paramkind: ParamKind::ParamExec,
                paramid: known.paramno,
                paramtype,
                paramtypmod: typmod,
                paramcollid: collation,
                location: -1,
            });
        }
        let param = new_exec_param(self.p.st, paramtype, typmod, collation);
        let given = OuterParam { paramno: param.paramid, paramval: value.clone() };
        self.p.st[self.root].cur_outer_params.push(given);
        Ok(param)
    }
}

impl Mutate for Replace<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        let outside = &self.p.st[self.root].cur_outer_rels;
        let location = match node {
            Node::Var(v) if v.varno > 0 && outside.contains(v.varno as usize) => v.location,
            Node::Var(_) => return Ok(()),
            Node::PlaceHolderVar(phv) => {
                let info = placeholder::find(self.p.st, self.root, phv)?;
                if !info.ph_eval_at.is_subset(outside) {
                    return mutate_children(node, self);
                }
                -1
            }
            node => return mutate_children(node, self),
        };
        let param = self.param(node)?;
        *node = Param { location, ..param }.into();
        Ok(())
    }
}

/// `identify_current_nestloop_params`: takes out the parameters the outer side of a loop has to give, with the outer joins
/// that can have made them null there.
pub fn take_params_of(
    p: &mut Planner<'_>,
    root: RootId,
    left: &Relids,
    outer: &Relids,
) -> SqlResult<Vec<OuterParam>> {
    let all = left.union(outer);
    let mut found = Vec::new();
    let mut kept = Vec::new();
    for mut param in std::mem::take(&mut p.st[root].cur_outer_params) {
        let is_ours = match &mut param.paramval {
            Node::Var(v) if left.contains(v.varno as usize) => {
                let rel = p.st[root].base_rel(v.varno)?;
                v.varnullingrels = p.st[rel].nulling_relids.intersect(left);
                true
            }
            Node::PlaceHolderVar(phv) => {
                let info = placeholder::find(p.st, root, phv)?.clone();
                let ours = info.ph_eval_at.is_subset(&all) && info.ph_eval_at.overlaps(left);
                if ours {
                    if p.st[root].parse.has_sub_links {
                        // The copy of the information has its subqueries as plans already.
                        **phv = info.ph_var.clone();
                    }
                    let nulling = placeholder::nulling_relids(p.st, root, &info);
                    phv.phnullingrels = nulling.intersect(left);
                }
                ours
            }
            _ => false,
        };
        if is_ours { found.push(param) } else { kept.push(param) }
    }
    p.st[root].cur_outer_params = kept;
    Ok(found)
}
