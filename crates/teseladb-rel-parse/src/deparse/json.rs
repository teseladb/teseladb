//! Translated from the JSON of utils/adt/ruleutils.c of the reference (see NOTICE): the constructors and the queries of
//! JSON, and `JSON_TABLE`.

use teseladb_rel_catalog::lsyscache::{format_type, get_type_category_preferred};
use teseladb_rel_core::SqlResult;
use teseladb_rel_core::ids::pg_type::{BOOLOID, JSONBOID, TYPCATEGORY_STRING};
use teseladb_rel_nodes::{
    JsonBehavior, JsonBehaviorType as Behavior, JsonConstructorExpr, JsonConstructorType as Ctor,
    JsonEncoding, JsonExpr, JsonExprOp, JsonFormat, JsonFormatType, JsonIsPredicate, JsonReturning,
    JsonTablePath, JsonTablePathScan, JsonValueType, JsonWrapper, Node, TableFunc, TableFuncType,
};

use super::call::JsonCall;
use super::expr::oid_of;
use super::writer::{INDENT_VAR, Writer, internal, nth, part};

pub(super) fn modifier_of(node: &Node) -> SqlResult<i32> {
    match node {
        Node::IntItem(modifier) => Ok(*modifier),
        other => internal(format!("unrecognized node type: {}", other.tag())),
    }
}

/// How the grammar and the functions call a behavior.
fn behavior_name(behavior: Behavior) -> &'static str {
    match behavior {
        Behavior::JsonBehaviorNull => " NULL",
        Behavior::JsonBehaviorError => " ERROR",
        Behavior::JsonBehaviorEmpty => " EMPTY",
        Behavior::JsonBehaviorTrue => " TRUE",
        Behavior::JsonBehaviorFalse => " FALSE",
        Behavior::JsonBehaviorUnknown => " UNKNOWN",
        Behavior::JsonBehaviorEmptyArray => " EMPTY ARRAY",
        Behavior::JsonBehaviorEmptyObject => " EMPTY OBJECT",
        Behavior::JsonBehaviorDefault => " DEFAULT ",
    }
}

impl<'q> Writer<'q, '_> {
    /// `get_json_format`.
    pub fn json_format(&mut self, format: Option<&JsonFormat>) {
        let Some(format) = format else { return };
        self.put(match format.format_type {
            JsonFormatType::JsFormatDefault => return,
            JsonFormatType::JsFormatJson => " FORMAT JSON",
            JsonFormatType::JsFormatJsonb => " FORMAT JSONB",
        });
        self.put(match format.encoding {
            JsonEncoding::JsEncDefault => "",
            JsonEncoding::JsEncUtf8 => " ENCODING UTF8",
            JsonEncoding::JsEncUtf16 => " ENCODING UTF16",
            JsonEncoding::JsEncUtf32 => " ENCODING UTF32",
        });
    }

    /// `get_json_returning`.
    fn json_returning(
        &mut self,
        returning: &JsonReturning,
        json_by_default: bool,
    ) -> SqlResult<()> {
        if !returning.typid.is_valid() {
            return Ok(());
        }
        let name = format_type(self.s, returning.typid, Some(returning.typmod), false)?;
        self.put(&format!(" RETURNING {name}"));
        let own = match returning.typid {
            JSONBOID => JsonFormatType::JsFormatJsonb,
            _ => JsonFormatType::JsFormatJson,
        };
        let format = returning.format.as_deref();
        if !json_by_default || format.is_none_or(|format| format.format_type != own) {
            self.json_format(format);
        }
        Ok(())
    }

    /// `get_json_constructor`.
    pub fn json_constructor(&mut self, of: &'q JsonConstructorExpr) -> SqlResult<()> {
        let name = match of.type_ {
            Ctor::JsctorJsonObjectagg => return self.json_aggregate(of, "JSON_OBJECTAGG", true),
            Ctor::JsctorJsonArrayagg => return self.json_aggregate(of, "JSON_ARRAYAGG", false),
            Ctor::JsctorJsonArrayQuery => {
                let Some(Node::Query(query)) = &of.orig_query else {
                    return internal("the query of an array of JSON is missing");
                };
                self.put("JSON_ARRAY(");
                self.subquery(query, None, false)?;
                self.json_format(of.format.as_deref());
                self.json_options(of)?;
                self.put(")");
                return Ok(());
            }
            Ctor::JsctorJsonObject => "JSON_OBJECT(",
            Ctor::JsctorJsonArray => "JSON_ARRAY(",
            Ctor::JsctorJsonParse => "JSON(",
            Ctor::JsctorJsonScalar => "JSON_SCALAR(",
            Ctor::JsctorJsonSerialize => "JSON_SERIALIZE(",
        };
        self.put(name);
        let pairs = of.type_ == Ctor::JsctorJsonObject;
        for (place, arg) in of.args.iter().enumerate() {
            if place > 0 {
                self.put(if pairs && place % 2 != 0 { " : " } else { ", " });
            }
            self.expr(arg, true)?;
        }
        self.json_options(of)?;
        self.put(")");
        Ok(())
    }

    /// `get_json_constructor_options`.
    fn json_options(&mut self, of: &JsonConstructorExpr) -> SqlResult<()> {
        let object = matches!(of.type_, Ctor::JsctorJsonObject | Ctor::JsctorJsonObjectagg);
        let array = matches!(of.type_, Ctor::JsctorJsonArray | Ctor::JsctorJsonArrayagg);
        if of.absent_on_null && object {
            self.put(" ABSENT ON NULL");
        } else if !of.absent_on_null && array {
            self.put(" NULL ON NULL");
        }
        if of.unique {
            self.put(" WITH UNIQUE KEYS");
        }
        // `JSON()` and `JSON_SCALAR()` have no `RETURNING`.
        match &of.returning {
            Some(returning)
                if !matches!(of.type_, Ctor::JsctorJsonParse | Ctor::JsctorJsonScalar) =>
            {
                self.json_returning(returning, true)
            }
            _ => Ok(()),
        }
    }

    /// `get_json_agg_constructor`.
    fn json_aggregate(
        &mut self,
        of: &'q JsonConstructorExpr,
        name: &str,
        is_object: bool,
    ) -> SqlResult<()> {
        let options = self.apart(|w| w.json_options(of))?;
        let json = JsonCall { name, options: &options, is_object };
        let write = |w: &mut Self, node: &'q Node| match node {
            Node::Aggref(call) => w.aggregate_as(call, call, Some(json)),
            Node::WindowFunc(call) => w.window_call(call, Some(json)),
            other => internal(format!(
                "invalid JsonConstructorExpr underlying node type: {}",
                other.tag()
            )),
        };
        match part(&of.func)? {
            // In a plan the aggregate can be of another one.
            node @ Node::Var(_) => self.resolve(node, &mut |w, node| match node {
                Node::Aggref(_) | Node::WindowFunc(_) => write(w, node),
                _ => {
                    internal("JSON aggregate constructor does not point to an Aggref or WindowFunc")
                }
            }),
            node => write(self, node),
        }
    }

    pub fn is_json(&mut self, node: &'q Node, is: &'q JsonIsPredicate) -> SqlResult<()> {
        self.inner(part(&is.expr)?, true, node)?;
        self.put(" IS JSON");
        self.put(match is.item_type {
            JsonValueType::JsTypeAny => "",
            JsonValueType::JsTypeScalar => " SCALAR",
            JsonValueType::JsTypeArray => " ARRAY",
            JsonValueType::JsTypeObject => " OBJECT",
        });
        self.put(if is.unique_keys { " WITH UNIQUE KEYS" } else { "" });
        Ok(())
    }

    /// `get_json_path_spec`.
    fn json_path(&mut self, path: &'q Node, implicit: bool) -> SqlResult<()> {
        match path {
            Node::Const(value) => self.constant(value, -1),
            path => self.expr(path, implicit),
        }
    }

    pub fn json_expr(&mut self, of: &'q JsonExpr, implicit: bool) -> SqlResult<()> {
        let is_exists = of.op == JsonExprOp::JsonExistsOp;
        self.put(match of.op {
            JsonExprOp::JsonExistsOp => "JSON_EXISTS(",
            JsonExprOp::JsonQueryOp => "JSON_QUERY(",
            JsonExprOp::JsonValueOp => "JSON_VALUE(",
            JsonExprOp::JsonTableOp => return internal("unrecognized JsonExpr op: 3"),
        });
        self.maybe(&of.formatted_expr, implicit)?;
        self.put(", ");
        self.json_path(part(&of.path_spec)?, implicit)?;
        for (place, (name, value)) in of.passing_names.iter().zip(&of.passing_values).enumerate() {
            self.put(if place == 0 { " PASSING " } else { ", " });
            self.expr(value, implicit)?;
            self.put(" AS ");
            self.quoted(name.as_string().unwrap_or_default());
        }
        if let Some(returning) = &of.returning
            && (!is_exists || returning.typid != BOOLOID)
        {
            self.json_returning(returning, of.op == JsonExprOp::JsonQueryOp)?;
        }
        self.json_behaviors(of)?;
        self.put(")");
        Ok(())
    }

    /// `get_json_expr_options`.
    fn json_behaviors(&mut self, of: &'q JsonExpr) -> SqlResult<()> {
        if of.op == JsonExprOp::JsonQueryOp {
            self.put(match of.wrapper {
                JsonWrapper::JswConditional => " WITH CONDITIONAL WRAPPER",
                JsonWrapper::JswUnconditional => " WITH UNCONDITIONAL WRAPPER",
                JsonWrapper::JswNone | JsonWrapper::JswUnspec => " WITHOUT WRAPPER",
            });
            self.put(if of.omit_quotes { " OMIT QUOTES" } else { " KEEP QUOTES" });
        }
        let usual = match of.op {
            JsonExprOp::JsonExistsOp => Behavior::JsonBehaviorFalse,
            _ => Behavior::JsonBehaviorNull,
        };
        for (behavior, on) in [(&of.on_empty, "EMPTY"), (&of.on_error, "ERROR")] {
            if let Some(behavior) = behavior.as_deref().filter(|b| b.btype != usual) {
                self.json_behavior(behavior, on)?;
            }
        }
        Ok(())
    }

    fn json_behavior(&mut self, behavior: &'q JsonBehavior, on: &str) -> SqlResult<()> {
        self.put(behavior_name(behavior.btype));
        if behavior.btype == Behavior::JsonBehaviorDefault {
            self.maybe(&behavior.expr, false)?;
        }
        self.put(&format!(" ON {on}"));
        Ok(())
    }

    /// `get_tablefunc`.
    pub fn table_function(&mut self, of: &'q TableFunc, implicit: bool) -> SqlResult<()> {
        match of.functype {
            TableFuncType::TftXmltable => self.xml_table(of, implicit),
            TableFuncType::TftJsonTable => self.json_table(of, implicit),
        }
    }

    /// Puts what goes inside further in.
    fn deeper(&mut self, by: i32) {
        if self.at.flags.indent {
            self.at.indent += by;
        }
    }

    fn json_table(&mut self, of: &'q TableFunc, implicit: bool) -> SqlResult<()> {
        let (Some(Node::JsonExpr(json)), Some(Node::JsonTablePathScan(root))) =
            (&of.docexpr, &of.plan)
        else {
            return internal("JSON_TABLE is not analyzed");
        };
        self.put("JSON_TABLE(");
        self.deeper(INDENT_VAR);
        self.keyword("", 0, 0, 0);
        self.maybe(&json.formatted_expr, implicit)?;
        self.put(", ");
        self.json_table_path(root)?;
        if !json.passing_values.is_empty() {
            self.put(" ");
            self.keyword("PASSING ", 0, 0, 0);
            self.deeper(INDENT_VAR);
            let all = json.passing_names.iter().zip(&json.passing_values);
            for (place, (name, value)) in all.enumerate() {
                self.put(if place > 0 { ", " } else { "" });
                self.keyword("", 0, 0, 0);
                self.expr(value, false)?;
                self.put(" AS ");
                self.quoted(name.as_string().unwrap_or_default());
            }
            self.deeper(-INDENT_VAR);
        }
        self.json_table_columns(of, root, implicit)?;
        if let Some(behavior) = &json.on_error
            && behavior.btype != Behavior::JsonBehaviorEmptyArray
        {
            self.json_behavior(behavior, "ERROR")?;
        }
        self.deeper(-INDENT_VAR);
        self.keyword(")", 0, 0, 0);
        Ok(())
    }

    fn json_table_path(&mut self, scan: &'q JsonTablePathScan) -> SqlResult<()> {
        let Some(JsonTablePath { value: Some(value), name }) = scan.path.as_deref() else {
            return internal("a path of JSON_TABLE is missing");
        };
        self.constant(value, -1)?;
        self.put(" AS ");
        self.quoted(name.as_deref().unwrap_or_default());
        Ok(())
    }

    /// `get_json_table_nested_columns`.
    fn json_table_nested(
        &mut self,
        of: &'q TableFunc,
        plan: &'q Node,
        implicit: bool,
        comma: bool,
    ) -> SqlResult<()> {
        self.s.check_stack()?;
        match plan {
            Node::JsonTablePathScan(scan) => {
                self.put(if comma { ", " } else { " " });
                self.keyword("NESTED PATH ", 0, 0, 0);
                self.json_table_path(scan)?;
                self.json_table_columns(of, scan, implicit)
            }
            Node::JsonTableSiblingJoin(join) => {
                self.json_table_nested(of, part(&join.lplan)?, implicit, comma)?;
                self.json_table_nested(of, part(&join.rplan)?, implicit, true)
            }
            other => internal(format!("unrecognized node type: {}", other.tag())),
        }
    }

    fn json_table_columns(
        &mut self,
        of: &'q TableFunc,
        scan: &'q JsonTablePathScan,
        implicit: bool,
    ) -> SqlResult<()> {
        self.put(" ");
        self.keyword("COLUMNS (", 0, 0, 0);
        self.deeper(INDENT_VAR);
        // Those of this path are together; without columns the first is negative.
        let first = usize::try_from(scan.col_min).ok();
        let last = usize::try_from(scan.col_max).unwrap_or(0);
        for place in first.map_or(0..0, |first| first..of.colnames.len().min(last + 1)) {
            if Some(place) != first {
                self.put(", ");
            }
            self.keyword("", 0, 0, 0);
            self.quoted(of.colnames[place].as_string().unwrap_or_default());
            let column = match of.colvalexprs.get(place) {
                Some(Node::JsonExpr(column)) => column,
                _ => {
                    self.put(" FOR ORDINALITY");
                    continue;
                }
            };
            let oid = oid_of(nth(&of.coltypes, place)?)?;
            let modifier = modifier_of(nth(&of.coltypmods, place)?)?;
            let name = format_type(self.s, oid, Some(modifier), false)?;
            self.put(&format!(" {name}"));
            if column.op == JsonExprOp::JsonExistsOp {
                self.put(" EXISTS");
            } else if column.op == JsonExprOp::JsonQueryOp
                && get_type_category_preferred(self.s, oid)?.0 == TYPCATEGORY_STRING
            {
                // A column of JSON, or of a type with columns, is a query without saying it; a text is not.
                let format = column.format.as_ref().map(|format| format.format_type);
                let is_jsonb = format == Some(JsonFormatType::JsFormatJsonb);
                self.put(if is_jsonb { " FORMAT JSONB" } else { " FORMAT JSON" });
            }
            self.put(" PATH ");
            self.json_path(part(&column.path_spec)?, implicit)?;
            self.json_behaviors(column)?;
        }
        if let Some(child) = &scan.child {
            self.json_table_nested(of, child, implicit, scan.col_min >= 0)?;
        }
        self.deeper(-INDENT_VAR);
        self.keyword(")", 0, 0, 0);
        Ok(())
    }
}
