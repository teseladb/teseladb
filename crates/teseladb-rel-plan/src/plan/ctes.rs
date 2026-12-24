//! Translated from `SS_process_ctes` of optimizer/plan/subselect.c of the reference (see NOTICE): the queries of `WITH`. One that
//! is read once goes in the place where it is read; the others are worked out once and kept.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    CTEMaterialize, CmdType, CommonTableExpr, Node, Query, RTEKind, RangeTblEntry,
};

use super::create::create_plan;
use super::outer_params::ancestor;
use super::planner::{Level, choose_plan_name, subquery_planner};
use super::subplans::{add_cte_plan, cheapest_total};
use crate::info::rel::UpperRel;
use crate::info::{Planner, Relids, RootId, State};
use crate::util::clauses::contain_volatile_functions;
use crate::util::manip::increment_levels;
use crate::util::relnode::fetch_upper_rel;
use crate::util::walk::{
    EXAMINE_RTES_AFTER, EXAMINE_RTES_BEFORE, Mutate, Walk, mutate_children, mutate_query, walk,
    walk_children, walk_query,
};

/// `SS_process_ctes`.
pub fn process_ctes(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    for place in 0..p.st[root].parse.cte_list.len() {
        let Node::CommonTableExpr(cte) = p.st[root].parse.cte_list[place].clone() else {
            return Err(SqlError::internal("a WITH that has no query"));
        };
        let Some(Node::Query(query)) = &cte.ctequery else {
            return Err(SqlError::internal("a WITH that has no query"));
        };
        let is_select = query.command_type == CmdType::CmdSelect;
        let id = if cte.cterefcount == 0 && is_select {
            // Nobody reads it and it changes nothing.
            -1
        } else if is_select && goes_in_place(p, &cte)? {
            inline(&mut p.st[root].parse, &cte)?;
            -1
        } else {
            let query = (**query).clone();
            let name = cte.ctename.as_deref().unwrap_or("");
            let name = choose_plan_name(&mut p.st.glob, name, false);
            let recursive = cte.cterecursive;
            let level =
                Level { name: Some(name), parent: Some(root), recursive, ..Level::default() };
            let subroot = subquery_planner(p, query, level)?;
            if !p.st[root].plan_params.is_empty() {
                return Err(SqlError::internal("unexpected outer reference in CTE query"));
            }
            let last = fetch_upper_rel(p.st, subroot, UpperRel::Final, &Relids::new());
            let path = cheapest_total(p, last)?;
            let plan = create_plan(p, subroot, path)?;
            add_cte_plan(p, root, subroot, path, plan)?
        };
        p.st[root].cte_plan_ids.push(id);
    }
    Ok(())
}

/// Whether a query of `WITH` that only reads goes where it is read.
fn goes_in_place(p: &mut Planner<'_>, cte: &CommonTableExpr) -> SqlResult<bool> {
    let asked = match cte.ctematerialized {
        CTEMaterialize::CTEMaterializeNever => true,
        CTEMaterialize::CTEMaterializeDefault => cte.cterefcount == 1,
        CTEMaterialize::CTEMaterializeAlways => false,
    };
    let query = cte.ctequery.as_ref().unwrap_or(&Node::Null);
    Ok(asked
        && !cte.cterecursive
        && !contain_dml(query)?
        && (cte.cterefcount <= 1 || !contain_outer_selfref(query)?)
        && !contain_volatile_functions(p.s, query)?)
}

/// `contain_dml`: whether some part of a query changes or locks rows.
fn contain_dml(node: &Node) -> SqlResult<bool> {
    struct Find;
    impl Walk for Find {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            walk_children(node, self)
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            Ok(query.command_type != CmdType::CmdSelect
                || !query.row_marks.is_empty()
                || walk_query(query, self, 0)?)
        }
    }
    walk(node, &mut Find)
}

/// `contain_outer_selfref`: whether a query reads the rows so far of a recursive one around it.
fn contain_outer_selfref(node: &Node) -> SqlResult<bool> {
    struct Find(u32);
    impl Walk for Find {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::RangeTblEntry(rte) => Ok(rte.rtekind == RTEKind::RteCte
                    && rte.self_reference
                    && rte.ctelevelsup >= self.0),
                node => walk_children(node, self),
            }
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            self.0 += 1;
            let found = walk_query(query, self, EXAMINE_RTES_BEFORE);
            self.0 -= 1;
            found
        }
    }
    walk(node, &mut Find(0))
}

/// `inline_cte`: changes the places that read a query of `WITH` for the query.
fn inline(parse: &mut Query, cte: &CommonTableExpr) -> SqlResult<()> {
    struct Inline<'a> {
        cte: &'a CommonTableExpr,
        level: u32,
    }
    impl Mutate for Inline<'_> {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            let Node::RangeTblEntry(rte) = node else { return mutate_children(node, self) };
            if rte.rtekind != RTEKind::RteCte
                || rte.ctename != self.cte.ctename
                || rte.ctelevelsup != self.level
            {
                return Ok(());
            }
            let mut query = self.cte.ctequery.clone().unwrap_or_default();
            if self.level > 0 {
                increment_levels(&mut query, self.level as i32, 1)?;
            }
            let Node::Query(query) = query else {
                return Err(SqlError::internal("a WITH that has no query"));
            };
            **rte = RangeTblEntry {
                rtekind: RTEKind::RteSubquery,
                subquery: Some(query),
                security_barrier: false,
                ctename: None,
                ctelevelsup: 0,
                self_reference: false,
                coltypes: Vec::new(),
                coltypmods: Vec::new(),
                colcollations: Vec::new(),
                ..std::mem::take(&mut **rte)
            };
            Ok(())
        }

        fn query(&mut self, query: &mut Query) -> SqlResult<()> {
            self.level += 1;
            let result = mutate_query(query, self, EXAMINE_RTES_AFTER);
            self.level -= 1;
            result
        }
    }
    mutate_query(parse, &mut Inline { cte, level: 0 }, EXAMINE_RTES_AFTER)
}

/// The place in the list of plans of the one of a query of `WITH`.
pub fn cte_plan(st: &State, root: RootId, rte: &RangeTblEntry) -> SqlResult<usize> {
    let name = rte.ctename.as_deref().unwrap_or("");
    let error = |what: &str| SqlError::internal(format!("{what} CTE \"{name}\""));
    let level = ancestor(st, root, rte.ctelevelsup).map_err(|_| error("bad levelsup for"))?;
    let is_named = |node: &Node| matches!(node, Node::CommonTableExpr(cte) if cte.ctename.as_deref() == Some(name));
    let place = st[level].parse.cte_list.iter().position(is_named);
    let place = place.ok_or_else(|| error("could not find"))?;
    let id = st[level].cte_plan_ids.get(place).copied();
    let id = id.ok_or_else(|| error("could not find plan for"))?;
    let place = usize::try_from(id - 1).ok().filter(|place| *place < st.glob.subroots.len());
    place.ok_or_else(|| error("no plan was made for"))
}

/// The recursive query a table of its rows so far is of.
pub fn recursive_root(st: &State, root: RootId, rte: &RangeTblEntry) -> SqlResult<RootId> {
    let name = rte.ctename.as_deref().unwrap_or("");
    let error = || SqlError::internal(format!("bad levelsup for CTE \"{name}\""));
    // The query is inside the level that has the `WITH`.
    let levels = rte.ctelevelsup.checked_sub(1).ok_or_else(error)?;
    ancestor(st, root, levels).map_err(|_| error())
}
