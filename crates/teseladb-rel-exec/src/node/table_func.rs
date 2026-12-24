//! `XMLTABLE` and `JSON_TABLE`. Translated from executor/nodeTableFuncscan.c and from the plans of `JSON_TABLE` in
//! utils/adt/jsonpath_exec.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{
    Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, functions, states,
};
use teseladb_rel_nodes::instrument::{Detail, Facts};
use teseladb_rel_nodes::{
    Bitmapset, JsonExpr, JsonTablePathScan, JsonWrapper, Node, TableFunc, TableFuncScan,
    TableFuncType,
};

use super::ExecNode;
use super::function::described;
use super::scan::{Rows, ScanNode};
use crate::expr::{Context, Env, Program};
use crate::lookup::{Site, call_unlisted};
use crate::rows::RowStore;
use crate::rows::step;
use crate::state::{EState, Slot};
use crate::typing::{describe, need};

fn is_null(message: impl Into<String>) -> SqlError {
    SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message)
}

/// The function that reads a type from its text, with the type of the elements it takes.
struct Input {
    site: Site,
    parameter: Oid,
}

/// What `XMLTABLE` needs besides the document.
struct Xml {
    uris: Vec<Program>,
    names: Vec<Option<String>>,
    row_filter: Program,
    /// The path of each column; one that says none is its name.
    filters: Vec<Option<Program>>,
    inputs: Vec<Input>,
}

/// A variable of the paths of `JSON_TABLE`.
struct Variable {
    name: String,
    of: (Oid, i32),
    program: Program,
}

struct Json {
    variables: Vec<Variable>,
    /// The value of each column from the item of its path; without one it is the number of the item.
    values: Vec<Option<Program>>,
    plan: JsonPlan,
}

enum Kind {
    Xml(Xml),
    Json(Json),
}

struct TableFuncRows {
    document: Program,
    kind: Kind,
    desc: Rc<TupleDesc>,
    ordinality: Option<usize>,
    defaults: Vec<Option<Program>>,
    not_null: Bitmapset,
    rows: Option<RowStore>,
    at: usize,
}

fn programs(s: &mut Session, env: &Env<'_>, list: &[Node]) -> SqlResult<Vec<Option<Program>>> {
    list.iter()
        .map(|n| match n {
            Node::Null => Ok(None),
            n => Program::new(s, env, n).map(Some),
        })
        .collect()
}

impl Xml {
    fn new(s: &mut Session, env: &Env<'_>, n: &TableFunc, desc: &TupleDesc) -> SqlResult<Xml> {
        let mut inputs = Vec::with_capacity(desc.len());
        for column in &desc.attributes {
            let info = s.type_info(column.type_oid)?;
            let parameter = if info.element.is_valid() { info.element } else { column.type_oid };
            inputs.push(Input { site: Site::new(s, info.io[0], Oid::INVALID)?, parameter });
        }
        Ok(Xml {
            uris: n.ns_uris.iter().map(|u| Program::new(s, env, u)).collect::<SqlResult<_>>()?,
            names: n.ns_names.iter().map(|n| n.as_string().map(str::to_owned)).collect(),
            row_filter: Program::new(s, env, need(n.rowexpr.as_ref())?)?,
            filters: programs(s, env, &n.colexprs)?,
            inputs,
        })
    }

    /// The texts of the columns of each row. They come from a function of the types.
    fn rows(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        document: Datum,
        desc: &Rc<TupleDesc>,
        ordinality: Option<usize>,
    ) -> SqlResult<Vec<Row>> {
        let mut spaces = Vec::with_capacity(self.uris.len() * 2);
        for (uri, name) in self.uris.iter_mut().zip(&self.names) {
            let uri = uri.eval(s, cx)?;
            if uri.is_none() {
                return Err(is_null("namespace URI must not be null"));
            }
            spaces.extend([name.as_deref().map(Datum::text), uri]);
        }
        let filter = self.row_filter.eval(s, cx)?;
        if filter.is_none() {
            return Err(is_null("row filter expression must not be null"));
        }
        let mut args = vec![Some(document), filter, Some((self.uris.len() as i32).into())];
        let mut types = vec![t::XMLOID, t::TEXTOID, t::INT4OID];
        types.extend(spaces.iter().map(|_| t::TEXTOID));
        args.extend(spaces);
        for (i, column) in desc.attributes.iter().enumerate() {
            let filter = match self.filters.get_mut(i).and_then(Option::as_mut) {
                _ if ordinality == Some(i) => None,
                None => Some(Datum::text(&column.name)),
                Some(filter) => {
                    let value = filter.eval(s, cx)?;
                    if value.is_none() {
                        let detail = format!("Filter for column \"{}\" is null.", column.name);
                        return Err(
                            is_null("column filter expression must not be null").detail(detail)
                        );
                    }
                    value
                }
            };
            args.extend([filter, Some(column.type_oid.into())]);
            types.extend([t::TEXTOID, t::OIDOID]);
        }
        let (_, called) = call_unlisted(s, "xmltable", types, t::RECORDOID, &args, false)?;
        Ok(called.set.rows.unwrap_or_default())
    }

    /// The value of a column from its text.
    fn value(
        &mut self,
        s: &mut Session,
        column: usize,
        text: Option<Datum>,
        modifier: i32,
    ) -> SqlResult<Option<Datum>> {
        let Some(text) = text else { return Ok(None) };
        let input = &mut self.inputs[column];
        input.site.call(s, &[Some(text), Some(input.parameter.into()), Some(modifier.into())])
    }
}

/// The variables of the paths, as the functions of the types take them, and their types.
type Passed = (Vec<Option<Datum>>, Vec<Oid>);

/// The rows of a path of `JSON_TABLE`, with those of the paths inside of it.
struct JsonPath {
    path: Datum,
    fails: bool,
    columns: std::ops::RangeInclusive<i32>,
    nested: Option<Box<JsonPlan>>,
    items: std::vec::IntoIter<Datum>,
    current: Option<Datum>,
    ordinal: i32,
}

enum JsonPlan {
    Path(JsonPath),
    /// The rows of one and then those of the other.
    Siblings(Box<JsonPlan>, Box<JsonPlan>),
}

impl JsonPlan {
    fn new(s: &mut Session, node: &Node) -> SqlResult<JsonPlan> {
        s.check_stack()?;
        match node {
            Node::JsonTablePathScan(scan) => JsonPath::new(s, scan).map(JsonPlan::Path),
            Node::JsonTableSiblingJoin(join) => Ok(JsonPlan::Siblings(
                Box::new(JsonPlan::new(s, need(join.lplan.as_ref())?)?),
                Box::new(JsonPlan::new(s, need(join.rplan.as_ref())?)?),
            )),
            other => Err(SqlError::internal(format!("invalid JsonTablePlan {}", other.tag()))),
        }
    }

    fn next(&mut self, s: &mut Session, passed: &Passed) -> SqlResult<bool> {
        match self {
            JsonPlan::Path(path) => path.next(s, passed),
            JsonPlan::Siblings(left, right) => Ok(left.next(s, passed)? || right.next(s, passed)?),
        }
    }

    /// Starts again on the item of the path it is inside of.
    fn reset(&mut self, s: &mut Session, item: &Datum, passed: &Passed) -> SqlResult<()> {
        match self {
            JsonPlan::Path(path) => path.reset(s, item, passed),
            JsonPlan::Siblings(left, right) => {
                left.reset(s, item, passed)?;
                right.reset(s, item, passed)
            }
        }
    }

    /// The path a column belongs to.
    fn path_of(&self, column: i32) -> Option<&JsonPath> {
        match self {
            JsonPlan::Path(path) if path.columns.contains(&column) => Some(path),
            JsonPlan::Path(path) => path.nested.as_ref()?.path_of(column),
            JsonPlan::Siblings(left, right) => {
                left.path_of(column).or_else(|| right.path_of(column))
            }
        }
    }
}

impl JsonPath {
    fn new(s: &mut Session, scan: &JsonTablePathScan) -> SqlResult<JsonPath> {
        let path = scan.path.as_ref().and_then(|p| p.value.as_ref()?.constvalue.clone());
        // A path without columns of its own has -1 in both ends.
        let columns = scan.col_min..=scan.col_max;
        Ok(JsonPath {
            path: path.ok_or_else(|| SqlError::internal("JSON_TABLE has no path"))?,
            fails: scan.error_on_error,
            columns,
            nested: match &scan.child {
                None | Some(Node::Null) => None,
                Some(child) => Some(Box::new(JsonPlan::new(s, child)?)),
            },
            items: Vec::new().into_iter(),
            current: None,
            ordinal: 0,
        })
    }

    fn reset(&mut self, s: &mut Session, item: &Datum, passed: &Passed) -> SqlResult<()> {
        let mut args = vec![
            Some(item.clone()),
            Some(self.path.clone()),
            Some((JsonWrapper::JswUnconditional as i32).into()),
            None,
            Some(1.into()),
        ];
        let mut types = vec![t::JSONBOID, t::JSONPATHOID, t::INT4OID, t::TEXTOID, t::INT4OID];
        args.extend(passed.0.iter().cloned());
        types.extend(&passed.1);
        let (found, called) =
            call_unlisted(s, "JsonPathQuery", types, t::JSONBOID, &args, !self.fails)?;
        let failed = called.soft_error.flatten().is_some();
        let items = match found.filter(|_| !failed && !called.set.done) {
            Some(found) => elements(s, found)?,
            None => Vec::new(),
        };
        (self.items, self.current, self.ordinal) = (items.into_iter(), None, 0);
        Ok(())
    }

    fn next(&mut self, s: &mut Session, passed: &Passed) -> SqlResult<bool> {
        s.check_stack()?;
        if self.current.is_some()
            && let Some(nested) = &mut self.nested
            && nested.next(s, passed)?
        {
            return Ok(true);
        }
        self.current = self.items.next();
        let Some(item) = &self.current else { return Ok(false) };
        self.ordinal += 1;
        if let Some(nested) = &mut self.nested {
            nested.reset(s, item, passed)?;
            // Without a row inside, the columns of the paths inside are null in this one.
            nested.next(s, passed)?;
        }
        Ok(true)
    }
}

/// The elements of an array of `jsonb`.
fn elements(s: &mut Session, array: Datum) -> SqlResult<Vec<Datum>> {
    let mut site = Site::new(s, functions::F_JSONB_ARRAY_ELEMENTS, Oid::INVALID)?;
    let args = [Some(array)];
    let mut items = Vec::new();
    loop {
        site.state.set.done = false;
        let value = site.call(s, &args)?;
        if let Some(rows) = site.state.set.rows.take() {
            return Ok(rows.into_iter().filter_map(|mut row| row.0.pop().flatten()).collect());
        }
        if site.state.set.done {
            return Ok(items);
        }
        items.extend(value);
    }
}

impl Json {
    fn new(s: &mut Session, env: &Env<'_>, n: &TableFunc, doc: &JsonExpr) -> SqlResult<Json> {
        let mut variables = Vec::with_capacity(n.passingvalexprs.len());
        for (value, name) in n.passingvalexprs.iter().zip(&doc.passing_names) {
            let d = describe(s, value)?;
            let (name, of) = (name.as_string().unwrap_or("").to_owned(), (d.oid, d.modifier));
            variables.push(Variable { name, of, program: Program::new(s, env, value)? });
        }
        Ok(Json {
            variables,
            values: programs(s, env, &n.colvalexprs)?,
            plan: JsonPlan::new(s, need(n.plan.as_ref())?)?,
        })
    }

    fn passed(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<Passed> {
        let (mut args, mut types) = (Vec::new(), Vec::new());
        for variable in &mut self.variables {
            let value = variable.program.eval(s, cx)?;
            args.extend([Some(Datum::text(&variable.name)), Some(variable.of.1.into()), value]);
            types.extend([t::TEXTOID, t::INT4OID, variable.of.0]);
        }
        Ok((args, types))
    }

    fn value(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        column: usize,
    ) -> SqlResult<Option<Datum>> {
        let path = self.plan.path_of(column as i32);
        let Some((path, item)) = path.and_then(|p| Some((p, p.current.as_ref()?))) else {
            return Ok(None);
        };
        match self.values.get_mut(column).and_then(Option::as_mut) {
            Some(program) => program.eval(s, &Context { case_value: Some(item), ..*cx }),
            None => Ok(Some(path.ordinal.into())),
        }
    }
}

impl TableFuncRows {
    fn load(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<RowStore> {
        let cx = Context::new(es);
        let mut store = RowStore::default();
        let passed = match &mut self.kind {
            Kind::Json(json) => json.passed(s, &cx)?,
            Kind::Xml(_) => Passed::default(),
        };
        let Some(document) = self.document.eval(s, &cx)? else { return Ok(store) };
        let mut texts = match &mut self.kind {
            Kind::Xml(xml) => xml.rows(s, &cx, document, &self.desc, self.ordinality)?,
            Kind::Json(json) => {
                json.plan.reset(s, &document, &passed)?;
                Vec::new()
            }
        }
        .into_iter();
        let mut ordinal = 0;
        loop {
            s.check()?;
            let mut texts = match &mut self.kind {
                Kind::Xml(_) => match texts.next() {
                    Some(row) => row.0,
                    None => return Ok(store),
                },
                Kind::Json(json) => {
                    if !json.plan.next(s, &passed)? {
                        return Ok(store);
                    }
                    Vec::new()
                }
            };
            ordinal += 1;
            let mut row = Vec::with_capacity(self.desc.len());
            for (i, column) in self.desc.attributes.iter().enumerate() {
                if self.ordinality == Some(i) {
                    row.push(Some(ordinal.into()));
                    continue;
                }
                let mut value = match &mut self.kind {
                    Kind::Xml(xml) => {
                        let text = texts.get_mut(i).and_then(Option::take);
                        xml.value(s, i, text, column.type_mod)?
                    }
                    Kind::Json(json) => json.value(s, &cx, i)?,
                };
                if value.is_none()
                    && let Some(Some(default)) = self.defaults.get_mut(i)
                {
                    value = default.eval(s, &cx)?;
                }
                if value.is_none() && self.not_null.contains(i) {
                    let text = format!("null is not allowed in column \"{}\"", column.name);
                    return Err(is_null(text));
                }
                row.push(value);
            }
            store.push(s, Slot::new(Row(row)))?;
        }
    }
}

impl Rows for TableFuncRows {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        let mut rows = match self.rows.take() {
            Some(rows) => rows,
            None => self.load(s, es)?,
        };
        let row = match step(&mut self.at, rows.len(), direction) {
            Some(at) => rows.get(s, at)?,
            None => None,
        };
        self.rows = Some(rows);
        Ok(row)
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.at = 0;
        if !changed.is_empty() {
            self.rows = None;
        }
        Ok(())
    }

    fn facts(&self) -> Facts {
        let space = self.rows.as_ref().map(RowStore::space).unwrap_or_default();
        Facts { detail: Detail::Storage(space), ..Facts::default() }
    }
}

pub(super) fn table_func(
    s: &mut Session,
    es: &Rc<EState>,
    n: &TableFuncScan,
) -> SqlResult<Box<dyn ExecNode>> {
    let f = n.tablefunc.as_ref();
    let f = f.ok_or_else(|| SqlError::internal("a table function does not say what it is"))?;
    let desc = described(&f.colnames, &f.coltypes, &f.coltypmods, &f.colcollations);
    let desc = Rc::new(desc);
    let env = Env::new(es);
    let document = need(f.docexpr.as_ref())?;
    let (document, kind) = match (f.functype, document) {
        (TableFuncType::TftJsonTable, Node::JsonExpr(json)) => {
            (need(json.formatted_expr.as_ref())?, Kind::Json(Json::new(s, &env, f, json)?))
        }
        (TableFuncType::TftJsonTable, other) => {
            return Err(SqlError::internal(format!("JSON_TABLE reads a {}", other.tag())));
        }
        (TableFuncType::TftXmltable, document) => {
            (document, Kind::Xml(Xml::new(s, &env, f, &desc)?))
        }
    };
    let rows = TableFuncRows {
        document: Program::new(s, &env, document)?,
        kind,
        desc: desc.clone(),
        ordinality: usize::try_from(f.ordinalitycol).ok(),
        defaults: programs(s, &env, &f.coldefexprs)?,
        not_null: f.notnulls.clone(),
        rows: None,
        at: 0,
    };
    Ok(Box::new(ScanNode::new(s, es, &n.scan, desc, rows)?))
}
