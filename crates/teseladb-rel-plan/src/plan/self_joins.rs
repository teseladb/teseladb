//! Translated from `remove_useless_self_joins` of optimizer/plan/analyzejoins.c of the reference (see NOTICE): a table joined
//! with itself by a key is read once.

use std::collections::BTreeMap;

use teseladb_rel_core::ids::pg_class::RELKIND_RELATION;
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{FromExpr, JoinType, Node, NullTest, NullTestType, RTEKind};

use super::analyzejoins::renumber_relation;
use super::deconstruct::{JoinList, quals_of, two_args};
use crate::info::{Planner, Relids, RinfoId, RootId, Seen};
use crate::path::ec_join::join_implied_equalities;
use crate::path::unique::{inner_unique_for, supports_distinctness};
use crate::prep::jointree::unknown;
use crate::selfuncs::variable::permission_info;
use crate::util::catalog::{func_strict, set_opfuncid};
use crate::util::clauses::contain_volatile_functions;
use crate::util::expr::expr_type;
use crate::util::manip::change_var_nodes;
use crate::util::opfamily::can_merge;
use crate::util::var::pull_varnos;

/// `remove_useless_self_joins`: whether some was removed.
pub fn remove_useless_self_joins(
    p: &mut Planner<'_>,
    root: RootId,
    joinlist: &[JoinList],
) -> SqlResult<bool> {
    if !p.s.guc.on("enable_self_join_elimination", true)
        || matches!(joinlist, [] | [JoinList::Rel(_)])
    {
        return Ok(false);
    }
    remove_in(p, root, joinlist)
}

/// `remove_self_joins_recurse`.
fn remove_in(p: &mut Planner<'_>, root: RootId, joinlist: &[JoinList]) -> SqlResult<bool> {
    p.s.check_stack()?;
    let mut removed = false;
    // The tables that are the same one, seen by the same user.
    let mut groups: BTreeMap<(Oid, Oid), Relids> = BTreeMap::new();
    for item in joinlist {
        let varno = match item {
            JoinList::Rel(varno) => *varno,
            JoinList::List(items) => {
                removed |= remove_in(p, root, items)?;
                continue;
            }
        };
        let parse = &p.st[root].parse;
        let rte = p.st[root].rte(varno)?;
        if rte.rtekind == RTEKind::RteRelation
            && rte.relkind == RELKIND_RELATION
            && !rte.inh
            && rte.tablesample.is_none()
            && varno != parse.result_relation
            && varno != parse.merge_target_relation
        {
            let mut user = Oid::INVALID;
            if rte.perminfoindex != 0 {
                user = permission_info(&parse.rteperminfos, rte)?.check_as_user;
            }
            groups.entry((rte.relid, user)).or_default().insert(varno as usize);
        }
    }
    for group in groups.values().filter(|group| group.len() > 1) {
        removed |= remove_in_group(p, root, group)?;
    }
    Ok(removed)
}

/// `remove_self_joins_one_group`.
fn remove_in_group(p: &mut Planner<'_>, root: RootId, group: &Relids) -> SqlResult<bool> {
    let mut removed = false;
    for gone in group.iter() {
        for kept in group.iter().filter(|kept| *kept > gone) {
            if is_same_row(p, root, kept, gone)? {
                merge(p, root, kept as i32, gone as i32)?;
                removed = true;
                break;
            }
        }
    }
    Ok(removed)
}

/// Whether two readings of a table are always of the same row.
fn is_same_row(p: &mut Planner<'_>, root: RootId, kept: usize, gone: usize) -> SqlResult<bool> {
    let apart = |side: &Relids| side.contains(kept) != side.contains(gone);
    let mut joins = p.st[root].join_info_list.iter().map(|id| &p.st[*id]);
    if joins.any(|sj| apart(&sj.syn_lefthand) || apart(&sj.syn_righthand)) {
        return Ok(false);
    }
    let mark = |rti: usize| {
        let mark = p.st[root].row_marks.iter().find(|mark| mark.rti as usize == rti);
        mark.map(|mark| mark.mark_type)
    };
    if let (Some(a), Some(b)) = (mark(kept), mark(gone))
        && a != b
    {
        return Ok(false);
    }
    let (krel, rrel) = (p.st[root].base_rel(kept as i32)?, p.st[root].base_rel(gone as i32)?);
    let outer = Relids::singleton(gone);
    let join: Relids = [kept, gone].into_iter().collect();
    let clauses = join_implied_equalities(p, root, &join, &outer, krel, false)?;
    if clauses.is_empty() {
        return Ok(false);
    }
    let mut own = same_columns(p, &clauses)?;
    own.extend(&p.st[krel].baserestrictinfo);
    if own.is_empty() || !supports_distinctness(p, root, krel)? {
        return Ok(false);
    }
    let of = (&join, &outer);
    let Some(used) = inner_unique_for(p, root, of, krel, JoinType::JoinInner, &own)? else {
        return Ok(false);
    };
    // `match_unique_clauses`: a condition of one of them that makes the row only one has to be also of the other.
    for rinfo in used {
        let mut clause = p.st[rinfo].clause.clone();
        change_var_nodes(&mut clause, kept as i32, gone as i32, 0)?;
        if !p.st[rrel].baserestrictinfo.iter().any(|r| p.st[*r].clause == clause) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `split_selfjoin_quals`: the conditions that say that a column is equal to itself in the other reading.
fn same_columns(p: &Planner<'_>, clauses: &[RinfoId]) -> SqlResult<Vec<RinfoId>> {
    let bare = |node: &Node| match node {
        Node::RelabelType(e) => e.arg.clone().unwrap_or_default(),
        node => node.clone(),
    };
    let mut found = Vec::new();
    for rinfo in clauses {
        let r = &p.st[*rinfo];
        let (Some(left), Some(right)) = (r.left_relids.single(), r.right_relids.single()) else {
            continue;
        };
        let Some((_, a, b)) = two_args(&r.clause) else { continue };
        if r.mergeopfamilies.is_empty() || r.clause_relids.len() != 2 {
            continue;
        }
        let mut b = bare(b);
        change_var_nodes(&mut b, right as i32, left as i32, 0)?;
        if bare(a) == b {
            found.push(*rinfo);
        }
    }
    Ok(found)
}

/// `remove_self_join_rel`: takes out one of the two readings and uses the other in its place.
fn merge(p: &mut Planner<'_>, root: RootId, kept: i32, gone: i32) -> SqlResult<()> {
    let from = p.st[root].parse.jointree.take().unwrap_or_default();
    let mut found = 0;
    let (from, orphans) = take_from(*from, gone, &mut found)?;
    let from = from
        .filter(|_| found == 1 && orphans.is_empty())
        .ok_or_else(|| SqlError::internal(format!("failed to find relation {gone} in jointree")))?;
    p.st[root].parse.jointree = Some(Box::new(from));
    renumber_relation(p, root, gone, kept)?;
    p.st[root].rte_mut(gone)?.security_quals = Vec::new();
    let mut from = p.st[root].parse.jointree.take().unwrap_or_default();
    let mut lifted = Vec::new();
    let result = Fixup { p, root, relid: kept }.in_from(&mut from, &mut lifted);
    p.st[root].parse.jointree = Some(from);
    if !result? || !lifted.is_empty() {
        return Err(SqlError::internal(format!("failed to find relation {kept} in jointree")));
    }
    let marks = &mut p.st[root].row_marks;
    if marks.iter().any(|mark| mark.rti as i32 == kept) {
        marks.retain(|mark| mark.rti as i32 != gone);
    }
    for mark in marks.iter_mut().filter(|mark| mark.rti as i32 == gone) {
        mark.rti = kept as u32;
        mark.prti = kept as u32;
    }
    Ok(())
}

fn as_quals(quals: Vec<Node>) -> Option<Node> {
    (!quals.is_empty()).then_some(Node::List(quals))
}

/// `remove_rel_from_jointree`: a part of the tree without a relation, and the conditions left without a place.
fn take(node: Node, relid: i32, found: &mut usize) -> SqlResult<(Option<Node>, Vec<Node>)> {
    match node {
        Node::RangeTblRef(rel) if rel.rtindex == relid => {
            *found += 1;
            Ok((None, Vec::new()))
        }
        Node::RangeTblRef(_) => Ok((Some(node), Vec::new())),
        Node::FromExpr(from) => {
            let (from, orphans) = take_from(*from, relid, found)?;
            Ok((from.map(Node::from), orphans))
        }
        Node::JoinExpr(mut join) => {
            let (left, mut orphans) = take(join.larg.take().unwrap_or_default(), relid, found)?;
            let (right, others) = take(join.rarg.take().unwrap_or_default(), relid, found)?;
            orphans.extend(others);
            match (left, right) {
                (Some(left), Some(right)) => {
                    (join.larg, join.rarg) = (Some(left), Some(right));
                    Ok((Some(Node::JoinExpr(join)), orphans))
                }
                (Some(only), None) | (None, Some(only)) => {
                    orphans.extend(quals_of(join.quals.take()));
                    let from = FromExpr { fromlist: vec![only], quals: as_quals(orphans) };
                    Ok((Some(from.into()), Vec::new()))
                }
                (None, None) => Err(SqlError::internal("a join without its two sides")),
            }
        }
        other => Err(unknown(&other)),
    }
}

fn take_from(
    from: FromExpr,
    relid: i32,
    found: &mut usize,
) -> SqlResult<(Option<FromExpr>, Vec<Node>)> {
    let mut fromlist = Vec::with_capacity(from.fromlist.len());
    let mut quals = Vec::new();
    for node in from.fromlist {
        let (node, orphans) = take(node, relid, found)?;
        fromlist.extend(node);
        quals.extend(orphans);
    }
    quals.extend(quals_of(from.quals));
    if fromlist.is_empty() {
        return Ok((None, quals));
    }
    Ok((Some(FromExpr { fromlist, quals: as_quals(quals) }), Vec::new()))
}

/// `fixup_selfjoin_jointree`: the conditions that name the relation that is left go where the relation is.
struct Fixup<'a, 'p> {
    p: &'a mut Planner<'p>,
    root: RootId,
    relid: i32,
}

impl Fixup<'_, '_> {
    /// Whether the relation is in this part; if not, the conditions that name it are lifted.
    fn node(&mut self, node: &mut Node, lifted: &mut Vec<Node>) -> SqlResult<bool> {
        match node {
            Node::Null => Ok(false),
            Node::RangeTblRef(rel) => Ok(rel.rtindex == self.relid),
            Node::FromExpr(from) => self.in_from(from, lifted),
            Node::JoinExpr(join) => {
                let (mut found, mut inside) = (false, Vec::new());
                for side in join.larg.iter_mut().chain(&mut join.rarg) {
                    found |= self.node(side, &mut inside)?;
                }
                self.quals(&mut join.quals, inside, found, lifted)?;
                Ok(found)
            }
            other => Err(unknown(other)),
        }
    }

    fn in_from(&mut self, from: &mut FromExpr, lifted: &mut Vec<Node>) -> SqlResult<bool> {
        let (mut found, mut inside) = (false, Vec::new());
        for node in &mut from.fromlist {
            found |= self.node(node, &mut inside)?;
        }
        self.quals(&mut from.quals, inside, found, lifted)?;
        Ok(found)
    }

    fn names(&self, qual: &Node) -> SqlResult<bool> {
        let varnos = pull_varnos(Some(&Seen { st: self.p.st, root: self.root }), qual)?;
        Ok(varnos.contains(self.relid as usize))
    }

    fn quals(
        &mut self,
        quals: &mut Option<Node>,
        mut inside: Vec<Node>,
        found: bool,
        lifted: &mut Vec<Node>,
    ) -> SqlResult<()> {
        let mut kept = Vec::new();
        if found {
            kept = inside;
            kept.extend(quals_of(quals.take()));
        } else {
            for qual in quals_of(quals.take()) {
                if self.names(&qual)? { inside.push(qual) } else { kept.push(qual) }
            }
            inside.append(lifted);
            *lifted = inside;
        }
        // `fixup_selfjoin_quals`.
        let mut result: Vec<Node> = Vec::with_capacity(kept.len());
        for mut qual in kept {
            if self.names(&qual)? {
                qual = self.itself(qual)?;
                if result.contains(&qual) {
                    continue;
                }
            }
            result.push(qual);
        }
        *quals = as_quals(result);
        Ok(())
    }

    /// `replace_selfjoin_qual`: a column that is equal to itself is one that is not null.
    fn itself(&mut self, qual: Node) -> SqlResult<Node> {
        let Some((op, left, right)) = two_args(&qual) else { return Ok(qual) };
        if left != right {
            return Ok(qual);
        }
        let (opno, mut function, arg) = (op.opno, op.opfuncid, left.clone());
        let s = &mut *self.p.s;
        set_opfuncid(s, opno, &mut function)?;
        let of = expr_type(s, &arg)?;
        if !func_strict(s, function)?
            || !can_merge(s, opno, of)?
            || contain_volatile_functions(s, &arg)?
        {
            return Ok(qual);
        }
        Ok(NullTest {
            arg: Some(arg),
            nulltesttype: NullTestType::IsNotNull,
            argisrow: false,
            location: -1,
        }
        .into())
    }
}
