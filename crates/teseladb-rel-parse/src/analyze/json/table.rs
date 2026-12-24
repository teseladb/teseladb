//! Translated from parser/parse_jsontable.c of the reference (see NOTICE): `JSON_TABLE`.

use teseladb_rel_catalog::lsyscache::{get_base_type, get_element_type, get_typtype};
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::ids::pg_type::{TYPTYPE_COMPOSITE, TYPTYPE_DOMAIN};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::{describe, expr_type};
use teseladb_rel_nodes::{
    A_Const, CaseTestExpr, JsonBehaviorType, JsonExprOp, JsonFormatType, JsonFuncExpr, JsonOutput,
    JsonQuotes, JsonReturning, JsonTable, JsonTableColumn, JsonTableColumnType, JsonTablePath,
    JsonTablePathScan, JsonTablePathSpec, JsonTableSiblingJoin, JsonValueExpr, JsonWrapper, Node,
    TableFunc, TableFuncType,
};

use super::{json_format, typed_const};
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::expr::transform_expr;
use crate::analyze::kind::ExprKind;
use crate::analyze::relation::add_table_function;
use crate::analyze::state::{NsItem, ParseState};
use crate::analyze::type_name::typename_type_id_and_mod;
use crate::analyze::walk::contain_vars_of_level;

/// The table in course.
struct Table {
    made: TableFunc,
    /// The names of its columns and of its paths.
    names: Vec<String>,
    /// The number of the next path without a name.
    next_path: usize,
    /// The type of the value it reads.
    item: Oid,
    passing: Vec<Node>,
    error_on_error: bool,
}

fn missing() -> SqlError {
    SqlError::internal("JSON_TABLE lacks a part")
}

fn column_of(node: Node) -> SqlResult<JsonTableColumn> {
    match node {
        Node::JsonTableColumn(column) => Ok(*column),
        _ => Err(SqlError::internal("a column of JSON_TABLE is not one")),
    }
}

/// The text of a path as it was written.
fn path_text(path: &JsonTablePathSpec) -> SqlResult<&str> {
    match &path.string {
        Some(Node::A_Const(path)) => path.val.as_string().ok_or_else(missing),
        _ => Err(missing()),
    }
}

impl Table {
    fn path_name(&mut self) -> String {
        let name = format!("json_table_path_{}", self.next_path);
        self.next_path += 1;
        self.names.push(name.clone());
        name
    }

    fn check_names(&mut self, p: &ParseState<'_>, columns: &[Node]) -> SqlResult<()> {
        for column in columns {
            let Node::JsonTableColumn(column) = column else { return Err(missing()) };
            let is_nested = column.coltype == JsonTableColumnType::JtcNested;
            let path = column.pathspec.as_ref();
            let (name, location) = match path.filter(|_| is_nested) {
                Some(path) => (&path.name, path.name_location),
                None => (&column.name, column.location),
            };
            if let Some(name) = name {
                if self.names.contains(name) {
                    let message = format!("duplicate JSON_TABLE column or path name: {name}");
                    return Err(p.error(states::DUPLICATE_ALIAS, message, location));
                }
                self.names.push(name.clone());
            }
            if is_nested {
                self.check_names(p, &column.columns)?;
            }
        }
        Ok(())
    }

    /// The analysis of a value of the table.
    fn value(
        &self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        value: JsonFuncExpr,
    ) -> SqlResult<Node> {
        let mut value = transform_expr(s, p, value.into(), ExprKind::FromFunction)?;
        assign_expr_collations(s, p, &mut value)?;
        Ok(value)
    }

    /// Adds the columns of a path, and gives what reads them.
    fn columns(
        &mut self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        columns: Vec<Node>,
        path: &JsonTablePathSpec,
    ) -> SqlResult<Node> {
        s.check_stack()?;
        let first = self.made.colvalexprs.len();
        let mut nested = Vec::new();
        let mut has_ordinality = false;
        for column in columns {
            let mut column = column_of(column)?;
            if column.coltype == JsonTableColumnType::JtcNested {
                nested.push(column);
                continue;
            }
            self.made.colnames.push(Node::String(column.name.clone().unwrap_or_default()));
            let (oid, typmod, collation, value) =
                if column.coltype == JsonTableColumnType::JtcForOrdinality {
                    if has_ordinality {
                        let message = "only one FOR ORDINALITY column is allowed";
                        return Err(p.error(states::SYNTAX_ERROR, message, column.location));
                    }
                    has_ordinality = true;
                    (t::INT4OID, -1, Oid::INVALID, Node::Null)
                } else {
                    if column.coltype == JsonTableColumnType::JtcRegular {
                        let name = column.type_name.as_ref().ok_or_else(missing)?;
                        let (oid, _) = typename_type_id_and_mod(s, name, p.text)?;
                        if holds_json(s, oid)?
                            || column.quotes != JsonQuotes::JsQuotesUnspec
                            || column.wrapper != JsonWrapper::JswUnspec
                        {
                            column.coltype = JsonTableColumnType::JtcFormatted;
                        }
                    }
                    let value = column_query(column, self.item, self.passing.clone());
                    let value = self.value(s, p, value)?;
                    let is = describe(s, &value)?;
                    (is.oid, is.modifier, is.collation, value)
                };
            self.made.coltypes.push(Node::OidItem(oid));
            self.made.coltypmods.push(Node::IntItem(typmod));
            self.made.colcollations.push(Node::OidItem(collation));
            self.made.colvalexprs.push(value);
        }
        let end = self.made.colvalexprs.len();
        let (col_min, col_max) =
            if end == first { (-1, -1) } else { (first as i32, end as i32 - 1) };
        let child = self.nested(s, p, nested)?;
        let value = typed_const(s, t::JSONPATHOID, -1, path_text(path)?)?;
        let scan = JsonTablePathScan {
            path: Some(Box::new(JsonTablePath {
                value: Some(Box::new(value)),
                name: path.name.clone(),
            })),
            error_on_error: self.error_on_error,
            child,
            col_min,
            col_max,
            ..JsonTablePathScan::default()
        };
        Ok(scan.into())
    }

    /// The paths inside another, each joined to those before it.
    fn nested(
        &mut self,
        s: &mut Session,
        p: &mut ParseState<'_>,
        nested: Vec<JsonTableColumn>,
    ) -> SqlResult<Option<Node>> {
        let mut plan = None;
        for column in nested {
            let mut path = column.pathspec.ok_or_else(missing)?;
            if path.name.is_none() {
                path.name = Some(self.path_name());
            }
            let next = self.columns(s, p, column.columns, &path)?;
            plan = Some(match plan {
                None => next,
                Some(before) => JsonTableSiblingJoin {
                    lplan: Some(before),
                    rplan: Some(next),
                    ..JsonTableSiblingJoin::default()
                }
                .into(),
            });
        }
        Ok(plan)
    }
}

/// Whether the values of a type are read as JSON and not as a scalar.
fn holds_json(s: &mut Session, oid: Oid) -> SqlResult<bool> {
    if [t::JSONOID, t::JSONBOID, t::RECORDOID].contains(&oid)
        || get_element_type(s, oid)?.is_valid()
    {
        return Ok(true);
    }
    match get_typtype(s, oid)? {
        TYPTYPE_COMPOSITE => Ok(true),
        TYPTYPE_DOMAIN => {
            let base = get_base_type(s, oid)?;
            holds_json(s, base)
        }
        _ => Ok(false),
    }
}

/// Writes a text as a string of JSON.
fn write_quoted(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The query a column is.
fn column_query(column: JsonTableColumn, item: Oid, passing: Vec<Node>) -> JsonFuncExpr {
    let op = match column.coltype {
        JsonTableColumnType::JtcRegular => JsonExprOp::JsonValueOp,
        JsonTableColumnType::JtcExists => JsonExprOp::JsonExistsOp,
        _ => JsonExprOp::JsonQueryOp,
    };
    let pathspec = match column.pathspec {
        Some(path) => path.string,
        None => {
            let mut path = "$.".to_owned();
            write_quoted(&mut path, column.name.as_deref().unwrap_or_default());
            let val = Node::String(path);
            Some(A_Const { val, isnull: false, location: -1 }.into())
        }
    };
    let item = CaseTestExpr { type_id: item, type_mod: -1, collation: Oid::INVALID };
    let item = JsonValueExpr {
        raw_expr: Some(item.into()),
        formatted_expr: None,
        format: Some(Box::new(json_format(JsonFormatType::JsFormatDefault))),
    };
    let returning = JsonReturning { format: column.format, ..JsonReturning::default() };
    let output = JsonOutput { type_name: column.type_name, returning: Some(Box::new(returning)) };
    JsonFuncExpr {
        op,
        column_name: column.name,
        context_item: Some(Box::new(item)),
        pathspec,
        passing,
        output: Some(Box::new(output)),
        on_empty: column.on_empty,
        on_error: column.on_error,
        wrapper: column.wrapper,
        quotes: column.quotes,
        location: column.location,
    }
}

pub(in crate::analyze) fn transform_json_table(
    s: &mut Session,
    p: &mut ParseState<'_>,
    table: JsonTable,
) -> SqlResult<NsItem> {
    let on_error = table.on_error.as_ref();
    let allowed = [
        JsonBehaviorType::JsonBehaviorError,
        JsonBehaviorType::JsonBehaviorEmpty,
        JsonBehaviorType::JsonBehaviorEmptyArray,
    ];
    if let Some(behavior) = on_error.filter(|b| !allowed.contains(&b.btype)) {
        let detail = "Only EMPTY [ ARRAY ] or ERROR is allowed in the top-level ON ERROR clause.";
        let message = "invalid ON ERROR behavior";
        return Err(p.error(states::SYNTAX_ERROR, message, behavior.location).detail(detail));
    }
    let error_on_error = on_error.is_some_and(|b| b.btype == JsonBehaviorType::JsonBehaviorError);
    let mut path = table.pathspec.ok_or_else(missing)?;
    let mut course = Table {
        made: TableFunc {
            functype: TableFuncType::TftJsonTable,
            ordinalitycol: -1,
            location: table.location,
            ..TableFunc::default()
        },
        names: Vec::new(),
        next_path: 0,
        item: Oid::INVALID,
        passing: table.passing,
        error_on_error,
    };
    match &path.name {
        Some(name) => course.names.push(name.clone()),
        None => path.name = Some(course.path_name()),
    }
    course.check_names(p, &table.columns)?;
    p.top.lateral_active = true;
    let read = JsonFuncExpr {
        op: JsonExprOp::JsonTableOp,
        context_item: table.context_item,
        pathspec: path.string.clone(),
        passing: course.passing.clone(),
        on_error: table.on_error,
        location: table.location,
        ..JsonFuncExpr::default()
    };
    let read = course.value(s, p, read)?;
    course.item = expr_type(s, &read)?;
    if let Node::JsonExpr(read) = &read {
        course.made.passingvalexprs.clone_from(&read.passing_values);
    }
    course.made.docexpr = Some(read);
    course.made.plan = Some(course.columns(s, p, table.columns, &path)?);
    p.top.lateral_active = false;
    let made = Node::from(course.made);
    let lateral = table.lateral || contain_vars_of_level(&made, 0);
    let Node::TableFunc(made) = made else { return Err(missing()) };
    add_table_function(p, *made, table.alias.map(|a| *a), lateral, true)
}
