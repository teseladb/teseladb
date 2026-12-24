//! Translated from transformXmlExpr and transformXmlSerialize of parser/parse_expr.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::format_type_be;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::XmlNames;
use teseladb_rel_nodes::{CoercionContext, Node, XmlExpr, XmlExprOp, XmlSerialize};

use super::{needed, part, recurse};
use crate::analyze::coerce::{
    Coercion, coerce_to_boolean, coerce_to_specific_type, coerce_to_target_type,
};
use crate::analyze::state::ParseState;
use crate::analyze::target_list::figure_name;
use crate::analyze::type_name::typename_type_id_and_mod;

fn xml_name(s: &mut Session, name: &str, fully: bool) -> SqlResult<String> {
    let escape = s.slot::<XmlNames>().0;
    escape(name, fully)
}

pub(super) fn transform_xml(
    s: &mut Session,
    p: &mut ParseState<'_>,
    x: XmlExpr,
) -> SqlResult<Node> {
    let name = x.name.map(|name| xml_name(s, &name, false)).transpose()?;
    let mut new = XmlExpr {
        op: x.op,
        name,
        xmloption: x.xmloption,
        type_: t::XMLOID,
        typmod: -1,
        location: x.location,
        ..XmlExpr::default()
    };
    let is_element = x.op == XmlExprOp::IsXmlelement;
    let syntax = |p: &ParseState<'_>, message: String, at: i32| {
        Err(p.error(states::SYNTAX_ERROR, message, at))
    };
    for arg in x.named_args {
        let Node::ResTarget(arg) = arg else { return needed(None) };
        let value = needed(arg.val)?;
        let from_column =
            if matches!(value, Node::ColumnRef(_)) { Some(figure_name(p, &value)) } else { None };
        let value = recurse(s, p, value)?;
        let name = match (arg.name, from_column) {
            (Some(name), _) => xml_name(s, &name, false)?,
            (None, Some(name)) => xml_name(s, &name, true)?,
            (None, None) => {
                let what = if is_element { "attribute" } else { "element" };
                let message = format!("unnamed XML {what} value must be a column reference");
                return syntax(p, message, arg.location);
            }
        };
        if is_element && new.arg_names.iter().any(|n| n.as_string() == Some(&name)) {
            let message = format!("XML attribute name \"{name}\" appears more than once");
            return syntax(p, message, arg.location);
        }
        new.named_args.push(value);
        new.arg_names.push(Node::String(name));
    }
    for (n, arg) in x.args.into_iter().enumerate() {
        let arg = recurse(s, p, arg)?;
        let (to, construct) = match (x.op, n) {
            (XmlExprOp::IsXmlconcat, _) => (t::XMLOID, "XMLCONCAT"),
            (XmlExprOp::IsXmlforest, _) => (t::XMLOID, "XMLFOREST"),
            (XmlExprOp::IsXmlparse, 0) => (t::TEXTOID, "XMLPARSE"),
            (XmlExprOp::IsXmlpi, _) => (t::TEXTOID, "XMLPI"),
            (XmlExprOp::IsXmlroot, 0) => (t::XMLOID, "XMLROOT"),
            (XmlExprOp::IsXmlroot, 1) => (t::TEXTOID, "XMLROOT"),
            (XmlExprOp::IsXmlroot, _) => (t::INT4OID, "XMLROOT"),
            (XmlExprOp::IsDocument, _) => (t::XMLOID, "IS DOCUMENT"),
            (XmlExprOp::IsXmlparse, _) => {
                new.args.push(coerce_to_boolean(s, p, arg, "XMLPARSE")?);
                continue;
            }
            // Its content is of any type, and `XMLSERIALIZE` does not come this way.
            (XmlExprOp::IsXmlelement | XmlExprOp::IsXmlserialize, _) => {
                new.args.push(arg);
                continue;
            }
        };
        new.args.push(coerce_to_specific_type(s, p, arg, to, construct)?);
    }
    Ok(new.into())
}

pub(super) fn transform_xml_serialize(
    s: &mut Session,
    p: &mut ParseState<'_>,
    x: XmlSerialize,
) -> SqlResult<Node> {
    let arg = part(s, p, x.expr)?;
    let arg = coerce_to_specific_type(s, p, arg, t::XMLOID, "XMLSERIALIZE")?;
    let name = x.type_name.ok_or_else(|| SqlError::internal("XMLSERIALIZE lacks its type"))?;
    let (to, typmod) = typename_type_id_and_mod(s, &name, p.text)?;
    let made = XmlExpr {
        op: XmlExprOp::IsXmlserialize,
        args: vec![arg],
        xmloption: x.xmloption,
        indent: x.indent,
        type_: to,
        typmod,
        location: x.location,
        ..XmlExpr::default()
    };
    // The executor always gives a text.
    let how = Coercion::unwritten(CoercionContext::CoercionImplicit, typmod);
    match coerce_to_target_type(s, p, made.into(), t::TEXTOID, to, how)? {
        Some(result) => Ok(result),
        None => {
            let message = format!("cannot cast XMLSERIALIZE result to {}", format_type_be(s, to)?);
            Err(p.error(states::CANNOT_COERCE, message, x.location))
        }
    }
}
