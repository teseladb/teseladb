//! Translated from `transformIndexStmt` and `transformStatsStmt` of parser/parse_utilcmd.c, and from what the commands of
//! commands/ and catalog/heap.c do with the expressions of the objects they define, of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{DefinitionExpr, ExprScope};
use teseladb_rel_nodes::hooks::{Definition, DefinitionPlace, DefinitionScope, NameHooks};
use teseladb_rel_nodes::{
    Alias, CoerceToDomainValue, ColumnRef, CreateStatsStmt, IndexStmt, Node, ParamRef,
};

use crate::analyze::clause::transform_condition;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::expr::transform_expr;
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::{ACCESS_SHARE, add_item, add_relation};
use crate::analyze::state::ParseState;
use crate::analyze::target_list::figure_index_name;
use crate::analyze::walk::contain_vars_of_level;

/// `replace_domain_constraint_value`: the name `value` in the condition of a domain.
struct DomainValue(CoerceToDomainValue);

impl NameHooks for DomainValue {
    fn pre_column_ref(&self, _: &mut Session, name: &ColumnRef) -> SqlResult<Option<Node>> {
        let is_value = matches!(&name.fields[..], [one] if one.as_string() == Some("value"));
        let value = || CoerceToDomainValue { location: name.location, ..self.0.clone() }.into();
        Ok(is_value.then(value))
    }

    fn post_column_ref(
        &self,
        _: &mut Session,
        _: &ColumnRef,
        _: Option<&Node>,
    ) -> SqlResult<Option<Node>> {
        Ok(None)
    }

    fn param_ref(&self, _: &mut Session, _: &ParamRef) -> SqlResult<Option<Node>> {
        Ok(None)
    }
}

/// Makes the columns of a relation visible; `joined` puts it also in the list of the query.
pub(super) fn see_relation(
    s: &mut Session,
    p: &mut ParseState<'_>,
    relation: Oid,
    alias: Option<&str>,
    in_from: bool,
    joined: bool,
) -> SqlResult<()> {
    let relation = s.relation(relation)?;
    let alias = alias.map(|a| Alias { aliasname: Some(a.to_owned()), colnames: Vec::new() });
    let item = add_relation(p, &relation, ACCESS_SHARE, alias, false, in_from)?;
    add_item(p, &item, joined, true, true);
    Ok(())
}

fn wrong_reference(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_COLUMN_REFERENCE, message)
}

/// `transformExpr` or, for a condition, `transformWhereClause`, with the collations assigned.
fn transform(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: &Node,
    kind: ExprKind,
    condition: Option<&str>,
) -> SqlResult<Node> {
    let mut expr = match condition {
        None => transform_expr(s, p, node.clone(), kind)?,
        Some(construct) => transform_condition(s, p, Some(node.clone()), kind, construct)?
            .ok_or_else(|| SqlError::internal("a condition went away in its analysis"))?,
    };
    assign_expr_collations(s, p, &mut expr)?;
    Ok(expr)
}

/// The place of an expression and, if it is a condition, how the messages call it.
fn place_of(kind: DefinitionExpr) -> (ExprKind, Option<&'static str>) {
    match kind {
        DefinitionExpr::CheckConstraint => (ExprKind::CheckConstraint, Some("CHECK")),
        DefinitionExpr::DomainCheck => (ExprKind::DomainCheck, Some("CHECK")),
        DefinitionExpr::ColumnDefault => (ExprKind::ColumnDefault, None),
        DefinitionExpr::FunctionDefault => (ExprKind::FunctionDefault, None),
        DefinitionExpr::GeneratedColumn => (ExprKind::GeneratedColumn, None),
        DefinitionExpr::IndexExpression => (ExprKind::IndexExpression, None),
        DefinitionExpr::IndexPredicate => (ExprKind::IndexPredicate, Some("WHERE")),
        DefinitionExpr::StatsExpression => (ExprKind::StatsExpression, None),
        DefinitionExpr::AlterColTransform => (ExprKind::AlterColTransform, None),
        DefinitionExpr::TriggerWhen => (ExprKind::TriggerWhen, Some("WHEN")),
        DefinitionExpr::Policy => (ExprKind::Policy, Some("POLICY")),
        DefinitionExpr::PartitionBound => (ExprKind::PartitionBound, None),
        DefinitionExpr::PartitionExpression => (ExprKind::PartitionExpression, None),
        DefinitionExpr::Where => (ExprKind::Where, Some("PUBLICATION WHERE")),
        DefinitionExpr::CopyWhere => (ExprKind::CopyWhere, Some("WHERE")),
    }
}

/// An expression of a definition, for `Definitions::expression`.
pub(super) fn expression(s: &mut Session, node: &Node, scope: &ExprScope<'_>) -> SqlResult<Node> {
    use DefinitionExpr::*;
    // Whoever has no statement at hand gives an empty text, and the errors have no position.
    let text = Some(scope.text).filter(|t| !t.is_empty());
    let mut p = ParseState { text, ..ParseState::default() };
    if let Some((type_id, type_mod, collation)) = scope.value {
        let value = CoerceToDomainValue { type_id, type_mod, collation, location: -1 };
        p.hooks = Some(Rc::new(DomainValue(value)));
    }
    let relation = scope.relation;
    if relation.is_valid() {
        match scope.kind {
            TriggerWhen => {
                see_relation(s, &mut p, relation, Some("old"), false, false)?;
                see_relation(s, &mut p, relation, Some("new"), false, false)?;
            }
            IndexExpression | IndexPredicate | StatsExpression | AlterColTransform => {
                see_relation(s, &mut p, relation, None, true, false)?;
            }
            Policy | Where | CopyWhere => see_relation(s, &mut p, relation, None, false, false)?,
            _ => see_relation(s, &mut p, relation, None, true, true)?,
        }
    }
    let (kind, condition) = place_of(scope.kind);
    let expr = transform(s, &mut p, node, kind, condition)?;
    let entries = p.top.rtable.len();
    match scope.kind {
        CheckConstraint if entries != 1 => {
            let name = s.relation(relation)?.name.clone();
            let message = format!("only table \"{name}\" can be referenced in check constraint");
            Err(wrong_reference(message))
        }
        DomainCheck if entries != 0 || contain_vars_of_level(&expr, 0) => {
            Err(wrong_reference("cannot use table references in domain check constraint"))
        }
        _ => Ok(expr),
    }
}

/// The same with the entries its columns are of, for `hooks::Definitions`.
pub(super) fn define(
    s: &mut Session,
    node: &Node,
    scope: &DefinitionScope<'_>,
) -> SqlResult<Definition> {
    let is_key = scope.place == DefinitionPlace::PartitionExpression;
    // The errors of a partition key say no place in the command, as the ones of the reference.
    let text = scope.text.filter(|_| !is_key);
    let mut p = ParseState { text, ..ParseState::default() };
    let kind = match scope.place {
        DefinitionPlace::TriggerWhen => ExprKind::TriggerWhen,
        DefinitionPlace::Policy => ExprKind::Policy,
        DefinitionPlace::PartitionBound => ExprKind::PartitionBound,
        DefinitionPlace::PartitionExpression => ExprKind::PartitionExpression,
    };
    for (relation, alias) in scope.relations {
        see_relation(s, &mut p, *relation, *alias, is_key, is_key)?;
    }
    let expr = transform(s, &mut p, node, kind, scope.condition)?;
    Ok(Definition { expr, rtable: p.top.rtable.into_iter().map(Node::from).collect() })
}

/// `CREATE INDEX`, for `Definitions::index`.
pub(super) fn index(
    s: &mut Session,
    relation: Oid,
    stmt: &IndexStmt,
    text: &str,
) -> SqlResult<IndexStmt> {
    let mut stmt = stmt.clone();
    if stmt.transformed {
        return Ok(stmt);
    }
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    see_relation(s, &mut p, relation, None, true, false)?;
    if let Some(clause) = &stmt.where_clause {
        let made = transform(s, &mut p, clause, ExprKind::IndexPredicate, Some("WHERE"))?;
        stmt.where_clause = Some(made);
    }
    for param in &mut stmt.index_params {
        let Node::IndexElem(column) = param else {
            return Err(SqlError::internal("a column of an index is not one"));
        };
        if let Some(expr) = &column.expr {
            if column.indexcolname.is_none() {
                column.indexcolname = figure_index_name(expr);
            }
            let made = transform(s, &mut p, expr, ExprKind::IndexExpression, None)?;
            column.expr = Some(made);
        }
    }
    if p.top.rtable.len() != 1 {
        let message = "index expressions and predicates can refer only to the table being indexed";
        return Err(wrong_reference(message));
    }
    stmt.transformed = true;
    Ok(stmt)
}

/// `CREATE STATISTICS`, for `Definitions::statistics`.
pub(super) fn statistics(
    s: &mut Session,
    relation: Oid,
    stmt: &CreateStatsStmt,
    text: &str,
) -> SqlResult<CreateStatsStmt> {
    let mut stmt = stmt.clone();
    if stmt.transformed {
        return Ok(stmt);
    }
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    see_relation(s, &mut p, relation, None, true, false)?;
    for elem in &mut stmt.exprs {
        let Node::StatsElem(elem) = elem else {
            return Err(SqlError::internal("a column of some statistics is not one"));
        };
        if let Some(expr) = &elem.expr {
            let made = transform(s, &mut p, expr, ExprKind::StatsExpression, None)?;
            elem.expr = Some(made);
        }
    }
    if p.top.rtable.len() != 1 {
        let message = "statistics expressions can refer only to the table being referenced";
        return Err(wrong_reference(message));
    }
    stmt.transformed = true;
    Ok(stmt)
}
