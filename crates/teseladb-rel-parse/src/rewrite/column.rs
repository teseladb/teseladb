//! Translated from build_column_default, build_generation_expression, get_generated_columns and
//! expand_generated_columns_in_expr of rewrite/rewriteHandler.c of the reference (see NOTICE): the expressions that give a
//! column its value.

use teseladb_rel_catalog::dependency::identity_sequence;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_typdefault};
use teseladb_rel_core::ids::pg_attrdef::{ADBIN, ADNUM, ADRELID, ATTR_DEFAULT_RELATION_ID};
use teseladb_rel_core::ids::pg_attribute::{
    ATTRIBUTE_GENERATED_STORED, ATTRIBUTE_GENERATED_VIRTUAL,
};
use teseladb_rel_core::{Attribute, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    Alias, CoercionContext, CollateExpr, NextValueExpr, Node, RTEKind, RangeTblEntry, TargetEntry,
    from_text,
};

use super::manip::change_vars;
use super::replace::{Missing, Replacement, replace_vars};
use crate::analyze::coerce::coercer;

/// The column of a relation with a number.
pub(super) fn attribute(relation: &Relation, number: i16) -> SqlResult<&Attribute> {
    let found = usize::try_from(number - 1).ok().and_then(|n| relation.desc.attributes.get(n));
    found.ok_or_else(|| {
        let message = format!("invalid attribute number {number} of relation {}", relation.oid);
        SqlError::internal(message)
    })
}

/// The expression kept for a column: its `DEFAULT`, or that of a generated one.
fn kept_default(s: &mut Session, relation: &Relation, number: i16) -> SqlResult<Node> {
    let filter = [(ADRELID, relation.oid.into()), (ADNUM, number.into())];
    let rows = s.catalog().known(s, ATTR_DEFAULT_RELATION_ID, &filter)?;
    let text = rows.first().and_then(|row| row.get(ADBIN)).ok_or_else(|| {
        let name = &relation.name;
        let message =
            format!("default expression not found for attribute {number} of relation \"{name}\"");
        SqlError::internal(message)
    })?;
    from_text(text.as_str()?).map_err(|e| SqlError::internal(e.to_string()))
}

/// `build_column_default`: the value of a column that nobody gives, if it has one.
pub fn column_default(
    s: &mut Session,
    relation: &Relation,
    number: i16,
) -> SqlResult<Option<Node>> {
    let column = attribute(relation, number)?;
    let to = column.type_oid;
    if column.identity != 0 {
        let seqid = identity_sequence(s, relation.oid, number, false)?;
        return Ok(Some(NextValueExpr { seqid, type_id: to }.into()));
    }
    let mut found = None;
    if column.has_default {
        found = Some(kept_default(s, relation, number)?);
    } else if column.generated == 0 {
        found = get_typdefault(s, to)?;
    }
    let Some(expr) = found else { return Ok(None) };
    let from = expr_type(s, &expr)?;
    let context = CoercionContext::CoercionAssignment;
    if let Some(expr) = coercer(s, expr, from, (to, column.type_mod), context)? {
        return Ok(Some(expr));
    }
    let message = format!(
        "column \"{}\" is of type {} but default expression is of type {}",
        column.name,
        format_type_be(s, to)?,
        format_type_be(s, from)?
    );
    Err(SqlError::new(states::DATATYPE_MISMATCH, message)
        .hint("You will need to rewrite or cast the expression."))
}

/// `build_generation_expression`: the expression of a generated column.
pub fn generation_expression(s: &mut Session, relation: &Relation, number: i16) -> SqlResult<Node> {
    let expr = column_default(s, relation, number)?.ok_or_else(|| {
        let name = &relation.name;
        let message = format!(
            "no generation expression found for column number {number} of table \"{name}\""
        );
        SqlError::internal(message)
    })?;
    let coll_oid = attribute(relation, number)?.collation;
    if !coll_oid.is_valid() || describe(s, &expr)?.collation == coll_oid {
        return Ok(expr);
    }
    Ok(CollateExpr { arg: Some(expr), coll_oid, location: -1 }.into())
}

/// `get_generated_columns`: the expressions of the generated columns of the entry `varno`, by the number of the column.
/// Those whose value is stored only if they are asked for.
pub(super) fn generated_columns(
    s: &mut Session,
    relation: &Relation,
    varno: i32,
    include_stored: bool,
) -> SqlResult<Vec<Node>> {
    let mut found = Vec::new();
    for (column, resno) in relation.desc.attributes.iter().zip(1i16..) {
        let is_wanted = column.generated == ATTRIBUTE_GENERATED_VIRTUAL
            || (include_stored && column.generated == ATTRIBUTE_GENERATED_STORED);
        if is_wanted {
            let mut expr = generation_expression(s, relation, resno)?;
            change_vars(&mut expr, 1, varno);
            let entry = TargetEntry { expr: Some(expr), resno, ..TargetEntry::default() };
            found.push(entry.into());
        }
    }
    Ok(found)
}

/// `expand_generated_columns_in_expr`: puts in an expression over a relation, whose number is `varno`, the expressions of
/// the generated columns whose value is not stored.
pub fn expand_generated_columns(
    s: &mut Session,
    node: &mut Node,
    relation: &Relation,
    varno: i32,
) -> SqlResult<()> {
    let list = generated_columns(s, relation, varno, false)?;
    if list.is_empty() {
        return Ok(());
    }
    let eref = Alias { aliasname: Some(relation.name.clone()), colnames: Vec::new() };
    let entry = RangeTblEntry {
        eref: Some(Box::new(eref)),
        rtekind: RTEKind::RteRelation,
        relid: relation.oid,
        ..RangeTblEntry::default()
    };
    let missing = Missing::Entry(varno);
    let how = Replacement { varno, entry: &entry, list: &list, result: 0, missing };
    replace_vars(s, node, &how, &mut false)
}
