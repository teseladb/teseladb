//! Translated from optimizer/plan/initsplan.c of the reference (see NOTICE): which columns each relation gives and which
//! conditions it has. The tree of the joins is in `deconstruct`.

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::ids::pg_type::BOOLOID;
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{JoinType, Node, NullTestType, OpExpr};

use crate::info::clause::{OrClause, OuterJoinClause};
use crate::info::{JdId, Planner, Relids, RinfoId, RootId, Seen, SjId, State};
use crate::path::equivclass::{Equivalence, SortItem, class_for_sort, process_equivalence};
use crate::util::clauses::contain_volatile_functions;
use crate::util::const_fold::eval_const_expressions;
use crate::util::expr::expr_type;
use crate::util::joininfo::add_join_clause_to_rels;
use crate::util::make::bool_const;
use crate::util::nonnull::expr_is_nonnullable;
use crate::util::opfamily::{can_hash, can_merge, compatible_hash_operators, merge_families};
use crate::util::placeholder::find_or_make;
use crate::util::restrict::{RestrictPlace, is_volatile, make_restrictinfo};
use crate::util::typcache::type_ops;
use crate::util::var::{Pull, PullFlags, pull_var_clause, pull_var_clauses, pull_varnos};

/// The columns inside the aggregates and the window functions, and the placeholders whole.
pub const ALL_VARS: PullFlags =
    PullFlags { aggregates: Pull::Recurse, windows: Pull::Recurse, placeholders: Pull::Include };

/// `build_base_rel_tlists`: the relations give the columns the result needs.
pub fn build_base_rel_tlists(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let mut vars = pull_var_clauses(&p.st[root].processed_tlist, ALL_VARS)?;
    if let Some(having) = &p.st[root].parse.having_qual {
        vars.extend(pull_var_clause(having, PullFlags { windows: Pull::Refuse, ..ALL_VARS })?);
    }
    // Relation 0 is what is above the joins.
    add_vars_to_targetlist(p, root, &vars, &Relids::singleton(0))
}

/// `add_vars_to_targetlist`: the relations give these columns, needed where `needed` says.
pub fn add_vars_to_targetlist(
    p: &mut Planner<'_>,
    root: RootId,
    vars: &[Node],
    needed: &Relids,
) -> SqlResult<()> {
    for node in vars {
        match node {
            Node::Var(v) => {
                let rel = p.st[root].base_rel(v.varno)?;
                let rel = &mut p.st[rel];
                if needed.is_subset(&rel.relids) {
                    continue;
                }
                let place = rel.attr(v.varattno).filter(|a| *a < rel.attr_needed.len());
                let place = place.ok_or_else(|| {
                    SqlError::internal(format!("invalid attribute number {}", v.varattno))
                })?;
                if rel.attr_needed[place].is_empty() {
                    // The value from the scan is not that of above an outer join.
                    let mut v = (**v).clone();
                    v.varnullingrels = Relids::new();
                    std::rc::Rc::make_mut(&mut rel.reltarget).exprs.push(v.into());
                }
                rel.attr_needed[place] = rel.attr_needed[place].union(needed);
            }
            Node::PlaceHolderVar(phv) => {
                let place = find_or_make(p, root, phv)?;
                let info = &mut p.st[root].placeholder_list[place];
                info.ph_needed = info.ph_needed.union(needed);
            }
            other => {
                return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
            }
        }
    }
    Ok(())
}

/// Where the conditions of a part of the `FROM` go: the arguments of `distribute_qual_to_rels`.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct QualPlace {
    pub jdomain: JdId,
    pub sjinfo: Option<SjId>,
    pub security_level: u32,
    pub scope: Relids,
    /// The least an outer join needs; `None` when the conditions are not of one.
    pub ojscope: Option<Relids>,
    /// The side of the outer join whose rows are all kept.
    pub nonnullable: Relids,
    pub incompatible: Relids,
    pub allow_equivalence: bool,
    pub has_clone: bool,
    pub is_clone: bool,
    /// Whether the conditions of the outer join wait until all the joins are known.
    pub postpone: bool,
}

impl QualPlace {
    /// Conditions that hold for every row of `scope`.
    pub fn of(jdomain: JdId, security_level: u32, scope: &Relids) -> QualPlace {
        QualPlace {
            jdomain,
            sjinfo: None,
            security_level,
            scope: scope.clone(),
            ojscope: None,
            nonnullable: Relids::new(),
            incompatible: Relids::new(),
            allow_equivalence: true,
            has_clone: false,
            is_clone: false,
            postpone: false,
        }
    }
}

/// What became of a condition.
#[derive(Clone, Debug)]
pub enum Placed {
    /// A relation or a class has it.
    Done,
    /// It names a relation that is not of this part: a part above has to place it.
    Above(Node),
    /// It is of an outer join and waits for the others.
    Later(Node),
}

/// `distribute_qual_to_rels`: gives a condition to its relations or to the classes.
pub fn distribute_qual(
    p: &mut Planner<'_>,
    root: RootId,
    clause: Node,
    place: &QualPlace,
) -> SqlResult<Placed> {
    let mut relids = pull_varnos(Some(&Seen { st: p.st, root }), &clause)?;
    if !relids.is_subset(&place.scope) {
        return Ok(Placed::Above(clause));
    }
    if place.ojscope.as_ref().is_some_and(|s| !relids.is_subset(s)) {
        return Err(SqlError::internal("JOIN qualification cannot refer to other relations"));
    }
    let mut pseudoconstant = false;
    if relids.is_empty() {
        relids = place.scope.clone();
        if let Some(ojscope) = &place.ojscope {
            relids = ojscope.clone();
        } else if !contain_volatile_functions(p.s, &clause)? {
            // One that does not change is looked at once, above the whole query if it can be.
            if p.st[root].join_domains.first() == Some(&place.jdomain) {
                relids = p.st[place.jdomain].relids.clone();
            }
            pseudoconstant = true;
            p.st[root].has_pseudo_constant_quals = true;
        }
    }
    // One that names the side whose rows are all kept only says which rows of the other go with them.
    let of_join = relids.overlaps(&place.nonnullable);
    if of_join {
        if place.postpone {
            return Ok(Placed::Later(clause));
        }
        relids = place.ojscope.clone().unwrap_or(relids);
    }
    let about = RestrictPlace {
        is_pushed_down: !of_join,
        has_clone: place.has_clone,
        is_clone: place.is_clone,
        pseudoconstant,
        security_level: place.security_level,
        required_relids: Some(relids.clone()),
        incompatible_relids: place.incompatible.clone(),
        outer_relids: place.nonnullable.clone(),
    };
    let mut rinfo = make_restrictinfo(p, root, clause, &about)?;
    if relids.len() > 1 {
        let vars = pull_var_clause(&p.st[rinfo].clause.clone(), ALL_VARS)?;
        if place.is_clone {
            relids = relids.intersect(&p.st[root].all_baserels);
        }
        add_vars_to_targetlist(p, root, &vars, &relids)?;
    }
    check_mergejoinable(p, rinfo)?;
    if p.st[rinfo].mergeopfamilies.is_empty() {
        distribute_to_rels(p, root, rinfo)?;
        return Ok(Placed::Done);
    }
    if !of_join && place.allow_equivalence {
        match process_equivalence(p, root, rinfo, place.jdomain)? {
            Equivalence::Taken => return Ok(Placed::Done),
            Equivalence::Left(other) => rinfo = other,
        }
        if !p.st[rinfo].mergeopfamilies.is_empty() {
            initialize_eclasses(p, root, rinfo)?;
        }
    } else {
        initialize_eclasses(p, root, rinfo)?;
        let across = of_join && p.st[rinfo].can_join;
        if across && keep_for_reconsidering(p, root, rinfo, place) {
            return Ok(Placed::Done);
        }
    }
    distribute_to_rels(p, root, rinfo)?;
    Ok(Placed::Done)
}

/// Keeps an equality between the two sides of an outer join, that may say something of a constant.
fn keep_for_reconsidering(
    p: &mut Planner<'_>,
    root: RootId,
    rinfo: RinfoId,
    place: &QualPlace,
) -> bool {
    let Some(sjinfo) = place.sjinfo else { return false };
    let full = p.st[sjinfo].jointype == JoinType::JoinFull;
    let (left, right) = (&p.st[rinfo].left_relids, &p.st[rinfo].right_relids);
    let across =
        |a: &Relids, b: &Relids| a.is_subset(&place.nonnullable) && !b.overlaps(&place.nonnullable);
    let (on_left, on_right) = (across(left, right), across(right, left));
    let r = &mut p.st[root];
    let list = if on_left {
        &mut r.left_join_clauses
    } else if on_right {
        &mut r.right_join_clauses
    } else if full {
        &mut r.full_join_clauses
    } else {
        return false;
    };
    list.push(OuterJoinClause { rinfo, sjinfo });
    true
}

/// `initialize_mergeclause_eclasses`: the classes of the two sides of an equality that is not in one.
pub fn initialize_eclasses(p: &mut Planner<'_>, root: RootId, rinfo: RinfoId) -> SqlResult<()> {
    use teseladb_rel_core::ids::{CacheId, pg_operator};
    let r = p.st[rinfo].clone();
    let Node::OpExpr(op) = &r.clause else { return Ok(()) };
    let [left, right] = &op.args[..] else { return Ok(()) };
    let row = p.s.need(CacheId::Operoid, &[op.opno.into()])?;
    let mut class = |expr: &Node, opcintype: Oid| {
        let item = SortItem {
            opfamilies: &r.mergeopfamilies,
            opcintype,
            collation: op.inputcollid,
            sortref: 0,
        };
        class_for_sort(p, root, expr, item, &Relids::new(), true)
    };
    let left_ec = class(left, row.oid(pg_operator::OPRLEFT)?)?;
    let right_ec = class(right, row.oid(pg_operator::OPRRIGHT)?)?;
    let r = &mut p.st[rinfo];
    (r.left_ec, r.right_ec) = (left_ec, right_ec);
    Ok(())
}

/// `distribute_restrictinfo_to_rels`.
pub fn distribute_to_rels(p: &mut Planner<'_>, root: RootId, rinfo: RinfoId) -> SqlResult<()> {
    let relids = p.st[rinfo].required_relids.clone();
    match relids.single() {
        Some(relid) => add_base_clause(p, root, relid as i32, rinfo),
        None if relids.is_empty() => {
            Err(SqlError::internal("cannot cope with variable-free clause"))
        }
        None => {
            check_hashjoinable(p, rinfo)?;
            check_memoizable(p, rinfo)?;
            add_join_clause_to_rels(p, root, rinfo, &relids)
        }
    }
}

/// `add_base_clause_to_rel`.
fn add_base_clause(
    p: &mut Planner<'_>,
    root: RootId,
    relid: i32,
    mut rinfo: RinfoId,
) -> SqlResult<()> {
    let rel = p.st[root].base_rel(relid)?;
    let rte = p.st[root].rte(relid)?;
    // A child can take nulls where its parent does not.
    if !rte.inh || rte.relkind == pg_class::RELKIND_PARTITIONED_TABLE {
        if always(p, root, rinfo, true)? {
            return Ok(());
        }
        rinfo = false_if_never(p, root, rinfo)?;
    }
    let level = p.st[rinfo].security_level;
    let rel = &mut p.st[rel];
    rel.baserestrictinfo.push(rinfo);
    rel.baserestrict_min_security = rel.baserestrict_min_security.min(level);
    Ok(())
}

/// The condition, or `false` in its place if it is known that it never holds.
pub fn false_if_never(p: &mut Planner<'_>, root: RootId, rinfo: RinfoId) -> SqlResult<RinfoId> {
    if !always(p, root, rinfo, false)? {
        return Ok(rinfo);
    }
    let r = p.st[rinfo].clone();
    let last = p.st[root].last_rinfo_serial;
    let place = RestrictPlace {
        is_pushed_down: r.is_pushed_down,
        has_clone: r.has_clone,
        is_clone: r.is_clone,
        pseudoconstant: r.pseudoconstant,
        security_level: 0,
        required_relids: Some(r.required_relids),
        incompatible_relids: r.incompatible_relids,
        outer_relids: r.outer_relids,
    };
    let made = make_restrictinfo(p, root, bool_const(Some(false)), &place)?;
    p.st[made].rinfo_serial = r.rinfo_serial;
    p.st[root].last_rinfo_serial = last;
    Ok(made)
}

/// `restriction_is_always_true` and `restriction_is_always_false`: what a column that takes no null says of a condition.
pub fn always(p: &mut Planner<'_>, root: RootId, rinfo: RinfoId, holds: bool) -> SqlResult<bool> {
    let r = &p.st[rinfo];
    // The copies of a condition have to go together.
    if r.has_clone || r.is_clone {
        return Ok(false);
    }
    if let Node::NullTest(test) = &r.clause {
        let wanted = if holds { NullTestType::IsNotNull } else { NullTestType::IsNull };
        if test.nulltesttype != wanted || test.argisrow {
            return Ok(false);
        }
        let arg = test.arg.clone().unwrap_or_default();
        return expr_is_nonnullable(p.s, Some(&mut p.st.view(root)), &arg);
    }
    let Some(OrClause::Or(arms)) = r.orclause.clone() else { return Ok(false) };
    for arm in arms {
        let found = match arm {
            OrClause::Rinfo(arm) => always(p, root, arm, holds)?,
            _ => false,
        };
        // One that holds is enough, and all have to fail.
        if found == holds {
            return Ok(holds);
        }
    }
    Ok(!holds)
}

/// The condition `a = b` with an operator and a collation.
fn equality((opno, inputcollid): (Oid, Oid), items: (Node, Node)) -> Node {
    OpExpr {
        opno,
        opresulttype: BOOLOID,
        inputcollid,
        args: vec![items.0, items.1],
        location: -1,
        ..OpExpr::default()
    }
    .into()
}

/// `build_implied_join_equality`: the condition `a = b` for a join, that nobody else has.
pub fn implied_join_equality(
    p: &mut Planner<'_>,
    root: RootId,
    of: (Oid, Oid),
    items: (Node, Node),
    scope: &Relids,
    security_level: u32,
) -> SqlResult<RinfoId> {
    let place = RestrictPlace {
        is_pushed_down: true,
        security_level,
        required_relids: Some(scope.clone()),
        ..RestrictPlace::default()
    };
    let rinfo = make_restrictinfo(p, root, equality(of, items), &place)?;
    check_mergejoinable(p, rinfo)?;
    check_hashjoinable(p, rinfo)?;
    check_memoizable(p, rinfo)?;
    Ok(rinfo)
}

/// `get_join_domain_min_rels`: the relations of a domain without those an outer join can fill with nulls, where a condition
/// without columns has to be looked at.
fn join_domain_min_rels(st: &State, root: RootId, scope: &Relids) -> Relids {
    let mut result = scope.clone();
    if result == st[root].all_query_rels {
        return result;
    }
    for sjinfo in st[root].join_info_list.iter().map(|sj| &st[*sj]) {
        if sjinfo.jointype == JoinType::JoinLeft && result.contains(sjinfo.ojrelid as usize) {
            result.remove(sjinfo.ojrelid as usize);
            result = result.difference(&sjinfo.syn_righthand);
        }
    }
    result
}

/// `process_implied_equality`: makes `a = b` and gives it to its relations; `None` when it holds always.
pub fn process_implied(
    p: &mut Planner<'_>,
    root: RootId,
    of: (Oid, Oid),
    items: (Node, Node),
    scope: &Relids,
    security_level: u32,
    both_const: bool,
) -> SqlResult<Option<RinfoId>> {
    let mut clause = equality(of, items);
    if both_const {
        clause = eval_const_expressions(p.s, Some(&mut p.st.view(root)), None, clause)?;
        if let Node::Const(c) = &clause
            && c.constvalue.as_ref().map_or(Ok(false), |v| v.as_bool())?
        {
            return Ok(None);
        }
    }
    let mut relids = pull_varnos(Some(&Seen { st: p.st, root }), &clause)?;
    let pseudoconstant = relids.is_empty();
    if pseudoconstant {
        relids = join_domain_min_rels(p.st, root, scope);
        p.st[root].has_pseudo_constant_quals = true;
    }
    let place = RestrictPlace {
        is_pushed_down: true,
        pseudoconstant,
        security_level,
        required_relids: Some(relids.clone()),
        ..RestrictPlace::default()
    };
    let rinfo = make_restrictinfo(p, root, clause, &place)?;
    if relids.len() > 1 {
        let vars = pull_var_clause(&p.st[rinfo].clause.clone(), ALL_VARS)?;
        add_vars_to_targetlist(p, root, &vars, &relids)?;
    }
    check_mergejoinable(p, rinfo)?;
    distribute_to_rels(p, root, rinfo)?;
    Ok(Some(rinfo))
}

/// The operator of a condition and its two arguments, if it can be that of a join.
fn join_operator(p: &Planner<'_>, rinfo: RinfoId) -> Option<(Oid, Node, Node)> {
    let r = &p.st[rinfo];
    match &r.clause {
        Node::OpExpr(op) if !r.pseudoconstant => match &op.args[..] {
            [left, right] => Some((op.opno, left.clone(), right.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// `check_mergejoinable`: notes the families where a condition is an equality.
fn check_mergejoinable(p: &mut Planner<'_>, rinfo: RinfoId) -> SqlResult<()> {
    let Some((opno, left, _)) = join_operator(p, rinfo) else { return Ok(()) };
    let left = expr_type(p.s, &left)?;
    if can_merge(p.s, opno, left)? && !is_volatile(p, rinfo)? {
        p.st[rinfo].mergeopfamilies = merge_families(p.s, opno)?;
    }
    Ok(())
}

/// `check_hashjoinable`: notes whether the two sides of a condition can be hashed.
fn check_hashjoinable(p: &mut Planner<'_>, rinfo: RinfoId) -> SqlResult<()> {
    let Some((opno, left, _)) = join_operator(p, rinfo) else { return Ok(()) };
    let left = expr_type(p.s, &left)?;
    if can_hash(p.s, opno, left)? && !is_volatile(p, rinfo)? {
        p.st[rinfo].hashjoinoperator = opno;
    }
    Ok(())
}

/// `check_memoizable`: notes the equality of each side, to look for it in what was kept.
fn check_memoizable(p: &mut Planner<'_>, rinfo: RinfoId) -> SqlResult<()> {
    let Some((_, left, right)) = join_operator(p, rinfo) else { return Ok(()) };
    let (left, right) = (expr_type(p.s, &left)?, expr_type(p.s, &right)?);
    let op = p.st[rinfo].hashjoinoperator;
    let found = if op.is_valid() {
        if left == right {
            (op, op)
        } else {
            compatible_hash_operators(p.s, op)?.unwrap_or_default()
        }
    } else {
        let mut side = |of: Oid| -> SqlResult<Oid> {
            let ops = type_ops(p.s, of)?;
            Ok(if ops.hash_proc.is_valid() { ops.eq } else { Oid::INVALID })
        };
        (side(left)?, side(right)?)
    };
    let r = &mut p.st[rinfo];
    (r.left_hasheqoperator, r.right_hasheqoperator) = found;
    Ok(())
}
