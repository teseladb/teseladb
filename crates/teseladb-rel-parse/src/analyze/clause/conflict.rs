//! Translated from transformOnConflictArbiter of parser/parse_clause.c of the reference (see NOTICE): what `ON CONFLICT`
//! looks at.

use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::object::address::{operator_group, relation_constraint};
use teseladb_rel_catalog::relcache::constraints;
use teseladb_rel_core::ids::{pg_am, pg_opclass};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_SELECT, ColumnRef, IndexElem, InferClause, InferenceElem, Node, OnConflictAction,
    OnConflictClause, SortByDir, SortByNulls,
};

use crate::analyze::expr::transform_expr;
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::column_member;
use crate::analyze::state::ParseState;
use crate::analyze::type_name::lookup_collation;

/// The first object that is not of the system.
const FIRST_UNPINNED: u32 = 12_000;

/// What says that a row is in conflict with another: the columns of an index, with its condition, or a constraint.
#[derive(Debug, Default)]
pub struct Arbiter {
    /// The columns.
    pub elems: Vec<Node>,
    /// The condition.
    pub condition: Option<Node>,
    /// The constraint.
    pub constraint: Oid,
}

fn is_catalog_table(relation: &Relation) -> SqlResult<bool> {
    let options = PgClass::of(&relation.row)?.reloptions.unwrap_or_default();
    let value = options.iter().rev().find_map(|o| o.strip_prefix("user_catalog_table="));
    Ok(matches!(value, Some("true" | "on" | "yes" | "1" | "t" | "y")))
}

/// The analysis of the target of `ON CONFLICT`.
pub fn transform_arbiter(
    s: &mut Session,
    p: &mut ParseState<'_>,
    clause: &mut OnConflictClause,
) -> SqlResult<Arbiter> {
    let location = clause.location;
    let infer = clause.infer.take();
    let command = match clause.action {
        OnConflictAction::OnconflictUpdate => Some("UPDATE"),
        OnConflictAction::OnconflictSelect => Some("SELECT"),
        _ => None,
    };
    if let (Some(command), None) = (command, &infer) {
        let message =
            format!("ON CONFLICT DO {command} requires inference specification or constraint name");
        let error = p.error(states::SYNTAX_ERROR, message, location);
        return Err(error.hint("For example, ON CONFLICT (column_name)."));
    }
    let relation = p.top.target_relation.clone();
    let relation = relation.ok_or_else(|| SqlError::internal("an INSERT has no table"))?;
    let refused = |p: &ParseState<'_>, message: &str| {
        p.error(states::FEATURE_NOT_SUPPORTED, message, location)
    };
    if relation.oid.0 < FIRST_UNPINNED {
        return Err(refused(p, "ON CONFLICT is not supported with system catalog tables"));
    }
    if is_catalog_table(&relation)? {
        let name = &relation.name;
        let message =
            format!("ON CONFLICT is not supported on table \"{name}\" used as a catalog table");
        return Err(refused(p, &message));
    }
    let mut arbiter = Arbiter::default();
    let Some(infer) = infer else { return Ok(arbiter) };
    let InferClause { index_elems, where_clause, conname, location } = *infer;
    for elem in index_elems {
        let Node::IndexElem(elem) = elem else {
            return Err(SqlError::internal("a column of ON CONFLICT is not one"));
        };
        arbiter.elems.push(transform_elem(s, p, *elem, location)?.into());
    }
    if let Some(condition) = where_clause {
        arbiter.condition = Some(transform_expr(s, p, condition, ExprKind::IndexPredicate)?);
    }
    if let Some(name) = conname {
        arbiter.constraint = relation_constraint(s, relation.oid, &name, false)?;
        let all = constraints(s, relation.oid)?;
        let columns = all.into_iter().find(|c| c.oid == arbiter.constraint).and_then(|c| c.conkey);
        let place = p.top.target_item.as_ref().map_or(0, |item| item.rtindex);
        let permission = p.top.permission(place)?;
        permission.required_perms |= ACL_SELECT;
        for number in columns.unwrap_or_default() {
            permission.selected_cols.insert(column_member(number));
        }
    }
    Ok(arbiter)
}

fn transform_elem(
    s: &mut Session,
    p: &mut ParseState<'_>,
    elem: IndexElem,
    written: i32,
) -> SqlResult<InferenceElem> {
    let location = elem.location;
    let message = if elem.ordering != SortByDir::SortbyDefault {
        Some("ASC/DESC is not allowed in ON CONFLICT clause")
    } else if elem.nulls_ordering != SortByNulls::SortbyNullsDefault {
        Some("NULLS FIRST/LAST is not allowed in ON CONFLICT clause")
    } else if !elem.opclassopts.is_empty() {
        Some("operator class options are not allowed in ON CONFLICT clause")
    } else {
        None
    };
    if let Some(message) = message {
        return Err(p.error(states::INVALID_COLUMN_REFERENCE, message, location));
    }
    let expr = elem.expr.unwrap_or_else(|| {
        let fields = vec![Node::String(elem.name.unwrap_or_default())];
        ColumnRef { fields, location: written }.into()
    });
    let expr = transform_expr(s, p, expr, ExprKind::IndexExpression)?;
    let infercollid = match elem.collation.is_empty() {
        true => Oid::INVALID,
        false => lookup_collation(s, &elem.collation, p.text, location)?,
    };
    let inferopclass = match elem.opclass.is_empty() {
        true => Oid::INVALID,
        false => {
            let classes = pg_opclass::OPERATOR_CLASS_RELATION_ID;
            operator_group(s, classes, pg_am::BTREE_AM_OID, &elem.opclass, false)?
        }
    };
    Ok(InferenceElem { expr: Some(expr), infercollid, inferopclass })
}
