//! Which rows of a table are published: the condition of `WHERE`, with only what can be worked out of the row alone, today
//! and when its changes are read.

use teseladb_rel_catalog::lsyscache::func_volatile;
use teseladb_rel_catalog::publication::NewRelation;
use teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_TABLE;
use teseladb_rel_core::ids::pg_proc::PROVOLATILE_IMMUTABLE;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{DefinitionExpr, Definitions, ExprScope};
use teseladb_rel_nodes::hooks::ExpressionFacts;
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{Flow, Node, Visit, Visitor, expr_location};
use teseladb_rel_parse::rewrite::expand_generated_columns;

/// Analyses the conditions of some relations: `TransformPubWhereClauses`.
pub(super) fn analyse(
    s: &mut Session,
    relations: &mut [NewRelation],
    text: &str,
    via_root: bool,
) -> SqlResult<()> {
    for new in relations {
        let Some(filter) = &new.filter else { continue };
        let relation = &new.relation;
        if !via_root && relation.kind == RELKIND_PARTITIONED_TABLE {
            let message =
                format!("cannot use publication WHERE clause for relation \"{}\"", relation.name);
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message).detail(
                "WHERE clause cannot be used for a partitioned table when \
                 publish_via_partition_root is false.",
            ));
        }
        let kind = DefinitionExpr::Where;
        let scope = ExprScope { kind, relation: relation.oid, value: None, text };
        let analyse = s.slot::<Definitions>().expression;
        let mut filter = analyse(s, filter, &scope)?;
        expand_generated_columns(s, &mut filter, relation, 1)?;
        let mut check = Simple { s, text, error: None };
        let _ = filter.visit(&mut check);
        if let Some(error) = check.error {
            return Err(error);
        }
        new.filter = Some(filter);
    }
    Ok(())
}

/// Fails at the first node that a filter cannot have.
struct Simple<'a> {
    s: &'a mut Session,
    text: &'a str,
    error: Option<SqlError>,
}

impl Visitor for Simple<'_> {
    fn node(&mut self, node: &Node) -> Flow {
        match node {
            // The branches of a `CASE` are not expressions, and these are parts of a comparison of rows.
            Node::CaseWhen(_) | Node::List(_) => return node.visit_children(self),
            Node::OidItem(_) | Node::Integer(_) | Node::String(_) => return Flow::Continue(()),
            _ => {}
        }
        let refused = match self.refused(node) {
            Ok(None) => return node.visit_children(self),
            Ok(Some(why)) => SqlError::unsupported("invalid publication WHERE expression")
                .detail(why)
                .at(self.text, expr_location(node)),
            Err(error) => error,
        };
        self.error = Some(refused);
        Flow::Break(())
    }
}

fn is_users(oid: Oid) -> bool {
    oid >= Oid::FIRST_NORMAL
}

/// `exprInputCollation`, for the nodes a filter can have.
fn input_collation(node: &Node) -> Oid {
    match node {
        Node::FuncExpr(e) => e.inputcollid,
        Node::OpExpr(e) => e.inputcollid,
        Node::DistinctExpr(e) => e.inputcollid,
        Node::NullIfExpr(e) => e.inputcollid,
        Node::ScalarArrayOpExpr(e) => e.inputcollid,
        Node::MinMaxExpr(e) => e.inputcollid,
        _ => Oid::INVALID,
    }
}

impl Simple<'_> {
    /// Why a node cannot be in a filter.
    fn refused(&mut self, node: &Node) -> SqlResult<Option<&'static str>> {
        const OPERATORS: &str = "User-defined operators are not allowed.";
        let is_item = |n: &Node| matches!(n, Node::OidItem(op) if is_users(*op));
        let operator = match node {
            Node::Var(e) if e.varattno < 0 => {
                return Ok(Some("System columns are not allowed."));
            }
            Node::OpExpr(e) => is_users(e.opno),
            Node::DistinctExpr(e) => is_users(e.opno),
            Node::NullIfExpr(e) => is_users(e.opno),
            Node::ScalarArrayOpExpr(e) => is_users(e.opno),
            Node::RowCompareExpr(e) => e.opnos.iter().any(is_item),
            Node::Var(_)
            | Node::Const(_)
            | Node::FuncExpr(_)
            | Node::BoolExpr(_)
            | Node::RelabelType(_)
            | Node::CollateExpr(_)
            | Node::CaseExpr(_)
            | Node::CaseTestExpr(_)
            | Node::ArrayExpr(_)
            | Node::RowExpr(_)
            | Node::CoalesceExpr(_)
            | Node::MinMaxExpr(_)
            | Node::XmlExpr(_)
            | Node::NullTest(_)
            | Node::BooleanTest(_) => false,
            _ => {
                return Ok(Some(
                    "Only columns, constants, built-in operators, built-in data types, built-in \
                     collations, and immutable built-in functions are allowed.",
                ));
            }
        };
        if operator {
            return Ok(Some(OPERATORS));
        }
        let of = describe(self.s, node)?;
        if is_users(of.oid) {
            return Ok(Some("User-defined types are not allowed."));
        }
        let ask = self.s.slot::<ExpressionFacts>().functions;
        let mut is_bad = |s: &mut Session, function: Oid| {
            Ok(func_volatile(s, function)? != PROVOLATILE_IMMUTABLE || is_users(function))
        };
        if ask(self.s, node, &mut is_bad)? {
            return Ok(Some("User-defined or built-in mutable functions are not allowed."));
        }
        let collation = is_users(of.collation) || is_users(input_collation(node));
        Ok(collation.then_some("User-defined collations are not allowed."))
    }
}
