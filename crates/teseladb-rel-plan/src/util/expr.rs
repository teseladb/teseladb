//! Translated from nodes/nodeFuncs.c of the reference (see NOTICE): what the result of an expression is.

use teseladb_rel_core::ids::{pg_collation, pg_type};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Const, Node, Query, RelabelType, SubLink, SubLinkType, SubPlan, TargetEntry, XmlExprOp, typing,
};

use super::walk::{Walk, walk, walk_children};

#[cold]
fn unrecognized(node: &Node) -> SqlError {
    SqlError::internal(format!("unrecognized node type: {}", node.tag()))
}

/// The value of a field that can be missing.
fn arg(node: &Option<Node>) -> &Node {
    node.as_ref().unwrap_or(&Node::Null)
}

/// Whether a subquery of this kind gives a value of its first column.
fn gives_column(kind: SubLinkType) -> bool {
    matches!(kind, SubLinkType::ExprSublink | SubLinkType::ArraySublink)
}

fn first_column<'a>(link: &'a SubLink, what: &str) -> SqlResult<&'a Node> {
    let Some(Node::Query(query)) = &link.subselect else {
        return Err(SqlError::internal(format!("cannot get {what} for untransformed sublink")));
    };
    let Query { target_list, .. } = &**query;
    match target_list.first() {
        Some(Node::TargetEntry(entry)) => {
            let TargetEntry { expr, .. } = &**entry;
            Ok(arg(expr))
        }
        _ => Err(SqlError::internal(format!("cannot get {what} for a sublink without columns"))),
    }
}

/// The type of an expression; 0 for a missing one.
pub fn expr_type(s: &mut Session, node: &Node) -> SqlResult<Oid> {
    match node {
        Node::Null => Ok(Oid::INVALID),
        node => typing::expr_type(s, node),
    }
}

/// The modifier of the type of an expression, -1 when it is not known.
pub fn expr_typmod(s: &mut Session, node: &Node) -> SqlResult<i32> {
    match node {
        Node::Null => Ok(-1),
        node => Ok(typing::describe(s, node)?.modifier),
    }
}

/// The collation of the result of an expression; 0 when it has none.
pub fn expr_collation(node: &Node) -> SqlResult<Oid> {
    Ok(match node {
        Node::Null => Oid::INVALID,
        Node::Var(n) => n.varcollid,
        Node::Const(n) => n.constcollid,
        Node::Param(n) => n.paramcollid,
        Node::Aggref(n) => n.aggcollid,
        Node::WindowFunc(n) => n.wincollid,
        Node::MergeSupportFunc(n) => n.msfcollid,
        Node::SubscriptingRef(n) => n.refcollid,
        Node::FuncExpr(n) => n.funccollid,
        Node::NamedArgExpr(n) => expr_collation(arg(&n.arg))?,
        Node::OpExpr(n) => n.opcollid,
        Node::DistinctExpr(n) => n.opcollid,
        Node::NullIfExpr(n) => n.opcollid,
        Node::SubLink(n) if gives_column(n.sub_link_type) => {
            expr_collation(first_column(n, "collation")?)?
        }
        Node::SubPlan(n) => {
            let SubPlan { sub_link_type, first_col_collation, .. } = &**n;
            if gives_column(*sub_link_type) { *first_col_collation } else { Oid::INVALID }
        }
        Node::AlternativeSubPlan(n) => expr_collation(n.subplans.first().unwrap_or(&Node::Null))?,
        Node::FieldSelect(n) => n.resultcollid,
        Node::RelabelType(n) => n.resultcollid,
        Node::CoerceViaIO(n) => n.resultcollid,
        Node::ArrayCoerceExpr(n) => n.resultcollid,
        Node::CollateExpr(n) => n.coll_oid,
        Node::CaseExpr(n) => n.casecollid,
        Node::CaseTestExpr(n) => n.collation,
        Node::ArrayExpr(n) => n.array_collid,
        Node::CoalesceExpr(n) => n.coalescecollid,
        Node::MinMaxExpr(n) => n.minmaxcollid,
        Node::SQLValueFunction(n) if n.type_ == pg_type::NAMEOID => pg_collation::C_COLLATION_OID,
        Node::XmlExpr(n) if n.op == XmlExprOp::IsXmlserialize => {
            pg_collation::DEFAULT_COLLATION_OID
        }
        Node::JsonValueExpr(n) => expr_collation(arg(&n.formatted_expr))?,
        Node::JsonConstructorExpr(n) => expr_collation(arg(match n.coercion {
            Some(_) => &n.coercion,
            None => &n.func,
        }))?,
        Node::JsonExpr(n) => n.collation,
        Node::JsonBehavior(n) => expr_collation(arg(&n.expr))?,
        Node::CoerceToDomain(n) => n.resultcollid,
        Node::CoerceToDomainValue(n) => n.collation,
        Node::SetToDefault(n) => n.collation,
        Node::InferenceElem(n) => expr_collation(arg(&n.expr))?,
        Node::ReturningExpr(n) => expr_collation(arg(&n.retexpr))?,
        Node::PlaceHolderVar(n) => expr_collation(arg(&n.phexpr))?,
        Node::GroupingFunc(_)
        | Node::SubLink(_)
        | Node::ScalarArrayOpExpr(_)
        | Node::BoolExpr(_)
        | Node::FieldStore(_)
        | Node::ConvertRowtypeExpr(_)
        | Node::RowExpr(_)
        | Node::RowCompareExpr(_)
        | Node::SQLValueFunction(_)
        | Node::XmlExpr(_)
        | Node::JsonIsPredicate(_)
        | Node::NullTest(_)
        | Node::BooleanTest(_)
        | Node::CurrentOfExpr(_)
        | Node::NextValueExpr(_) => Oid::INVALID,
        node => return Err(unrecognized(node)),
    })
}

/// Gives an expression another type with the same representation, with no more nodes than it takes.
pub fn apply_relabel_type(s: &mut Session, node: Node, to: RelabelType) -> SqlResult<Node> {
    let mut node = node;
    while let Node::RelabelType(inner) = node {
        node = inner.arg.unwrap_or_default();
    }
    if let Node::Const(c) = node {
        let value = c.constvalue.clone();
        let constvalue = value.map(|v| s.relabel(v, to.resulttype)).transpose()?;
        return Ok(Const {
            consttype: to.resulttype,
            consttypmod: to.resulttypmod,
            constcollid: to.resultcollid,
            constvalue,
            ..*c
        }
        .into());
    }
    if expr_type(s, &node)? == to.resulttype
        && expr_typmod(s, &node)? == to.resulttypmod
        && expr_collation(&node)? == to.resultcollid
    {
        return Ok(node);
    }
    Ok(RelabelType { arg: Some(node), ..to }.into())
}

/// Whether an expression gives rows, looking outside its aggregates and its window functions.
pub fn returns_set(node: &Node) -> SqlResult<bool> {
    struct ReturnsSet;
    impl Walk for ReturnsSet {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            match node {
                Node::FuncExpr(e) if e.funcretset => Ok(true),
                Node::OpExpr(e) if e.opretset => Ok(true),
                Node::Aggref(_) | Node::GroupingFunc(_) | Node::WindowFunc(_) => Ok(false),
                node => walk_children(node, self),
            }
        }
    }
    walk(node, &mut ReturnsSet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::make::constant;
    use teseladb_rel_core::ids::pg_type::{INT4ARRAYOID, INT4OID, TEXTOID, VARCHAROID};
    use teseladb_rel_nodes::CoercionForm;
    use teseladb_rel_nodes::{Aggref, CaseExpr, CaseWhen, CoalesceExpr, FuncExpr, Var};
    use teseladb_rel_testkit::Kit;

    fn varchar(typmod: i32) -> Node {
        Var {
            vartype: VARCHAROID,
            vartypmod: typmod,
            varcollid: pg_collation::DEFAULT_COLLATION_OID,
            ..Var::default()
        }
        .into()
    }

    #[test]
    fn a_constant_takes_the_form_of_its_new_type() {
        let mut kit = Kit::new(&[]);
        let s = &mut kit.session;
        let number = constant(s, INT4OID, -1, Oid::INVALID, Some(1259.into())).expect("a constant");
        let to =
            RelabelType { resulttype: pg_type::OIDOID, resulttypmod: -1, ..Default::default() };
        let Node::Const(found) = apply_relabel_type(s, number.into(), to).expect("a constant")
        else {
            panic!("a constant");
        };
        assert_eq!((found.consttype, found.constvalue), (pg_type::OIDOID, Some(Oid(1259).into())));
    }

    fn link(kind: SubLinkType, column: Node) -> Node {
        let entry = TargetEntry { expr: Some(column), ..TargetEntry::default() };
        let query = Query { target_list: vec![entry.into()], ..Query::default() };
        SubLink { sub_link_type: kind, subselect: Some(query.into()), ..SubLink::default() }.into()
    }

    #[test]
    fn a_subquery_has_the_type_of_its_kind() {
        let s = &mut Kit::new(&[]).session;
        let int = Node::from(constant(s, INT4OID, -1, Oid::INVALID, None).unwrap());
        let mut of = |kind| expr_type(s, &link(kind, int.clone()));
        assert_eq!(of(SubLinkType::ExprSublink), Ok(INT4OID));
        assert_eq!(of(SubLinkType::ArraySublink), Ok(INT4ARRAYOID));
        assert_eq!(of(SubLinkType::ExistsSublink), Ok(pg_type::BOOLOID));
        assert_eq!(of(SubLinkType::MultiexprSublink), Ok(pg_type::RECORDOID));
        let raw = SubLink { sub_link_type: SubLinkType::ExprSublink, ..SubLink::default() };
        assert_eq!(
            expr_type(s, &raw.into()).unwrap_err().message,
            "cannot get type for untransformed sublink"
        );
    }

    #[test]
    fn the_modifier_is_known_when_every_result_has_it() {
        let s = &mut Kit::new(&[]).session;
        let mut coalesce = |a, b| {
            let node = CoalesceExpr {
                coalescetype: VARCHAROID,
                args: vec![varchar(a), varchar(b)],
                ..CoalesceExpr::default()
            };
            expr_typmod(s, &node.into()).unwrap()
        };
        assert_eq!((coalesce(14, 14), coalesce(14, 24), coalesce(-1, -1)), (14, -1, -1));
        let mut case = |defresult| {
            let when = CaseWhen { result: Some(varchar(14)), ..CaseWhen::default() };
            let node = CaseExpr {
                casetype: VARCHAROID,
                args: vec![when.into()],
                defresult,
                ..CaseExpr::default()
            };
            expr_typmod(s, &node.into()).unwrap()
        };
        assert_eq!((case(Some(varchar(14))), case(Some(varchar(9))), case(None)), (14, -1, -1));
    }

    #[test]
    fn a_cast_with_a_length_gives_its_modifier() {
        let s = &mut Kit::new(&[]).session;
        let length = constant(s, INT4OID, -1, Oid::INVALID, Some(14.into())).unwrap();
        let mut cast = |funcformat| {
            let args = vec![varchar(-1), length.clone().into()];
            expr_typmod(s, &FuncExpr { funcformat, args, ..FuncExpr::default() }.into()).unwrap()
        };
        assert_eq!(cast(CoercionForm::CoerceImplicitCast), 14);
        assert_eq!(cast(CoercionForm::CoerceExplicitCall), -1);
    }

    #[test]
    fn a_relabel_adds_a_node_only_when_the_type_changes() {
        let s = &mut Kit::new(&[]).session;
        let to = |resulttype, resulttypmod| RelabelType {
            resulttype,
            resulttypmod,
            resultcollid: pg_collation::DEFAULT_COLLATION_OID,
            ..RelabelType::default()
        };
        assert_eq!(apply_relabel_type(s, varchar(14), to(VARCHAROID, 14)), Ok(varchar(14)));
        let text = apply_relabel_type(s, varchar(14), to(TEXTOID, -1)).unwrap();
        let Node::RelabelType(relabel) = &text else { panic!("{text:?}") };
        assert_eq!(relabel.arg, Some(varchar(14)));
        // The new one takes the place of the old one.
        assert_eq!(apply_relabel_type(s, text, to(VARCHAROID, 14)), Ok(varchar(14)));
        let c = constant(s, VARCHAROID, 14, Oid::INVALID, Some("a".into())).unwrap();
        let c = apply_relabel_type(s, c.into(), to(TEXTOID, -1)).unwrap();
        assert!(matches!(&c, Node::Const(c) if (c.consttype, c.consttypmod) == (TEXTOID, -1)));
    }

    #[test]
    fn the_rows_inside_an_aggregate_are_not_of_the_expression() {
        let set = Node::from(FuncExpr { funcretset: true, ..FuncExpr::default() });
        let outer = FuncExpr { args: vec![set.clone()], ..FuncExpr::default() };
        assert_eq!(returns_set(&outer.into()), Ok(true));
        let agg = Aggref { args: vec![set], ..Aggref::default() };
        assert_eq!(returns_set(&agg.into()), Ok(false));
    }

    #[test]
    fn what_is_not_an_expression_has_no_type() {
        let s = &mut Kit::new(&[]).session;
        let node = Node::from(teseladb_rel_nodes::FromExpr::default());
        assert_eq!(expr_type(s, &node).unwrap_err().message, "unrecognized node type: FromExpr");
        assert!(expr_collation(&node).is_err());
        assert!(expr_typmod(s, &node).is_err());
        assert_eq!(expr_typmod(s, &Node::Null), Ok(-1));
    }
}
