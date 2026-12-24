//! Translated from `convert_saop_to_hashed_saop` and `make_SAOP_expr` of optimizer/util/clauses.c and
//! `get_op_hash_functions_ext` of utils/cache/lsyscache.c of the reference (see NOTICE): comparisons with the elements of an
//! array.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_am, pg_amop, pg_operator};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, functions};
use teseladb_rel_nodes::{ArrayExpr, Node, ScalarArrayOpExpr};

use super::catalog;
use super::clauses::array_len;
use super::expr::expr_type;
use super::make::constant;
use super::typcache::{opfamily_proc, type_ops};
use super::walk::{Mutate, mutate, mutate_children};

/// The elements from which a table of hashes is faster than looking at each one.
const MIN_ARRAY_SIZE_FOR_HASHED_SAOP: usize = 9;
/// The strategy of equality in the families of hash.
const EQUAL_STRATEGY: i16 = 1;
/// The function that hashes, in the same families.
const HASH_PROC: i16 = 1;

/// The functions that hash the two sides of an operator of equality, if it can be looked for in a table of hashes.
pub fn op_hash_functions(
    s: &mut Session,
    op: Oid,
    input_type: Oid,
) -> SqlResult<Option<(Oid, Oid)>> {
    // The operators of the types made of others depend on whether those can be hashed.
    let of_parts = match i32::try_from(op.0) {
        Ok(pg_operator::ARRAY_EQ_OP) => Some(functions::F_HASH_ARRAY),
        Ok(pg_operator::RECORD_EQ_OP) => Some(functions::F_HASH_RECORD),
        Ok(pg_operator::RANGE_EQ_OP) => Some(functions::F_HASH_RANGE),
        Ok(pg_operator::MULTIRANGE_EQ_OP) => Some(functions::F_HASH_MULTIRANGE),
        _ => None,
    };
    if let Some(expected) = of_parts
        && type_ops(s, input_type)?.hash_proc != expected
    {
        return Ok(None);
    }
    let catalog = s.catalog();
    for row in catalog.list(s, CacheId::Amopopid, &[op.into()])? {
        if row.oid(pg_amop::AMOPMETHOD)? != pg_am::HASH_AM_OID
            || row.need(pg_amop::AMOPSTRATEGY)?.as_i16()? != EQUAL_STRATEGY
        {
            continue;
        }
        let family = row.oid(pg_amop::AMOPFAMILY)?;
        let (left, right) = (row.oid(pg_amop::AMOPLEFTTYPE)?, row.oid(pg_amop::AMOPRIGHTTYPE)?);
        let of_left = opfamily_proc(s, family, left, left, HASH_PROC)?;
        let of_right = if left == right {
            of_left
        } else {
            opfamily_proc(s, family, right, right, HASH_PROC)?
        };
        if of_left.is_valid() && of_right.is_valid() {
            return Ok(Some((of_left, of_right)));
        }
    }
    Ok(None)
}

/// Marks the comparisons with long constant arrays that a table of hashes answers.
pub fn convert_saop_to_hashed_saop(s: &mut Session, node: &mut Node) -> SqlResult<()> {
    struct Convert<'a>(&'a mut Session);
    impl Mutate for Convert<'_> {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            if let Node::ScalarArrayOpExpr(e) = node
                && self.convert(e)?
            {
                return Ok(());
            }
            mutate_children(node, self)
        }
    }
    impl Convert<'_> {
        /// Whether a table can answer it, with few elements too.
        fn convert(&mut self, e: &mut ScalarArrayOpExpr) -> SqlResult<bool> {
            let [left, Node::Const(array)] = &e.args[..] else { return Ok(false) };
            let Some(array) = &array.constvalue else { return Ok(false) };
            // `<> ALL` is that the table does not have it.
            let equal = if e.use_or { e.opno } else { catalog::negator(self.0, e.opno)? };
            if !equal.is_valid() {
                return Ok(false);
            }
            let left_type = expr_type(self.0, left)?;
            let hash = match op_hash_functions(self.0, equal, left_type)? {
                Some((left, right)) if left == right => left,
                _ => return Ok(false),
            };
            if array_len(array.as_bytes()?) >= MIN_ARRAY_SIZE_FOR_HASHED_SAOP {
                e.hashfuncid = hash;
                if !e.use_or {
                    e.negfuncid = catalog::opcode(self.0, equal)?;
                }
            }
            Ok(true)
        }
    }
    mutate(node, &mut Convert(s))
}

/// `left op ANY (elements)`, with the array as a constant when all its elements are; `None` when the type has no arrays.
pub fn make_saop_expr(
    s: &mut Session,
    op: Oid,
    left: Node,
    element_type: Oid,
    (array_collation, input_collation): (Oid, Oid),
    elements: Vec<Node>,
) -> SqlResult<Option<ScalarArrayOpExpr>> {
    let info = s.type_info(element_type)?;
    if !info.array.is_valid() {
        return Ok(None);
    }
    let constants: Option<Vec<_>> = elements
        .iter()
        .map(|e| match e {
            Node::Const(c) => Some(c.constvalue.clone()),
            _ => None,
        })
        .collect();
    let array = match constants {
        Some(values) => {
            let value = Array::vector(element_type, values).to_datum(info.layout)?;
            constant(s, info.array, -1, array_collation, Some(value))?.into()
        }
        None => ArrayExpr {
            element_typeid: element_type,
            array_typeid: info.array,
            elements,
            location: -1,
            ..ArrayExpr::default()
        }
        .into(),
    };
    let function = catalog::opcode(s, op)?;
    if !function.is_valid() {
        return Err(SqlError::internal(format!("operator {op} does not exist")));
    }
    Ok(Some(ScalarArrayOpExpr {
        opno: op,
        opfuncid: function,
        use_or: true,
        inputcollid: input_collation,
        args: vec![left, array],
        location: -1,
        ..ScalarArrayOpExpr::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::ids::pg_type::{INT4OID, INT8OID};
    use teseladb_rel_nodes::Var;
    use teseladb_rel_testkit::Kit;

    const INT4_EQ: Oid = Oid(96);
    const INT4_NE: Oid = Oid(518);
    const INT4_LT: Oid = Oid(97);

    fn column() -> Node {
        Var { varno: 1, varattno: 1, vartype: INT4OID, ..Var::default() }.into()
    }

    fn any(s: &mut Session, op: Oid, count: i32) -> ScalarArrayOpExpr {
        let elements = (0..count)
            .map(|n| constant(s, INT4OID, -1, Oid::INVALID, Some(n.into())).unwrap().into())
            .collect();
        let none = (Oid::INVALID, Oid::INVALID);
        make_saop_expr(s, op, column(), INT4OID, none, elements).unwrap().unwrap()
    }

    fn converted(s: &mut Session, e: ScalarArrayOpExpr) -> (Oid, Oid) {
        let mut node = Node::from(e);
        convert_saop_to_hashed_saop(s, &mut node).unwrap();
        let Node::ScalarArrayOpExpr(e) = node else { unreachable!() };
        (e.hashfuncid, e.negfuncid)
    }

    #[test]
    fn a_long_list_is_looked_for_in_a_table() {
        let s = &mut Kit::new(&[]).session;
        let nine = any(s, INT4_EQ, 9);
        assert_eq!(converted(s, nine), (functions::F_HASHINT4, Oid::INVALID));
        let eight = any(s, INT4_EQ, 8);
        assert_eq!(converted(s, eight), (Oid::INVALID, Oid::INVALID));
        let less = any(s, INT4_LT, 9);
        assert_eq!(converted(s, less), (Oid::INVALID, Oid::INVALID));
    }

    #[test]
    fn not_in_is_the_absence_of_the_table() {
        let s = &mut Kit::new(&[]).session;
        let all = ScalarArrayOpExpr { use_or: false, ..any(s, INT4_NE, 9) };
        assert_eq!(converted(s, all), (functions::F_HASHINT4, functions::F_INT4EQ));
    }

    #[test]
    fn an_operator_of_two_types_hashes_each_side() {
        let s = &mut Kit::new(&[]).session;
        // int4 = int8
        let both = Some((functions::F_HASHINT4, functions::F_HASHINT8));
        assert_eq!(op_hash_functions(s, Oid(15), INT4OID), Ok(both));
        assert_eq!(op_hash_functions(s, INT4_LT, INT8OID), Ok(None));
    }

    #[test]
    fn a_list_with_a_column_is_not_a_constant() {
        let s = &mut Kit::new(&[]).session;
        let none = (Oid::INVALID, Oid::INVALID);
        let e = make_saop_expr(s, INT4_EQ, column(), INT4OID, none, vec![column()]).unwrap();
        assert!(matches!(&e.unwrap().args[1], Node::ArrayExpr(a) if a.elements == [column()]));
    }
}
