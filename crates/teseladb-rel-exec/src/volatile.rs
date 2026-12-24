//! Whether an expression can be worked out once for two uses. Translated from optimizer/util/clauses.c and from
//! `check_functions_in_node` of nodes/nodeFuncs.c of the reference (see NOTICE).

use std::ops::ControlFlow;

use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Flow, Node, Visitor};

use crate::lookup::operator_function;
use crate::typing::expr_type;

/// Whether it calls a function whose result can change between two rows.
pub(crate) fn is_volatile(s: &mut Session, node: &Node) -> SqlResult<bool> {
    search(s, node, false)
}

/// Whether it calls such a function or runs a subquery.
pub(crate) fn is_volatile_or_has_subplans(s: &mut Session, node: &Node) -> SqlResult<bool> {
    search(s, node, true)
}

fn search(s: &mut Session, node: &Node, subplans: bool) -> SqlResult<bool> {
    let mut search = Search { s, subplans, error: None };
    let found = search.node(node).is_break();
    match search.error {
        Some(error) => Err(error),
        None => Ok(found),
    }
}

struct Search<'a> {
    s: &'a mut Session,
    subplans: bool,
    error: Option<SqlError>,
}

impl Visitor for Search<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        match self.stops(node) {
            Ok(false) => node.visit_children(self),
            Ok(true) => ControlFlow::Break(()),
            Err(error) => {
                self.error = Some(error);
                ControlFlow::Break(())
            }
        }
    }
}

impl Search<'_> {
    fn stops(&mut self, node: &Node) -> SqlResult<bool> {
        match node {
            Node::NextValueExpr(_) => Ok(true),
            Node::SubPlan(_) | Node::AlternativeSubPlan(_) | Node::SubLink(_) if self.subplans => {
                Ok(true)
            }
            Node::Aggref(n) => self.changes(n.aggfnoid),
            Node::WindowFunc(n) => self.changes(n.winfnoid),
            Node::FuncExpr(n) => self.changes(n.funcid),
            Node::OpExpr(n) => self.operator(n.opno, n.opfuncid),
            Node::DistinctExpr(n) => self.operator(n.opno, n.opfuncid),
            Node::NullIfExpr(n) => self.operator(n.opno, n.opfuncid),
            Node::ScalarArrayOpExpr(n) => self.operator(n.opno, n.opfuncid),
            Node::RowCompareExpr(n) => {
                for operator in crate::expr::oid_list(&n.opnos)? {
                    if self.operator(operator, Oid::INVALID)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Node::CoerceViaIO(n) => {
                let input = self.s.type_info(n.resulttype)?.io[0];
                if self.changes(input)? {
                    return Ok(true);
                }
                let Some(arg) = &n.arg else { return Ok(false) };
                let from = expr_type(self.s, arg)?;
                let output = self.s.type_info(from)?.io[1];
                self.changes(output)
            }
            _ => Ok(false),
        }
    }

    fn operator(&mut self, operator: Oid, function: Oid) -> SqlResult<bool> {
        let function =
            if function.is_valid() { function } else { operator_function(self.s, operator)? };
        self.changes(function)
    }

    fn changes(&mut self, function: Oid) -> SqlResult<bool> {
        let row = self.s.need(CacheId::Procoid, &[function.into()])?;
        Ok(row.char(pg_proc::PROVOLATILE)? == pg_proc::PROVOLATILE_VOLATILE)
    }
}
