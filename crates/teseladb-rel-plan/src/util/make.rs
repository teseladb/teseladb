//! Translated from the parts of nodes/makefuncs.c of the reference (see NOTICE) that the planner uses.

use teseladb_rel_catalog::lsyscache::type_is_rowtype;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::{
    BoolExpr, BoolExprType, Const, Node, RTEKind, RangeTblEntry, RangeTblFunction, Var,
};

use super::appendinfo::row_type;
use super::expr::expr_type;

/// `makeVar`: a column by its number, with its type, its modifier and its collation.
pub fn column_var(varno: i32, attno: i16, (of, typmod, collation): (Oid, i32, Oid)) -> Node {
    Var {
        varno,
        varattno: attno,
        vartype: of,
        vartypmod: typmod,
        varcollid: collation,
        varnosyn: varno as u32,
        varattnosyn: attno,
        location: -1,
        ..Var::default()
    }
    .into()
}

/// `makeWholeRowVar`: the column that is all of a row.
pub fn whole_row_var(s: &mut Session, rte: &RangeTblEntry, varno: i32) -> SqlResult<Node> {
    let of = match (rte.rtekind, &rte.functions[..]) {
        (RTEKind::RteRelation, _) => row_type(s, rte.relid)?,
        // The rows of a view.
        (RTEKind::RteSubquery, _) if rte.relid.is_valid() => row_type(s, rte.relid)?,
        // The body of a function that took its place: the row is still the one of the function.
        (RTEKind::RteSubquery, [Node::RangeTblFunction(f), ..]) => returned_row(s, f)?,
        (RTEKind::RteFunction, [Node::RangeTblFunction(f)]) if !rte.funcordinality => {
            returned_row(s, f)?
        }
        _ => pg_type::RECORDOID,
    };
    Ok(column_var(varno, 0, (of, -1, Oid::INVALID)))
}

/// The type of the rows of a function; that of no table if it gives single values.
fn returned_row(s: &mut Session, function: &RangeTblFunction) -> SqlResult<Oid> {
    let of = expr_type(s, function.funcexpr.as_ref().unwrap_or(&Node::Null))?;
    Ok(if type_is_rowtype(s, of)? { of } else { pg_type::RECORDOID })
}

/// A constant of a type.
pub fn constant(
    s: &mut Session,
    type_oid: Oid,
    type_mod: i32,
    collation: Oid,
    value: Option<Datum>,
) -> SqlResult<Const> {
    let info = s.type_info(type_oid)?;
    Ok(Const {
        consttype: type_oid,
        consttypmod: type_mod,
        constcollid: collation,
        constlen: info.layout.length.into(),
        constvalue: value,
        constbyval: info.row.bool(pg_type::TYPBYVAL)?,
        location: -1,
    })
}

/// A boolean constant; `None` is null.
pub fn bool_const(value: Option<bool>) -> Node {
    Const {
        consttype: pg_type::BOOLOID,
        consttypmod: -1,
        constcollid: Oid::INVALID,
        constlen: 1,
        constvalue: value.map(Datum::Bool),
        constbyval: true,
        location: -1,
    }
    .into()
}

fn bool_expr(boolop: BoolExprType, args: Vec<Node>) -> Node {
    BoolExpr { boolop, args, location: -1 }.into()
}

/// `AND` of some clauses.
pub fn and_clause(args: Vec<Node>) -> Node {
    bool_expr(BoolExprType::AndExpr, args)
}

/// `OR` of some clauses.
pub fn or_clause(args: Vec<Node>) -> Node {
    bool_expr(BoolExprType::OrExpr, args)
}

/// `NOT` of a clause.
pub fn not_clause(arg: Node) -> Node {
    bool_expr(BoolExprType::NotExpr, vec![arg])
}

/// The clauses of an `AND` or of an `OR`; `None` for any other node.
pub fn args_of(node: &Node, boolop: BoolExprType) -> Option<&[Node]> {
    match node {
        Node::BoolExpr(e) if e.boolop == boolop => Some(&e.args),
        _ => None,
    }
}

/// Whether a node is an `AND`.
pub fn is_and(node: &Node) -> bool {
    args_of(node, BoolExprType::AndExpr).is_some()
}

/// Whether a node is an `OR`.
pub fn is_or(node: &Node) -> bool {
    args_of(node, BoolExprType::OrExpr).is_some()
}

/// The clauses all of which have to be true: none for a constant that is true.
pub fn ands_implicit(clause: Option<Node>) -> Vec<Node> {
    match clause {
        None => Vec::new(),
        Some(Node::BoolExpr(e)) if e.boolop == BoolExprType::AndExpr => e.args,
        Some(Node::Const(c)) if c.constvalue == Some(Datum::Bool(true)) => Vec::new(),
        Some(clause) => vec![clause],
    }
}

/// The clause that is true when all of them are.
pub fn ands_explicit(mut clauses: Vec<Node>) -> Node {
    match clauses.len() {
        0 => bool_const(Some(true)),
        1 => clauses.remove(0),
        _ => and_clause(clauses),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_core::ids::pg_class;
    use teseladb_rel_nodes::FuncExpr;
    use teseladb_rel_testkit::Kit;

    #[test]
    fn a_function_replaced_by_its_body_keeps_the_type_of_its_rows() {
        let s = &mut Kit::new(&[]).session;
        let of_table = row_type(s, pg_class::RELATION_RELATION_ID).unwrap();
        for (returns, row) in [(of_table, of_table), (pg_type::INT4OID, pg_type::RECORDOID)] {
            let call = FuncExpr { funcresulttype: returns, ..FuncExpr::default() };
            let function = RangeTblFunction { funcexpr: Some(call.into()), ..Default::default() };
            for rtekind in [RTEKind::RteFunction, RTEKind::RteSubquery] {
                let functions = vec![function.clone().into()];
                let rte = RangeTblEntry { rtekind, functions, ..RangeTblEntry::default() };
                let whole = column_var(2, 0, (row, -1, Oid::INVALID));
                assert_eq!(whole_row_var(s, &rte, 2), Ok(whole));
            }
        }
        let query = RangeTblEntry { rtekind: RTEKind::RteSubquery, ..RangeTblEntry::default() };
        let whole = column_var(1, 0, (pg_type::RECORDOID, -1, Oid::INVALID));
        assert_eq!(whole_row_var(s, &query, 1), Ok(whole));
    }

    #[test]
    fn a_list_of_clauses_goes_to_a_clause_and_back() {
        let (t, f) = (bool_const(Some(true)), bool_const(Some(false)));
        assert_eq!(ands_implicit(None), []);
        assert_eq!(ands_implicit(Some(t.clone())), []);
        assert_eq!(ands_implicit(Some(bool_const(None))), [bool_const(None)]);
        assert_eq!(ands_explicit(vec![]), t);
        assert_eq!(ands_explicit(vec![f.clone()]), f);
        let both = ands_explicit(vec![f.clone(), t.clone()]);
        assert!(is_and(&both) && !is_or(&both));
        assert_eq!(ands_implicit(Some(both)), [f, t]);
    }
}
