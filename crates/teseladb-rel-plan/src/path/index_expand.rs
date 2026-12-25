//! Translated from `match_orclause_to_indexcol`, `match_rowcompare_to_indexcol` and `expand_indexqual_rowcompare` of
//! optimizer/path/indxpath.c of the reference (see NOTICE): the conditions that an index answers once they are written in
//! another way.

use teseladb_rel_core::ids::{
    pg_am,
    pg_type::{BOOLOID, RECORDOID},
};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{CompareType, Node, OpExpr, RowCompareExpr};

use super::index_match::{Matched, collation_matches, match_operand};
use crate::info::clause::OrClause;
use crate::info::rel::IndexOptInfo;
use crate::info::{Planner, RelId, RinfoId, RootId, Seen};
use crate::util::catalog::commutator;
use crate::util::clauses::contain_volatile_functions;
use crate::util::expr::expr_type;
use crate::util::opfamily::{op_in_family, place_in_family, strategy_in};
use crate::util::restrict::{RestrictPlace, make_restrictinfo};
use crate::util::saop::make_saop_expr;
use crate::util::typcache::opfamily_member;
use crate::util::var::pull_varnos;

const LESS: i16 = CompareType::CompareLt as i16;
const LESS_EQUAL: i16 = CompareType::CompareLe as i16;
const GREATER_EQUAL: i16 = CompareType::CompareGe as i16;
const GREATER: i16 = CompareType::CompareGt as i16;

/// `make_simple_restrictinfo`.
fn simple(p: &mut Planner<'_>, root: RootId, clause: Node) -> SqlResult<RinfoId> {
    let place = RestrictPlace { is_pushed_down: true, ..RestrictPlace::default() };
    make_restrictinfo(p, root, clause, &place)
}

/// `match_orclause_to_indexcol`: an `OR` whose arms compare the column with a value each, all in the same way, is a comparison
/// with a list.
pub(super) fn match_or(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    arms: &[OrClause],
    (column, index): (usize, &IndexOptInfo),
) -> SqlResult<Option<Matched>> {
    if !index.am.search_array {
        return Ok(None);
    }
    let relid = p.st[rel].relid as usize;
    let mut ours = None;
    let mut first: Option<(Oid, Oid, Oid)> = None;
    let mut values = Vec::with_capacity(arms.len());
    for arm in arms {
        let OrClause::Rinfo(rinfo) = arm else { return Ok(None) };
        let r = &p.st[*rinfo];
        let Node::OpExpr(op) = &r.clause else { return Ok(None) };
        let [left, right] = &op.args[..] else { return Ok(None) };
        let (mut opno, collation) = (op.opno, op.inputcollid);
        let is_operand = |node: &Node| match_operand(p.st, rel, node, column, index);
        let (operand, value) = if is_operand(left)?
            && !r.right_relids.contains(relid)
            && !contain_volatile_functions(p.s, right)?
        {
            (left.clone(), right.clone())
        } else if is_operand(right)?
            && !r.left_relids.contains(relid)
            && !contain_volatile_functions(p.s, left)?
        {
            opno = commutator(p.s, opno)?;
            (right.clone(), left.clone())
        } else {
            return Ok(None);
        };
        if !opno.is_valid() {
            return Ok(None);
        }
        let kind = expr_type(p.s, &value)?;
        match first {
            Some(first) if first != (opno, collation, kind) => return Ok(None),
            Some(_) => {}
            None => {
                let known = collation_matches(index.indexcollations[column], collation)
                    && op_in_family(p.s, opno, index.opfamily[column])?;
                // Two rows can have other columns, so they do not go in one array.
                if !known || kind == RECORDOID || expr_type(p.s, &operand)? == RECORDOID {
                    return Ok(None);
                }
                first = Some((opno, collation, kind));
            }
        }
        ours = Some(operand);
        values.push(value);
    }
    let (Some((opno, collation, kind)), Some(operand)) = (first, ours) else { return Ok(None) };
    let list = make_saop_expr(p.s, opno, operand, kind, (collation, collation), values)?;
    let Some(list) = list else { return Ok(None) };
    Ok(Some(Matched::exact(simple(p, root, list.into())?)))
}

fn oid_at(list: &[Node], at: usize) -> SqlResult<Oid> {
    match list.get(at) {
        Some(Node::OidItem(oid)) => Ok(*oid),
        _ => Err(SqlError::internal("a comparison of rows without all its operators")),
    }
}

/// Whether an expression has a column of the relation or gives another value each time.
fn is_not_a_value(p: &mut Planner<'_>, root: RootId, rel: RelId, node: &Node) -> SqlResult<bool> {
    let names = pull_varnos(Some(&Seen { st: p.st, root }), node)?;
    Ok(names.contains(p.st[rel].relid as usize) || contain_volatile_functions(p.s, node)?)
}

/// A column of a comparison of rows that the index has.
struct Part {
    op: Oid,
    family: Oid,
    left: Oid,
    right: Oid,
}

fn part_of(p: &mut Planner<'_>, op: Oid, family: Oid) -> SqlResult<(Part, i16)> {
    let place = place_in_family(p.s, op, family, false)?.ok_or_else(|| {
        SqlError::internal(format!("operator {op} is not a member of opfamily {family}"))
    })?;
    Ok((Part { op, family, left: place.left, right: place.right }, place.strategy))
}

/// `match_rowcompare_to_indexcol` and `expand_indexqual_rowcompare`: the first columns of a comparison of rows that the index
/// has too.
pub(super) fn match_rows(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    rinfo: RinfoId,
    clause: &RowCompareExpr,
    (column, index): (usize, &IndexOptInfo),
) -> SqlResult<Option<Matched>> {
    if index.relam != pg_am::BTREE_AM_OID {
        return Ok(None);
    }
    let (Some(left), Some(right)) = (clause.largs.first(), clause.rargs.first()) else {
        return Ok(None);
    };
    let mut op = oid_at(&clause.opnos, 0)?;
    if !collation_matches(index.indexcollations[column], oid_at(&clause.inputcollids, 0)?) {
        return Ok(None);
    }
    let of_left =
        match_operand(p.st, rel, left, column, index)? && !is_not_a_value(p, root, rel, right)?;
    if !of_left {
        let of_right =
            match_operand(p.st, rel, right, column, index)? && !is_not_a_value(p, root, rel, left)?;
        op = commutator(p.s, op)?;
        if !of_right || !op.is_valid() {
            return Ok(None);
        }
    }
    let strategy = strategy_in(p.s, op, index.opfamily[column])?;
    if ![LESS, LESS_EQUAL, GREATER_EQUAL, GREATER].contains(&strategy) {
        return Ok(None);
    }
    let (ours, theirs) =
        if of_left { (&clause.largs, &clause.rargs) } else { (&clause.rargs, &clause.largs) };
    let mut columns = vec![column];
    let mut parts = vec![part_of(p, op, index.opfamily[column])?.0];
    for (at, (our, their)) in ours.iter().zip(theirs).enumerate().skip(1) {
        let mut op = oid_at(&clause.opnos, at)?;
        if !of_left {
            op = commutator(p.s, op)?;
        }
        if !op.is_valid() || is_not_a_value(p, root, rel, their)? {
            break;
        }
        let collation = oid_at(&clause.inputcollids, at)?;
        let mut found = None;
        for i in 0..index.nkeycolumns {
            if match_operand(p.st, rel, our, i, index)?
                && strategy_in(p.s, op, index.opfamily[i])? == strategy
                && collation_matches(index.indexcollations[i], collation)
            {
                found = Some(i);
                break;
            }
        }
        let Some(i) = found else { break };
        columns.push(i);
        parts.push(part_of(p, op, index.opfamily[i])?.0);
    }
    let lossy = parts.len() != clause.opnos.len();
    if of_left && !lossy {
        return Ok(Some(Matched { quals: vec![rinfo], lossy, columns }));
    }
    // With fewer columns, the rows that are equal in them are wanted too.
    let strategy = match strategy {
        LESS if lossy => LESS_EQUAL,
        GREATER if lossy => GREATER_EQUAL,
        other => other,
    };
    let mut ops = Vec::with_capacity(parts.len());
    for part in &parts {
        let op = if lossy {
            opfamily_member(p.s, part.family, part.left, part.right, strategy)?
        } else {
            part.op
        };
        if !op.is_valid() {
            let Part { family, left, right, .. } = part;
            let message =
                format!("missing operator {strategy}({left},{right}) in opfamily {family}");
            return Err(SqlError::internal(message));
        }
        ops.push(op);
    }
    let many = parts.len();
    let made = if let [op] = ops[..] {
        columns.clear();
        OpExpr {
            opno: op,
            opresulttype: BOOLOID,
            inputcollid: oid_at(&clause.inputcollids, 0)?,
            args: vec![ours[0].clone(), theirs[0].clone()],
            location: -1,
            ..OpExpr::default()
        }
        .into()
    } else {
        RowCompareExpr {
            cmptype: match strategy {
                LESS => CompareType::CompareLt,
                LESS_EQUAL => CompareType::CompareLe,
                GREATER_EQUAL => CompareType::CompareGe,
                _ => CompareType::CompareGt,
            },
            opnos: ops.into_iter().map(Node::OidItem).collect(),
            opfamilies: clause.opfamilies[..many].to_vec(),
            inputcollids: clause.inputcollids[..many].to_vec(),
            largs: ours[..many].to_vec(),
            rargs: theirs[..many].to_vec(),
        }
        .into()
    };
    Ok(Some(Matched { quals: vec![simple(p, root, made)?], lossy, columns }))
}
