//! Translated from `get_relids_in_jointree` and `find_jointree_node_for_rel` of optimizer/prep/prepjointree.c and
//! `find_subquery_safe_quals` of optimizer/util/clauses.c of the reference (see NOTICE): what the tree of the joins has.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, FromExpr, JoinExpr, JoinType, Node, Query};

use crate::util::var::add_relid;

pub(crate) fn unknown(node: &Node) -> SqlError {
    SqlError::internal(format!("unrecognized node in a join tree: {node:?}"))
}

/// The two sides of a join.
fn sides(join: &JoinExpr) -> impl Iterator<Item = &Node> {
    join.larg.iter().chain(&join.rarg)
}

/// The relations of a part of the tree of the joins, with the outer joins, the inner joins, both or none.
pub fn relids_in_jointree(node: &Node, outer: bool, inner: bool) -> SqlResult<Bitmapset> {
    let mut relids = Bitmapset::new();
    collect(node, outer, inner, &mut relids)?;
    Ok(relids)
}

/// The same for the whole tree of a query.
pub fn relids_in_from(from: &FromExpr, outer: bool, inner: bool) -> SqlResult<Bitmapset> {
    let mut relids = Bitmapset::new();
    from.fromlist.iter().try_for_each(|node| collect(node, outer, inner, &mut relids))?;
    Ok(relids)
}

fn collect(node: &Node, outer: bool, inner: bool, relids: &mut Bitmapset) -> SqlResult<()> {
    match node {
        Node::Null => Ok(()),
        Node::RangeTblRef(rel) => add_relid(relids, rel.rtindex),
        Node::FromExpr(from) => {
            from.fromlist.iter().try_for_each(|node| collect(node, outer, inner, relids))
        }
        Node::JoinExpr(join) => {
            sides(join).try_for_each(|node| collect(node, outer, inner, relids))?;
            let wanted = if join.jointype == JoinType::JoinInner { inner } else { outer };
            if wanted && join.rtindex != 0 { add_relid(relids, join.rtindex) } else { Ok(()) }
        }
        other => Err(unknown(other)),
    }
}

/// The node of a relation or of a join in a list of parts of the tree.
fn find<'a>(
    nodes: impl IntoIterator<Item = &'a Node>,
    rtindex: i32,
) -> SqlResult<Option<&'a Node>> {
    for node in nodes {
        let found = match node {
            Node::Null => None,
            Node::RangeTblRef(rel) => (rel.rtindex == rtindex).then_some(node),
            Node::FromExpr(from) => find(&from.fromlist, rtindex)?,
            Node::JoinExpr(join) if join.rtindex == rtindex => Some(node),
            Node::JoinExpr(join) => find(sides(join), rtindex)?,
            other => return Err(unknown(other)),
        };
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// The relations a join joins, with the outer joins among them.
pub fn relids_for_join(query: &Query, rtindex: i32) -> SqlResult<Bitmapset> {
    let from = query.jointree.iter().flat_map(|from| &from.fromlist);
    let join = find(from, rtindex)?
        .ok_or_else(|| SqlError::internal(format!("could not find join node {rtindex}")))?;
    relids_in_jointree(join, true, false)
}

/// The conditions every row of a query fulfils, without those an outer join leaves out.
pub fn safe_quals(from: &FromExpr) -> SqlResult<Vec<Node>> {
    let mut quals = Vec::new();
    collect_quals_of_from(from, &mut quals)?;
    Ok(quals)
}

fn collect_quals_of_from(from: &FromExpr, quals: &mut Vec<Node>) -> SqlResult<()> {
    from.fromlist.iter().try_for_each(|node| collect_quals(node, quals))?;
    quals.extend(from.quals.clone());
    Ok(())
}

fn collect_quals(node: &Node, quals: &mut Vec<Node>) -> SqlResult<()> {
    match node {
        Node::Null | Node::RangeTblRef(_) => Ok(()),
        Node::FromExpr(from) => collect_quals_of_from(from, quals),
        Node::JoinExpr(join) => match join.jointype {
            JoinType::JoinInner => {
                sides(join).try_for_each(|node| collect_quals(node, quals))?;
                quals.extend(join.quals.clone());
                Ok(())
            }
            JoinType::JoinLeft | JoinType::JoinSemi | JoinType::JoinAnti => {
                join.larg.iter().try_for_each(|node| collect_quals(node, quals))
            }
            JoinType::JoinRight => join.rarg.iter().try_for_each(|node| collect_quals(node, quals)),
            JoinType::JoinFull => Ok(()),
            other => Err(SqlError::internal(format!("unrecognized join type: {}", other as i32))),
        },
        other => Err(unknown(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::bool_const;
    use teseladb_rel_nodes::RangeTblRef;

    fn rel(rtindex: i32) -> Node {
        RangeTblRef { rtindex }.into()
    }

    fn join(jointype: JoinType, larg: Node, rarg: Node, rtindex: i32) -> Node {
        let quals = Some(bool_const(Some(rtindex % 2 == 0)));
        JoinExpr {
            jointype,
            larg: Some(larg),
            rarg: Some(rarg),
            quals,
            rtindex,
            ..JoinExpr::default()
        }
        .into()
    }

    /// `(1 LEFT JOIN 2) JOIN 4`
    fn tree() -> FromExpr {
        let left = join(JoinType::JoinLeft, rel(1), rel(2), 3);
        FromExpr { fromlist: vec![join(JoinType::JoinInner, left, rel(4), 6)], quals: None }
    }

    #[test]
    fn the_joins_are_there_when_they_are_wanted() {
        let relids = |outer, inner| {
            relids_in_from(&tree(), outer, inner).unwrap().iter().collect::<Vec<_>>()
        };
        assert_eq!(relids(false, false), [1, 2, 4]);
        assert_eq!(relids(true, false), [1, 2, 3, 4]);
        assert_eq!(relids(true, true), [1, 2, 3, 4, 6]);
    }

    #[test]
    fn a_join_is_found_by_its_number() {
        let query = Query { jointree: Some(Box::new(tree())), ..Query::default() };
        let relids = relids_for_join(&query, 3).unwrap();
        assert_eq!(relids.iter().collect::<Vec<_>>(), [1, 2, 3]);
        let error = relids_for_join(&query, 9).unwrap_err();
        assert_eq!(error.message, "could not find join node 9");
    }

    #[test]
    fn the_condition_of_an_outer_join_does_not_hold_for_every_row() {
        assert_eq!(safe_quals(&tree()).unwrap(), [bool_const(Some(true))]);
    }
}
