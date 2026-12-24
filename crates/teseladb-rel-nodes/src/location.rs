//! Translated from `exprLocation` in nodes/nodeFuncs.c of the reference (see NOTICE).

use crate::Node;

/// The first of two places; what is not known is negative.
fn leftmost(a: i32, b: i32) -> i32 {
    match (a < 0, b < 0) {
        (true, _) => b,
        (_, true) => a,
        _ => a.min(b),
    }
}

fn of(node: &Option<Node>) -> i32 {
    node.as_ref().map_or(-1, expr_location)
}

/// Where the first node of a list with a known place was written, or -1.
pub fn list_location(list: &[Node]) -> i32 {
    list.iter().map(expr_location).find(|l| *l >= 0).unwrap_or(-1)
}

/// Where an expression starts in its text, or -1 if it is not known.
pub fn expr_location(node: &Node) -> i32 {
    match node {
        Node::List(n) => list_location(n),
        Node::RangeVar(n) => n.location,
        Node::TableFunc(n) => n.location,
        Node::Var(n) => n.location,
        Node::Const(n) => n.location,
        Node::Param(n) => n.location,
        Node::Aggref(n) => n.location,
        Node::GroupingFunc(n) => n.location,
        Node::WindowFunc(n) => n.location,
        Node::MergeSupportFunc(n) => n.location,
        Node::CaseExpr(n) => n.location,
        Node::CaseWhen(n) => n.location,
        Node::ArrayExpr(n) => n.location,
        Node::RowExpr(n) => n.location,
        Node::CoalesceExpr(n) => n.location,
        Node::MinMaxExpr(n) => n.location,
        Node::SQLValueFunction(n) => n.location,
        Node::JsonFormat(n) => n.location,
        Node::JsonConstructorExpr(n) => n.location,
        Node::JsonIsPredicate(n) => n.location,
        Node::CoerceToDomainValue(n) => n.location,
        Node::SetToDefault(n) => n.location,
        Node::ColumnRef(n) => n.location,
        Node::ParamRef(n) => n.location,
        Node::A_Const(n) => n.location,
        Node::A_ArrayExpr(n) => n.location,
        Node::ResTarget(n) => n.location,
        Node::WindowDef(n) => n.location,
        Node::RangeTableSample(n) => n.location,
        Node::TypeName(n) => n.location,
        Node::ColumnDef(n) => n.location,
        Node::IndexElem(n) => n.location,
        Node::Constraint(n) => n.location,
        Node::FunctionParameter(n) => n.location,
        Node::XmlSerialize(n) => n.location,
        Node::GroupingSet(n) => n.location,
        Node::WithClause(n) => n.location,
        Node::InferClause(n) => n.location,
        Node::OnConflictClause(n) => n.location,
        Node::CTESearchClause(n) => n.location,
        Node::CTECycleClause(n) => n.location,
        Node::CommonTableExpr(n) => n.location,
        Node::JsonObjectConstructor(n) => n.location,
        Node::JsonArrayConstructor(n) => n.location,
        Node::JsonArrayQueryConstructor(n) => n.location,
        Node::JsonAggConstructor(n) => n.location,
        Node::PartitionElem(n) => n.location,
        Node::PartitionSpec(n) => n.location,
        Node::PartitionBoundSpec(n) => n.location,
        Node::PartitionRangeDatum(n) => n.location,
        Node::SubscriptingRef(n) => of(&n.refexpr),
        Node::FuncExpr(n) => leftmost(n.location, list_location(&n.args)),
        Node::NamedArgExpr(n) => leftmost(n.location, of(&n.arg)),
        Node::OpExpr(n) => leftmost(n.location, list_location(&n.args)),
        Node::DistinctExpr(n) => leftmost(n.location, list_location(&n.args)),
        Node::NullIfExpr(n) => leftmost(n.location, list_location(&n.args)),
        Node::ScalarArrayOpExpr(n) => leftmost(n.location, list_location(&n.args)),
        Node::BoolExpr(n) => leftmost(n.location, list_location(&n.args)),
        Node::SubLink(n) => leftmost(n.location, of(&n.testexpr)),
        Node::FieldSelect(n) => of(&n.arg),
        Node::FieldStore(n) => of(&n.arg),
        Node::RelabelType(n) => leftmost(n.location, of(&n.arg)),
        Node::CoerceViaIO(n) => leftmost(n.location, of(&n.arg)),
        Node::ArrayCoerceExpr(n) => leftmost(n.location, of(&n.arg)),
        Node::ConvertRowtypeExpr(n) => leftmost(n.location, of(&n.arg)),
        Node::CollateExpr(n) => of(&n.arg),
        Node::RowCompareExpr(n) => list_location(&n.largs),
        Node::XmlExpr(n) => leftmost(n.location, list_location(&n.args)),
        Node::JsonValueExpr(n) => of(&n.raw_expr),
        Node::JsonExpr(n) => leftmost(n.location, of(&n.formatted_expr)),
        Node::JsonBehavior(n) => of(&n.expr),
        Node::NullTest(n) => leftmost(n.location, of(&n.arg)),
        Node::BooleanTest(n) => leftmost(n.location, of(&n.arg)),
        Node::CoerceToDomain(n) => leftmost(n.location, of(&n.arg)),
        Node::ReturningExpr(n) => of(&n.retexpr),
        Node::TargetEntry(n) => of(&n.expr),
        Node::IntoClause(n) => n.rel.as_ref().map_or(-1, |n| n.location),
        Node::A_Expr(n) => leftmost(n.location, of(&n.lexpr)),
        Node::FuncCall(n) => leftmost(n.location, list_location(&n.args)),
        Node::MultiAssignRef(n) => of(&n.source),
        Node::TypeCast(n) => {
            let of_type = n.type_name.as_ref().map_or(-1, |t| t.location);
            leftmost(leftmost(of(&n.arg), of_type), n.location)
        }
        Node::CollateClause(n) => of(&n.arg),
        Node::SortBy(n) => of(&n.node),
        Node::JsonKeyValue(n) => of(&n.key),
        Node::JsonObjectAgg(n) => n.constructor.as_ref().map_or(-1, |n| n.location),
        Node::JsonArrayAgg(n) => n.constructor.as_ref().map_or(-1, |n| n.location),
        Node::PlaceHolderVar(n) => of(&n.phexpr),
        Node::InferenceElem(n) => of(&n.expr),
        _ => -1,
    }
}
