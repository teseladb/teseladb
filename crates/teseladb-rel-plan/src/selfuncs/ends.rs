//! Translated from the part of utils/adt/selfuncs.c of the reference (see NOTICE) that reads in an index the least and the
//! greatest value a column has now.

use teseladb_rel_core::ids::pg_index;
use teseladb_rel_core::services::{Direction, ScanKey, ScanSpec};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlResult};
use teseladb_rel_nodes::Node;

use super::variable::VariableStats;
use crate::info::Planner;
use crate::info::rel::IndexOptInfo;
use crate::path::index_match::match_operand;
use crate::util::const_fold::eval_const_expressions;
use crate::util::make::constant;
use crate::util::opfamily::strategy_in;
use crate::util::walk::{Mutate, mutate_children};

/// The strategies of `<` and `>` in the family of an order.
const LESS: i16 = 1;
const GREATER: i16 = 5;
/// `IS NOT NULL` as a condition of a scan.
const IS_NOT_NULL: u16 = 1;

/// One of the ends of the values of a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    First,
    Last,
}

/// `get_actual_variable_range`, for one end of the order of an operator. `None` when no index says it.
pub(super) fn actual_end(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    sortop: Oid,
    collation: Oid,
    end: End,
) -> SqlResult<Option<Datum>> {
    let Some(rel) = vardata.rel else { return Ok(None) };
    // The indexes of a partitioned table have nothing in them.
    if p.st[rel].is_partitioned() {
        return Ok(None);
    }
    for index in p.st[rel].indexlist.clone() {
        let usable = !index.sortopfamily.is_empty()
            && index.indpred.is_empty()
            && !index.hypothetical
            && index.canreturn.first() == Some(&true)
            && index.indexcollations.first() == Some(&collation)
            && match_operand(p.st, rel, &vardata.var, 0, &index)?;
        if !usable {
            continue;
        }
        let descending = match strategy_in(p.s, sortop, index.sortopfamily[0])? {
            LESS => index.reverse_sort[0],
            GREATER => !index.reverse_sort[0],
            _ => continue,
        };
        return read_end(p, &index, descending == (end == End::First));
    }
    Ok(None)
}

/// `get_actual_variable_endpoint`: the value of the first row that has one, from one side of the index.
fn read_end(p: &mut Planner<'_>, index: &IndexOptInfo, backward: bool) -> SqlResult<Option<Datum>> {
    let column = index.indexkeys[0];
    let relation = p.s.relation(index.indexoid)?;
    let Some(info) = relation.index.clone() else { return Ok(None) };
    let table = p.s.relation(info.row.oid(pg_index::INDRELID)?)?;
    let direction = if backward { Direction::Backward } else { Direction::Forward };
    let not_null = ScanKey {
        column: 1,
        strategy: IS_NOT_NULL,
        subtype: Oid::INVALID,
        collation: Oid::INVALID,
        function: Oid::INVALID,
        argument: None,
        any_of: false,
    };
    let spec = ScanSpec {
        index: Some(index.indexoid),
        keys: vec![not_null],
        direction,
        columns: (column > 0).then(|| vec![column]),
        index_only: column > 0,
        limit: 1,
        ..ScanSpec::default()
    };
    let store = p.s.store();
    let mut scan = store.scan(p.s, &table, spec)?;
    let Some(row) = scan.next(p.s, direction)? else { return Ok(None) };
    if column > 0 {
        return Ok(row.row.get(column).cloned());
    }
    // The store gives the columns of the table, and an expression is not one of them: it is worked out from them.
    let Some(expr) = index.indexprs.first() else { return Ok(None) };
    let mut expr = expr.clone();
    Of { s: p.s, row: &row.row }.node(&mut expr)?;
    match eval_const_expressions(p.s, None, None, expr)? {
        Node::Const(value) => Ok(value.constvalue),
        _ => Ok(None),
    }
}

/// Puts the values of a row in place of the columns of an expression.
struct Of<'a> {
    s: &'a mut Session,
    row: &'a Row,
}

impl Mutate for Of<'_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        let Node::Var(v) = node else { return mutate_children(node, self) };
        let value = self.row.get(v.varattno).cloned();
        *node = constant(self.s, v.vartype, v.vartypmod, v.varcollid, value)?.into();
        Ok(())
    }
}
