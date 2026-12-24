//! Translated from `remove_useless_result_rtes` of optimizer/prep/prepjointree.c of the reference (see NOTICE): the relations
//! of one row without columns that a join does not need.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, FromExpr, JoinExpr, JoinType, Node, Query, RTEKind};

use super::jointree::{relids_in_from, relids_in_jointree, unknown};
use super::outer::forget_joins;
use crate::info::{Planner, RootId};
use crate::plan::deconstruct::quals_of;
use crate::util::walk::{
    Mutate, Walk, mutate, mutate_children, mutate_query, walk_children, walk_list, walk_query,
    walk_range_table,
};

/// `remove_useless_result_rtes`.
pub fn remove_useless_results(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let from = p.st[root].parse.jointree.take().unwrap_or_default();
    let mut work = Results { p, root, with_placeholders: None, dropped: Bitmapset::new() };
    if work.p.st.glob.last_ph_id != 0 {
        let query = Query { jointree: Some(from.clone()), ..work.p.st[root].parse.clone() };
        let baserels = relids_in_from(&from, false, false)?;
        work.with_placeholders = Some(Placeholders { query, baserels, moved: Vec::new() });
    }
    let from = work.in_from(*from)?;
    let Results { with_placeholders, dropped, .. } = work;
    p.st[root].parse.jointree = Some(Box::new(from));
    for (varno, relids) in with_placeholders.map(|w| w.moved).unwrap_or_default() {
        let r = &mut p.st[root];
        let mut change = Substitute { varno, relids: &relids, level: 0 };
        mutate_query(&mut r.parse, &mut change, 0)?;
        fix_append_rels(&mut r.append_rel_list, varno, &relids)?;
    }
    if !dropped.is_empty() {
        forget_joins(p, root, &dropped, &Bitmapset::new())?;
    }
    let r = &mut p.st[root];
    let rtable = &r.parse.rtable;
    r.row_marks.retain(|mark| !is_result(rtable, mark.rti as i32));
    Ok(())
}

/// What is needed only when the query has placeholders.
struct Placeholders {
    /// The query as it was, with the relations changed in its placeholders.
    query: Query,
    baserels: Bitmapset,
    /// The relations that go away, and those the placeholders have instead.
    moved: Vec<(i32, Bitmapset)>,
}

struct Results<'a, 'p> {
    p: &'a mut Planner<'p>,
    root: RootId,
    with_placeholders: Option<Placeholders>,
    /// The outer joins that go away.
    dropped: Bitmapset,
}

fn is_result(rtable: &[Node], varno: i32) -> bool {
    let entry = usize::try_from(varno - 1).ok().and_then(|n| rtable.get(n));
    matches!(entry, Some(Node::RangeTblEntry(rte)) if rte.rtekind == RTEKind::RteResult)
}

/// The conditions as a node of the tree has them.
fn as_quals(quals: Vec<Node>) -> Option<Node> {
    (!quals.is_empty()).then_some(Node::List(quals))
}

/// Adds conditions before those of the node above.
fn put_before(above: &mut Vec<Node>, mut quals: Vec<Node>) {
    quals.append(above);
    *above = quals;
}

impl Results<'_, '_> {
    /// `remove_useless_results_recurse`. `above` are the conditions of the node above when those of this one can go there.
    fn node(&mut self, node: Node, above: Option<&mut Vec<Node>>) -> SqlResult<Node> {
        match node {
            Node::RangeTblRef(_) => Ok(node),
            Node::FromExpr(from) => {
                let mut from = self.in_from(*from)?;
                if from.fromlist.len() == 1 && (from.quals.is_none() || above.is_some()) {
                    if let Some(above) = above {
                        put_before(above, quals_of(from.quals.take()));
                    }
                    return Ok(from.fromlist.remove(0));
                }
                Ok(from.into())
            }
            Node::JoinExpr(join) => self.join(*join, above),
            other => Err(unknown(&other)),
        }
    }

    /// The part for a `FROM`, without moving its conditions above.
    fn in_from(&mut self, from: FromExpr) -> SqlResult<FromExpr> {
        let mut quals = quals_of(from.quals);
        let mut list = from.fromlist;
        let mut gone = Vec::new();
        let mut at = 0;
        while at < list.len() {
            let child = std::mem::take(&mut list[at]);
            list[at] = self.node(child, Some(&mut quals))?;
            let varno = self.result_relid(&list[at]);
            if list.len() > 1 && varno != 0 {
                let whole = FromExpr { fromlist: list.clone(), quals: as_quals(quals.clone()) };
                if !self.is_needed_in(&whole.into(), varno)? {
                    list.remove(at);
                    gone.push(varno);
                    continue;
                }
            }
            at += 1;
        }
        let from = FromExpr { fromlist: list, quals: as_quals(quals) };
        if self.with_placeholders.is_some() {
            gone.sort_unstable();
            for varno in gone {
                self.remove_refs(varno, relids_in_from(&from, true, false)?)?;
            }
        }
        Ok(from)
    }

    /// The side that is left of an inner join or a semijoin.
    fn left_alone(&self, side: Node, quals: Vec<Node>, above: Option<&mut Vec<Node>>) -> Node {
        match above {
            _ if quals.is_empty() => side,
            None => FromExpr { fromlist: vec![side], quals: as_quals(quals) }.into(),
            Some(above) => {
                put_before(above, quals);
                side
            }
        }
    }

    fn join(&mut self, mut join: JoinExpr, mut above: Option<&mut Vec<Node>>) -> SqlResult<Node> {
        let mut quals = quals_of(join.quals.take());
        let missing = || SqlError::internal("a join without its two sides");
        let left = join.larg.take().ok_or_else(missing)?;
        let left = match join.jointype {
            JoinType::JoinInner => self.node(left, Some(&mut quals))?,
            JoinType::JoinLeft => self.node(left, above.as_deref_mut())?,
            _ => self.node(left, None)?,
        };
        let right = join.rarg.take().ok_or_else(missing)?;
        let right = match join.jointype {
            JoinType::JoinInner | JoinType::JoinLeft => self.node(right, Some(&mut quals))?,
            _ => self.node(right, None)?,
        };
        let (of_left, of_right) = (self.result_relid(&left), self.result_relid(&right));
        match join.jointype {
            JoinType::JoinInner => {
                if of_left != 0 && !self.is_needed_in(&right, of_left)? {
                    self.remove_refs_to(of_left, &right)?;
                    return Ok(self.left_alone(right, quals, above));
                }
                if of_right != 0 {
                    self.remove_refs_to(of_right, &left)?;
                    return Ok(self.left_alone(left, quals, above));
                }
            }
            JoinType::JoinLeft => {
                if of_right != 0 && (quals.is_empty() || !self.is_needed(of_right)?) {
                    self.remove_refs_to(of_right, &left)?;
                    self.dropped.insert(join.rtindex as usize);
                    return Ok(left);
                }
            }
            JoinType::JoinSemi => {
                if of_right != 0 {
                    self.remove_refs_to(of_right, &left)?;
                    return Ok(self.left_alone(left, quals, above));
                }
            }
            JoinType::JoinFull | JoinType::JoinAnti => {}
            other => {
                let message = format!("unrecognized join type: {}", other as i32);
                return Err(SqlError::internal(message));
            }
        }
        join.quals = as_quals(quals);
        join.larg = Some(left);
        join.rarg = Some(right);
        Ok(join.into())
    }

    /// `get_result_relid`: the number of the relation if it is one of these, and 0 if not.
    fn result_relid(&self, node: &Node) -> i32 {
        match node {
            Node::RangeTblRef(rel)
                if is_result(&self.p.st[self.root].parse.rtable, rel.rtindex) =>
            {
                rel.rtindex
            }
            _ => 0,
        }
    }

    fn remove_refs_to(&mut self, varno: i32, place: &Node) -> SqlResult<()> {
        if self.with_placeholders.is_none() {
            return Ok(());
        }
        self.remove_refs(varno, relids_in_jointree(place, true, false)?)
    }

    /// `remove_result_refs`: the placeholders that were worked out there are worked out in others.
    fn remove_refs(&mut self, varno: i32, relids: Bitmapset) -> SqlResult<()> {
        let Some(with) = &mut self.with_placeholders else { return Ok(()) };
        mutate_query(&mut with.query, &mut Substitute { varno, relids: &relids, level: 0 }, 0)?;
        with.moved.push((varno, relids));
        Ok(())
    }

    /// `find_dependent_phvs`: whether some placeholder is worked out only in a relation.
    fn is_needed(&self, varno: i32) -> SqlResult<bool> {
        let Some(with) = &self.with_placeholders else { return Ok(false) };
        let mut find = Dependent::new(varno, with);
        Ok(walk_query(&with.query, &mut find, 0)? || self.is_needed_in_children(&mut find)?)
    }

    fn is_needed_in_children(&self, find: &mut Dependent<'_>) -> SqlResult<bool> {
        for info in &self.p.st[self.root].append_rel_list {
            if walk_list(&info.translated_vars, find)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `find_dependent_phvs_in_jointree`: the same for a part of the tree.
    fn is_needed_in(&self, node: &Node, varno: i32) -> SqlResult<bool> {
        let Some(with) = &self.with_placeholders else { return Ok(false) };
        let mut node = node.clone();
        for (varno, relids) in &with.moved {
            mutate(&mut node, &mut Substitute { varno: *varno, relids, level: 0 })?;
        }
        let mut find = Dependent::new(varno, with);
        if find.node(&node)? {
            return Ok(true);
        }
        let mut relids = relids_in_jointree(&node, false, false)?;
        for relid in relids.iter() {
            let rtable = with.query.rtable.get(relid - 1..relid).unwrap_or_default();
            let lateral = matches!(rtable, [Node::RangeTblEntry(rte)] if rte.lateral);
            if lateral && walk_range_table(rtable, &mut find, 0)? {
                return Ok(true);
            }
        }
        relids.remove(varno as usize);
        find.siblings = Some(relids);
        walk_query(&with.query, &mut find, 0)
    }
}

/// `find_dependent_phvs_walker`, and with `siblings` `find_nested_dependent_phvs_walker`.
struct Dependent<'a> {
    relids: Bitmapset,
    baserels: &'a Bitmapset,
    /// The other relations of the part looked at: only the placeholders inside one that is worked out in some of them are
    /// looked at.
    siblings: Option<Bitmapset>,
    level: u32,
}

impl<'a> Dependent<'a> {
    fn new(varno: i32, with: &'a Placeholders) -> Self {
        let relids = Bitmapset::singleton(varno as usize);
        Self { relids, baserels: &with.baserels, siblings: None, level: 0 }
    }
}

impl Walk for Dependent<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        if let Node::PlaceHolderVar(phv) = node
            && phv.phlevelsup == self.level
        {
            let rels = phv.phrels.intersect(self.baserels);
            let Some(siblings) = &self.siblings else {
                return Ok(rels == self.relids || walk_children(node, self)?);
            };
            let outside = !self.relids.is_subset(&rels)
                && rels.overlaps(siblings)
                && !siblings.is_subset(&rels);
            if outside && let Some(expr) = &phv.phexpr {
                let siblings = self.siblings.take();
                let found = self.node(expr);
                self.siblings = siblings;
                if found? {
                    return Ok(true);
                }
            }
        }
        walk_children(node, self)
    }

    fn query(&mut self, query: &Query) -> SqlResult<bool> {
        self.level += 1;
        let found = walk_query(query, self, 0);
        self.level -= 1;
        found
    }
}

/// `substitute_phv_relids`: the placeholders worked out in a relation are worked out in others.
struct Substitute<'a> {
    varno: i32,
    relids: &'a Bitmapset,
    level: u32,
}

impl Mutate for Substitute<'_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        if let Node::PlaceHolderVar(phv) = node
            && phv.phlevelsup == self.level
            && phv.phrels.contains(self.varno as usize)
        {
            phv.phrels = phv.phrels.union(self.relids);
            phv.phrels.remove(self.varno as usize);
        }
        mutate_children(node, self)
    }

    fn query(&mut self, query: &mut Query) -> SqlResult<()> {
        self.level += 1;
        let result = mutate_query(query, self, 0);
        self.level -= 1;
        result
    }
}

/// Changes a relation for others in the expressions of a node.
pub fn substitute_placeholder_relids(
    node: &mut Node,
    varno: i32,
    relids: &Bitmapset,
) -> SqlResult<()> {
    let mut change = Substitute { varno, relids, level: 0 };
    crate::util::walk::mutate_query_or_expr(node, &mut change, 0)
}

/// `fix_append_rel_relids`.
pub fn fix_append_rels(
    infos: &mut [teseladb_rel_nodes::AppendRelInfo],
    varno: i32,
    relids: &Bitmapset,
) -> SqlResult<()> {
    for info in infos {
        if info.child_relid as i32 == varno {
            let only = relids.single();
            let only = only.ok_or_else(|| SqlError::internal("bitmapset has multiple members"))?;
            info.child_relid = only as _;
        }
        for node in &mut info.translated_vars {
            substitute_placeholder_relids(node, varno, relids)?;
        }
    }
    Ok(())
}
