//! Translated from optimizer/path/equivclass.c of the reference (see NOTICE): expressions known to be equal. What the
//! joins derive from the classes is in `ec_join`.

use std::rc::Rc;

use teseladb_rel_core::ids::{CacheId, pg_operator, pg_type};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    AppendRelInfo, CoercionForm, Node, NullTest, NullTestType, OpExpr, RelabelType,
};

use super::ec_join::classes_of;
use crate::info::clause::{EquivalenceClass, EquivalenceMember, PathKey};
use crate::info::target::entry;
use crate::info::{EcId, EmId, JdId, Planner, RelId, Relids, RinfoId, RootId, Seen};
use crate::plan::initsplan::{
    ALL_VARS, add_vars_to_targetlist, distribute_to_rels, process_implied,
};
use crate::util::appendinfo::{adjust_attrs, adjust_attrs_multilevel, child_relids_multilevel};
use crate::util::catalog::{func_leakproof, func_strict, opcode, set_opfuncid};
use crate::util::clauses::{
    contain_agg_clause, contain_volatile_functions, contain_window_function,
};
use crate::util::expr::{apply_relabel_type, expr_collation, expr_type, expr_typmod, returns_set};
use crate::util::opfamily::EQUAL;
use crate::util::restrict::{RestrictPlace, make_restrictinfo};
use crate::util::typcache::opfamily_member;
use crate::util::var::{pull_var_clause, pull_varnos};

/// An expression that is or will be of a class.
struct Item {
    expr: Node,
    relids: Relids,
    datatype: Oid,
}

/// `canonicalize_ec_expression`: the expression with the type and the collation the class works with.
pub fn canonical(p: &mut Planner<'_>, expr: Node, of: Oid, collation: Oid) -> SqlResult<Node> {
    let actual = expr_type(p.s, &expr)?;
    let polymorphic = matches!(
        of,
        pg_type::ANYELEMENTOID
            | pg_type::ANYARRAYOID
            | pg_type::ANYNONARRAYOID
            | pg_type::ANYENUMOID
            | pg_type::ANYRANGEOID
            | pg_type::ANYMULTIRANGEOID
            | pg_type::ANYCOMPATIBLEOID
            | pg_type::ANYCOMPATIBLEARRAYOID
            | pg_type::ANYCOMPATIBLENONARRAYOID
            | pg_type::ANYCOMPATIBLERANGEOID
            | pg_type::ANYCOMPATIBLEMULTIRANGEOID
            | pg_type::RECORDOID
    );
    let of = if polymorphic { actual } else { of };
    if actual == of && expr_collation(&expr)? == collation {
        return Ok(expr);
    }
    let resulttypmod = if actual == of { expr_typmod(p.s, &expr)? } else { -1 };
    let to = RelabelType {
        arg: None,
        resulttype: of,
        resulttypmod,
        resultcollid: collation,
        relabelformat: CoercionForm::CoerceImplicitCast,
        location: -1,
    };
    apply_relabel_type(p.s, expr, to)
}

fn add_member(p: &mut Planner<'_>, ec: EcId, item: Item, jdomain: JdId) -> EmId {
    // Without columns it is a constant, but for one that changes, which its class says.
    let is_const = item.relids.is_empty();
    p.st[ec].has_const |= is_const;
    p.st[ec].relids = p.st[ec].relids.union(&item.relids);
    let em = p.st.add_em(EquivalenceMember {
        expr: item.expr,
        relids: item.relids,
        is_const,
        is_child: false,
        datatype: item.datatype,
        jdomain: Some(jdomain),
        parent: None,
    });
    p.st[ec].members.push(em);
    em
}

/// Adds a condition to a class it says something of.
fn add_source(p: &mut Planner<'_>, ec: EcId, rinfo: RinfoId, members: (EmId, EmId)) {
    let level = p.st[rinfo].security_level;
    let class = &mut p.st[ec];
    class.sources.push(rinfo);
    class.min_security = class.min_security.min(level);
    class.max_security = class.max_security.max(level);
    let r = &mut p.st[rinfo];
    (r.left_ec, r.right_ec) = (Some(ec), Some(ec));
    (r.left_em, r.right_em) = (Some(members.0), Some(members.1));
}

/// What becomes of a condition that is an equality.
pub enum Equivalence {
    /// A class has it.
    Taken,
    /// It goes with the others, as it was or as another.
    Left(RinfoId),
}

/// `process_equivalence`: puts `a = b` in the classes.
pub fn process_equivalence(
    p: &mut Planner<'_>,
    root: RootId,
    rinfo: RinfoId,
    jdomain: JdId,
) -> SqlResult<Equivalence> {
    let r = p.st[rinfo].clone();
    // One that could show what it should not cannot be moved.
    if r.security_level > 0 && !r.leakproof {
        return Ok(Equivalence::Left(rinfo));
    }
    let Node::OpExpr(op) = &r.clause else { return Ok(Equivalence::Left(rinfo)) };
    let [left, right] = &op.args[..] else { return Ok(Equivalence::Left(rinfo)) };
    let collation = op.inputcollid;
    let of = expr_type(p.s, left)?;
    let left = canonical(p, left.clone(), of, collation)?;
    let of = expr_type(p.s, right)?;
    let right = canonical(p, right.clone(), of, collation)?;
    if left == right {
        return itself(p, root, rinfo, op, left);
    }
    let row = p.s.need(CacheId::Operoid, &[op.opno.into()])?;
    let left = Item {
        expr: left,
        relids: r.left_relids.clone(),
        datatype: row.oid(pg_operator::OPRLEFT)?,
    };
    let right = Item {
        expr: right,
        relids: r.right_relids.clone(),
        datatype: row.oid(pg_operator::OPRRIGHT)?,
    };
    let of_left = find_member(p, root, &r.mergeopfamilies, collation, &left, jdomain);
    let of_right = find_member(p, root, &r.mergeopfamilies, collation, &right, jdomain);
    let (ec, members) = match (of_left, of_right) {
        (Some((ec, l)), Some((other, r))) => {
            if ec != other {
                merge(p, root, ec, other)?;
            }
            (ec, (l, r))
        }
        (Some((ec, l)), None) => (ec, (l, add_member(p, ec, right, jdomain))),
        (None, Some((ec, r))) => (ec, (add_member(p, ec, left, jdomain), r)),
        (None, None) => {
            let ec = p.st.add_ec(EquivalenceClass {
                opfamilies: r.mergeopfamilies.clone(),
                collation,
                min_security: r.security_level,
                max_security: r.security_level,
                ..EquivalenceClass::default()
            });
            p.st[root].eq_classes.push(ec);
            let left = add_member(p, ec, left, jdomain);
            (ec, (left, add_member(p, ec, right, jdomain)))
        }
    };
    add_source(p, ec, rinfo, members);
    Ok(Equivalence::Taken)
}

/// `x = x` holds when `x` is not null, if the operator is strict.
fn itself(
    p: &mut Planner<'_>,
    root: RootId,
    rinfo: RinfoId,
    op: &OpExpr,
    arg: Node,
) -> SqlResult<Equivalence> {
    let mut function = op.opfuncid;
    set_opfuncid(p.s, op.opno, &mut function)?;
    if !func_strict(p.s, function)? {
        return Ok(Equivalence::Left(rinfo));
    }
    let test = NullTest {
        arg: Some(arg),
        nulltesttype: NullTestType::IsNotNull,
        argisrow: false,
        location: -1,
    };
    let r = &p.st[rinfo];
    let place = RestrictPlace {
        is_pushed_down: r.is_pushed_down,
        has_clone: r.has_clone,
        is_clone: r.is_clone,
        pseudoconstant: r.pseudoconstant,
        security_level: r.security_level,
        required_relids: None,
        incompatible_relids: r.incompatible_relids.clone(),
        outer_relids: r.outer_relids.clone(),
    };
    Ok(Equivalence::Left(make_restrictinfo(p, root, test.into(), &place)?))
}

/// The class an expression is of, and which member it is.
fn find_member(
    p: &Planner<'_>,
    root: RootId,
    opfamilies: &[Oid],
    collation: Oid,
    item: &Item,
    jdomain: JdId,
) -> Option<(EcId, EmId)> {
    let classes = p.st[root].eq_classes.iter().copied();
    classes
        .filter(|ec| {
            let ec = &p.st[*ec];
            !ec.has_volatile && ec.collation == collation && ec.opfamilies == opfamilies
        })
        .find_map(|ec| {
            let mut members = p.st[ec].members.iter().copied();
            let found = members.find(|em| {
                let em = &p.st[*em];
                // A constant is the same one only where the same joins hold.
                (!em.is_const || em.jdomain == Some(jdomain))
                    && em.datatype == item.datatype
                    && em.expr == item.expr
            });
            found.map(|em| (ec, em))
        })
}

/// Makes one class of two.
fn merge(p: &mut Planner<'_>, root: RootId, into: EcId, other: EcId) -> SqlResult<()> {
    if p.st[root].ec_merging_done {
        return Err(SqlError::internal("too late to merge equivalence classes"));
    }
    let gone = std::mem::take(&mut p.st[other]);
    p.st[other].merged = Some(into);
    p.st[root].eq_classes.retain(|ec| *ec != other);
    let class = &mut p.st[into];
    class.members.extend(gone.members);
    class.sources.extend(gone.sources);
    class.derives.extend(gone.derives);
    class.relids = class.relids.union(&gone.relids);
    class.has_const |= gone.has_const;
    class.min_security = class.min_security.min(gone.min_security);
    class.max_security = class.max_security.max(gone.max_security);
    Ok(())
}

/// The members of a class, those of the children in `relids` too.
pub fn members_for(p: &Planner<'_>, ec: EcId, relids: &Relids) -> Vec<EmId> {
    let class = &p.st[ec];
    let children = relids.iter().filter_map(|r| class.childmembers.get(&r)).flatten();
    class.members.iter().chain(children).copied().collect()
}

/// `add_child_rel_equivalences`: the members of the classes that are of a relation, for a child of it.
pub fn add_child_equivalences(
    p: &mut Planner<'_>,
    root: RootId,
    infos: &[Rc<AppendRelInfo>],
    parent: RelId,
    child: RelId,
) -> SqlResult<()> {
    let (relids, relid) = (p.st[child].relids.clone(), p.st[child].relid as usize);
    let top = p.st[child].top_parent.unwrap_or(parent);
    let of_top = p.st[child].top_parent_relids.clone();
    for place in p.st[parent].eclass_indexes.clone().iter() {
        let ec = p.st[root].eq_classes[place];
        if p.st[ec].has_volatile {
            continue;
        }
        for em in p.st[ec].members.clone() {
            let member = p.st[em].clone();
            if member.is_const || member.relids.is_empty() || !member.relids.is_subset(&of_top) {
                continue;
            }
            let mut expr = member.expr.clone();
            if parent == top {
                adjust_attrs(p, root, infos, &mut expr)?;
            } else {
                adjust_attrs_multilevel(p, root, &mut expr, child, top)?;
            }
            let new = EquivalenceMember {
                expr,
                relids: relids.clone(),
                is_child: true,
                parent: Some(em),
                ..member
            };
            let new = p.st.add_em(new);
            p.st[ec].childmembers.entry(relid).or_default().push(new);
            p.st[child].eclass_indexes.insert(place);
        }
    }
    Ok(())
}

/// `add_child_join_rel_equivalences`: the members that are of several relations of a join, for a part of it.
pub fn add_child_join_equivalences(
    p: &mut Planner<'_>,
    root: RootId,
    infos: &[Rc<AppendRelInfo>],
    parent: RelId,
    child: RelId,
) -> SqlResult<()> {
    let (relids, of_top) = (p.st[child].relids.clone(), p.st[child].top_parent_relids.clone());
    let first = relids.iter().next().unwrap_or_default();
    let top = p.st[child].top_parent.unwrap_or(parent);
    let is_child = p.st[parent].is_other();
    for place in classes_of(p.st, root, &of_top).iter() {
        let ec = p.st[root].eq_classes[place];
        if p.st[ec].has_volatile {
            continue;
        }
        for em in p.st[ec].members.clone() {
            let member = p.st[em].clone();
            // Those of one relation were added with it.
            let several = member.relids.len() > 1 && member.relids.is_subset(&of_top);
            if member.is_const || !several {
                continue;
            }
            let mut expr = member.expr.clone();
            if is_child {
                adjust_attrs_multilevel(p, root, &mut expr, child, top)?;
            } else {
                adjust_attrs(p, root, infos, &mut expr)?;
            }
            let new = EquivalenceMember {
                expr,
                relids: relids.clone(),
                is_child: true,
                parent: Some(em),
                ..member
            };
            let new = p.st.add_em(new);
            p.st[ec].childmembers.entry(first).or_default().push(new);
        }
    }
    Ok(())
}

/// `add_child_rel_pathkey_equivalences`: the members of the classes of an order for a child, when they were not needed before.
pub fn add_child_key_equivalences(
    p: &mut Planner<'_>,
    root: RootId,
    child: RelId,
    keys: &[PathKey],
) -> SqlResult<()> {
    let (relids, of_top) = (p.st[child].relids.clone(), p.st[child].top_parent_relids.clone());
    let Some(top) = p.st[child].top_parent else { return Ok(()) };
    for ec in keys.iter().map(|key| key.ec) {
        if p.st[ec].has_volatile {
            continue;
        }
        for em in p.st[ec].members.clone() {
            let member = p.st[em].clone();
            if member.is_const || !member.relids.is_subset(&of_top) {
                continue;
            }
            let is_known = members_for(p, ec, &relids).into_iter().any(|known| {
                let known = &p.st[known];
                known.parent == Some(em) && known.relids.is_subset(&relids)
            });
            if is_known {
                continue;
            }
            let new_relids = child_relids_multilevel(p.st, root, &member.relids, child, top)?;
            let Some(first) = new_relids.difference(&of_top).iter().next() else { continue };
            let mut expr = member.expr.clone();
            adjust_attrs_multilevel(p, root, &mut expr, child, top)?;
            let new = EquivalenceMember {
                expr,
                relids: new_relids,
                is_child: true,
                parent: Some(em),
                ..member
            };
            let new = p.st.add_em(new);
            p.st[ec].childmembers.entry(first).or_default().push(new);
        }
    }
    Ok(())
}

/// `add_setop_child_rel_equivalences`: the columns of a query of a set operation are members of the classes of the order the
/// operation wants.
pub fn add_set_operation_equivalences(
    p: &mut Planner<'_>,
    root: RootId,
    child: RelId,
    tlist: &[Node],
    keys: &[PathKey],
) -> SqlResult<()> {
    let few = || SqlError::internal("too few pathkeys for set operation");
    let (relids, relid) = (p.st[child].relids.clone(), p.st[child].relid as usize);
    let mut keys = keys.iter();
    for column in tlist.iter().filter_map(entry).filter(|e| !e.resjunk) {
        let ec = keys.next().ok_or_else(few)?.ec;
        let parent = *p.st[ec].members.first().ok_or_else(few)?;
        let expr = column.expr.clone().unwrap_or_default();
        let new = EquivalenceMember {
            datatype: expr_type(p.s, &expr)?,
            expr,
            relids: relids.clone(),
            is_const: false,
            is_child: true,
            jdomain: p.st[parent].jdomain,
            parent: Some(parent),
        };
        let new = p.st.add_em(new);
        p.st[ec].childmembers.entry(relid).or_default().push(new);
    }
    for place in 0..p.st[root].eq_classes.len() {
        p.st[child].eclass_indexes.insert(place);
    }
    Ok(())
}

/// What an order or a group is of.
#[derive(Clone, Copy, Debug)]
#[allow(missing_docs)]
pub struct SortItem<'a> {
    pub opfamilies: &'a [Oid],
    pub opcintype: Oid,
    pub collation: Oid,
    pub sortref: u32,
}

/// `get_eclass_for_sort_expr`: the class of an expression, which is made if `create` says so.
pub fn class_for_sort(
    p: &mut Planner<'_>,
    root: RootId,
    expr: &Node,
    item: SortItem<'_>,
    rel: &Relids,
    create: bool,
) -> SqlResult<Option<EcId>> {
    let expr = canonical(p, expr.clone(), item.opcintype, item.collation)?;
    let jdomain = *p.st[root]
        .join_domains
        .first()
        .ok_or_else(|| SqlError::internal("a query without its first join domain"))?;
    for ec in p.st[root].eq_classes.clone() {
        let class = &p.st[ec];
        let other = class.has_volatile && (item.sortref == 0 || item.sortref != class.sortref);
        if other || class.collation != item.collation || class.opfamilies != item.opfamilies {
            continue;
        }
        let same = members_for(p, ec, rel).into_iter().any(|em| {
            let em = &p.st[em];
            (!em.is_child || em.relids == *rel)
                && (!em.is_const || em.jdomain == Some(jdomain))
                && em.datatype == item.opcintype
                && em.expr == expr
        });
        if same {
            return Ok(Some(ec));
        }
    }
    if !create {
        return Ok(None);
    }
    let has_volatile = contain_volatile_functions(p.s, &expr)?;
    if has_volatile && item.sortref == 0 {
        return Err(SqlError::internal("volatile EquivalenceClass has no sortref"));
    }
    let relids = pull_varnos(Some(&Seen { st: p.st, root }), &expr)?;
    // Without columns, it still is not one value for every row.
    let changes = has_volatile
        || returns_set(&expr)?
        || contain_agg_clause(&expr)?
        || contain_window_function(&expr)?;
    let ec = p.st.add_ec(EquivalenceClass {
        opfamilies: item.opfamilies.to_vec(),
        collation: item.collation,
        has_volatile,
        sortref: item.sortref,
        min_security: u32::MAX,
        ..EquivalenceClass::default()
    });
    let em = add_member(p, ec, Item { expr, relids, datatype: item.opcintype }, jdomain);
    if p.st[ec].has_const && changes {
        p.st[ec].has_const = false;
        p.st[em].is_const = false;
    }
    p.st[root].eq_classes.push(ec);
    if p.st[root].ec_merging_done {
        note_class(p, root, ec, false);
    }
    Ok(Some(ec))
}

/// Tells the relations of a class that they have a part in it.
fn note_class(p: &mut Planner<'_>, root: RootId, ec: EcId, joins: bool) {
    let place = p.st[root].eq_classes.iter().position(|e| *e == ec).unwrap_or_default();
    for relid in p.st[ec].relids.clone().iter() {
        // An outer join has a number too, and no relation.
        if let Some(rel) = p.st[root].base_rel_opt(relid as i32) {
            p.st[rel].eclass_indexes.insert(place);
            p.st[rel].has_eclass_joins |= joins;
        }
    }
}

/// `generate_base_implied_equalities`: gives each relation the conditions the classes say of it alone.
pub fn generate_base_implied_equalities(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    p.st[root].ec_merging_done = true;
    for ec in p.st[root].eq_classes.clone() {
        let several = p.st[ec].members.len() > 1;
        if several {
            if p.st[ec].has_const {
                with_constant(p, root, ec)?;
            } else {
                without_constant(p, root, ec)?;
            }
            if p.st[ec].broken {
                sources_as_they_were(p, root, ec)?;
            }
        }
        let joins = several && p.st[ec].relids.len() > 1;
        note_class(p, root, ec, joins);
    }
    Ok(())
}

fn with_constant(p: &mut Planner<'_>, root: RootId, ec: EcId) -> SqlResult<()> {
    let class = p.st[ec].clone();
    if let ([_, _], [only]) = (&class.members[..], &class.sources[..]) {
        return distribute_to_rels(p, root, *only);
    }
    let constants = || class.members.iter().copied().filter(|em| p.st[*em].is_const);
    // One that is known already is better than a parameter.
    let known = constants().find(|em| matches!(p.st[*em].expr, Node::Const(_)));
    let Some(constant) = known.or_else(|| constants().next_back()) else { return Ok(()) };
    let value = p.st[constant].clone();
    for member in class.members.iter().copied().filter(|em| *em != constant) {
        let em = p.st[member].clone();
        let op = equality_operator(p, ec, em.datatype, value.datatype)?;
        if !op.is_valid() {
            p.st[ec].broken = true;
            break;
        }
        let scope = value.jdomain.map(|d| p.st[d].relids.clone()).unwrap_or_default();
        let made = process_implied(
            p,
            root,
            (op, class.collation),
            (em.expr, value.expr.clone()),
            &scope,
            class.min_security,
            em.is_const,
        )?;
        if let Some(rinfo) = made.filter(|r| !p.st[*r].mergeopfamilies.is_empty()) {
            let r = &mut p.st[rinfo];
            (r.left_ec, r.right_ec) = (Some(ec), Some(ec));
            (r.left_em, r.right_em) = (Some(member), Some(constant));
            p.st[ec].derives.push(rinfo);
        }
    }
    Ok(())
}

fn without_constant(p: &mut Planner<'_>, root: RootId, ec: EcId) -> SqlResult<()> {
    let class = p.st[ec].clone();
    let mut before: Vec<(usize, EmId)> = Vec::new();
    for member in class.members.iter().copied() {
        let em = p.st[member].clone();
        let Some(relid) = em.relids.single() else { continue };
        let last = before.iter_mut().find(|(r, _)| *r == relid);
        let Some((_, last)) = last else {
            before.push((relid, member));
            continue;
        };
        let previous = std::mem::replace(last, member);
        let other = p.st[previous].clone();
        let op = equality_operator(p, ec, other.datatype, em.datatype)?;
        if !op.is_valid() {
            p.st[ec].broken = true;
            break;
        }
        let made = process_implied(
            p,
            root,
            (op, class.collation),
            (other.expr, em.expr),
            &em.relids,
            class.min_security,
            false,
        )?;
        if let Some(rinfo) = made.filter(|r| !p.st[*r].mergeopfamilies.is_empty()) {
            let r = &mut p.st[rinfo];
            (r.left_ec, r.right_ec) = (Some(ec), Some(ec));
            (r.left_em, r.right_em) = (Some(previous), Some(member));
        }
    }
    // The joins will compare any of them.
    for member in class.members {
        let vars = pull_var_clause(&p.st[member].expr.clone(), ALL_VARS)?;
        add_vars_to_targetlist(p, root, &vars, &class.relids)?;
    }
    Ok(())
}

/// Without an operator for every pair, the conditions go as they were written.
fn sources_as_they_were(p: &mut Planner<'_>, root: RootId, ec: EcId) -> SqlResult<()> {
    let has_const = p.st[ec].has_const;
    for rinfo in p.st[ec].sources.clone() {
        if has_const || p.st[rinfo].required_relids.len() <= 1 {
            distribute_to_rels(p, root, rinfo)?;
        }
    }
    Ok(())
}

/// `select_equality_operator`: the `=` of the families of a class between two types, or 0.
pub fn equality_operator(p: &mut Planner<'_>, ec: EcId, left: Oid, right: Oid) -> SqlResult<Oid> {
    let secured = p.st[ec].max_security > 0;
    for family in p.st[ec].opfamilies.clone() {
        let op = opfamily_member(p.s, family, left, right, EQUAL)?;
        if !op.is_valid() {
            continue;
        }
        let function = opcode(p.s, op)?;
        if !secured || func_leakproof(p.s, function)? {
            return Ok(op);
        }
    }
    Ok(Oid::INVALID)
}
