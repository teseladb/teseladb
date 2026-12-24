//! Translated from the parts of utils/cache/lsyscache.c of the reference (see NOTICE) that the planner uses: a fact of a
//! function, of an operator or of a type.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{
    pg_class, pg_collation, pg_constraint, pg_operator, pg_proc, pg_type,
};
use teseladb_rel_core::{
    CacheId, Datum, Oid, Row, Session, SqlError, SqlResult, functions, states,
};

/// `pg_operator::BOOLEAN_EQUAL_OPERATOR` as an identifier.
pub const BOOLEAN_EQUAL: Oid = Oid(pg_operator::BOOLEAN_EQUAL_OPERATOR as u32);
/// `pg_operator::BOOLEAN_NOT_EQUAL_OPERATOR` as an identifier.
pub const BOOLEAN_NOT_EQUAL: Oid = Oid(pg_operator::BOOLEAN_NOT_EQUAL_OPERATOR as u32);

/// The row of a function, which has to be there.
pub fn function_row(s: &mut Session, function: Oid) -> SqlResult<Rc<Row>> {
    s.lookup(CacheId::Procoid, &[function.into()])?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for function {function}")))
}

/// Whether a null argument makes the result null.
pub fn func_strict(s: &mut Session, function: Oid) -> SqlResult<bool> {
    function_row(s, function)?.bool(pg_proc::PROISSTRICT)
}

/// `provolatile`.
pub fn func_volatile(s: &mut Session, function: Oid) -> SqlResult<u8> {
    function_row(s, function)?.char(pg_proc::PROVOLATILE)
}

/// `proparallel`.
pub fn func_parallel(s: &mut Session, function: Oid) -> SqlResult<u8> {
    function_row(s, function)?.char(pg_proc::PROPARALLEL)
}

/// `prosupport`: the function that helps to plan it, or 0.
pub fn func_support(s: &mut Session, function: Oid) -> SqlResult<Oid> {
    function_row(s, function)?.oid(pg_proc::PROSUPPORT)
}

/// Whether it tells nothing of its arguments.
pub fn func_leakproof(s: &mut Session, function: Oid) -> SqlResult<bool> {
    function_row(s, function)?.bool(pg_proc::PROLEAKPROOF)
}

fn operator(s: &mut Session, operator: Oid, column: i16) -> SqlResult<Oid> {
    match s.lookup(CacheId::Operoid, &[operator.into()])? {
        Some(row) => row.oid(column),
        None => Ok(Oid::INVALID),
    }
}

/// The function of an operator, or 0.
pub fn opcode(s: &mut Session, op: Oid) -> SqlResult<Oid> {
    operator(s, op, pg_operator::OPRCODE)
}

/// The operator with the opposite result, or 0.
pub fn negator(s: &mut Session, op: Oid) -> SqlResult<Oid> {
    operator(s, op, pg_operator::OPRNEGATE)
}

/// The operator with the arguments the other way round, or 0.
pub fn commutator(s: &mut Session, op: Oid) -> SqlResult<Oid> {
    operator(s, op, pg_operator::OPRCOM)
}

/// Whether the function of an operator is strict.
pub fn op_strict(s: &mut Session, op: Oid) -> SqlResult<bool> {
    let function = opcode(s, op)?;
    if !function.is_valid() {
        return Err(SqlError::internal(format!("operator {op} does not exist")));
    }
    func_strict(s, function)
}

/// Finds the function of an operator when the node does not have it yet.
pub fn set_opfuncid(s: &mut Session, op: Oid, function: &mut Oid) -> SqlResult<()> {
    if !function.is_valid() {
        *function = opcode(s, op)?;
    }
    Ok(())
}

/// The name of a type as an error shows it.
pub fn format_type(s: &mut Session, type_oid: Oid) -> SqlResult<String> {
    let args = [Some(type_oid.into()), None];
    match s.call(functions::F_FORMAT_TYPE, Oid::INVALID, &args)? {
        Some(name) => Ok(name.as_str()?.to_owned()),
        None => Ok("???".to_owned()),
    }
}

fn io_function(s: &mut Session, type_oid: Oid, which: usize, kind: &str) -> SqlResult<Oid> {
    let info = s.type_info(type_oid)?;
    if !info.row.bool(pg_type::TYPISDEFINED)? {
        let name = format_type(s, type_oid)?;
        return Err(SqlError::new(
            states::UNDEFINED_OBJECT,
            format!("type {name} is only a shell"),
        ));
    }
    if !info.io[which].is_valid() {
        let name = format_type(s, type_oid)?;
        return Err(SqlError::new(
            states::UNDEFINED_FUNCTION,
            format!("no {kind} function available for type {name}"),
        ));
    }
    Ok(info.io[which])
}

/// The input function of a type and the type it is given.
pub fn type_input(s: &mut Session, type_oid: Oid) -> SqlResult<(Oid, Oid)> {
    let function = io_function(s, type_oid, 0, "input")?;
    let element = s.type_info(type_oid)?.element;
    Ok((function, if element.is_valid() { element } else { type_oid }))
}

/// The output function of a type.
pub fn type_output(s: &mut Session, type_oid: Oid) -> SqlResult<Oid> {
    io_function(s, type_oid, 1, "output")
}

/// Whether two texts are equal in a collation only when their bytes are.
pub fn collation_deterministic(s: &mut Session, collation: Oid) -> SqlResult<bool> {
    s.lookup(CacheId::Colloid, &[collation.into()])?
        .ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for collation {collation}"))
        })?
        .bool(pg_collation::COLLISDETERMINISTIC)
}

/// Whether a table has or had children.
pub fn has_subclass(s: &mut Session, relation: Oid) -> SqlResult<bool> {
    s.need(CacheId::Reloid, &[relation.into()])?.bool(pg_class::RELHASSUBCLASS)
}

/// `relpersistence`.
pub fn rel_persistence(s: &mut Session, relation: Oid) -> SqlResult<u8> {
    s.need(CacheId::Reloid, &[relation.into()])?.char(pg_class::RELPERSISTENCE)
}

/// Whether every row fulfils the `NOT NULL` of a column: one that is `NOT VALID` says nothing of the old ones.
pub fn not_null_is_valid(s: &mut Session, relation: Oid, attnum: i16) -> SqlResult<bool> {
    let filter = [
        (pg_constraint::CONRELID, relation.into()),
        (pg_constraint::CONTYPE, Datum::from(pg_constraint::CONSTRAINT_NOTNULL)),
        (pg_constraint::CONVALIDATED, false.into()),
    ];
    let layout = s.type_info(pg_type::INT2OID)?.layout;
    let catalog = s.catalog();
    for row in catalog.scan(s, pg_constraint::CONSTRAINT_RELATION_ID, &filter)? {
        let columns = Array::from_datum(row.need(pg_constraint::CONKEY)?, layout)?;
        if columns.values.contains(&Some(attnum.into())) {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_testkit::Kit;

    const INT4_LT: Oid = Oid(97);
    const INT4_GE: Oid = Oid(525);
    const INT4_GT: Oid = Oid(521);
    const NONE: Oid = Oid(9_999_999);

    #[test]
    fn an_operator_gives_its_function_and_its_partners() {
        let s = &mut Kit::new(&[]).session;
        assert_eq!(opcode(s, INT4_LT), Ok(functions::F_INT4LT));
        assert_eq!((negator(s, INT4_LT), commutator(s, INT4_LT)), (Ok(INT4_GE), Ok(INT4_GT)));
        assert_eq!(opcode(s, NONE), Ok(Oid::INVALID));
        assert_eq!(op_strict(s, INT4_LT), Ok(true));
        assert_eq!(op_strict(s, NONE).unwrap_err().message, "operator 9999999 does not exist");
    }

    #[test]
    fn a_function_gives_its_marks() {
        let s = &mut Kit::new(&[]).session;
        assert_eq!(func_volatile(s, functions::F_INT4LT), Ok(pg_proc::PROVOLATILE_IMMUTABLE));
        assert_eq!(func_volatile(s, functions::F_NEXTVAL), Ok(pg_proc::PROVOLATILE_VOLATILE));
        assert_eq!(func_parallel(s, functions::F_NEXTVAL), Ok(pg_proc::PROPARALLEL_UNSAFE));
        assert_eq!(func_leakproof(s, functions::F_INT4LT), Ok(true));
        assert_eq!(
            func_strict(s, NONE).unwrap_err().message,
            "cache lookup failed for function 9999999"
        );
    }

    #[test]
    fn an_array_is_its_own_promoted_type() {
        let s = &mut Kit::new(&[]).session;
        let ints = teseladb_rel_nodes::typing::promoted_array_type(s, pg_type::INT4OID).unwrap();
        assert_eq!(ints, pg_type::INT4ARRAYOID);
        assert_eq!(teseladb_rel_nodes::typing::promoted_array_type(s, ints), Ok(ints));
        assert_eq!(teseladb_rel_nodes::typing::promoted_array_type(s, NONE), Ok(Oid::INVALID));
    }

    #[test]
    fn the_input_function_of_an_array_is_given_its_element() {
        let s = &mut Kit::new(&[]).session;
        assert_eq!(type_input(s, pg_type::INT4ARRAYOID).unwrap().1, pg_type::INT4OID);
        assert_eq!(type_input(s, pg_type::INT4OID), Ok((functions::F_INT4IN, pg_type::INT4OID)));
        assert_eq!(type_output(s, pg_type::INT4OID), Ok(functions::F_INT4OUT));
        assert_eq!(collation_deterministic(s, pg_collation::C_COLLATION_OID), Ok(true));
    }
}
