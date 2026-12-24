//! Translated from the XML of utils/adt/ruleutils.c and map_xml_name_to_sql_identifier of utils/adt/xml.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::format_type;
use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::{Node, TableFunc, XmlExpr, XmlExprOp as Op, XmlOptionType};

use super::expr::oid_of;
use super::json::modifier_of;
use super::writer::{Writer, internal, nth};
use crate::grammar::prelude::{XML_STANDALONE_NO, XML_STANDALONE_NO_VALUE, XML_STANDALONE_YES};

/// The identifier that a name of XML was: `_xHHHH_` is the character with that number.
fn identifier(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(first) = rest.chars().next() {
        let escaped = rest.strip_prefix("_x").and_then(|after| {
            let (digits, after) = after.split_at_checked(4)?;
            let after = after.strip_prefix('_')?;
            let is_hex = digits.bytes().all(|b| b.is_ascii_hexdigit());
            let code = u32::from_str_radix(digits, 16).ok().filter(|_| is_hex)?;
            Some((char::from_u32(code)?, after))
        });
        let (character, after) = escaped.unwrap_or((first, &rest[first.len_utf8()..]));
        out.push(character);
        rest = after;
    }
    out
}

impl<'q> Writer<'q, '_> {
    pub fn xml(&mut self, node: &'q Node, xml: &'q XmlExpr) -> SqlResult<()> {
        match xml.op {
            Op::IsXmlconcat => self.put("XMLCONCAT("),
            Op::IsXmlelement => self.put("XMLELEMENT("),
            Op::IsXmlforest => self.put("XMLFOREST("),
            Op::IsXmlparse => self.put("XMLPARSE("),
            Op::IsXmlpi => self.put("XMLPI("),
            Op::IsXmlroot => self.put("XMLROOT("),
            Op::IsXmlserialize => self.put("XMLSERIALIZE("),
            Op::IsDocument => {
                self.open();
                for arg in &xml.args {
                    self.inner(arg, false, node)?;
                }
                self.put(" IS DOCUMENT");
                self.close();
                return Ok(());
            }
        }
        if matches!(xml.op, Op::IsXmlparse | Op::IsXmlserialize) {
            let document = xml.xmloption == XmlOptionType::XmloptionDocument;
            self.put(if document { "DOCUMENT " } else { "CONTENT " });
        }
        let mut comma = false;
        if let Some(name) = &xml.name {
            self.put("NAME ");
            self.quoted(&identifier(name));
            comma = true;
        }
        if !xml.named_args.is_empty() {
            let forest = xml.op == Op::IsXmlforest;
            if !forest {
                self.put(if comma { ", XMLATTRIBUTES(" } else { "XMLATTRIBUTES(" });
                comma = false;
            }
            for (arg, name) in xml.named_args.iter().zip(&xml.arg_names) {
                self.put(if comma { ", " } else { "" });
                self.expr(arg, true)?;
                self.put(" AS ");
                self.quoted(&identifier(name.as_string().unwrap_or_default()));
                comma = true;
            }
            self.put(if forest { "" } else { ")" });
        }
        if !xml.args.is_empty() {
            self.put(if comma { ", " } else { "" });
            match xml.op {
                Op::IsXmlparse => {
                    self.expr(nth(&xml.args, 0)?, true)?;
                    let keep = match nth(&xml.args, 1)? {
                        Node::Const(value) => value.constvalue.as_ref(),
                        other => {
                            return internal(format!("unrecognized node type: {}", other.tag()));
                        }
                    };
                    let keep = keep.map(|v| v.as_bool()).transpose()?.unwrap_or(false);
                    self.put(if keep { " PRESERVE WHITESPACE" } else { " STRIP WHITESPACE" });
                }
                Op::IsXmlroot => self.xml_root(&xml.args)?,
                _ => self.list(&xml.args, true)?,
            }
        }
        if xml.op == Op::IsXmlserialize {
            let name = format_type(self.s, xml.type_, Some(xml.typmod), false)?;
            self.put(&format!(" AS {name}"));
            self.put(if xml.indent { " INDENT" } else { " NO INDENT" });
        }
        self.put(")");
        Ok(())
    }

    fn xml_root(&mut self, args: &'q [Node]) -> SqlResult<()> {
        self.expr(nth(args, 0)?, true)?;
        self.put(", VERSION ");
        match nth(args, 1)? {
            Node::Const(version) if version.constvalue.is_none() => self.put("NO VALUE"),
            version => self.expr(version, false)?,
        }
        let Node::Const(standalone) = nth(args, 2)? else {
            return internal("whether a document is standalone is not a constant");
        };
        let standalone = standalone.constvalue.as_ref().map(|v| v.as_i32()).transpose()?;
        self.put(match standalone {
            Some(XML_STANDALONE_YES) => ", STANDALONE YES",
            Some(XML_STANDALONE_NO) => ", STANDALONE NO",
            Some(XML_STANDALONE_NO_VALUE) => ", STANDALONE NO VALUE",
            _ => "",
        });
        Ok(())
    }

    /// `get_xmltable`.
    pub fn xml_table(&mut self, of: &'q TableFunc, implicit: bool) -> SqlResult<()> {
        self.put("XMLTABLE(");
        if !of.ns_uris.is_empty() {
            self.put("XMLNAMESPACES (");
            for (place, (uri, name)) in of.ns_uris.iter().zip(&of.ns_names).enumerate() {
                self.put(if place > 0 { ", " } else { "" });
                match name.as_string() {
                    Some(name) => {
                        self.expr(uri, implicit)?;
                        self.put(" AS ");
                        self.quoted(name);
                    }
                    None => {
                        self.put("DEFAULT ");
                        self.expr(uri, implicit)?;
                    }
                }
            }
            self.put("), ");
        }
        self.put("(");
        self.maybe(&of.rowexpr, implicit)?;
        self.put(") PASSING (");
        self.maybe(&of.docexpr, implicit)?;
        self.put(")");
        let count = if of.colexprs.is_empty() { 0 } else { of.colnames.len() };
        for place in 0..count {
            self.put(if place == 0 { " COLUMNS " } else { ", " });
            self.quoted(of.colnames[place].as_string().unwrap_or_default());
            if usize::try_from(of.ordinalitycol) == Ok(place) {
                self.put(" FOR ORDINALITY");
                continue;
            }
            let oid = oid_of(nth(&of.coltypes, place)?)?;
            let modifier = modifier_of(nth(&of.coltypmods, place)?)?;
            let name = format_type(self.s, oid, Some(modifier), false)?;
            self.put(&format!(" {name}"));
            let parts = [(" DEFAULT (", &of.coldefexprs), (" PATH (", &of.colexprs)];
            for (word, list) in parts {
                if let Some(expr) = list.get(place).filter(|e| !matches!(e, Node::Null)) {
                    self.put(word);
                    self.expr(expr, implicit)?;
                    self.put(")");
                }
            }
            self.put(if of.notnulls.contains(place) { " NOT NULL" } else { "" });
        }
        self.put(")");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::identifier;

    #[test]
    fn a_name_of_xml_gives_back_the_identifier_it_was() {
        // `select xmlelement(name "a b")` keeps `a_x0020_b`, and the view shows `"a b"`.
        for (name, expected) in [
            ("a_x0020_b", "a b"),
            ("_x005F_x0020_", "_x0020_"),
            ("a_x00_", "a_x00_"),
            ("_xD800_é_x", "_xD800_é_x"),
            ("", ""),
        ] {
            assert_eq!(identifier(name), expected);
        }
    }
}
