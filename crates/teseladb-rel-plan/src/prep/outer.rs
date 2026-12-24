//! Translated from `reduce_outer_joins` of optimizer/prep/prepjointree.c of the reference (see NOTICE): an outer join whose
//! rows without a pair do not pass a condition is another kind of join.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, FromExpr, JoinExpr, JoinType, Node, Query, RTEKind};

use crate::info::{Planner, RootId};
use crate::util::manip::remove_nulling_relids;
use crate::util::nonnull::{
    Columns, find_forced_null_var, find_forced_null_vars, find_nonnullable_rels,
    find_nonnullable_vars,
};
use crate::util::plancat::find_not_null_columns;

use super::jointree::unknown;

/// `reduce_outer_joins_pass1_state`: what a part of the tree has.
#[derive(Debug, Default)]
struct Part {
    relids: Bitmapset,
    contains_outer: bool,
    /// The relations an outer join of this part can make null.
    nullable: Bitmapset,
    parts: Vec<Part>,
}

/// `reduce_outer_joins_pass2_state`: the joins that changed.
#[derive(Debug, Default)]
struct Reduced {
    inner: Bitmapset,
    anti: Bitmapset,
    /// The full joins that keep the rows of one side, and the relations of the side that can still be null.
    full: Vec<(usize, Bitmapset)>,
}

/// `reduce_outer_joins`.
pub fn reduce_outer_joins(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let mut from = p.st[root].parse.jointree.take().unwrap_or_default();
    let part = look_from(&from)?;
    let mut done = Reduced::default();
    if part.contains_outer {
        reduce_from(p, root, &mut from, &part, &mut done, &Known::default())?;
    }
    p.st[root].parse.jointree = Some(from);
    let none = Bitmapset::new();
    if !done.inner.is_empty() {
        forget_joins(p, root, &done.inner, &none)?;
    }
    for (join, side) in &done.full {
        forget_joins(p, root, &Bitmapset::singleton(*join), side)?;
    }
    if !done.anti.is_empty()
        && let Some(from) = &mut p.st[root].parse.jointree
    {
        strip_from(from, &done.anti)?;
    }
    Ok(())
}

/// Says in the whole query that some joins no longer make null the columns, but for those of some relations.
pub fn forget_joins(
    p: &mut Planner<'_>,
    root: RootId,
    joins: &Bitmapset,
    except: &Bitmapset,
) -> SqlResult<()> {
    let mut query: Node = std::mem::take(&mut p.st[root].parse).into();
    let result = remove_nulling_relids(&mut query, joins, except);
    if let Node::Query(query) = query {
        p.st[root].parse = *query;
    }
    result?;
    for info in &mut p.st[root].append_rel_list {
        for node in &mut info.translated_vars {
            remove_nulling_relids(node, joins, except)?;
        }
    }
    Ok(())
}

/// `reduce_outer_joins_pass1`.
fn look(node: &Node) -> SqlResult<Part> {
    match node {
        Node::Null => Ok(Part::default()),
        Node::RangeTblRef(rel) => {
            let relids = Bitmapset::singleton(rel.rtindex as usize);
            Ok(Part { relids, ..Part::default() })
        }
        Node::FromExpr(from) => look_from(from),
        Node::JoinExpr(join) => look_join(join),
        other => Err(unknown(other)),
    }
}

fn look_from(from: &FromExpr) -> SqlResult<Part> {
    let mut whole = Part::default();
    for node in &from.fromlist {
        let part = look(node)?;
        whole.relids = whole.relids.union(&part.relids);
        whole.contains_outer |= part.contains_outer;
        whole.nullable = whole.nullable.union(&part.nullable);
        whole.parts.push(part);
    }
    Ok(whole)
}

fn look_join(join: &JoinExpr) -> SqlResult<Part> {
    let left = look(join.larg.as_ref().unwrap_or(&Node::Null))?;
    let right = look(join.rarg.as_ref().unwrap_or(&Node::Null))?;
    let (of_left, of_right) = match join.jointype {
        JoinType::JoinInner | JoinType::JoinSemi => (&left.nullable, &right.nullable),
        JoinType::JoinLeft | JoinType::JoinAnti => (&left.nullable, &right.relids),
        JoinType::JoinRight => (&left.relids, &right.nullable),
        JoinType::JoinFull => (&left.relids, &right.relids),
        other => return Err(wrong_type(other)),
    };
    let plain = matches!(join.jointype, JoinType::JoinInner | JoinType::JoinSemi);
    Ok(Part {
        relids: left.relids.union(&right.relids),
        contains_outer: !plain || left.contains_outer || right.contains_outer,
        nullable: of_left.union(of_right),
        parts: vec![left, right],
    })
}

fn wrong_type(jointype: JoinType) -> SqlError {
    SqlError::internal(format!("unrecognized join type: {}", jointype as i32))
}

/// What the conditions above say: the relations that cannot be all null, and the columns that have to be null.
#[derive(Clone, Default)]
struct Known {
    nonnullable: Bitmapset,
    forced_null: Columns,
}

impl Known {
    fn of(p: &mut Planner<'_>, quals: Option<&Node>) -> SqlResult<Self> {
        let quals = clauses(quals);
        Ok(Self {
            nonnullable: find_nonnullable_rels(p.s, quals)?,
            forced_null: find_forced_null_vars(quals),
        })
    }

    fn with(mut self, other: &Self) -> Self {
        self.nonnullable = self.nonnullable.union(&other.nonnullable);
        self.forced_null.add(&other.forced_null);
        self
    }
}

fn clauses(quals: Option<&Node>) -> &[Node] {
    match quals {
        Some(Node::List(list)) => list,
        Some(node) => std::slice::from_ref(node),
        None => &[],
    }
}

/// `reduce_outer_joins_pass2`.
fn reduce(
    p: &mut Planner<'_>,
    root: RootId,
    node: Option<&mut Node>,
    part: &Part,
    done: &mut Reduced,
    known: &Known,
) -> SqlResult<()> {
    match node {
        Some(Node::FromExpr(from)) => reduce_from(p, root, from, part, done, known),
        Some(Node::JoinExpr(join)) => reduce_join(p, root, join, part, done, known),
        Some(other) => Err(unknown(other)),
        None => Err(SqlError::internal("reached empty jointree")),
    }
}

fn reduce_from(
    p: &mut Planner<'_>,
    root: RootId,
    from: &mut FromExpr,
    part: &Part,
    done: &mut Reduced,
    known: &Known,
) -> SqlResult<()> {
    let known = Known::of(p, from.quals.as_ref())?.with(known);
    for (node, part) in from.fromlist.iter_mut().zip(&part.parts) {
        if part.contains_outer {
            reduce(p, root, Some(node), part, done, &known)?;
        }
    }
    Ok(())
}

/// The kind a join is once it is known which of its sides cannot be null, and the side a full join still makes null.
fn reduced_type(
    jointype: JoinType,
    (left, right): (bool, bool),
) -> SqlResult<(JoinType, Option<usize>)> {
    Ok(match jointype {
        JoinType::JoinLeft if right => (JoinType::JoinInner, None),
        JoinType::JoinRight if left => (JoinType::JoinInner, None),
        JoinType::JoinFull if left && right => (JoinType::JoinInner, None),
        JoinType::JoinFull if left => (JoinType::JoinLeft, Some(1)),
        JoinType::JoinFull if right => (JoinType::JoinRight, Some(0)),
        JoinType::JoinInner
        | JoinType::JoinLeft
        | JoinType::JoinRight
        | JoinType::JoinFull
        | JoinType::JoinSemi
        | JoinType::JoinAnti => (jointype, None),
        other => return Err(wrong_type(other)),
    })
}

fn reduce_join(
    p: &mut Planner<'_>,
    root: RootId,
    join: &mut JoinExpr,
    part: &Part,
    done: &mut Reduced,
    known: &Known,
) -> SqlResult<()> {
    let [left, right] = &part.parts[..] else {
        return Err(SqlError::internal("a join without its two sides"));
    };
    let (mut left, mut right) = (left, right);
    let cannot = |side: &Part| known.nonnullable.overlaps(&side.relids);
    let (mut jointype, side) = reduced_type(join.jointype, (cannot(left), cannot(right)))?;
    if let Some(side) = side {
        done.full.push((join.rtindex as usize, part.parts[side].relids.clone()));
    }
    if jointype == JoinType::JoinRight {
        std::mem::swap(&mut join.larg, &mut join.rarg);
        std::mem::swap(&mut left, &mut right);
        jointype = JoinType::JoinLeft;
    }
    // A column that cannot be null in a pair and has to be: only the rows without a pair are left.
    if jointype == JoinType::JoinLeft && !known.forced_null.is_empty() {
        let columns = find_nonnullable_vars(p.s, clauses(join.quals.as_ref()))?;
        if columns.overlap(&known.forced_null).overlaps(&right.relids)
            || has_not_null_column(p, root, &known.forced_null, right)?
        {
            jointype = JoinType::JoinAnti;
        }
    }
    if join.rtindex != 0 && jointype != join.jointype {
        let rte = p.st[root].rte_mut(join.rtindex)?;
        if rte.rtekind != RTEKind::RteJoin {
            return Err(SqlError::internal("a join whose entry is not of a join"));
        }
        rte.jointype = jointype;
        if jointype == JoinType::JoinInner {
            done.inner.insert(join.rtindex as usize);
        } else if jointype == JoinType::JoinAnti {
            done.anti.insert(join.rtindex as usize);
        }
    }
    join.jointype = jointype;
    if !left.contains_outer && !right.contains_outer {
        return Ok(());
    }
    let plain = matches!(jointype, JoinType::JoinInner | JoinType::JoinSemi);
    let nothing = Known::default();
    let mut own = Known::default();
    if jointype != JoinType::JoinFull {
        own = Known::of(p, join.quals.as_ref())?;
        if plain {
            own = own.with(known);
        }
    }
    if left.contains_outer {
        let known = match jointype {
            _ if plain => &own,
            JoinType::JoinFull => &nothing,
            // The conditions of the join do not take rows of this side away.
            _ => known,
        };
        reduce(p, root, join.larg.as_mut(), left, done, known)?;
    }
    if right.contains_outer {
        reduce(p, root, join.rarg.as_mut(), right, done, &own)?;
    }
    Ok(())
}

/// `has_notnull_forced_var`: whether a column that has to be null is one its table never has null.
fn has_not_null_column(
    p: &mut Planner<'_>,
    root: RootId,
    forced: &Columns,
    side: &Part,
) -> SqlResult<bool> {
    for varno in side.relids.difference(&side.nullable).iter() {
        let attnos = forced.of(varno);
        if attnos.is_empty() {
            continue;
        }
        // The system columns are never null.
        if attnos.iter().any(|a| *a < 0) {
            return Ok(true);
        }
        let rte = p.st[root].rte(varno as i32)?;
        let partitioned =
            rte.relkind == teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_TABLE;
        if rte.rtekind != RTEKind::RteRelation || (rte.inh && !partitioned) {
            continue;
        }
        let relid = rte.relid;
        let columns = find_not_null_columns(p, relid)?;
        if attnos.iter().any(|a| columns.contains(*a as usize)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `remove_redundant_nullability_quals`: an antijoin gives only rows without a pair, so that nobody has to look if they are
/// null.
fn strip(node: &mut Node, antijoins: &Bitmapset) -> SqlResult<()> {
    match node {
        Node::Null | Node::RangeTblRef(_) => Ok(()),
        Node::FromExpr(from) => strip_from(from, antijoins),
        Node::JoinExpr(join) => {
            let JoinExpr { larg, rarg, quals, .. } = &mut **join;
            larg.iter_mut().chain(rarg).try_for_each(|side| strip(side, antijoins))?;
            strip_quals(quals, antijoins);
            Ok(())
        }
        other => Err(unknown(other)),
    }
}

fn strip_from(from: &mut FromExpr, antijoins: &Bitmapset) -> SqlResult<()> {
    from.fromlist.iter_mut().try_for_each(|node| strip(node, antijoins))?;
    strip_quals(&mut from.quals, antijoins);
    Ok(())
}

fn strip_quals(quals: &mut Option<Node>, antijoins: &Bitmapset) {
    let Some(Node::List(list)) = quals else { return };
    list.retain(|clause| {
        !find_forced_null_var(clause).is_some_and(|v| v.varnullingrels.overlaps(antijoins))
    });
    if list.is_empty() {
        *quals = None;
    }
}

/// Whether a query has some outer join.
pub fn has_outer_joins(query: &Query) -> bool {
    query.rtable.iter().any(|node| {
        matches!(node, Node::RangeTblEntry(rte) if rte.rtekind == RTEKind::RteJoin
            && crate::path::cost_join::is_outer_join(rte.jointype))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_side_that_cannot_be_null_changes_the_kind_of_the_join() {
        use JoinType::*;
        let of = |jointype, sides| reduced_type(jointype, sides).unwrap();
        assert_eq!(of(JoinLeft, (true, false)), (JoinLeft, None));
        assert_eq!(of(JoinLeft, (false, true)), (JoinInner, None));
        assert_eq!(of(JoinRight, (true, false)), (JoinInner, None));
        assert_eq!(of(JoinFull, (true, true)), (JoinInner, None));
        assert_eq!(of(JoinFull, (true, false)), (JoinLeft, Some(1)));
        assert_eq!(of(JoinFull, (false, true)), (JoinRight, Some(0)));
        assert_eq!(of(JoinFull, (false, false)), (JoinFull, None));
        assert!(reduced_type(JoinUniqueOuter, (false, false)).is_err());
    }
}
