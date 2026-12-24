//! The modifier of the expressions made of others, as the reference gives it.

use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{
    ArrayExpr, CaseExpr, CaseWhen, CoalesceExpr, CoercionForm, Const, FuncExpr, InferenceElem,
    Node, NullIfExpr, Query, SubLink, SubLinkType, TargetEntry, Var, XmlExpr, XmlExprOp,
};
use teseladb_rel_testkit::Kit;

const NUMERIC_5_2: i32 = 327_686;

fn int4(value: i32) -> Node {
    Const {
        consttype: t::INT4OID,
        consttypmod: -1,
        constcollid: Oid::INVALID,
        constlen: 4,
        constvalue: Some(value.into()),
        constbyval: true,
        location: -1,
    }
    .into()
}

/// A number with a modifier, as a cast to `numeric(p, s)` leaves it.
fn numeric(typmod: i32, funcformat: CoercionForm) -> Node {
    FuncExpr {
        funcid: Oid(1703),
        funcresulttype: t::NUMERICOID,
        funcformat,
        args: vec![int4(1), int4(typmod)],
        ..FuncExpr::default()
    }
    .into()
}

#[test]
fn the_modifier_is_the_one_the_parts_share() {
    let mut kit = Kit::new(&[]);
    let mut modifier = |node: Node| describe(&mut kit.session, &node).unwrap().modifier;
    let cast = |typmod| numeric(typmod, CoercionForm::CoerceExplicitCast);
    assert_eq!(modifier(cast(NUMERIC_5_2)), NUMERIC_5_2);
    assert_eq!(modifier(numeric(NUMERIC_5_2, CoercionForm::CoerceExplicitCall)), -1);
    let coalesce = |args| CoalesceExpr { coalescetype: t::NUMERICOID, args, ..Default::default() };
    assert_eq!(modifier(coalesce(vec![cast(NUMERIC_5_2); 2]).into()), NUMERIC_5_2);
    assert_eq!(modifier(coalesce(vec![cast(NUMERIC_5_2), cast(8)]).into()), -1);
    assert_eq!(modifier(coalesce(vec![cast(NUMERIC_5_2), int4(1)]).into()), -1);
    let array = |elements| ArrayExpr {
        array_typeid: t::NUMERICARRAYOID,
        element_typeid: t::NUMERICOID,
        elements,
        ..ArrayExpr::default()
    };
    assert_eq!(modifier(array(vec![cast(NUMERIC_5_2)]).into()), NUMERIC_5_2);
    assert_eq!(modifier(array(vec![]).into()), -1);
    let null_if = NullIfExpr {
        opresulttype: t::NUMERICOID,
        args: vec![cast(NUMERIC_5_2), cast(8)],
        ..NullIfExpr::default()
    };
    assert_eq!(modifier(null_if.into()), NUMERIC_5_2);
    let arm = CaseWhen { result: Some(cast(NUMERIC_5_2)), ..CaseWhen::default() };
    let case = |defresult| CaseExpr {
        casetype: t::NUMERICOID,
        args: vec![arm.clone().into()],
        defresult,
        ..CaseExpr::default()
    };
    assert_eq!(modifier(case(Some(cast(NUMERIC_5_2))).into()), NUMERIC_5_2);
    assert_eq!(modifier(case(None).into()), -1);
}

#[test]
fn only_the_text_of_an_xml_value_has_a_collation() {
    let mut kit = Kit::new(&[]);
    let mut of = |op| {
        let made = describe(&mut kit.session, &XmlExpr { op, ..XmlExpr::default() }.into());
        let made = made.unwrap();
        (made.oid, made.collation)
    };
    assert_eq!(of(XmlExprOp::IsXmlserialize), (t::TEXTOID, DEFAULT_COLLATION_OID));
    assert_eq!(of(XmlExprOp::IsXmlparse), (t::XMLOID, Oid::INVALID));
    assert_eq!(of(XmlExprOp::IsDocument), (t::BOOLOID, Oid::INVALID));
}

#[test]
fn a_query_in_an_expression_is_of_its_first_column() {
    let mut kit = Kit::new(&[]);
    let mut of = |sub_link_type| {
        let expr = Some(numeric(NUMERIC_5_2, CoercionForm::CoerceImplicitCast));
        let column = TargetEntry { expr, ..TargetEntry::default() };
        let query = Query { target_list: vec![column.into()], ..Query::default() };
        let link = SubLink { sub_link_type, subselect: Some(query.into()), ..SubLink::default() };
        let found = describe(&mut kit.session, &link.into()).unwrap();
        (found.oid, found.modifier)
    };
    assert_eq!(of(SubLinkType::ExprSublink), (t::NUMERICOID, NUMERIC_5_2));
    assert_eq!(of(SubLinkType::ArraySublink), (t::NUMERICARRAYOID, NUMERIC_5_2));
    assert_eq!(of(SubLinkType::ExistsSublink), (t::BOOLOID, -1));
    assert_eq!(of(SubLinkType::MultiexprSublink), (t::RECORDOID, -1));
    let raw = SubLink { sub_link_type: SubLinkType::ExprSublink, ..SubLink::default() };
    assert!(describe(&mut kit.session, &raw.into()).is_err());
}

#[test]
fn what_a_conflict_is_looked_for_with_has_no_modifier() {
    let s = &mut Kit::new(&[]).session;
    let column = Var { vartype: t::VARCHAROID, vartypmod: 14, ..Var::default() };
    let node = InferenceElem { expr: Some(column.into()), ..InferenceElem::default() };
    let found = describe(s, &node.into()).unwrap();
    assert_eq!((found.oid, found.modifier), (t::VARCHAROID, -1));
}
