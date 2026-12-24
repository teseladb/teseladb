//! Translated from optimizer/plan/initsplan.c of the reference (see NOTICE): the tree of the joins, taken apart into the
//! relations to join, the conditions and what each outer join allows.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{JoinExpr, JoinType, LockClauseStrength, Node, OpExpr};

use super::initsplan::{Placed, QualPlace, distribute_qual};
use super::outer_join::make_outerjoininfo;
use crate::info::clause::JoinDomain;
use crate::info::{JdId, Planner, Relids, RootId, SjId};
use crate::util::manip::{add_nulling_relids, remove_nulling_relids};

/// The relations to join. A list inside another is joined apart.
#[derive(Clone, Debug, PartialEq)]
pub enum JoinList {
    /// One of the range table.
    Rel(i32),
    /// Those that can be joined in any order.
    List(Vec<JoinList>),
}

/// The conditions of a node of the tree.
enum Shape {
    Rel(i32),
    From,
    Join { jointype: JoinType, rtindex: i32 },
}

/// A node of the tree: `JoinTreeItem`.
struct Item {
    shape: Shape,
    quals: Vec<Node>,
    parent: Option<usize>,
    jdomain: JdId,
    scope: Relids,
    inner_join_rels: Relids,
    left: Relids,
    right: Relids,
    nonnullable: Relids,
    sjinfo: Option<SjId>,
    /// The conditions of an outer join that wait for the others.
    later: Vec<Node>,
    /// Those of the parts below that name relations outside them.
    lateral: Vec<Node>,
}

/// The list of the conditions that have to hold.
pub fn quals_of(quals: Option<Node>) -> Vec<Node> {
    match quals {
        Some(Node::List(quals)) => quals,
        quals => quals.into_iter().collect(),
    }
}

/// The tree in course: its nodes and the order they were finished in, each after its parts.
struct Tree {
    items: Vec<Item>,
    order: Vec<usize>,
    from_limit: usize,
    join_limit: usize,
}

/// `deconstruct_jointree`: gives the conditions to the relations and says what there is to join.
pub fn deconstruct_jointree(p: &mut Planner<'_>, root: RootId) -> SqlResult<Vec<JoinList>> {
    p.st[root].placeholders_frozen = true;
    let top = *p.st[root]
        .join_domains
        .first()
        .ok_or_else(|| SqlError::internal("a query without its first join domain"))?;
    p.st[top].relids = Relids::new();
    let limit = |name: &str| p.s.guc.int(name, 8).max(1) as usize;
    let mut tree = Tree {
        items: Vec::new(),
        order: Vec::new(),
        from_limit: limit("from_collapse_limit"),
        join_limit: limit("join_collapse_limit"),
    };
    let from = p.st[root].parse.jointree.clone().unwrap_or_default();
    let (_, joinlist) = recurse(p, root, &mut tree, Node::FromExpr(from), top, None)?;
    let r = &mut p.st[root];
    r.all_query_rels = r.all_baserels.union(&r.outer_join_rels);
    let Tree { mut items, order, .. } = tree;
    for at in &order {
        distribute(p, root, &mut items, *at)?;
    }
    for at in &order {
        if !items[*at].later.is_empty() {
            distribute_later(p, root, &mut items, &order, *at)?;
        }
    }
    Ok(joinlist)
}

fn new_domain(p: &mut Planner<'_>, root: RootId) -> JdId {
    let made = p.st.add_domain(JoinDomain::default());
    p.st[root].join_domains.push(made);
    made
}

fn join_domains(p: &mut Planner<'_>, into: JdId, from: JdId) {
    p.st[into].relids = p.st[into].relids.union(&p.st[from].relids);
}

/// `deconstruct_recurse`: the place of a node in the tree and what there is to join in it.
fn recurse(
    p: &mut Planner<'_>,
    root: RootId,
    tree: &mut Tree,
    node: Node,
    parent_domain: JdId,
    parent: Option<usize>,
) -> SqlResult<(usize, Vec<JoinList>)> {
    p.s.check_stack()?;
    let at = tree.items.len();
    let mut item = Item {
        shape: Shape::From,
        quals: Vec::new(),
        parent,
        jdomain: parent_domain,
        scope: Relids::new(),
        inner_join_rels: Relids::new(),
        left: Relids::new(),
        right: Relids::new(),
        nonnullable: Relids::new(),
        sjinfo: None,
        later: Vec::new(),
        lateral: Vec::new(),
    };
    let joinlist = match node {
        Node::RangeTblRef(only) => {
            let relid = only.rtindex as usize;
            p.st[root].all_baserels.insert(relid);
            p.st[parent_domain].relids.insert(relid);
            item.scope.insert(relid);
            item.shape = Shape::Rel(only.rtindex);
            tree.items.push(item);
            vec![JoinList::Rel(only.rtindex)]
        }
        Node::FromExpr(from) => {
            item.quals = quals_of(from.quals);
            tree.items.push(item);
            let mut joinlist = Vec::new();
            let mut remaining = from.fromlist.len();
            let several = remaining > 1;
            for node in from.fromlist {
                let (sub, list) = recurse(p, root, tree, node, parent_domain, Some(at))?;
                let scope = tree.items[at].scope.union(&tree.items[sub].scope);
                tree.items[at].scope = scope;
                tree.items[at].inner_join_rels = tree.items[sub].inner_join_rels.clone();
                remaining -= 1;
                if list.len() <= 1 || joinlist.len() + list.len() + remaining <= tree.from_limit {
                    joinlist.extend(list);
                } else {
                    joinlist.push(JoinList::List(list));
                }
            }
            if several {
                tree.items[at].inner_join_rels = tree.items[at].scope.clone();
            }
            joinlist
        }
        Node::JoinExpr(join) => {
            item.quals = quals_of(join.quals.clone());
            item.shape = Shape::Join { jointype: join.jointype, rtindex: join.rtindex };
            tree.items.push(item);
            recurse_join(p, root, tree, *join, parent_domain, at)?
        }
        other => {
            return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
        }
    };
    tree.order.push(at);
    Ok((at, joinlist))
}

fn recurse_join(
    p: &mut Planner<'_>,
    root: RootId,
    tree: &mut Tree,
    join: JoinExpr,
    parent: JdId,
    at: usize,
) -> SqlResult<Vec<JoinList>> {
    let (jointype, rtindex) = (join.jointype, join.rtindex);
    let (larg, rarg) = (join.larg.unwrap_or_default(), join.rarg.unwrap_or_default());
    let outer = !matches!(jointype, JoinType::JoinInner | JoinType::JoinSemi);
    let (left, right) = match jointype {
        JoinType::JoinInner | JoinType::JoinSemi => {
            let left = recurse(p, root, tree, larg, parent, Some(at))?;
            (left, recurse(p, root, tree, rarg, parent, Some(at))?)
        }
        JoinType::JoinLeft | JoinType::JoinAnti => {
            // What holds on the right does not hold above the join.
            let child = new_domain(p, root);
            tree.items[at].jdomain = child;
            let left = recurse(p, root, tree, larg, parent, Some(at))?;
            let right = recurse(p, root, tree, rarg, child, Some(at))?;
            join_domains(p, parent, child);
            (left, right)
        }
        JoinType::JoinFull => {
            // Each side has its own, and the condition of the join another.
            let whole = new_domain(p, root);
            tree.items[at].jdomain = whole;
            let child = new_domain(p, root);
            let left = recurse(p, root, tree, larg, child, Some(at))?;
            join_domains(p, whole, child);
            let child = new_domain(p, root);
            let right = recurse(p, root, tree, rarg, child, Some(at))?;
            join_domains(p, whole, child);
            join_domains(p, parent, whole);
            (left, right)
        }
        other => {
            return Err(SqlError::internal(format!("unrecognized join type: {}", other as i32)));
        }
    };
    let ((left, left_list), (right, right_list)) = (left, right);
    let (left_rels, right_rels) = (tree.items[left].scope.clone(), tree.items[right].scope.clone());
    let mut scope = left_rels.union(&right_rels);
    if outer {
        scope.insert(rtindex as usize);
        p.st[parent].relids.insert(rtindex as usize);
        p.st[root].outer_join_rels.insert(rtindex as usize);
        if jointype == JoinType::JoinFull {
            mark_nulled(p, root, rtindex, &left_rels);
        }
        mark_nulled(p, root, rtindex, &right_rels);
    }
    let inner = tree.items[left].inner_join_rels.union(&tree.items[right].inner_join_rels);
    let item = &mut tree.items[at];
    item.inner_join_rels = if jointype == JoinType::JoinInner { scope.clone() } else { inner };
    item.nonnullable = match jointype {
        JoinType::JoinLeft | JoinType::JoinAnti => left_rels.clone(),
        JoinType::JoinFull => scope.clone(),
        _ => Relids::new(),
    };
    (item.scope, item.left, item.right) = (scope, left_rels, right_rels);
    let part = |mut list: Vec<JoinList>| match list.len() {
        1 => list.remove(0),
        _ => JoinList::List(list),
    };
    Ok(if jointype == JoinType::JoinFull {
        // It is joined as it is written.
        let sides = vec![JoinList::List(left_list), JoinList::List(right_list)];
        vec![JoinList::List(sides)]
    } else if left_list.len() + right_list.len() <= tree.join_limit {
        left_list.into_iter().chain(right_list).collect()
    } else {
        vec![part(left_list), part(right_list)]
    })
}

/// `mark_rels_nulled_by_join`.
fn mark_nulled(p: &mut Planner<'_>, root: RootId, ojrelid: i32, below: &Relids) {
    for relid in below.iter() {
        if let Some(rel) = p.st[root].base_rel_opt(relid as i32) {
            p.st[rel].nulling_relids.insert(ojrelid as usize);
        }
    }
}

/// Gives some conditions their places, and leaves those that wait in the nodes they wait for.
fn distribute_all(
    p: &mut Planner<'_>,
    root: RootId,
    items: &mut [Item],
    at: usize,
    quals: Vec<Node>,
    place: &QualPlace,
) -> SqlResult<()> {
    for qual in quals {
        match distribute_qual(p, root, qual, place)? {
            Placed::Done => {}
            Placed::Later(qual) => items[at].later.push(qual),
            Placed::Above(qual) => {
                let relids = crate::util::var::pull_varnos(
                    Some(&crate::info::Seen { st: p.st, root }),
                    &qual,
                )?;
                let mut above = items[at].parent;
                while let Some(up) = above.filter(|up| !relids.is_subset(&items[*up].scope)) {
                    above = items[up].parent;
                }
                let up = above.ok_or_else(|| {
                    SqlError::internal("failed to postpone qual containing lateral reference")
                })?;
                items[up].lateral.push(qual);
            }
        }
    }
    Ok(())
}

/// `deconstruct_distribute`: the conditions of a node, when those of its parts are placed.
fn distribute(p: &mut Planner<'_>, root: RootId, items: &mut [Item], at: usize) -> SqlResult<()> {
    let level = p.st[root].qual_security_level;
    let item = &mut items[at];
    let mut quals = std::mem::take(&mut item.lateral);
    quals.append(&mut item.quals);
    let mut place = QualPlace::of(item.jdomain, level, &item.scope);
    match item.shape {
        // Those that hide rows go before the others.
        Shape::Rel(relid) => {
            place.ojscope = Some(place.scope.clone());
            let levels = p.st[root].rte(relid)?.security_quals.clone();
            for (level, quals) in levels.into_iter().enumerate() {
                place.security_level = level as u32;
                distribute_all(p, root, items, at, quals_of(Some(quals)), &place)?;
            }
            return Ok(());
        }
        Shape::From => {}
        Shape::Join { jointype: JoinType::JoinInner, .. } => {}
        Shape::Join { jointype, rtindex } => {
            let sides = (&item.left, &item.right, &item.inner_join_rels);
            let made = make_outerjoininfo(p, root, sides, (jointype, rtindex), &quals)?;
            let sj = &made;
            place.nonnullable = item.nonnullable.clone();
            if jointype != JoinType::JoinSemi {
                place.ojscope = Some(sj.min_lefthand.union(&sj.min_righthand));
            }
            // One that can change places with another has more than one form of its conditions.
            if jointype == JoinType::JoinLeft && sj.lhs_strict {
                place.postpone = true;
                let commuting = sj.commute_below_l.union(&sj.commute_below_r);
                place.ojscope = place.ojscope.map(|s| s.union(&commuting));
            }
            let id = p.st.add_special_join(made);
            place.sjinfo = Some(id);
            item.sjinfo = Some(id);
        }
    }
    distribute_all(p, root, items, at, quals, &place)?;
    if let Some(sjinfo) = items[at].sjinfo {
        p.st[root].join_info_list.push(sjinfo);
    }
    Ok(())
}

/// `deconstruct_distribute_oj_quals`: the conditions of an outer join that waited until every join was known, once for each
/// order it can have with those it commutes with.
fn distribute_later(
    p: &mut Planner<'_>,
    root: RootId,
    items: &mut [Item],
    order: &[usize],
    at: usize,
) -> SqlResult<()> {
    let Some(id) = items[at].sjinfo else { return Ok(()) };
    let sj = p.st[id].clone();
    let own = sj.ojrelid as usize;
    let mut scope = sj.syn_lefthand.union(&sj.syn_righthand);
    scope.insert(own);
    let ojscope = sj.min_lefthand.union(&sj.min_righthand);
    let level = p.st[root].qual_security_level;
    let base = QualPlace {
        sjinfo: Some(id),
        ojscope: Some(ojscope.clone()),
        nonnullable: sj.syn_lefthand.clone(),
        ..QualPlace::of(items[at].jdomain, level, &scope)
    };
    let mut quals = std::mem::take(&mut items[at].later);
    let (above, below) = (&sj.commute_above_r, &sj.commute_below_l);
    if above.is_empty() && below.is_empty() {
        return distribute_all(p, root, items, at, quals, &base);
    }
    if !below.is_empty() {
        for qual in &mut quals {
            remove_nulling_relids(qual, below, &Relids::new())?;
        }
    }
    let mut incompatible = below.union(above);
    incompatible.insert(own);
    let serial = p.st[root].last_rinfo_serial;
    let mut so_far = Relids::new();
    for other_at in order {
        let Some(other_id) = items[*other_at].sjinfo else { continue };
        let other = p.st[other_id].clone();
        let other_rel = other.ojrelid as usize;
        let is_below = below.contains(other_rel);
        let is_above = !is_below && other_id != id && above.contains(other_rel);
        if !(is_below || is_above || other_id == id) {
            continue;
        }
        // The copies of a condition have the same number.
        p.st[root].last_rinfo_serial = serial;
        let of_other = Relids::singleton(other_rel);
        if is_above {
            for qual in &mut quals {
                add_nulling_relids(qual, Some(&sj.syn_lefthand), &of_other)?;
            }
            incompatible.remove(other_rel);
        }
        let mut this_scope = scope.union(&so_far);
        let mut this_ojscope = ojscope.union(&so_far);
        if is_above {
            this_scope.insert(other_rel);
            this_ojscope.insert(other_rel);
            this_ojscope.remove(own);
        }
        let first = so_far.is_empty();
        let place = QualPlace {
            jdomain: items[*other_at].jdomain,
            scope: this_scope,
            ojscope: Some(this_ojscope),
            incompatible: incompatible.clone(),
            allow_equivalence: first,
            has_clone: first,
            is_clone: !first,
            ..base.clone()
        };
        distribute_all(p, root, items, *other_at, quals.clone(), &place)?;
        if is_below {
            for qual in &mut quals {
                add_nulling_relids(qual, Some(&other.syn_righthand), &of_other)?;
            }
            incompatible.remove(other_rel);
        }
        so_far.insert(other_rel);
    }
    Ok(())
}

/// The name of a lock in the messages: `LCS_asString`.
pub fn lock_name(strength: LockClauseStrength) -> &'static str {
    match strength {
        LockClauseStrength::LcsNone => "NONE",
        LockClauseStrength::LcsForkeyshare => "FOR KEY SHARE",
        LockClauseStrength::LcsForshare => "FOR SHARE",
        LockClauseStrength::LcsFornokeyupdate => "FOR NO KEY UPDATE",
        LockClauseStrength::LcsForupdate => "FOR UPDATE",
    }
}

/// The two arguments of a condition with an operator.
pub fn two_args(node: &Node) -> Option<(&OpExpr, &Node, &Node)> {
    match node {
        Node::OpExpr(op) => match &op.args[..] {
            [left, right] => Some((op, left, right)),
            _ => None,
        },
        _ => None,
    }
}
