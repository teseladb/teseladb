//! Translated from the parts of rewrite/rewriteManip.c of the reference (see NOTICE) that the planner uses: changes of the
//! columns of an expression.

use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, CoercionForm, ConvertRowtypeExpr, Node, Query, RTEKind, Var};

use super::clauses::contain_sublink;
use super::walk::{
    EXAMINE_RTES_BEFORE, Mutate, Walk, mutate_children, mutate_query, mutate_query_or_expr,
    mutate_range_table, walk_children, walk_query, walk_query_or_expr,
};

/// How the numbers of the relations change.
#[derive(Clone, Copy)]
enum Renumbering {
    /// All of them go up.
    Offset(i32),
    /// One becomes another. A number that is not of the range table only leaves the sets of relations.
    One { from: i32, to: i32 },
}

impl Renumbering {
    fn number(self, old: i32) -> i32 {
        match self {
            Renumbering::Offset(offset) => old + offset,
            Renumbering::One { from, to } if from == old => to,
            Renumbering::One { .. } => old,
        }
    }

    fn unsigned(self, old: &mut u32) {
        let new = i32::try_from(*old).map(|old| self.number(old));
        if let Some(new) = new.ok().and_then(|new| u32::try_from(new).ok()) {
            *old = new;
        }
    }

    /// A field where 0 is none.
    fn optional(self, old: &mut i32) {
        if *old != 0 {
            *old = self.number(*old);
        }
    }

    fn set(self, old: &mut Bitmapset) {
        match self {
            Renumbering::Offset(offset) => {
                let mut new = Bitmapset::new();
                for member in old.iter() {
                    new.insert(member.saturating_add_signed(offset as isize));
                }
                *old = new;
            }
            Renumbering::One { from, to } => {
                if usize::try_from(from).is_ok_and(|from| old.remove(from))
                    && let Ok(to) = usize::try_from(to)
                {
                    old.insert(to);
                }
            }
        }
    }
}

struct Renumber {
    how: Renumbering,
    level: u32,
}

impl Mutate for Renumber {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        let (how, own) = (self.how, self.level == 0);
        match node {
            Node::Var(v) => {
                if v.varlevelsup == self.level {
                    v.varno = how.number(v.varno);
                    how.set(&mut v.varnullingrels);
                    if v.varnosyn > 0 {
                        how.unsigned(&mut v.varnosyn);
                    }
                }
                return Ok(());
            }
            Node::PlaceHolderVar(phv) if phv.phlevelsup == self.level => {
                how.set(&mut phv.phrels);
                how.set(&mut phv.phnullingrels);
            }
            Node::CurrentOfExpr(e) if own => how.unsigned(&mut e.cvarno),
            Node::RangeTblRef(r) if own => r.rtindex = how.number(r.rtindex),
            Node::JoinExpr(j) if own => how.optional(&mut j.rtindex),
            Node::PlanRowMark(mark) if own => {
                how.unsigned(&mut mark.rti);
                how.unsigned(&mut mark.prti);
            }
            Node::AppendRelInfo(info) if own => {
                how.unsigned(&mut info.parent_relid);
                how.unsigned(&mut info.child_relid);
            }
            _ => {}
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

fn renumber(node: &mut Node, how: Renumbering, level: u32) -> SqlResult<()> {
    if let Node::Query(query) = node
        && level == 0
    {
        how.optional(&mut query.result_relation);
        how.optional(&mut query.merge_target_relation);
        if let Some(conflict) = &mut query.on_conflict {
            how.optional(&mut conflict.excl_rel_index);
        }
        for mark in &mut query.row_marks {
            if let Node::RowMarkClause(mark) = mark {
                how.unsigned(&mut mark.rti);
            }
        }
    }
    mutate_query_or_expr(node, &mut Renumber { how, level }, 0)
}

/// Adds a number to those of the relations of a level.
pub fn offset_var_nodes(node: &mut Node, offset: i32, level: u32) -> SqlResult<()> {
    renumber(node, Renumbering::Offset(offset), level)
}

/// Changes the number of a relation of a level.
pub fn change_var_nodes(node: &mut Node, from: i32, to: i32, level: u32) -> SqlResult<()> {
    renumber(node, Renumbering::One { from, to }, level)
}

struct IncrementLevels {
    delta: i32,
    min: u32,
}

impl IncrementLevels {
    fn level(&self, level: &mut u32) {
        if *level >= self.min {
            *level = level.saturating_add_signed(self.delta);
        }
    }
}

impl Mutate for IncrementLevels {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        match node {
            Node::Var(v) => {
                self.level(&mut v.varlevelsup);
                return Ok(());
            }
            Node::CurrentOfExpr(_) => {
                return if self.min == 0 {
                    Err(SqlError::internal("cannot push down CurrentOfExpr"))
                } else {
                    Ok(())
                };
            }
            Node::Aggref(a) => self.level(&mut a.agglevelsup),
            Node::GroupingFunc(g) => self.level(&mut g.agglevelsup),
            Node::PlaceHolderVar(p) => self.level(&mut p.phlevelsup),
            Node::ReturningExpr(r) => {
                if u32::try_from(r.retlevelsup).is_ok_and(|level| level >= self.min) {
                    r.retlevelsup += self.delta;
                }
            }
            Node::RangeTblEntry(entry) => {
                if entry.rtekind == RTEKind::RteCte {
                    self.level(&mut entry.ctelevelsup);
                }
                return Ok(());
            }
            _ => {}
        }
        mutate_children(node, self)
    }

    fn query(&mut self, query: &mut Query) -> SqlResult<()> {
        self.min += 1;
        let result = mutate_query(query, self, EXAMINE_RTES_BEFORE);
        self.min -= 1;
        result
    }
}

/// Moves an expression to another level: what is of the level `min` or of an outer one goes `delta` further out.
pub fn increment_levels(node: &mut Node, delta: i32, min: u32) -> SqlResult<()> {
    mutate_query_or_expr(node, &mut IncrementLevels { delta, min }, EXAMINE_RTES_BEFORE)
}

/// The same for the entries of a range table.
pub fn increment_levels_of_rtable(rtable: &mut [Node], delta: i32, min: u32) -> SqlResult<()> {
    mutate_range_table(rtable, &mut IncrementLevels { delta, min }, EXAMINE_RTES_BEFORE)
}

/// Whether an expression uses a relation of a level.
pub fn relation_used(node: &Node, varno: i32, level: u32) -> SqlResult<bool> {
    struct Used(i32, u32);
    impl Walk for Used {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            let own = self.1 == 0;
            match node {
                Node::Var(v) => Ok(v.varlevelsup == self.1
                    && (v.varno == self.0
                        || usize::try_from(self.0).is_ok_and(|n| v.varnullingrels.contains(n)))),
                Node::CurrentOfExpr(e) => Ok(own && i64::from(e.cvarno) == i64::from(self.0)),
                Node::RangeTblRef(r) => Ok(own && r.rtindex == self.0),
                Node::JoinExpr(j) if own && j.rtindex == self.0 => Ok(true),
                node => walk_children(node, self),
            }
        }

        fn query(&mut self, query: &Query) -> SqlResult<bool> {
            self.1 += 1;
            let found = walk_query(query, self, 0);
            self.1 -= 1;
            found
        }
    }
    walk_query_or_expr(node, &mut Used(varno, level), 0)
}

fn has(set: &Bitmapset, varno: i32) -> bool {
    usize::try_from(varno).is_ok_and(|varno| set.contains(varno))
}

/// Says that some joins can make null the columns of some relations, or of all of them.
pub fn add_nulling_relids(
    node: &mut Node,
    target: Option<&Bitmapset>,
    added: &Bitmapset,
) -> SqlResult<()> {
    struct Add<'a>(Option<&'a Bitmapset>, &'a Bitmapset, u32);
    impl Mutate for Add<'_> {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            match node {
                Node::Var(v)
                    if v.varlevelsup == self.2 && self.0.is_none_or(|t| has(t, v.varno)) =>
                {
                    v.varnullingrels = v.varnullingrels.union(self.1);
                    Ok(())
                }
                Node::PlaceHolderVar(p)
                    if p.phlevelsup == self.2 && self.0.is_none_or(|t| p.phrels.overlaps(t)) =>
                {
                    p.phnullingrels = p.phnullingrels.union(self.1);
                    Ok(())
                }
                node => mutate_children(node, self),
            }
        }

        fn query(&mut self, query: &mut Query) -> SqlResult<()> {
            self.2 += 1;
            let result = mutate_query(query, self, 0);
            self.2 -= 1;
            result
        }
    }
    mutate_query_or_expr(node, &mut Add(target, added, 0), 0)
}

/// Says that some joins no longer make null the columns, but for those of some relations.
pub fn remove_nulling_relids(
    node: &mut Node,
    removed: &Bitmapset,
    except: &Bitmapset,
) -> SqlResult<()> {
    struct Remove<'a>(&'a Bitmapset, &'a Bitmapset, u32);
    impl Mutate for Remove<'_> {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            match node {
                Node::Var(v) if v.varlevelsup == self.2 && !has(self.1, v.varno) => {
                    v.varnullingrels = v.varnullingrels.difference(self.0);
                }
                Node::PlaceHolderVar(p) if p.phlevelsup == self.2 && !p.phrels.overlaps(self.1) => {
                    p.phnullingrels = p.phnullingrels.difference(self.0);
                    p.phrels = p.phrels.difference(self.0);
                }
                _ => {}
            }
            mutate_children(node, self)
        }

        fn query(&mut self, query: &mut Query) -> SqlResult<()> {
            self.2 += 1;
            let result = mutate_query(query, self, 0);
            self.2 -= 1;
            result
        }
    }
    mutate_query_or_expr(node, &mut Remove(removed, except, 0), 0)
}

/// Gives another expression for each column of a relation. What it gives has to be at the level of the column. `sublinks`
/// says whether the query around the expression has subqueries, and is set when one comes in.
pub fn replace_rte_variables(
    node: &mut Node,
    varno: i32,
    level: u32,
    replace: &mut dyn FnMut(&Var) -> SqlResult<Node>,
    sublinks: Option<&mut bool>,
) -> SqlResult<()> {
    let inserted = match (&*node, &sublinks) {
        (Node::Query(query), _) => query.has_sub_links,
        (_, Some(sublinks)) => **sublinks,
        _ => false,
    };
    let mut change = ReplaceVars { varno, level, replace, inserted };
    mutate_query_or_expr(node, &mut change, 0)?;
    if change.inserted {
        match (node, sublinks) {
            (Node::Query(query), _) => query.has_sub_links = true,
            (_, Some(sublinks)) => *sublinks = true,
            _ => {
                return Err(SqlError::internal(
                    "replace_rte_variables inserted a SubLink, but has noplace to record it",
                ));
            }
        }
    }
    Ok(())
}

struct ReplaceVars<'a> {
    varno: i32,
    level: u32,
    replace: &'a mut dyn FnMut(&Var) -> SqlResult<Node>,
    inserted: bool,
}

impl Mutate for ReplaceVars<'_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        if let Node::Var(v) = &*node
            && v.varno == self.varno
            && v.varlevelsup == self.level
        {
            let new = (self.replace)(v)?;
            self.inserted = self.inserted || contain_sublink(&new)?;
            *node = new;
            return Ok(());
        }
        mutate_children(node, self)
    }

    fn query(&mut self, query: &mut Query) -> SqlResult<()> {
        self.level += 1;
        let outer = std::mem::replace(&mut self.inserted, query.has_sub_links);
        let result = mutate_query(query, self, 0);
        query.has_sub_links |= self.inserted;
        self.inserted = outer;
        self.level -= 1;
        result
    }
}

/// Changes the numbers of the columns of a relation for those of another with the same columns in other places. A whole row
/// is converted to the type it had when `to_rowtype` is another. Returns whether there was a whole row.
pub fn map_variable_attnos(
    node: &mut Node,
    varno: i32,
    level: u32,
    map: &[i16],
    to_rowtype: Oid,
) -> SqlResult<bool> {
    let mut change = MapAttnos { varno, level, map, to_rowtype, whole_row: false };
    mutate_query_or_expr(node, &mut change, 0)?;
    Ok(change.whole_row)
}

struct MapAttnos<'a> {
    varno: i32,
    level: u32,
    map: &'a [i16],
    to_rowtype: Oid,
    whole_row: bool,
}

impl MapAttnos<'_> {
    fn is_target(&self, v: &Var) -> bool {
        v.varno == self.varno && v.varlevelsup == self.level
    }

    fn converts(&self, v: &Var) -> bool {
        self.to_rowtype.is_valid() && self.to_rowtype != v.vartype
    }
}

impl Mutate for MapAttnos<'_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        match node {
            Node::Var(v) if self.is_target(v) => {
                if v.varattno > 0 {
                    let new = self.map.get(v.varattno as usize - 1).copied().unwrap_or(0);
                    if new == 0 {
                        return Err(SqlError::internal(format!(
                            "unexpected varattno {} in expression to be mapped",
                            v.varattno
                        )));
                    }
                    v.varattno = new;
                    if i64::from(v.varnosyn) == i64::from(self.varno) {
                        v.varattnosyn = new;
                    }
                } else if v.varattno == 0 {
                    self.whole_row = true;
                    if self.converts(v) {
                        let resulttype = std::mem::replace(&mut v.vartype, self.to_rowtype);
                        let arg = Some(std::mem::take(node));
                        *node = ConvertRowtypeExpr {
                            arg,
                            resulttype,
                            convertformat: CoercionForm::CoerceImplicitCast,
                            location: -1,
                        }
                        .into();
                    }
                }
                Ok(())
            }
            // Of two conversions one after the other, one is enough.
            Node::ConvertRowtypeExpr(e) => {
                if let Some(Node::Var(v)) = &mut e.arg
                    && self.is_target(v)
                    && v.varattno == 0
                    && self.converts(v)
                {
                    self.whole_row = true;
                    v.vartype = self.to_rowtype;
                    return Ok(());
                }
                mutate_children(node, self)
            }
            node => mutate_children(node, self),
        }
    }

    fn query(&mut self, query: &mut Query) -> SqlResult<()> {
        self.level += 1;
        let result = mutate_query(query, self, 0);
        self.level -= 1;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::and_clause;
    use crate::util::var::{pull_varnos, pull_vars_of_level};
    use teseladb_rel_nodes::{
        FromExpr, INVALID_VAR, JoinExpr, RangeTblEntry, RangeTblRef, SubLink,
    };

    fn var(varno: i32, varlevelsup: u32) -> Var {
        Var { varno, varattno: 2, varlevelsup, varnosyn: 1, varattnosyn: 2, ..Var::default() }
    }

    fn set(members: &[usize]) -> Bitmapset {
        let mut set = Bitmapset::new();
        members.iter().for_each(|m| {
            set.insert(*m);
        });
        set
    }

    /// `v1 AND EXISTS (SELECT v2, outer v1 FROM t2, with_one)`.
    fn tree() -> Node {
        let with = RangeTblEntry {
            rtekind: RTEKind::RteCte,
            ctename: Some("w".into()),
            ctelevelsup: 1,
            ..RangeTblEntry::default()
        };
        let query = Query {
            target_list: vec![var(2, 0).into(), var(1, 1).into()],
            rtable: vec![with.into()],
            ..Query::default()
        };
        let link = SubLink { subselect: Some(query.into()), ..SubLink::default() };
        and_clause(vec![var(1, 0).into(), link.into()])
    }

    fn inner(node: &Node) -> &Query {
        let Node::BoolExpr(e) = node else { panic!() };
        let Node::SubLink(link) = &e.args[1] else { panic!() };
        let Some(Node::Query(query)) = &link.subselect else { panic!() };
        query
    }

    #[test]
    fn the_numbers_of_a_level_change_and_the_others_do_not() {
        let mut node = tree();
        offset_var_nodes(&mut node, 3, 0).unwrap();
        assert_eq!(pull_varnos(None, &node), Ok(set(&[4])));
        assert_eq!(inner(&node).target_list[0], var(2, 0).into());
        change_var_nodes(&mut node, 4, 7, 0).unwrap();
        assert_eq!(pull_varnos(None, &node), Ok(set(&[7])));
    }

    #[test]
    fn a_query_changes_its_own_references() {
        let join = JoinExpr {
            larg: Some(RangeTblRef { rtindex: 1 }.into()),
            rarg: Some(RangeTblRef { rtindex: 2 }.into()),
            rtindex: 3,
            ..JoinExpr::default()
        };
        let mut node = Node::from(Query {
            result_relation: 1,
            jointree: Some(Box::new(FromExpr { fromlist: vec![join.into()], quals: None })),
            ..Query::default()
        });
        offset_var_nodes(&mut node, 10, 0).unwrap();
        for used in [11, 12, 13] {
            assert_eq!(relation_used(&node, used, 0), Ok(true));
        }
        assert_eq!(relation_used(&node, 1, 0), Ok(false));
        let Node::Query(query) = &node else { panic!() };
        // What has no relation goes on having none.
        assert_eq!((query.result_relation, query.merge_target_relation), (11, 0));
    }

    #[test]
    fn a_removed_relation_leaves_the_sets() {
        let mut node = Var { varnullingrels: set(&[3, 5]), ..var(1, 0) }.into();
        change_var_nodes(&mut node, 3, INVALID_VAR, 0).unwrap();
        assert_eq!(pull_varnos(None, &node), Ok(set(&[1, 5])));
    }

    #[test]
    fn a_tree_goes_to_an_inner_level_whole() {
        let mut node = tree();
        increment_levels(&mut node, 1, 0).unwrap();
        assert_eq!(pull_vars_of_level(&node, 1).unwrap().len(), 2);
        let query = inner(&node);
        assert_eq!(query.target_list, [var(2, 0).into(), var(1, 2).into()]);
        assert!(matches!(&query.rtable[0], Node::RangeTblEntry(e) if e.ctelevelsup == 2));
        increment_levels(&mut node, -1, 1).unwrap();
        assert_eq!(node, tree());
    }

    #[test]
    fn a_join_makes_columns_null_and_stops_doing_it() {
        let mut node = and_clause(vec![var(1, 0).into(), var(2, 0).into()]);
        let before = node.clone();
        add_nulling_relids(&mut node, Some(&set(&[2])), &set(&[4])).unwrap();
        assert_eq!(pull_varnos(None, &node), Ok(set(&[1, 2, 4])));
        let mut kept = node.clone();
        remove_nulling_relids(&mut kept, &set(&[4]), &set(&[2])).unwrap();
        assert_eq!(kept, node);
        remove_nulling_relids(&mut node, &set(&[4]), &Bitmapset::new()).unwrap();
        assert_eq!(node, before);
    }

    #[test]
    fn a_subquery_that_comes_in_is_noted_where_it_comes() {
        let link = Node::from(SubLink::default());
        let mut replace = |_: &Var| Ok(link.clone());
        let mut node = tree();
        let mut sublinks = false;
        replace_rte_variables(&mut node, 1, 0, &mut replace, Some(&mut sublinks)).unwrap();
        assert!(sublinks && inner(&node).has_sub_links);
        assert_eq!(inner(&node).target_list[1], link);
        let mut alone = Node::from(var(1, 0));
        assert_eq!(
            replace_rte_variables(&mut alone, 1, 0, &mut replace, None).unwrap_err().message,
            "replace_rte_variables inserted a SubLink, but has noplace to record it"
        );
    }

    #[test]
    fn columns_go_to_their_place_in_another_table() {
        let map =
            |node: &mut Node, attnos: &[i16]| map_variable_attnos(node, 1, 0, attnos, Oid(77));
        let mut node = var(1, 0).into();
        assert_eq!(map(&mut node, &[3, 5]), Ok(false));
        assert_eq!(node, Var { varattno: 5, varattnosyn: 5, ..var(1, 0) }.into());
        assert_eq!(
            map(&mut node, &[1]).unwrap_err().message,
            "unexpected varattno 5 in expression to be mapped"
        );
        let row = Var { varattno: 0, vartype: Oid(70), ..var(1, 0) };
        let mut node = Node::from(row.clone());
        assert_eq!(map(&mut node, &[]), Ok(true));
        let Node::ConvertRowtypeExpr(e) = &node else { panic!("{node:?}") };
        assert_eq!(
            (e.resulttype, &e.arg),
            (Oid(70), &Some(Var { vartype: Oid(77), ..row }.into()))
        );
    }
}
