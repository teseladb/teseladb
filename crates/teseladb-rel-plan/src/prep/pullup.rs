//! Translated from optimizer/prep/prepjointree.c of the reference (see NOTICE): the columns of a subquery that goes away change
//! for the expressions it gives.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{FromExpr, JoinType, Node, Query, RTEKind, RangeTblEntry, Var};

use super::jointree::unknown;
use crate::info::{Planner, Relids, RootId, Seen};
use crate::util::clauses::contain_nonstrict_functions;
use crate::util::manip::{add_nulling_relids, increment_levels, replace_rte_variables};
use crate::util::replace::{Target, from_target_list};
use crate::util::var::{contain_vars_of_level, pull_varnos};

/// `ReplaceWrapOption`: which expressions have to be worked out where the subquery was, whatever is above them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrap {
    /// Those that a join above can make null and would not be null by themselves.
    Needed,
    /// All of them.
    All,
    /// Those without columns.
    WithoutColumns,
}

/// `pullup_replace_vars_context`.
pub struct Replacement {
    /// The relation that goes away.
    pub varno: i32,
    /// What its columns are.
    pub target: Target,
    /// The relations of the subquery and its joins, when it uses others that are beside it.
    pub relids: Relids,
    /// `get_nullingrels`: the joins that can make null each relation, in the same case.
    pub nulling: Vec<Relids>,
    /// Which expressions go in a placeholder.
    pub wrap: Wrap,
    /// The placeholder of each column, so that there is one for each. The place 0 is the whole row.
    pub made: Vec<Option<Node>>,
}

impl Replacement {
    /// With the expressions of the columns.
    pub fn new(varno: i32, target: Target, wrap: Wrap) -> Replacement {
        let made = vec![None; target.targetlist.len() + 1];
        let (relids, nulling) = (Relids::new(), Vec::new());
        Replacement { varno, target, relids, nulling, wrap, made }
    }

    /// `pullup_replace_vars`. `sublinks` is whether the query around has subqueries, and is set if one comes in.
    pub fn replace(
        &mut self,
        p: &mut Planner<'_>,
        root: RootId,
        node: &mut Node,
        sublinks: Option<&mut bool>,
    ) -> SqlResult<()> {
        let varno = self.varno;
        replace_rte_variables(node, varno, 0, &mut |v| self.column(p, root, v), sublinks)
    }

    /// The same of a list.
    pub fn replace_all<'n>(
        &mut self,
        p: &mut Planner<'_>,
        root: RootId,
        nodes: impl IntoIterator<Item = &'n mut Node>,
        sublinks: &mut bool,
    ) -> SqlResult<()> {
        nodes.into_iter().try_for_each(|node| self.replace(p, root, node, Some(sublinks)))
    }

    /// `pullup_replace_vars_callback`.
    fn column(&mut self, p: &mut Planner<'_>, root: RootId, v: &Var) -> SqlResult<Node> {
        let Ok(attno) = usize::try_from(v.varattno) else {
            // A column of the system is only of the relation a query changes.
            return Ok(v.clone().into());
        };
        let needs = !v.varnullingrels.is_empty() || self.wrap != Wrap::Needed;
        let kept = self.made.get(attno).filter(|_| needs).cloned().flatten();
        let mut new = match kept {
            Some(kept) => kept,
            None => {
                let mut new = from_target_list(v, &self.target)?;
                if needs && self.has_to_wrap(p, root, attno, &new)? {
                    let rels = Relids::singleton(self.varno as usize);
                    new = p.st.make_placeholder(new, rels).into();
                    if let Some(place) = self.made.get_mut(attno) {
                        *place = Some(new.clone());
                    }
                }
                new
            }
        };
        if !v.varnullingrels.is_empty() {
            self.note_nulling(p, root, &mut new, &v.varnullingrels)?;
        }
        if v.varlevelsup > 0 {
            increment_levels(&mut new, v.varlevelsup as i32, 0)?;
        }
        Ok(new)
    }

    /// Whether some join that makes null the subquery does not do it with another relation.
    fn is_beside(&self, other: usize) -> bool {
        let empty = Relids::new();
        let of = |relid: usize| self.nulling.get(relid).unwrap_or(&empty);
        !of(self.varno as usize).is_subset(of(other))
    }

    fn has_to_wrap(
        &self,
        p: &mut Planner<'_>,
        root: RootId,
        attno: usize,
        new: &Node,
    ) -> SqlResult<bool> {
        if self.wrap == Wrap::All || attno == 0 {
            return Ok(true);
        }
        let lateral = self.target.lateral;
        match new {
            Node::Var(new) if new.varlevelsup == 0 => {
                let varno = new.varno as usize;
                return Ok(lateral && !self.relids.contains(varno) && self.is_beside(varno));
            }
            Node::PlaceHolderVar(new) if new.phlevelsup == 0 => {
                return Ok(lateral
                    && !new.phrels.is_subset(&self.relids)
                    && new.phrels.iter().any(|varno| self.is_beside(varno)));
            }
            _ => {}
        }
        // A strict expression of a column that becomes null is null too.
        let has_columns = if lateral {
            let varnos = pull_varnos(Some(&Seen { st: p.st, root }), new)?;
            varnos.overlaps(&self.relids) || varnos.iter().any(|varno| !self.is_beside(varno))
        } else {
            contain_vars_of_level(new, 0)?
        };
        Ok(!has_columns || contain_nonstrict_functions(p.s, new)?)
    }

    /// The new expression is made null by the same joins as the column.
    fn note_nulling(
        &self,
        p: &Planner<'_>,
        root: RootId,
        new: &mut Node,
        nulling: &Relids,
    ) -> SqlResult<()> {
        match new {
            Node::Var(v) => v.varnullingrels = v.varnullingrels.union(nulling),
            Node::PlaceHolderVar(phv) => phv.phnullingrels = phv.phnullingrels.union(nulling),
            new if self.target.lateral => {
                let varnos = pull_varnos(Some(&Seen { st: p.st, root }), new)?;
                for varno in varnos.difference(&self.relids).iter() {
                    let own = self.nulling.get(varno).map(|own| own.intersect(nulling));
                    if let Some(own) = own.filter(|own| !own.is_empty()) {
                        add_nulling_relids(new, Some(&Relids::singleton(varno)), &own)?;
                    }
                }
                add_nulling_relids(new, Some(&self.relids), nulling)?;
            }
            new => add_nulling_relids(new, None, nulling)?,
        }
        Ok(())
    }

    /// `perform_pullup_replace_vars`: changes all the expressions of a query. When the subquery is a part of a `UNION ALL`,
    /// `member` is its place in the list of those, and only it changes.
    pub fn perform(
        &mut self,
        p: &mut Planner<'_>,
        root: RootId,
        member: Option<usize>,
    ) -> SqlResult<()> {
        if let Some(member) = member {
            let wrap = std::mem::replace(&mut self.wrap, Wrap::Needed);
            let mut vars = std::mem::take(&mut p.st[root].append_rel_list[member].translated_vars);
            let mut sublinks = p.st[root].parse.has_sub_links;
            self.replace_all(p, root, &mut vars, &mut sublinks)?;
            p.st[root].append_rel_list[member].translated_vars = vars;
            p.st[root].parse.has_sub_links = sublinks;
            self.wrap = wrap;
            return Ok(());
        }
        let mut query = std::mem::take(&mut p.st[root].parse);
        let result = self.query(p, root, &mut query);
        p.st[root].parse = query;
        result
    }

    fn query(&mut self, p: &mut Planner<'_>, root: RootId, query: &mut Query) -> SqlResult<()> {
        let mut sublinks = query.has_sub_links;
        let own = query.target_list.iter_mut().chain(&mut query.returning_list);
        self.replace_all(p, root, own, &mut sublinks)?;
        if let Some(conflict) = &mut query.on_conflict {
            let own = conflict.on_conflict_set.iter_mut().chain(&mut conflict.on_conflict_where);
            self.replace_all(p, root, own, &mut sublinks)?;
        }
        for node in &mut query.merge_action_list {
            if let Node::MergeAction(action) = node {
                let own = action.qual.iter_mut().chain(&mut action.target_list);
                self.replace_all(p, root, own, &mut sublinks)?;
            }
        }
        self.replace_all(p, root, &mut query.merge_join_condition, &mut sublinks)?;
        if let Some(from) = &mut query.jointree {
            self.from(p, root, from, &mut query.rtable, &mut sublinks)?;
        }
        self.replace_all(p, root, &mut query.having_qual, &mut sublinks)?;
        for member in 0..p.st[root].append_rel_list.len() {
            let mut vars = std::mem::take(&mut p.st[root].append_rel_list[member].translated_vars);
            self.replace_all(p, root, &mut vars, &mut sublinks)?;
            p.st[root].append_rel_list[member].translated_vars = vars;
        }
        for node in &mut query.rtable {
            let Node::RangeTblEntry(rte) = node else { continue };
            match rte.rtekind {
                RTEKind::RteJoin => {
                    self.replace_all(p, root, &mut rte.joinaliasvars, &mut sublinks)?;
                }
                RTEKind::RteGroup => {
                    self.replace_all(p, root, &mut rte.groupexprs, &mut sublinks)?;
                }
                _ => {}
            }
        }
        query.has_sub_links = sublinks;
        Ok(())
    }

    fn from(
        &mut self,
        p: &mut Planner<'_>,
        root: RootId,
        from: &mut FromExpr,
        rtable: &mut [Node],
        sublinks: &mut bool,
    ) -> SqlResult<()> {
        for node in &mut from.fromlist {
            self.jointree(p, root, node, rtable, sublinks)?;
        }
        self.replace_all(p, root, &mut from.quals, sublinks)
    }

    /// `replace_vars_in_jointree`.
    fn jointree(
        &mut self,
        p: &mut Planner<'_>,
        root: RootId,
        node: &mut Node,
        rtable: &mut [Node],
        sublinks: &mut bool,
    ) -> SqlResult<()> {
        match node {
            Node::Null => Ok(()),
            Node::RangeTblRef(rel) => {
                if rel.rtindex == self.varno {
                    return Ok(());
                }
                match rtable.get_mut((rel.rtindex - 1) as usize) {
                    Some(Node::RangeTblEntry(rte)) if rte.lateral => {
                        self.beside(p, root, rte, sublinks)
                    }
                    _ => Ok(()),
                }
            }
            Node::FromExpr(from) => self.from(p, root, from, rtable, sublinks),
            Node::JoinExpr(join) => {
                for side in join.larg.iter_mut().chain(&mut join.rarg) {
                    self.jointree(p, root, side, rtable, sublinks)?;
                }
                let wrap = self.wrap;
                if join.jointype == JoinType::JoinFull {
                    // The condition of a full join needs columns of its two sides.
                    self.wrap = Wrap::WithoutColumns;
                }
                self.replace_all(p, root, &mut join.quals, sublinks)?;
                self.wrap = wrap;
                Ok(())
            }
            other => Err(unknown(other)),
        }
    }

    /// The expressions of a relation that uses those beside it.
    fn beside(
        &mut self,
        p: &mut Planner<'_>,
        root: RootId,
        rte: &mut RangeTblEntry,
        sublinks: &mut bool,
    ) -> SqlResult<()> {
        match rte.rtekind {
            RTEKind::RteRelation => {
                let Some(sample) = &mut rte.tablesample else { return Ok(()) };
                let own = sample.args.iter_mut().chain(&mut sample.repeatable);
                self.replace_all(p, root, own, sublinks)
            }
            RTEKind::RteSubquery => {
                let Some(query) = rte.subquery.take() else { return Ok(()) };
                let mut node = Node::Query(query);
                let varno = self.varno;
                let mut replace = |v: &Var| self.column(p, root, v);
                let result = replace_rte_variables(&mut node, varno, 1, &mut replace, None);
                if let Node::Query(query) = node {
                    rte.subquery = Some(query);
                }
                result
            }
            RTEKind::RteFunction => self.replace_all(p, root, &mut rte.functions, sublinks),
            RTEKind::RteTablefunc => {
                let Some(function) = rte.tablefunc.take() else { return Ok(()) };
                let mut node = Node::TableFunc(function);
                let result = self.replace(p, root, &mut node, Some(sublinks));
                if let Node::TableFunc(function) = node {
                    rte.tablefunc = Some(function);
                }
                result
            }
            RTEKind::RteValues => self.replace_all(p, root, &mut rte.values_lists, sublinks),
            _ => Err(SqlError::internal("a relation of this kind cannot be lateral")),
        }
    }
}

/// `get_nullingrels`: the outer joins that can make null each relation.
pub fn nulling_rels(query: &Query) -> SqlResult<Vec<Relids>> {
    fn note(node: &Node, above: &Relids, found: &mut [Relids]) -> SqlResult<()> {
        match node {
            Node::Null => Ok(()),
            Node::RangeTblRef(rel) => {
                if let Some(place) = found.get_mut(rel.rtindex as usize) {
                    *place = above.clone();
                }
                Ok(())
            }
            Node::FromExpr(from) => from.fromlist.iter().try_for_each(|n| note(n, above, found)),
            Node::JoinExpr(join) => {
                let mut both = above.clone();
                both.insert(join.rtindex as usize);
                let (left, right) = match join.jointype {
                    JoinType::JoinInner => (above, above),
                    JoinType::JoinLeft | JoinType::JoinSemi | JoinType::JoinAnti => (above, &both),
                    JoinType::JoinFull => (&both, &both),
                    JoinType::JoinRight => (&both, above),
                    other => {
                        let message = format!("unrecognized join type: {}", other as i32);
                        return Err(SqlError::internal(message));
                    }
                };
                note(join.larg.as_ref().unwrap_or(&Node::Null), left, found)?;
                note(join.rarg.as_ref().unwrap_or(&Node::Null), right, found)
            }
            other => Err(unknown(other)),
        }
    }
    let mut found = vec![Relids::new(); query.rtable.len() + 1];
    if let Some(from) = &query.jointree {
        from.fromlist.iter().try_for_each(|node| note(node, &Relids::new(), &mut found))?;
    }
    Ok(found)
}
