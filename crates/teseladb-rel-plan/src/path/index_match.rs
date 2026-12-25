//! Translated from the second half of optimizer/path/indxpath.c of the reference (see NOTICE): which conditions a column of an
//! index can answer.

use teseladb_rel_core::ids::{pg_opfamily, pg_proc, pg_type::BOOLOID};
use teseladb_rel_core::{Oid, SqlResult, functions};
use teseladb_rel_nodes::{BoolExprType, BoolTestType, Node, OpExpr};

use super::index_expand::{match_or, match_rows};
use crate::info::clause::OrClause;
use crate::info::path::IndexClause;
use crate::info::rel::IndexOptInfo;
use crate::info::{Planner, RelId, RinfoId, RootId, Seen, State};
use crate::selfuncs::scalar::BOOLEAN_EQUAL;
use crate::selfuncs::{network, pattern};
use crate::util::catalog::{commutator, function_row, opcode};
use crate::util::clauses::{commute, contain_volatile_functions};
use crate::util::make::{args_of, bool_const};
use crate::util::opfamily::op_in_family;
use crate::util::restrict::{RestrictPlace, make_restrictinfo};
use crate::util::var::pull_varnos;

/// `IndexCollMatchesExprColl`.
pub fn collation_matches(index: Oid, expr: Oid) -> bool {
    !index.is_valid() || index == expr
}

/// The conditions a column of the index answers a condition with.
#[derive(Clone, Debug)]
pub struct Matched {
    /// Those of the index.
    pub quals: Vec<RinfoId>,
    /// Whether the rows found have to be looked at again.
    pub lossy: bool,
    /// Of a comparison of rows, the column of the index of each part.
    pub columns: Vec<usize>,
}

impl Matched {
    pub(super) fn exact(rinfo: RinfoId) -> Matched {
        Matched { quals: vec![rinfo], lossy: false, columns: Vec::new() }
    }
}

/// `match_clause_to_indexcol`.
pub fn match_column(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    rinfo: RinfoId,
    column: usize,
    index: &IndexOptInfo,
) -> SqlResult<Option<Matched>> {
    if let Some(op) = match_boolean(p, rel, rinfo, column, index)? {
        let place = RestrictPlace { is_pushed_down: true, ..RestrictPlace::default() };
        return Ok(Some(Matched::exact(make_restrictinfo(p, root, op, &place)?)));
    }
    let is_operand = |p: &Planner<'_>, node: &Node| match_operand(p.st, rel, node, column, index);
    match p.st[rinfo].clause.clone() {
        Node::OpExpr(op) => match_operator(p, root, rel, rinfo, &op, column, index),
        Node::FuncExpr(e) => match e.args.iter().position(|arg| is_operand(p, arg)) {
            Some(place) => {
                from_support(p, root, (e.funcid, e.inputcollid), (&e.args, place), (column, index))
            }
            None => Ok(None),
        },
        Node::ScalarArrayOpExpr(e) => {
            let [left, right] = &e.args[..] else { return Ok(None) };
            if !e.use_or
                || !is_operand(p, left)
                || !collation_matches(index.indexcollations[column], e.inputcollid)
            {
                return Ok(None);
            }
            let names = pull_varnos(Some(&Seen { st: p.st, root }), right)?;
            let ours = names.overlaps(&p.st[rel].relids) || contain_volatile_functions(p.s, right)?;
            let known = !ours && op_in_family(p.s, e.opno, index.opfamily[column])?;
            Ok(known.then(|| Matched::exact(rinfo)))
        }
        Node::RowCompareExpr(e) => match_rows(p, root, rel, rinfo, &e, (column, index)),
        Node::BoolExpr(_) => match p.st[rinfo].orclause.clone() {
            Some(OrClause::Or(arms)) => match_or(p, root, rel, &arms, (column, index)),
            _ => Ok(None),
        },
        Node::NullTest(test) if index.am.search_nulls && !test.argisrow => {
            let ours = test.arg.as_ref().is_some_and(|arg| is_operand(p, arg));
            Ok(ours.then(|| Matched::exact(rinfo)))
        }
        _ => Ok(None),
    }
}

/// `match_opclause_to_indexcol`.
fn match_operator(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    rinfo: RinfoId,
    op: &OpExpr,
    column: usize,
    index: &IndexOptInfo,
) -> SqlResult<Option<Matched>> {
    let [left, right] = &op.args[..] else { return Ok(None) };
    let same_order = collation_matches(index.indexcollations[column], op.inputcollid);
    let family = index.opfamily[column];
    let r = &p.st[rinfo];
    let us = &p.st[rel].relids;
    let (of_left, of_right) = (r.left_relids.overlaps(us), r.right_relids.overlaps(us));
    if !of_right
        && match_operand(p.st, rel, left, column, index)
        && !contain_volatile_functions(p.s, right)?
    {
        if same_order && op_in_family(p.s, op.opno, family)? {
            return Ok(Some(Matched::exact(rinfo)));
        }
        let function = opcode(p.s, op.opno)?;
        return from_support(p, root, (function, op.inputcollid), (&op.args, 0), (column, index));
    }
    if !of_left
        && match_operand(p.st, rel, right, column, index)
        && !contain_volatile_functions(p.s, left)?
    {
        if same_order {
            let turned = commutator(p.s, op.opno)?;
            if turned.is_valid() && op_in_family(p.s, turned, family)? {
                return Ok(Some(Matched::exact(commute_restrictinfo(p, rinfo, op.clone())?)));
            }
        }
        let function = opcode(p.s, op.opno)?;
        return from_support(p, root, (function, op.inputcollid), (&op.args, 1), (column, index));
    }
    Ok(None)
}

/// `get_index_clause_from_support`: the conditions that the support function of a function gives, when the argument in
/// a place is the column of the index.
fn from_support(
    p: &mut Planner<'_>,
    root: RootId,
    (function, collation): (Oid, Oid),
    (args, place): (&[Node], usize),
    (column, index): (usize, &IndexOptInfo),
) -> SqlResult<Option<Matched>> {
    let support = function_row(p.s, function)?.oid(pg_proc::PROSUPPORT)?;
    let [left, right] = args else { return Ok(None) };
    let family = index.opfamily[column];
    let conditions = if support == functions::F_NETWORK_SUBSET_SUPPORT {
        network::index_conditions(p.s, function, (left, right), place, family)?
    } else if let (Some(kind), 0) = (pattern::of_support(support), place) {
        let order = (family, index.indexcollations[column]);
        pattern::index_conditions(p, kind, (left, right), collation, order)?
    } else {
        return Ok(None);
    };
    let place = RestrictPlace { is_pushed_down: true, ..RestrictPlace::default() };
    let mut quals = Vec::new();
    for condition in conditions {
        quals.push(make_restrictinfo(p, root, condition, &place)?);
    }
    Ok((!quals.is_empty()).then_some(Matched { quals, lossy: true, columns: Vec::new() }))
}

/// `commute_restrictinfo`: the same condition with its sides changed.
fn commute_restrictinfo(p: &mut Planner<'_>, rinfo: RinfoId, mut op: OpExpr) -> SqlResult<RinfoId> {
    let old = op.opno;
    commute(p.s, &mut op)?;
    let mut r = p.st[rinfo].clone();
    // An operator that is another has another table of hashes.
    if r.hashjoinoperator != old || op.opno != old {
        r.hashjoinoperator = Oid::INVALID;
    }
    r.clause = op.into();
    std::mem::swap(&mut r.left_relids, &mut r.right_relids);
    std::mem::swap(&mut r.left_ec, &mut r.right_ec);
    std::mem::swap(&mut r.left_em, &mut r.right_em);
    std::mem::swap(&mut r.left_bucketsize, &mut r.right_bucketsize);
    std::mem::swap(&mut r.left_mcvfreq, &mut r.right_mcvfreq);
    r.scansel_cache.clear();
    r.left_hasheqoperator = Oid::INVALID;
    r.right_hasheqoperator = Oid::INVALID;
    Ok(p.st.add_rinfo(r))
}

/// `match_boolean_index_clause`: a boolean column alone is `column = true`.
fn match_boolean(
    p: &mut Planner<'_>,
    rel: RelId,
    rinfo: RinfoId,
    column: usize,
    index: &IndexOptInfo,
) -> SqlResult<Option<Node>> {
    // `IsBooleanOpfamily`: another family is one if it has the equality of the booleans.
    let family = index.opfamily[column];
    let is_boolean = if family < Oid::FIRST_NORMAL {
        family == pg_opfamily::BOOL_BTREE_FAM_OID || family == pg_opfamily::BOOL_HASH_FAM_OID
    } else {
        op_in_family(p.s, BOOLEAN_EQUAL, family)?
    };
    if !is_boolean {
        return Ok(None);
    }
    let clause = &p.st[rinfo].clause;
    let found = match clause {
        Node::BooleanTest(test) => {
            let value = match test.booltesttype {
                BoolTestType::IsTrue => Some(true),
                BoolTestType::IsFalse => Some(false),
                _ => None,
            };
            value.zip(test.arg.as_ref())
        }
        _ => match args_of(clause, BoolExprType::NotExpr) {
            Some([arg]) => Some((false, arg)),
            _ => Some((true, clause)),
        },
    };
    let found = found.filter(|(_, arg)| match_operand(p.st, rel, arg, column, index));
    Ok(found.map(|(value, arg)| {
        OpExpr {
            opno: BOOLEAN_EQUAL,
            opresulttype: BOOLOID,
            args: vec![arg.clone(), bool_const(Some(value))],
            location: -1,
            ..OpExpr::default()
        }
        .into()
    }))
}

/// `indexcol_is_bool_constant_for_query`: whether a boolean column of the index has one value in every row wanted.
pub fn is_bool_constant(
    p: &mut Planner<'_>,
    rel: RelId,
    index: &IndexOptInfo,
    column: usize,
) -> SqlResult<bool> {
    for rinfo in p.st[rel].baserestrictinfo.clone() {
        if !p.st[rinfo].pseudoconstant && match_boolean(p, rel, rinfo, column, index)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An expression without the change of name around it.
pub(super) fn without_relabel(node: &Node) -> &Node {
    match node {
        Node::RelabelType(e) => e.arg.as_ref().unwrap_or(node),
        _ => node,
    }
}

/// An expression without the changes of name around it.
fn bare(mut node: &Node) -> &Node {
    while let Node::RelabelType(e) = node {
        let Some(arg) = &e.arg else { break };
        node = arg;
    }
    node
}

/// `match_index_to_operand`: whether an expression is a column of the index.
pub fn match_operand(
    st: &State,
    rel: RelId,
    operand: &Node,
    column: usize,
    index: &IndexOptInfo,
) -> bool {
    let operand = bare(operand);
    let key = index.indexkeys[column];
    if key != 0 {
        return matches!(operand, Node::Var(v)
            if v.varno == st[rel].relid
                && v.varattno == key
                && v.varlevelsup == 0
                && v.varnullingrels.is_empty());
    }
    let before = index.indexkeys[..column].iter().filter(|k| **k == 0).count();
    index.indexprs.get(before).is_some_and(|expr| bare(expr) == operand)
}

/// `extract_nonindex_conditions`: the conditions that have to be looked at in the rows the index gives.
pub fn other_conditions(
    st: &State,
    conditions: &[RinfoId],
    clauses: &[IndexClause],
) -> Vec<RinfoId> {
    let answered = |rinfo: RinfoId| {
        let parent = st[rinfo].parent_ec;
        clauses.iter().any(|c| {
            !c.lossy && (c.rinfo == rinfo || parent.is_some() && st[c.rinfo].parent_ec == parent)
        })
    };
    let kept = conditions.iter().copied();
    kept.filter(|r| !st[*r].pseudoconstant && !answered(*r)).collect()
}
