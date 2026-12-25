//! Translated from the order by operators in optimizer/path/indxpath.c of the reference (see NOTICE): `ORDER BY column
//! operator value` when an index can give its rows in that order.

use teseladb_rel_catalog::lsyscache::get_op_opfamily_sortfamily;
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::{CompareType, Node, OpExpr};

use super::equivclass::members_for;
use super::index_match::{collation_matches, match_operand};
use crate::info::clause::PathKey;
use crate::info::rel::IndexOptInfo;
use crate::info::{Planner, RelId, RootId};
use crate::util::catalog::commutator;
use crate::util::clauses::contain_volatile_functions;
use crate::util::var::contain_var_clause;

/// The order an index gives by its operators.
#[derive(Clone, Default)]
pub(super) struct OrderBy {
    pub keys: Vec<PathKey>,
    pub clauses: Vec<Node>,
    /// The column of the index each one is of.
    pub columns: Vec<usize>,
}

/// `match_pathkeys_to_index`: the first keys of the order of the query that the index can give.
pub(super) fn match_order(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    index: &IndexOptInfo,
) -> SqlResult<OrderBy> {
    let mut found = OrderBy::default();
    for key in p.st[root].query_pathkeys.clone() {
        if key.cmptype != CompareType::CompareLt || key.nulls_first || p.st[key.ec].has_volatile {
            break;
        }
        let Some((clause, column)) = match_key(p, rel, index, &key)? else { break };
        found.clauses.push(clause);
        found.columns.push(column);
        found.keys.push(key);
    }
    Ok(found)
}

/// The member of the class of a key that is an operator of the index.
fn match_key(
    p: &mut Planner<'_>,
    rel: RelId,
    index: &IndexOptInfo,
    key: &PathKey,
) -> SqlResult<Option<(Node, usize)>> {
    let relids = p.st[rel].relids.clone();
    for member in members_for(p, key.ec, &relids) {
        if p.st[member].relids != relids {
            continue;
        }
        let Node::OpExpr(op) = p.st[member].expr.clone() else { continue };
        for column in 0..index.nkeycolumns {
            if let Some(clause) = match_operator(p, rel, (index, column), &op, key.opfamily)? {
                return Ok(Some((clause, column)));
            }
        }
    }
    Ok(None)
}

/// `match_clause_to_ordering_op`: the operator with the column of the index on its left.
fn match_operator(
    p: &mut Planner<'_>,
    rel: RelId,
    (index, column): (&IndexOptInfo, usize),
    op: &OpExpr,
    family: Oid,
) -> SqlResult<Option<Node>> {
    let [left, right] = &op.args[..] else { return Ok(None) };
    if !collation_matches(index.indexcollations[column], op.inputcollid) {
        return Ok(None);
    }
    let is_value = |p: &mut Planner<'_>, node: &Node| -> SqlResult<bool> {
        Ok(!contain_var_clause(node)? && !contain_volatile_functions(p.s, node)?)
    };
    let mut clause = op.clone();
    if !(match_operand(p.st, rel, left, column, index)? && is_value(p, right)?) {
        if !match_operand(p.st, rel, right, column, index)? || !is_value(p, left)? {
            return Ok(None);
        }
        clause.opno = commutator(p.s, op.opno)?;
        if !clause.opno.is_valid() {
            return Ok(None);
        }
        clause.opfuncid = Oid::INVALID;
        clause.args = vec![right.clone(), left.clone()];
    }
    let sorts = get_op_opfamily_sortfamily(p.s, clause.opno, index.opfamily[column])?;
    Ok((sorts == family).then(|| clause.into()))
}
