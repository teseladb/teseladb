//! Translated from `generate_operator_clause` of utils/adt/ruleutils.c of the reference (see NOTICE): the operators of the
//! queries the server writes for itself, which name one operator and no other.

use teseladb_rel_catalog::forms::{Form, PgOperator, PgType};
use teseladb_rel_catalog::lsyscache::{
    get_namespace_name, get_namespace_name_or_temp, get_type, quote_identifier,
};
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};

/// An operator between two operands, each converted to the type the operator takes if it is of another.
pub(crate) fn operator_clause(
    s: &mut Session,
    left: (&str, Oid),
    operator: Oid,
    right: (&str, Oid),
) -> SqlResult<String> {
    let row = s.need(CacheId::Operoid, &[operator.into()])?;
    let of = PgOperator::of(&row)?;
    let left = converted(s, left, of.oprleft)?;
    let right = converted(s, right, of.oprright)?;
    let schema = get_namespace_name(s, of.oprnamespace)?.unwrap_or_default();
    let schema = quote_identifier(s, &schema);
    Ok(format!("{left} OPERATOR({schema}.{}) {right}", of.oprname))
}

fn converted(s: &mut Session, (operand, of): (&str, Oid), to: Oid) -> SqlResult<String> {
    if of == to {
        return Ok(operand.to_owned());
    }
    let PgType { typname, typnamespace, .. } = get_type(s, to)?;
    let schema = get_namespace_name_or_temp(s, typnamespace)?.unwrap_or_default();
    let (schema, name) = (quote_identifier(s, &schema), quote_identifier(s, &typname));
    Ok(format!("{operand}::{schema}.{name}"))
}
