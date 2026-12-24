//! Translated from the conversion of a row to a composite type in parser/parse_coerce.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{format_type_be, get_base_type_and_typmod};
use teseladb_rel_catalog::typcache::rowtype_desc;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{CoercionForm, Node, RowExpr, expr_location};

use super::{Coercion, coerce_to_domain, coerce_to_target_type};
use crate::analyze::build::null_const;
use crate::analyze::state::{ParseState, column_nodes};

/// The error of a row that cannot be of a type, at the conversion if it was written and if not at the expression.
fn refused(
    s: &mut Session,
    p: &ParseState<'_>,
    to: Oid,
    detail: Option<String>,
    (written, expression): (i32, i32),
) -> SqlResult<SqlError> {
    let (from, to) = (format_type_be(s, t::RECORDOID)?, format_type_be(s, to)?);
    let mut error =
        SqlError::new(states::CANNOT_COERCE, format!("cannot cast type {from} to {to}"));
    if let Some(detail) = detail {
        error = error.detail(detail);
    }
    Ok(p.at(error, if written >= 0 { written } else { expression }))
}

/// Makes a row a value of a composite type, or of a domain over one, converting each of its columns.
pub fn coerce_record_to_complex(
    s: &mut Session,
    p: &mut ParseState<'_>,
    node: Node,
    to: Oid,
    how: Coercion,
) -> SqlResult<Node> {
    let place = (how.location, expr_location(&node));
    let args = match node {
        Node::RowExpr(row) => row.args,
        Node::Var(var) if var.varattno == 0 => {
            let Some(item) = p.item_of(&var) else {
                return Err(SqlError::internal("nsitem not found (internal error)"));
            };
            column_nodes(p.columns_of(item, var.varlevelsup, var.location))
        }
        _ => return Err(refused(s, p, to, None, place)?),
    };
    let (base, typmod) = get_base_type_and_typmod(s, to, -1)?;
    let desc = rowtype_desc(s, base, typmod)?;
    let mut given = args.into_iter();
    let mut converted = Vec::with_capacity(desc.attributes.len());
    let mut number = 0;
    for column in &desc.attributes {
        if column.dropped {
            // Its type is no longer known, and any null will do.
            converted.push(null_const(s, t::INT4OID, -1, Oid::INVALID)?.into());
            continue;
        }
        let Some(value) = given.next() else {
            let detail = "Input has too few columns.".to_owned();
            return Err(refused(s, p, to, Some(detail), place)?);
        };
        number += 1;
        let from = expr_type(s, &value)?;
        let at = (how.location, expr_location(&value));
        let inner = Coercion::unwritten(how.context, column.type_mod);
        match coerce_to_target_type(s, p, value, from, column.type_oid, inner)? {
            Some(value) => converted.push(value),
            None => {
                let (from, wanted) =
                    (format_type_be(s, from)?, format_type_be(s, column.type_oid)?);
                let detail = format!("Cannot cast type {from} to {wanted} in column {number}.");
                return Err(refused(s, p, to, Some(detail), at)?);
            }
        }
    }
    if given.next().is_some() {
        let detail = "Input has too many columns.".to_owned();
        return Err(refused(s, p, to, Some(detail), place)?);
    }
    let row = RowExpr {
        args: converted,
        row_typeid: base,
        row_format: how.form,
        colnames: Vec::new(),
        location: how.location,
    };
    if base == to {
        return Ok(row.into());
    }
    let row = RowExpr { row_format: CoercionForm::CoerceImplicitCast, ..row };
    coerce_to_domain(s, row.into(), (base, typmod), to, how, false)
}
