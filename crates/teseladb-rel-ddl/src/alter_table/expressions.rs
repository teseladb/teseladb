//! Translated from `build_column_default` and the expansion of the generated columns of rewrite/rewriteHandler.c of the
//! reference (see NOTICE): the values of the columns, ready to be worked out.

use std::ops::ControlFlow;

use teseladb_rel_catalog::dependency::identity_sequence;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_typdefault};
use teseladb_rel_core::ids::pg_attribute::ATTRIBUTE_GENERATED_VIRTUAL;
use teseladb_rel_core::ids::{pg_attrdef, pg_class, pg_type};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Coercer;
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    CoercionContext, CollateExpr, Const, Flow, NextValueExpr, Node, RowExpr, Var, VisitorMut,
};
use teseladb_rel_plan::util::const_fold::{eval_const_expressions, fix_opfuncids};

use crate::rows::{column, forms, stored};
use teseladb_rel_catalog::forms::PgAttrdef;

/// The number of the system column `tableoid`.
const TABLE_OID: i16 = -6;

/// The variable of a column of a relation, which is the first of the query.
pub(crate) fn var_of(of: &Relation, number: i16) -> Var {
    let (vartype, vartypmod, varcollid) = match number {
        0 => (of.row.oid(pg_class::RELTYPE).unwrap_or_default(), -1, Oid::INVALID),
        _ => {
            let column = &of.desc.attributes[number as usize - 1];
            (column.type_oid, column.type_mod, column.collation)
        }
    };
    Var {
        varno: 1,
        varattno: number,
        vartype,
        vartypmod,
        varcollid,
        varnosyn: 1,
        varattnosyn: number,
        location: -1,
        ..Var::default()
    }
}

/// Makes an expression of the type of a column, as an assignment does. `None` when there is no way.
pub(super) fn assign_to(
    s: &mut Session,
    expr: Node,
    type_oid: Oid,
    typmod: i32,
) -> SqlResult<Option<Node>> {
    let from = expr_type(s, &expr)?;
    let coerce = s.slot::<Coercer>().0;
    coerce(s, expr, from, (type_oid, typmod), CoercionContext::CoercionAssignment)
}

/// The value a column has in a row that does not say it, with the conversion to its type. `None` is a null.
pub(crate) fn column_default(s: &mut Session, table: Oid, number: i16) -> SqlResult<Option<Node>> {
    let of = column(s, table, number)?;
    if of.attidentity != 0 {
        let seqid = identity_sequence(s, table, number, false)?;
        return Ok(Some(NextValueExpr { seqid, type_id: of.atttypid }.into()));
    }
    let mut expr = None;
    if of.atthasdef {
        let filter = [(pg_attrdef::ADRELID, table.into()), (pg_attrdef::ADNUM, number.into())];
        let kept = forms::<PgAttrdef>(s, &filter)?.pop().ok_or_else(|| {
            let of = s.relation(table).map(|r| r.name.to_string()).unwrap_or_default();
            SqlError::internal(format!(
                "default expression not found for attribute {number} of relation \"{of}\""
            ))
        })?;
        expr = Some(stored(&kept.adbin)?);
    }
    if expr.is_none() && of.attgenerated == 0 {
        expr = get_typdefault(s, of.atttypid)?;
    }
    let Some(expr) = expr else { return Ok(None) };
    let given = expr_type(s, &expr)?;
    if let Some(expr) = assign_to(s, expr, of.atttypid, of.atttypmod)? {
        return Ok(Some(expr));
    }
    let text = format!(
        "column \"{}\" is of type {} but default expression is of type {}",
        of.attname,
        format_type_be(s, of.atttypid)?,
        format_type_be(s, given)?
    );
    Err(SqlError::new(states::DATATYPE_MISMATCH, text)
        .hint("You will need to rewrite or cast the expression."))
}

/// What a column that is worked out when it is read stands for.
fn generation(s: &mut Session, of: &Relation, number: i16) -> SqlResult<Node> {
    let expr = column_default(s, of.oid, number)?.ok_or_else(|| {
        SqlError::internal(format!(
            "no generation expression found for column number {number} of table \"{}\"",
            of.name
        ))
    })?;
    let wanted = of.desc.attributes[number as usize - 1].collation;
    if !wanted.is_valid() || describe(s, &expr)?.collation == wanted {
        return Ok(expr);
    }
    Ok(CollateExpr { arg: Some(expr), coll_oid: wanted, location: -1 }.into())
}

struct Expand {
    columns: Vec<Node>,
    generated: Vec<bool>,
}

impl VisitorMut for Expand {
    fn node(&mut self, node: &mut Node) -> Flow {
        let Node::Var(var) = node else { return node.visit_children_mut(self) };
        match var.varattno {
            0 => {
                let whole = RowExpr {
                    args: self.columns.clone(),
                    row_typeid: var.vartype,
                    location: var.location,
                    ..RowExpr::default()
                };
                *node = whole.into();
            }
            number if number > 0 && self.generated[number as usize - 1] => {
                *node = self.columns[number as usize - 1].clone();
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// Puts in an expression over a relation what the columns that are not kept stand for.
pub(super) fn expand(s: &mut Session, of: &Relation, mut expr: Node) -> SqlResult<Node> {
    let is_virtual = |c: &teseladb_rel_core::Attribute| c.generated == ATTRIBUTE_GENERATED_VIRTUAL;
    if !of.desc.attributes.iter().any(is_virtual) {
        return Ok(expr);
    }
    let mut change = Expand { columns: Vec::new(), generated: Vec::new() };
    for (column, number) in of.desc.attributes.iter().zip(1i16..) {
        let node = if column.dropped {
            null_of(s, pg_type::INT4OID, -1, Oid::INVALID)?
        } else if is_virtual(column) {
            generation(s, of, number)?
        } else {
            var_of(of, number).into()
        };
        change.columns.push(node);
        change.generated.push(is_virtual(column));
    }
    let _ = change.node(&mut expr);
    Ok(expr)
}

/// A null of a type.
pub(super) fn null_of(
    s: &mut Session,
    type_oid: Oid,
    typmod: i32,
    collation: Oid,
) -> SqlResult<Node> {
    let null: Const =
        teseladb_rel_plan::util::make::constant(s, type_oid, typmod, collation, None)?;
    Ok(null.into())
}

/// Puts in place of `tableoid` the table the rows are of. A row that is read alone does not say it.
struct TableOid(Oid);

impl VisitorMut for TableOid {
    fn node(&mut self, node: &mut Node) -> Flow {
        match node {
            Node::Var(var) if var.varattno == TABLE_OID && var.varlevelsup == 0 => {
                let constant = Const {
                    consttype: pg_type::OIDOID,
                    consttypmod: -1,
                    constlen: size_of::<Oid>() as i32,
                    constvalue: Some(self.0.into()),
                    constbyval: true,
                    location: var.location,
                    ..Const::default()
                };
                *node = Node::Const(Box::new(constant));
                ControlFlow::Continue(())
            }
            _ => node.visit_children_mut(self),
        }
    }
}

/// Leaves an expression as a program takes it, with what never changes worked out: `expression_planner`.
pub(crate) fn ready(s: &mut Session, mut expr: Node, table: Oid) -> SqlResult<Node> {
    let _ = TableOid(table).node(&mut expr);
    let mut expr = eval_const_expressions(s, None, None, expr)?;
    fix_opfuncids(s, &mut expr)?;
    Ok(expr)
}

/// The value of an expression over a row.
pub(crate) fn value_of(s: &mut Session, expr: &Node, row: &Row) -> SqlResult<Option<Datum>> {
    let evaluate = s.slot::<Pipeline>().evaluate;
    evaluate(s, expr, row)
}
