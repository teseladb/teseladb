//! Runs the statements the tests read, with the functions and the operators of the catalogs.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_cast, pg_type as t};
use teseladb_rel_core::record::{deform, row_type};
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::subscript::{Subscript, SubscriptCall};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnInfo, FnState, Oid, Row, SqlError, SqlResult, states,
};

use super::parser::{Expr, Statement, TypeName, statement};
use super::{Test, Value, describe};
use crate::support::typcache::binary_coercible;

/// Why a statement gave no rows.
#[derive(Debug)]
pub enum Stop {
    /// The tests cannot run it.
    Unsupported(String),
    /// It failed.
    Failed(SqlError),
}

impl From<SqlError> for Stop {
    fn from(e: SqlError) -> Stop {
        if e.code == states::FEATURE_NOT_SUPPORTED && e.message.ends_with("in this server") {
            return Stop::Unsupported(e.message);
        }
        Stop::Failed(e)
    }
}

pub(super) type Eval<T> = Result<T, Stop>;
pub(super) type Typed = (Oid, Value);

pub(super) fn unsupported<T>(what: impl Into<String>) -> Eval<T> {
    Err(Stop::Unsupported(what.into()))
}

/// What a call gave: a value, or the rows of a set.
pub(super) enum Given {
    One(Typed),
    Rows(Vec<Vec<Typed>>),
}

const NUMBERS: [Oid; 6] =
    [t::INT2OID, t::INT4OID, t::INT8OID, t::NUMERICOID, t::FLOAT4OID, t::FLOAT8OID];

impl Test {
    /// The rows of a statement as text, the columns with a bar between them. The statement can go after `set time zone` with
    /// a zone for it alone.
    pub fn run(&mut self, sql: &str) -> Result<Vec<String>, Stop> {
        let zone =
            sql.trim_start().strip_prefix("set time zone '").and_then(|r| r.split_once("';"));
        let Some((zone, sql)) = zone else { return self.run_one(sql) };
        self.s().guc.set("timezone", zone);
        let done = self.run_one(sql);
        self.s().guc.set("timezone", "GMT");
        done
    }

    fn run_one(&mut self, sql: &str) -> Result<Vec<String>, Stop> {
        self.columns = None;
        let Some(statement) = statement(sql) else { return unsupported("syntax") };
        let rows = match statement {
            Statement::From { call, columns, shown } => self.from(&call, &columns, &shown)?,
            Statement::Table(table) => self.xml_table(&table)?,
            Statement::List(list) => {
                let mut columns = Vec::new();
                for e in &list {
                    columns.push(match self.give(e)? {
                        Given::One(value) => vec![value],
                        Given::Rows(rows) if rows.iter().all(|r| r.len() == 1) => {
                            rows.into_iter().flatten().collect()
                        }
                        Given::Rows(rows) => {
                            let of = |row: Vec<Typed>| Ok((t::RECORDOID, Some(self.row(row)?)));
                            rows.into_iter().map(of).collect::<Eval<_>>()?
                        }
                    });
                }
                let sets = columns.iter().map(Vec::len).max().unwrap_or(0);
                let empty = columns.iter().any(Vec::is_empty);
                let cell = |c: &Vec<Typed>, i: usize| match c.as_slice() {
                    [one] => one.clone(),
                    all => all.get(i).cloned().unwrap_or((t::TEXTOID, None)),
                };
                let row = |i| columns.iter().map(|c| cell(c, i)).collect();
                if empty { vec![] } else { (0..sets).map(row).collect() }
            }
        };
        let mut out = Vec::new();
        for row in rows {
            let mut cells = Vec::new();
            for (oid, value) in row {
                cells.push(match value {
                    None => String::new(),
                    Some(v) if matches!(oid, t::UNKNOWNOID | t::CSTRINGOID) => {
                        v.as_str()?.to_owned()
                    }
                    Some(v) => String::from_utf8_lossy(&self.write(oid, &v)?).into_owned(),
                });
            }
            out.push(cells.join("|"));
        }
        Ok(out)
    }

    /// The rows of a query over one function.
    fn from(
        &mut self,
        call: &Expr,
        columns: &[(String, TypeName)],
        shown: &[String],
    ) -> Eval<Vec<Vec<Typed>>> {
        let mut asked = Vec::new();
        for (name, of) in columns {
            let (oid, type_mod) = self.resolve(of)?;
            let collation = self.s().type_info(oid)?.collation;
            asked.push(Attribute::new(name.as_str(), oid, type_mod, collation));
        }
        self.columns = (!asked.is_empty()).then(|| Rc::new(TupleDesc::new(asked)));
        let mut rows = match self.give(call)? {
            Given::One(value) => vec![vec![value]],
            Given::Rows(rows) => rows,
        };
        for row in &mut rows {
            let [(oid, value)] = row.as_slice() else { continue };
            let desc = match value {
                _ if self.s().type_info(*oid)?.row.char(t::TYPCATEGORY)? != b'C'
                    && *oid != t::RECORDOID =>
                {
                    continue;
                }
                Some(value) => {
                    let (desc, values) = deform(self.s(), value)?;
                    let types = desc.attributes.iter().map(|a| a.type_oid);
                    *row = types.zip(values.0).collect();
                    desc
                }
                None => {
                    let desc = match self.columns.take() {
                        Some(desc) if *oid == t::RECORDOID => desc,
                        _ => row_type(self.s(), *oid, -1)?,
                    };
                    *row = desc.attributes.iter().map(|a| (a.type_oid, None)).collect();
                    desc
                }
            };
            self.columns = Some(desc);
        }
        if shown.is_empty() {
            return Ok(rows);
        }
        let Some(desc) = self.columns.take() else { return unsupported("columns by name") };
        let place = |name: &String| desc.attributes.iter().position(|a| &*a.name == name.as_str());
        let Some(places) = shown.iter().map(place).collect::<Option<Vec<_>>>() else {
            return unsupported("a column by name");
        };
        Ok(rows.iter().map(|row| places.iter().map(|at| row[*at].clone()).collect()).collect())
    }

    fn write(&mut self, oid: Oid, value: &Datum) -> SqlResult<std::rc::Rc<[u8]>> {
        let mut io = crate::support::Io::new(self.s(), oid, crate::support::call::IoKind::Output)?;
        io.write(self.s(), value)
    }

    pub(super) fn type_oid(&mut self, name: &str) -> Eval<Oid> {
        let name = match name {
            "int" | "integer" => "int4",
            "smallint" => "int2",
            "bigint" => "int8",
            "boolean" => "bool",
            "decimal" => "numeric",
            "char" => "bpchar",
            other => other,
        };
        for schema in [Oid(11), Oid(2200)] {
            let keys = [name.into(), schema.into()];
            if let Some(row) = self.s().lookup(CacheId::Typenamensp, &keys)? {
                return Ok(row.oid(t::OID)?);
            }
        }
        unsupported(format!("type {name}"))
    }

    pub(super) fn resolve(&mut self, name: &TypeName) -> Eval<(Oid, i32)> {
        let mut oid = self.type_oid(&name.name)?;
        let type_mod = match (name.name.as_str(), name.modifiers.as_slice()) {
            ("char", []) => 5,
            (_, []) => -1,
            ("numeric" | "decimal", [p]) => (p << 16) + 4,
            ("numeric" | "decimal", [p, s]) => ((p << 16) | s) + 4,
            ("varchar" | "char", [n]) => n + 4,
            _ => return unsupported("a modifier"),
        };
        if name.array {
            oid = self.s().type_info(oid)?.array;
        }
        Ok((oid, type_mod))
    }

    /// A value as one of another type.
    pub fn cast(&mut self, (from, value): Typed, to: Oid, type_mod: i32) -> Eval<Value> {
        let Some(value) = value else {
            // A domain may refuse a null.
            let info = self.s().type_info(to)?;
            if info.kind == t::TYPTYPE_DOMAIN {
                let args = [None, Some(to.into()), Some(type_mod.into())];
                let types = [t::CSTRINGOID, t::OIDOID, t::INT4OID];
                return Ok(self.call(info.io[0], &types, &args)?);
            }
            return Ok(None);
        };
        if from == to && type_mod < 0 {
            return Ok(Some(value));
        }
        if from == t::UNKNOWNOID {
            let text = value.as_str()?.to_owned();
            return Ok(Some(self.read_mod(to, &text, type_mod)?));
        }
        if type_mod < 0 && binary_coercible(self.s(), from, to)? {
            return Ok(Some(value));
        }
        let (source, target) = (self.s().type_info(from)?, self.s().type_info(to)?);
        if source.element.is_valid() && target.element.is_valid() && target.layout.length == -1 {
            let (mut array, _) = crate::array::take_apart(self.s(), &value)?;
            let mut values = Vec::new();
            for v in array.values {
                values.push(self.cast((source.element, v), target.element, type_mod)?);
            }
            (array.element, array.values) = (target.element, values);
            return Ok(Some(crate::array::put_together(self.s(), &array)?));
        }
        if let Some(row) = self.s().lookup(CacheId::Castsourcetarget, &[from.into(), to.into()])? {
            if row.char(pg_cast::CASTMETHOD)? == b'b' {
                return Ok(Some(value));
            }
            let function = row.oid(pg_cast::CASTFUNC)?;
            if function.is_valid() {
                let info = self.s().function(function)?;
                if info.function.is_some() && info.arg_types.len() == 1 {
                    return Ok(self.call(function, &[from], &[Some(value)])?);
                }
            }
        }
        let text = self.write(from, &value)?;
        let text = String::from_utf8_lossy(&text).into_owned();
        Ok(Some(self.read_mod(to, &text, type_mod)?))
    }

    pub(super) fn one(&mut self, e: &Expr) -> Eval<Typed> {
        match self.give(e)? {
            Given::One(value) => Ok(value),
            Given::Rows(_) => unsupported("a set inside an expression"),
        }
    }

    fn truth(&mut self, e: &Expr) -> Eval<Option<bool>> {
        let value = self.one(e)?;
        Ok(self.cast(value, t::BOOLOID, -1)?.map(|v| v.as_bool()).transpose()?)
    }

    fn give(&mut self, e: &Expr) -> Eval<Given> {
        let boolean = |v: Option<bool>| Ok(Given::One((t::BOOLOID, v.map(Datum::from))));
        let value = match e {
            Expr::Null => (t::UNKNOWNOID, None),
            Expr::Bool(b) => (t::BOOLOID, Some((*b).into())),
            Expr::Text(text) => (t::UNKNOWNOID, Some(text.as_str().into())),
            Expr::Number(n) => {
                if let Ok(n) = n.parse::<i32>() {
                    (t::INT4OID, Some(n.into()))
                } else if let Ok(n) = n.parse::<i64>() {
                    (t::INT8OID, Some(n.into()))
                } else {
                    (t::NUMERICOID, Some(self.read(t::NUMERICOID, n)?))
                }
            }
            Expr::Cast(inner, name) => {
                let (oid, type_mod) = self.resolve(name)?;
                let value = match &**inner {
                    // The elements take the type of the array.
                    Expr::Array(items) if name.array => {
                        let element = self.s().type_info(oid)?.element;
                        self.array(items, Some(element))?
                    }
                    other => self.one(other)?,
                };
                (oid, self.cast(value, oid, type_mod)?)
            }
            Expr::Array(items) => self.array(items, None)?,
            Expr::Row(items) => {
                let values = self.values(items)?;
                (t::RECORDOID, Some(self.row(values)?))
            }
            Expr::And(a, b) | Expr::Or(a, b) => {
                // The value that decides: false for AND, true for OR.
                let decides = matches!(e, Expr::Or(..));
                let (a, b) = (self.truth(a)?, self.truth(b)?);
                return boolean(match (a, b) {
                    (Some(v), _) | (_, Some(v)) if v == decides => Some(decides),
                    (_, Some(v)) if v == decides => Some(decides),
                    (Some(_), Some(_)) => Some(!decides),
                    _ => None,
                });
            }
            Expr::Not(a) => return boolean(self.truth(a)?.map(|v| !v)),
            Expr::IsNull(a, wanted) => {
                let null = self.one(a)?.1.is_none();
                return boolean(Some(null == *wanted));
            }
            Expr::Subscript(container, subscripts, slice) => {
                self.subscript(container, subscripts, *slice)?
            }
            Expr::Xml(x) => self.xml(x)?,
            Expr::Operator(name, args) => {
                let args = self.values(args)?;
                return self.operator(name, args);
            }
            Expr::Call { name, args, variadic } => {
                let args = self.values(args)?;
                return self.function(name, args, *variadic);
            }
        };
        Ok(Given::One(value))
    }

    fn values(&mut self, args: &[Expr]) -> Eval<Vec<Typed>> {
        args.iter().map(|a| self.one(a)).collect()
    }

    /// The type several values take together.
    pub(super) fn common(&mut self, types: &[Oid]) -> Eval<Oid> {
        let known: Vec<Oid> = types.iter().copied().filter(|o| *o != t::UNKNOWNOID).collect();
        let Some(first) = known.first().copied() else { return Ok(t::TEXTOID) };
        if known.iter().all(|o| *o == first) {
            return Ok(first);
        }
        let place = |o: &Oid| NUMBERS.iter().position(|n| n == o);
        match known.iter().map(place).collect::<Option<Vec<_>>>() {
            Some(places) => Ok(NUMBERS[places.into_iter().max().unwrap_or(0)]),
            None if known.iter().all(|o| matches!(*o, t::TEXTOID | t::VARCHAROID)) => {
                Ok(t::TEXTOID)
            }
            None => unsupported("types without a common one"),
        }
    }

    fn array(&mut self, items: &[Expr], element: Option<Oid>) -> Eval<Typed> {
        let mut values = Vec::new();
        for item in items {
            values.push(match item {
                Expr::Array(inner) => self.array(inner, element)?,
                other => self.one(other)?,
            });
        }
        let types: Vec<Oid> = values.iter().map(|v| v.0).collect();
        let first = types.first().copied().filter(|o| *o != t::UNKNOWNOID).unwrap_or_default();
        let nested = first.is_valid() && {
            let info = self.s().type_info(first)?;
            info.element.is_valid() && self.s().type_info(info.element)?.array == first
        };
        let element = match element {
            Some(element) => element,
            None if items.is_empty() => {
                return Err(Stop::Failed(
                    SqlError::new(
                        states::INDETERMINATE_DATATYPE,
                        "cannot determine type of empty array",
                    )
                    .hint("Explicitly cast to the desired type, for example ARRAY[]::integer[]."),
                ));
            }
            None if nested => {
                let mut inner = Vec::new();
                for oid in types {
                    inner.push(self.s().type_info(oid)?.element);
                }
                self.common(&inner)?
            }
            None => self.common(&types)?,
        };
        let array_type = self.s().type_info(element)?.array;
        let array = if nested {
            let mut parts = Vec::new();
            for v in values {
                if let Some(v) = self.cast(v, array_type, -1)? {
                    parts.push(crate::array::take_apart(self.s(), &v)?.0);
                }
            }
            let Some(first) = parts.first().cloned() else { return unsupported("null arrays") };
            if parts.iter().any(|p| p.lengths != first.lengths) {
                return unsupported("arrays of different dimensions");
            }
            if first.lengths.is_empty() {
                first
            } else {
                Array {
                    element,
                    lengths: std::iter::once(parts.len() as i32).chain(first.lengths).collect(),
                    lower: std::iter::once(1).chain(first.lower).collect(),
                    values: parts.into_iter().flat_map(|p| p.values).collect(),
                }
            }
        } else {
            let values = values.into_iter().map(|v| self.cast(v, element, -1));
            Array::vector(element, values.collect::<Eval<_>>()?)
        };
        Ok((array_type, Some(crate::array::put_together(self.s(), &array)?)))
    }

    fn row(&mut self, values: Vec<Typed>) -> Eval<Datum> {
        let (mut columns, mut row) = (Vec::new(), Vec::new());
        for (i, (oid, value)) in values.into_iter().enumerate() {
            let collation = self.s().type_info(oid)?.collation;
            columns.push(Attribute::new(format!("f{}", i + 1), oid, -1, collation));
            row.push(value);
        }
        let desc = TupleDesc::new(columns);
        Ok(crate::composite::row::anonymous(self.s(), &desc, Row(row))?)
    }

    fn subscript(
        &mut self,
        container: &Expr,
        subscripts: &[(Option<Expr>, Option<Expr>)],
        slice: bool,
    ) -> Eval<Typed> {
        let (oid, value) = self.one(container)?;
        let info = self.s().type_info(oid)?;
        let handler = info.row.oid(t::TYPSUBSCRIPT)?;
        if !handler.is_valid() {
            return unsupported("a type without subscripts");
        }
        let element = if info.element.is_valid() { info.element } else { oid };
        let mut request = SubscriptCall {
            assign: false,
            slice,
            subscripts: vec![],
            container: oid,
            element,
            types: vec![],
        };
        for (lower, upper) in subscripts {
            let mut wanted = t::INT4OID;
            let mut bounds = [None, None];
            for (bound, e) in bounds.iter_mut().zip([lower, upper]) {
                let Some(e) = e else { continue };
                let value = self.one(e)?;
                if oid == t::JSONBOID && !NUMBERS.contains(&value.0) {
                    wanted = t::TEXTOID;
                }
                *bound = Some(self.cast(value, wanted, -1)?);
            }
            let [lower, upper] = bounds;
            request.subscripts.push(Subscript { lower, upper });
            request.types.push(wanted);
        }
        let info = self.s().function(handler)?;
        let context: std::rc::Rc<dyn std::any::Any> = std::rc::Rc::new(request);
        let mut state = FnState { context: Some(context), ..FnState::default() };
        let info = FnInfo { strict: false, ..(*info).clone() };
        let value = self.kit.session.invoke(&mut FnCall {
            args: &[value],
            collation: Oid(100),
            info: &info,
            state: &mut state,
        })?;
        Ok((if slice { oid } else { element }, value))
    }

    pub(super) fn collect(&mut self, info: &FnInfo, values: &[Value]) -> Eval<Given> {
        let mut state = FnState::default();
        if info.result_type == t::RECORDOID {
            state.set.desc = self.columns.take();
        }
        if info.strict && info.returns_set && values.iter().any(Option::is_none) {
            return Ok(Given::Rows(vec![]));
        }
        let mut rows = Vec::new();
        loop {
            let mut call = FnCall { args: values, collation: Oid(100), info, state: &mut state };
            let value = self.kit.session.invoke(&mut call)?;
            if !info.returns_set {
                return Ok(Given::One((info.result_type, value)));
            }
            if let Some(all) = state.set.rows.take() {
                let Some(desc) = state.set.desc.take() else {
                    return unsupported("rows without a description");
                };
                let typed = |row: Row| {
                    desc.attributes.iter().map(|a| a.type_oid).zip(row.0).collect::<Vec<_>>()
                };
                let rows = all.into_iter().map(typed).collect();
                self.columns = Some(desc);
                return Ok(Given::Rows(rows));
            }
            if state.set.done {
                return Ok(Given::Rows(rows));
            }
            rows.push(vec![(info.result_type, value)]);
        }
    }
}

fn cells(line: &str) -> String {
    line.split('|').map(str::trim).collect::<Vec<_>>().join("|")
}

/// Runs the cases of a file. Each one is a statement, the rows it gives after `>` or its error after `!`, and a line with
/// `%%`.
pub fn check_cases(test: &mut Test, text: &str) {
    let mut wrong = Vec::new();
    let mut count = 0;
    for case in text.split("\n%%\n").filter(|c| !c.trim().is_empty()) {
        let at = case.find("\n>").into_iter().chain(case.find("\n!")).min();
        let (sql, expected) = case.split_at(at.unwrap_or(case.len()));
        count += 1;
        let given: Vec<String> = match test.run(sql) {
            Ok(rows) => {
                let lines = rows.iter().flat_map(|r| r.split('\n'));
                lines.map(|l| format!(">{}", cells(l))).collect()
            }
            Err(Stop::Failed(e)) => vec![format!("!{}", describe(e))],
            Err(Stop::Unsupported(what)) => vec![format!("?{what}")],
        };
        let expected: Vec<String> = expected
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.strip_prefix('>').map_or(l.trim().to_owned(), |l| format!(">{}", cells(l))))
            .collect();
        if given != expected {
            let sql = sql.trim();
            wrong.push(format!("%%\n{sql}\n  wanted {expected:?}\n  given  {given:?}"));
        }
    }
    assert!(count > 0, "there are no cases");
    assert!(wrong.is_empty(), "{} of {count} are wrong:\n{}\n%%", wrong.len(), wrong.join("\n"));
}
