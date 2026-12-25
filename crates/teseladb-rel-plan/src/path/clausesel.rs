//! Translated from optimizer/path/clausesel.c of the reference (see NOTICE), and `scalararraysel` and `rowcomparesel` of
//! utils/adt/selfuncs.c: what part of the rows some conditions keep.

use std::collections::BTreeSet;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions::{
    F_EQJOINSEL, F_EQSEL, F_NEQJOINSEL, F_NEQSEL, F_SCALARGESEL, F_SCALARGTSEL, F_SCALARLESEL,
    F_SCALARLTSEL,
};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    BoolExprType, CaseTestExpr, FuncExpr, JoinType, Node, NullTestType, RTEKind, ScalarArrayOpExpr,
};

use super::extended_sel::{extended_selectivity, single_rel};
use crate::info::clause::{OrClause, SpecialJoinInfo};
use crate::info::{Planner, RinfoId, RootId, Seen};
use crate::selfuncs::array::{base_element_type, scalararraysel_containment};
use crate::selfuncs::pattern::{self, of_support};
use crate::selfuncs::scalar::{
    DEFAULT_INEQ_SEL, DEFAULT_RANGE_INEQ_SEL, booltestsel, boolvarsel, nulltestsel,
};
use crate::selfuncs::{EstimateArgs, call_estimator, clamp_probability};
use crate::util::catalog::negator;
use crate::util::clauses::{contain_volatile_functions, is_pseudo_constant};
use crate::util::const_fold::estimate_expression_value;
use crate::util::cost::strip_array_coercion;
use crate::util::expr::expr_collation;
use crate::util::helper::{self, Answer, Helper, Request};
use crate::util::make::constant;
use crate::util::opfamily::{join_estimator, restriction_estimator};
use crate::util::predtest::implied_by;
use crate::util::typcache::type_ops;
use crate::util::var::pull_varnos;

/// Where the conditions are: of a relation, or of a join.
#[derive(Clone, Copy, Debug)]
pub struct Within<'a> {
    /// The relation whose columns count as such; 0 for all.
    pub var_relid: i32,
    /// The kind of join.
    pub jointype: JoinType,
    /// The join; `None` for the conditions of one relation.
    pub sjinfo: Option<&'a SpecialJoinInfo>,
    /// Whether the statistics of several columns together are looked at (`use_extended_stats`).
    pub extended: bool,
}

impl Within<'_> {
    /// The conditions of one relation.
    pub const SCAN: Within<'static> =
        Within { var_relid: 0, jointype: JoinType::JoinInner, sjinfo: None, extended: true };
}

/// A condition, with what is known of it or without.
#[derive(Clone, Debug)]
pub(super) enum Condition {
    Known(RinfoId),
    Plain(Node),
    And(Vec<Condition>),
    Or(Vec<Condition>),
}

impl From<&OrClause> for Condition {
    fn from(clause: &OrClause) -> Condition {
        let all = |of: &[OrClause]| of.iter().map(Condition::from).collect();
        match clause {
            OrClause::Rinfo(rinfo) => Condition::Known(*rinfo),
            OrClause::And(parts) => Condition::And(all(parts)),
            OrClause::Or(arms) => Condition::Or(all(arms)),
        }
    }
}

/// `clauselist_selectivity`: what some conditions keep, all of them.
pub fn clauselist_selectivity(
    p: &mut Planner<'_>,
    root: RootId,
    rinfos: &[RinfoId],
    within: Within<'_>,
) -> SqlResult<f64> {
    let conditions: Vec<_> = rinfos.iter().map(|r| Condition::Known(*r)).collect();
    all_of(p, root, &conditions, within)
}

/// The same for conditions that belong to no relation, as those of `HAVING`.
pub fn nodes_selectivity(
    p: &mut Planner<'_>,
    root: RootId,
    nodes: &[Node],
    within: Within<'_>,
) -> SqlResult<f64> {
    let conditions: Vec<_> = nodes.iter().cloned().map(Condition::Plain).collect();
    all_of(p, root, &conditions, within)
}

/// The same for the conditions of a scan of an index, with those of its rows that they do not say
/// (`add_predicate_to_index_quals`).
pub fn index_selectivity(
    p: &mut Planner<'_>,
    root: RootId,
    predicate: &[Node],
    rinfos: &[RinfoId],
    within: Within<'_>,
) -> SqlResult<f64> {
    if predicate.is_empty() {
        return clauselist_selectivity(p, root, rinfos, within);
    }
    let known: Vec<_> = rinfos.iter().map(|r| p.st[*r].clause.clone()).collect();
    let mut conditions = Vec::new();
    for one in predicate {
        if !implied_by(p.s, std::slice::from_ref(one), &known, false)? {
            conditions.push(Condition::Plain(one.clone()));
        }
    }
    conditions.extend(rinfos.iter().map(|r| Condition::Known(*r)));
    all_of(p, root, &conditions, within)
}

/// `clause_selectivity`, of a condition alone.
pub fn clause_selectivity(
    p: &mut Planner<'_>,
    root: RootId,
    clause: &Node,
    within: Within<'_>,
) -> SqlResult<f64> {
    one(p, root, clause, None, within)
}

/// Two limits of the same expression, that keep what is between them.
struct Range {
    of: Node,
    low: Option<f64>,
    high: Option<f64>,
}

fn add_range(ranges: &mut Vec<Range>, of: &Node, is_low: bool, selec: f64) {
    let place = match ranges.iter().position(|r| r.of == *of) {
        Some(place) => place,
        None => {
            ranges.push(Range { of: of.clone(), low: None, high: None });
            ranges.len() - 1
        }
    };
    let range = &mut ranges[place];
    let limit = if is_low { &mut range.low } else { &mut range.high };
    *limit = Some(limit.map_or(selec, |known| known.min(selec)));
}

/// `clauselist_selectivity_ext`.
pub(super) fn all_of(
    p: &mut Planner<'_>,
    root: RootId,
    conditions: &[Condition],
    within: Within<'_>,
) -> SqlResult<f64> {
    if let [only] = conditions {
        return condition(p, root, only, within);
    }
    let mut estimated = BTreeSet::new();
    let mut kept = together(p, root, conditions, within, (&mut estimated, false))?;
    let mut ranges = Vec::new();
    for (place, one) in conditions.iter().enumerate() {
        if estimated.contains(&place) {
            continue;
        }
        let selec = condition(p, root, one, within)?;
        match limit(p, root, one)? {
            Some((of, is_low)) => add_range(&mut ranges, &of, is_low, selec),
            None => kept *= selec,
        }
    }
    for range in ranges.iter().rev() {
        kept *= match (range.low, range.high) {
            (Some(low), Some(high)) => between(p, root, range, low, high, within)?,
            (one, other) => one.or(other).unwrap_or(1.0),
        };
    }
    Ok(kept)
}

/// What the conditions the statistics of several columns speak of keep, whose places are added to `estimated`.
fn together(
    p: &mut Planner<'_>,
    root: RootId,
    conditions: &[Condition],
    within: Within<'_>,
    (estimated, is_or): (&mut BTreeSet<usize>, bool),
) -> SqlResult<f64> {
    let none = if is_or { 0.0 } else { 1.0 };
    if !within.extended {
        return Ok(none);
    }
    let Some(rel) = single_rel(p, root, conditions)? else { return Ok(none) };
    if p.st[rel].rtekind != RTEKind::RteRelation || p.st[rel].statlist.is_empty() {
        return Ok(none);
    }
    extended_selectivity(p, root, conditions, (rel, within), (estimated, is_or))
}

/// The part of the rows between two limits.
fn between(
    p: &mut Planner<'_>,
    root: RootId,
    range: &Range,
    low: f64,
    high: f64,
    within: Within<'_>,
) -> SqlResult<f64> {
    if low == DEFAULT_INEQ_SEL || high == DEFAULT_INEQ_SEL {
        return Ok(DEFAULT_RANGE_INEQ_SEL);
    }
    // Each leaves out the nulls, that would be taken away twice.
    let nulls = nulltestsel(p, root, NullTestType::IsNull, &range.of, within.var_relid)?;
    let kept = high + low - 1.0 + nulls;
    Ok(match kept {
        // No estimate as bad as this is of values out of order: the limits are not of the same kind.
        k if k < -0.01 => DEFAULT_RANGE_INEQ_SEL,
        k if k <= 0.0 => 1.0e-10,
        k => k,
    })
}

/// Whether a condition is a limit of an expression, and whether it is the lower one.
fn limit(p: &mut Planner<'_>, root: RootId, one: &Condition) -> SqlResult<Option<(Node, bool)>> {
    let (clause, known) = match one {
        Condition::Known(r) if p.st[*r].pseudoconstant => return Ok(None),
        Condition::Known(r) => (p.st[*r].clause.clone(), Some(*r)),
        Condition::Plain(node) => (node.clone(), None),
        _ => return Ok(None),
    };
    let Node::OpExpr(e) = &clause else { return Ok(None) };
    let [left, right] = &e.args[..] else { return Ok(None) };
    let (one_rel, left_fixed, right_fixed) = match known {
        Some(r) => {
            let r = &p.st[r];
            let (one, left_free, right_free) =
                (r.num_base_rels == 1, r.left_relids.is_empty(), r.right_relids.is_empty());
            let right_fixed = right_free && !contain_volatile_functions(p.s, right)?;
            (one, left_free && !contain_volatile_functions(p.s, left)?, right_fixed)
        }
        None => {
            let one = base_rels(p, root, &clause)? == 1;
            (one, is_pseudo_constant(p.s, left)?, is_pseudo_constant(p.s, right)?)
        }
    };
    if !one_rel || !(left_fixed || right_fixed) {
        return Ok(None);
    }
    let less = match restriction_estimator(p.s, e.opno)? {
        F_SCALARLTSEL | F_SCALARLESEL => true,
        F_SCALARGTSEL | F_SCALARGESEL => false,
        _ => return Ok(None),
    };
    Ok(Some(if right_fixed { (left.clone(), !less) } else { (right.clone(), less) }))
}

/// `NumRelids`: how many tables an expression has columns of.
pub fn base_rels(p: &Planner<'_>, root: RootId, node: &Node) -> SqlResult<usize> {
    let all = pull_varnos(Some(&Seen { st: p.st, root }), node)?;
    Ok(p.st[root].without_outer_joins(&all).len())
}

/// `clause_selectivity_ext`.
pub(super) fn condition(
    p: &mut Planner<'_>,
    root: RootId,
    of: &Condition,
    within: Within<'_>,
) -> SqlResult<f64> {
    match of {
        Condition::Plain(node) => one(p, root, node, None, within),
        Condition::And(parts) => all_of(p, root, parts, within),
        Condition::Or(arms) => {
            let mut estimated = BTreeSet::new();
            let mut kept = together(p, root, arms, within, (&mut estimated, true))?;
            for (place, arm) in arms.iter().enumerate() {
                if estimated.contains(&place) {
                    continue;
                }
                let selec = condition(p, root, arm, within)?;
                // The two are taken as independent.
                kept = kept + selec - kept * selec;
            }
            Ok(kept)
        }
        Condition::Known(rinfo) => known(p, root, *rinfo, within),
    }
}

/// `clause_selectivity`, of a condition whose estimate is kept.
fn known(p: &mut Planner<'_>, root: RootId, rinfo: RinfoId, within: Within<'_>) -> SqlResult<f64> {
    let r = &p.st[rinfo];
    if r.pseudoconstant && !matches!(r.clause, Node::Const(_)) {
        // It keeps all of the rows or none.
        return Ok(1.0);
    }
    if r.norm_selec.is_some_and(|n| n > 1.0) {
        return Ok(1.0);
    }
    let relid = within.var_relid;
    let same = relid == 0
        || r.num_base_rels == 0
        || (r.num_base_rels == 1 && r.clause_relids.contains(relid as usize));
    let inner = within.jointype == JoinType::JoinInner;
    let kept = if inner { r.norm_selec } else { r.outer_selec };
    if let Some(selec) = kept.filter(|_| same) {
        return Ok(selec);
    }
    let selec = match r.orclause.as_ref().map(Condition::from) {
        Some(tree) => condition(p, root, &tree, within)?,
        None => {
            let clause = r.clause.clone();
            one(p, root, &clause, Some(rinfo), within)?
        }
    };
    if same {
        let r = &mut p.st[rinfo];
        *(if inner { &mut r.norm_selec } else { &mut r.outer_selec }) = Some(selec);
    }
    Ok(selec)
}

/// `treat_as_join_clause`.
fn is_of_join(
    p: &Planner<'_>,
    root: RootId,
    clause: &Node,
    rinfo: Option<RinfoId>,
    within: Within<'_>,
) -> SqlResult<bool> {
    if within.var_relid != 0 || within.sjinfo.is_none() {
        return Ok(false);
    }
    Ok(match rinfo {
        Some(rinfo) => p.st[rinfo].num_base_rels > 1,
        None => base_rels(p, root, clause)? > 1,
    })
}

fn one(
    p: &mut Planner<'_>,
    root: RootId,
    clause: &Node,
    rinfo: Option<RinfoId>,
    within: Within<'_>,
) -> SqlResult<f64> {
    p.s.check_stack()?;
    let relid = within.var_relid;
    let missing = || SqlError::internal("a condition without its argument");
    Ok(match clause {
        Node::Null => 0.5,
        Node::Var(v) if v.varlevelsup != 0 || (relid != 0 && relid != v.varno) => 0.5,
        Node::Const(_) => constant_selectivity(clause)?.unwrap_or(0.5),
        Node::Param(_) => {
            let params = p.st.glob.bound_params.clone();
            let value = estimate_expression_value(p.s, params.as_ref(), clause.clone())?;
            constant_selectivity(&value)?.unwrap_or(0.5)
        }
        Node::BoolExpr(e) => match e.boolop {
            BoolExprType::NotExpr => {
                let arg = e.args.first().ok_or_else(missing)?;
                1.0 - one(p, root, arg, None, within)?
            }
            of => {
                let args: Vec<_> = e.args.iter().cloned().map(Condition::Plain).collect();
                let whole = match of {
                    BoolExprType::AndExpr => Condition::And(args),
                    _ => Condition::Or(args),
                };
                condition(p, root, &whole, within)?
            }
        },
        Node::OpExpr(e) => {
            let join = is_of_join(p, root, clause, rinfo, within)?;
            operator(p, root, (e.opno, e.inputcollid), e.args.clone(), join, within)?
        }
        Node::DistinctExpr(e) => {
            let join = is_of_join(p, root, clause, rinfo, within)?;
            1.0 - operator(p, root, (e.opno, e.inputcollid), e.args.clone(), join, within)?
        }
        Node::ScalarArrayOpExpr(e) => {
            let join = is_of_join(p, root, clause, rinfo, within)?;
            scalararraysel(p, root, e, join, within)?
        }
        Node::RowCompareExpr(e) => {
            // Only the first column counts.
            let (Some(left), Some(right)) = (e.largs.first(), e.rargs.first()) else {
                return Err(missing());
            };
            let first = |of: &[Node]| match of.first() {
                Some(Node::OidItem(oid)) => *oid,
                _ => Oid::INVALID,
            };
            let args = vec![left.clone(), right.clone()];
            let join = is_of_join(p, root, &Node::List(args.clone()), None, within)?;
            operator(p, root, (first(&e.opnos), first(&e.inputcollids)), args, join, within)?
        }
        Node::NullTest(e) => {
            nulltestsel(p, root, e.nulltesttype, e.arg.as_ref().ok_or_else(missing)?, relid)?
        }
        Node::BooleanTest(e) => {
            booltestsel(p, root, e.booltesttype, e.arg.as_ref().ok_or_else(missing)?, within)?
        }
        Node::CurrentOfExpr(e) => {
            let tuples = p.st[p.st[root].base_rel(e.cvarno as i32)?].tuples;
            if tuples > 0.0 { 1.0 / tuples } else { 0.5 }
        }
        Node::RelabelType(e) => one(p, root, e.arg.as_ref().ok_or_else(missing)?, None, within)?,
        Node::CoerceToDomain(e) => one(p, root, e.arg.as_ref().ok_or_else(missing)?, None, within)?,
        Node::FuncExpr(e) => {
            let join = is_of_join(p, root, clause, rinfo, within)?;
            match function_selectivity(p, root, e, join, within)? {
                Some(selec) => selec,
                None => boolvarsel(p, root, clause, relid)?,
            }
        }
        other => boolvarsel(p, root, other, relid)?,
    })
}

/// `function_selectivity`: what a call to a function that gives a boolean keeps, if its helper knows.
fn function_selectivity(
    p: &mut Planner<'_>,
    root: RootId,
    call: &FuncExpr,
    is_join: bool,
    within: Within<'_>,
) -> SqlResult<Option<f64>> {
    let function = call.funcid;
    let Some(helper) = Helper::of(p.s, function)? else { return Ok(None) };
    let args = EstimateArgs {
        root,
        operator: Oid::INVALID,
        collation: call.inputcollid,
        args: call.args.clone(),
        var_relid: within.var_relid,
        jointype: within.jointype,
        sjinfo: within.sjinfo.cloned().map(Box::new),
    };
    let helper = match helper {
        Helper::Ours(helper) => {
            let Some(kind) = of_support(helper) else { return Ok(None) };
            return pattern::function_selectivity(p, &args, function, kind, is_join).map(Some);
        }
        Helper::Called(helper) => helper,
    };
    let request = Request::Selectivity { function, args, is_join };
    match helper::ask(p.s, Some(p.st), helper, request)? {
        Some(Answer::Selectivity(selec)) if (0.0..=1.0).contains(&selec) => Ok(Some(selec)),
        Some(Answer::Selectivity(selec)) => {
            Err(SqlError::internal(format!("invalid function selectivity: {selec:.6}")))
        }
        _ => Ok(None),
    }
}

/// What a constant keeps: all of the rows or none.
fn constant_selectivity(node: &Node) -> SqlResult<Option<f64>> {
    let Node::Const(c) = node else { return Ok(None) };
    let holds = c.constvalue.as_ref().map_or(Ok(false), |v| v.as_bool())?;
    Ok(Some(f64::from(u8::from(holds))))
}

/// `restriction_selectivity` and `join_selectivity`: what a condition with an operator and a collation keeps.
pub fn operator(
    p: &mut Planner<'_>,
    root: RootId,
    of: (Oid, Oid),
    args: Vec<Node>,
    join: bool,
    within: Within<'_>,
) -> SqlResult<f64> {
    let (operator, collation) = of;
    let estimator =
        if join { join_estimator(p.s, operator)? } else { restriction_estimator(p.s, operator)? };
    if !estimator.is_valid() {
        return Ok(0.5);
    }
    let args = EstimateArgs {
        root,
        operator,
        collation,
        args,
        var_relid: within.var_relid,
        jointype: within.jointype,
        sjinfo: within.sjinfo.filter(|_| join).cloned().map(Box::new),
    };
    call_estimator(p, estimator, args, if join { "join" } else { "restriction" })
}

/// How the parts of `ANY` and `ALL` go together.
struct Parts {
    any: bool,
    /// Whether the values are different ones, so that no row holds two of the conditions.
    apart: bool,
    /// The two estimates: as independent conditions and as conditions that exclude each other.
    independent: f64,
    disjoint: f64,
}

impl Parts {
    fn new(any: bool, apart: bool) -> Parts {
        let start = if any { 0.0 } else { 1.0 };
        Parts { any, apart, independent: start, disjoint: start }
    }

    fn add(&mut self, selec: f64) {
        if self.any {
            self.independent = self.independent + selec - self.independent * selec;
            self.disjoint += selec;
        } else {
            self.independent *= selec;
            self.disjoint += selec - 1.0;
        }
    }

    fn result(&self) -> f64 {
        let sure = self.apart && (0.0..=1.0).contains(&self.disjoint);
        if sure { self.disjoint } else { self.independent }
    }
}

/// `scalararraysel`: what a condition with `ANY` or `ALL` of an array keeps.
fn scalararraysel(
    p: &mut Planner<'_>,
    root: RootId,
    e: &ScalarArrayOpExpr,
    join: bool,
    within: Within<'_>,
) -> SqlResult<f64> {
    /// How many elements an array that is not known has.
    const ELEMENTS: usize = 10;
    let [left, right] = &e.args[..] else {
        return Err(SqlError::internal("a comparison with an array without two arguments"));
    };
    let params = p.st.glob.bound_params.clone();
    let left = estimate_expression_value(p.s, params.as_ref(), left.clone())?;
    let right = estimate_expression_value(p.s, params.as_ref(), right.clone())?;
    let array_type = crate::util::expr::expr_type(p.s, &right)?;
    let element = base_element_type(p.s, array_type)?;
    if !element.is_valid() {
        return Ok(0.5);
    }
    let collation = expr_collation(&right)?;
    let right = strip_array_coercion(&right).clone();
    let eq = type_ops(p.s, element)?.eq;
    let (mut equality, mut inequality) = (false, false);
    if eq.is_valid() {
        equality = e.opno == eq;
        inequality = !equality && negator(p.s, e.opno)? == eq;
    }
    if (equality || inequality) && !join {
        let found = scalararraysel_containment(
            p,
            root,
            (&left, &right),
            element,
            (equality, e.use_or),
            within.var_relid,
        )?;
        if let Some(selec) = found {
            return Ok(selec);
        }
    }
    let estimator =
        if join { join_estimator(p.s, e.opno)? } else { restriction_estimator(p.s, e.opno)? };
    if !estimator.is_valid() {
        return Ok(0.5);
    }
    equality |= matches!(estimator, F_EQSEL | F_EQJOINSEL);
    inequality |= matches!(estimator, F_NEQSEL | F_NEQJOINSEL);
    let of = (e.opno, e.inputcollid);
    let elements = match &right {
        Node::Const(c) => {
            let Some(array) = &c.constvalue else { return Ok(0.0) };
            let layout = p.s.type_info(element)?.layout;
            let array = Array::from_datum(array, layout)?;
            if !e.use_or && array.values.iter().any(Option::is_none) {
                return Ok(0.0);
            }
            let mut elements = Vec::with_capacity(array.values.len());
            for value in array.values {
                elements.push(Node::from(constant(p.s, element, -1, collation, value)?));
            }
            Some(elements)
        }
        Node::ArrayExpr(a) if !a.multidims => {
            let null = |n: &Node| matches!(n, Node::Const(c) if c.constvalue.is_none());
            if !e.use_or && a.elements.iter().any(null) {
                return Ok(0.0);
            }
            Some(a.elements.clone())
        }
        _ => None,
    };
    let known = elements.is_some();
    let apart = known && if e.use_or { equality } else { inequality };
    let mut parts = Parts::new(e.use_or, apart);
    match elements {
        Some(elements) => {
            for one in elements {
                parts.add(operator(p, root, of, vec![left.clone(), one], join, within)?);
            }
        }
        None => {
            let some = CaseTestExpr { type_id: element, type_mod: -1, collation: e.inputcollid };
            let selec = operator(p, root, of, vec![left, some.into()], join, within)?;
            (0..ELEMENTS).for_each(|_| parts.add(selec));
        }
    }
    Ok(clamp_probability(parts.result()))
}
