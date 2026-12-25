//! Translated from `cookDefault` and `cookConstraint` of catalog/heap.c of the reference (see NOTICE): the expressions of a
//! table, from what the user wrote to what is kept.

use std::ops::ControlFlow;

use teseladb_rel_catalog::bootstrap::FIRST_UNPINNED;
use teseladb_rel_catalog::forms::PgAttribute;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_attgenerated, get_attname};
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{DefinitionExpr, Definitions, ExprScope};
use teseladb_rel_nodes::hooks::{Coercer, ExpressionFacts};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{CoercionContext, Flow, Node, Visitor, expr_location};
use teseladb_rel_plan::util::const_fold::{eval_const_expressions, fix_opfuncids};

/// Calls something with each node of an expression, until it fails.
struct Each<F>(F, Option<SqlError>);

impl<F: FnMut(&Node) -> SqlResult<()>> Visitor for Each<F> {
    fn node(&mut self, node: &Node) -> Flow {
        if let Err(e) = (self.0)(node) {
            self.1 = Some(e);
            return ControlFlow::Break(());
        }
        node.visit_children(self)
    }
}

fn each(expr: &Node, visit: impl FnMut(&Node) -> SqlResult<()>) -> SqlResult<()> {
    let mut visitor = Each(visit, None);
    let _ = visitor.node(expr);
    visitor.1.map_or(Ok(()), Err)
}

/// The columns an expression over one relation names, each once and in the order they are found.
pub fn columns_of(expr: &Node) -> Vec<i16> {
    let mut found = Vec::new();
    let add = |node: &Node| {
        if let Node::Var(var) = node
            && !found.contains(&var.varattno)
        {
            found.push(var.varattno);
        }
        Ok(())
    };
    // Nothing in the visit fails.
    let _ = each(expr, add);
    found
}

/// An error at a place of the statement; one of a command that does not keep its text has no place.
fn placed(error: SqlError, text: &str, location: i32) -> SqlError {
    if text.is_empty() { error } else { error.at(text, location) }
}

fn check_generated(s: &mut Session, table: Oid, expr: &Node, text: &str) -> SqlResult<()> {
    let state = states::INVALID_OBJECT_DEFINITION;
    each(expr, |node| {
        let Node::Var(var) = node else { return Ok(()) };
        if var.varattno == 0 {
            let message = "cannot use whole-row variable in column generation expression";
            let error = SqlError::new(state, message)
                .detail("This would cause the generated column to depend on its own value.");
            return Err(placed(error, text, var.location));
        }
        if var.varattno > 0 && get_attgenerated(s, table, var.varattno)? != 0 {
            let name = get_attname(s, table, var.varattno, false)?.unwrap_or_default();
            let message =
                format!("cannot use generated column \"{name}\" in column generation expression");
            let error = SqlError::new(state, message)
                .detail("A generated column cannot reference another generated column.");
            return Err(placed(error, text, var.location));
        }
        Ok(())
    })
}

/// A column worked out when it is read runs with the privileges of who reads it: it can call nothing a user wrote.
fn check_virtual(s: &mut Session, expr: &Node, text: &str) -> SqlResult<()> {
    let functions = s.slot::<ExpressionFacts>().functions;
    let refuse = |node: &Node, what: &str| {
        let message = format!("generation expression uses user-defined {what}");
        let detail = format!(
            "Virtual generated columns that make use of user-defined {what}s are not yet supported."
        );
        let error = SqlError::new(states::FEATURE_NOT_SUPPORTED, message).detail(detail);
        Err(placed(error, text, expr_location(node)))
    };
    each(expr, |node| {
        if matches!(node, Node::List(_)) {
            return Ok(());
        }
        if functions(s, node, &mut |_, function| Ok(function >= FIRST_UNPINNED))? {
            return refuse(node, "function");
        }
        if expr_type(s, node)? >= FIRST_UNPINNED {
            return refuse(node, "type");
        }
        Ok(())
    })
}

/// Whether the result of an expression can change with the same input once the planner has worked on it, which puts in it
/// what the functions of SQL do: `contain_mutable_functions_after_planning`.
pub(crate) fn is_mutable(s: &mut Session, expr: &Node) -> SqlResult<bool> {
    let mut expr = eval_const_expressions(s, None, None, expr.clone())?;
    fix_opfuncids(s, &mut expr)?;
    let mutable = s.slot::<ExpressionFacts>().mutable;
    mutable(s, &expr)
}

/// The default of a column, or the expression it is generated with, of the type of the column.
pub fn cook_default(
    s: &mut Session,
    raw: &Node,
    column: &PgAttribute,
    text: &str,
) -> SqlResult<Node> {
    let generated = column.attgenerated != 0;
    let kind =
        if generated { DefinitionExpr::GeneratedColumn } else { DefinitionExpr::ColumnDefault };
    let scope = ExprScope { kind, relation: column.attrelid, value: None, text };
    let expression = s.slot::<Definitions>().expression;
    let expr = expression(s, raw, &scope)?;
    if generated {
        check_generated(s, column.attrelid, &expr, text)?;
        if is_mutable(s, &expr)? {
            let message = "generation expression is not immutable";
            return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message));
        }
        if column.attgenerated == ATTRIBUTE_GENERATED_VIRTUAL {
            check_virtual(s, &expr, text)?;
        }
    }
    let from = expr_type(s, &expr)?;
    let Coercer(coerce) = *s.slot::<Coercer>();
    let to = (column.atttypid, column.atttypmod);
    if let Some(expr) = coerce(s, expr, from, to, CoercionContext::CoercionAssignment)? {
        return Ok(expr);
    }
    let message = format!(
        "column \"{}\" is of type {} but default expression is of type {}",
        column.attname,
        format_type_be(s, column.atttypid)?,
        format_type_be(s, from)?
    );
    Err(SqlError::new(states::DATATYPE_MISMATCH, message)
        .hint("You will need to rewrite or cast the expression."))
}

/// The condition of a `CHECK`.
pub fn cook_check(s: &mut Session, raw: &Node, relation: Oid, text: &str) -> SqlResult<Node> {
    let kind = DefinitionExpr::CheckConstraint;
    let expression = s.slot::<Definitions>().expression;
    expression(s, raw, &ExprScope { kind, relation, value: None, text })
}
