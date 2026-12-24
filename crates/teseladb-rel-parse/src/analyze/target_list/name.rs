//! Translated from FigureColname of parser/parse_target.c of the reference (see NOTICE): the name of a column that has
//! none.

use teseladb_rel_nodes::{
    A_Expr_Kind, JsonExprOp, MinMaxOp, Node, SQLValueFunctionOp, SubLinkType, XmlExprOp,
};

use crate::analyze::state::ParseState;

/// A name and whether it is a good one: a cast gives its type only to an expression without one.
type Name = Option<(String, bool)>;

/// The name of a column from its expression as it was written, once the queries inside it are analysed.
pub fn figure_name(p: &ParseState<'_>, node: &Node) -> String {
    figure(Some(p), node).map_or_else(|| "?column?".to_owned(), |(name, _)| name)
}

/// The name of a column of an index, if it has one.
pub fn figure_index_name(node: &Node) -> Option<String> {
    figure(None, node).map(|(name, _)| name)
}

fn last_name(names: &[Node]) -> Name {
    let name = names.iter().rev().find_map(Node::as_string)?;
    Some((name.to_owned(), true))
}

fn figure(p: Option<&ParseState<'_>>, node: &Node) -> Name {
    let inner = |node: &Option<Node>| node.as_ref().and_then(|node| figure(p, node));
    let good = |name: &str| Some((name.to_owned(), true));
    match node {
        Node::ColumnRef(column) => last_name(&column.fields),
        Node::A_Indirection(i) => last_name(&i.indirection).or_else(|| inner(&i.arg)),
        Node::FuncCall(call) => last_name(&call.funcname),
        Node::A_Expr(a) if a.kind == A_Expr_Kind::AexprNullif => good("nullif"),
        Node::TypeCast(cast) => match (inner(&cast.arg), &cast.type_name) {
            (name @ Some((_, true)), _) | (name, None) => name,
            (_, Some(of)) => last_name(&of.names).map(|(name, _)| (name, false)),
        },
        Node::CollateClause(clause) => inner(&clause.arg),
        Node::GroupingFunc(_) => good("grouping"),
        Node::MergeSupportFunc(_) => good("merge_action"),
        Node::SubLink(link) => match link.sub_link_type {
            SubLinkType::ExistsSublink => good("exists"),
            SubLinkType::ArraySublink => good("array"),
            SubLinkType::ExprSublink => {
                let names = &p?.top.subquery_names;
                let (_, name) = names.iter().rev().find(|(at, _)| *at == link.location)?;
                name.clone().map(|name| (name, true))
            }
            _ => None,
        },
        Node::CaseExpr(case) => match inner(&case.defresult) {
            name @ Some((_, true)) => name,
            _ => Some(("case".to_owned(), false)),
        },
        Node::A_ArrayExpr(_) => good("array"),
        Node::RowExpr(_) => good("row"),
        Node::CoalesceExpr(_) => good("coalesce"),
        Node::MinMaxExpr(m) => good(match m.op {
            MinMaxOp::IsGreatest => "greatest",
            MinMaxOp::IsLeast => "least",
        }),
        Node::SQLValueFunction(f) => good(value_function(f.op)),
        Node::XmlExpr(x) => match x.op {
            XmlExprOp::IsXmlconcat => good("xmlconcat"),
            XmlExprOp::IsXmlelement => good("xmlelement"),
            XmlExprOp::IsXmlforest => good("xmlforest"),
            XmlExprOp::IsXmlparse => good("xmlparse"),
            XmlExprOp::IsXmlpi => good("xmlpi"),
            XmlExprOp::IsXmlroot => good("xmlroot"),
            XmlExprOp::IsXmlserialize => good("xmlserialize"),
            XmlExprOp::IsDocument => None,
        },
        Node::XmlSerialize(_) => good("xmlserialize"),
        Node::JsonParseExpr(_) => good("json"),
        Node::JsonScalarExpr(_) => good("json_scalar"),
        Node::JsonSerializeExpr(_) => good("json_serialize"),
        Node::JsonObjectConstructor(_) => good("json_object"),
        Node::JsonArrayConstructor(_) | Node::JsonArrayQueryConstructor(_) => good("json_array"),
        Node::JsonObjectAgg(_) => good("json_objectagg"),
        Node::JsonArrayAgg(_) => good("json_arrayagg"),
        Node::JsonFuncExpr(f) => match f.op {
            JsonExprOp::JsonExistsOp => good("json_exists"),
            JsonExprOp::JsonQueryOp => good("json_query"),
            JsonExprOp::JsonValueOp => good("json_value"),
            JsonExprOp::JsonTableOp => None,
        },
        _ => None,
    }
}

fn value_function(op: SQLValueFunctionOp) -> &'static str {
    use SQLValueFunctionOp::*;
    match op {
        SvfopCurrentDate => "current_date",
        SvfopCurrentTime | SvfopCurrentTimeN => "current_time",
        SvfopCurrentTimestamp | SvfopCurrentTimestampN => "current_timestamp",
        SvfopLocaltime | SvfopLocaltimeN => "localtime",
        SvfopLocaltimestamp | SvfopLocaltimestampN => "localtimestamp",
        SvfopCurrentRole => "current_role",
        SvfopCurrentUser => "current_user",
        SvfopUser => "user",
        SvfopSessionUser => "session_user",
        SvfopCurrentCatalog => "current_catalog",
        SvfopCurrentSchema => "current_schema",
    }
}
