//! What the tests that compare with the answers of the reference share: the definitions and the calls of their data, and
//! the errors as the data have them.

use std::rc::Rc;

use teseladb_rel_core::fmgr::{FnCall, FnInfo, FnState};
use teseladb_rel_core::ids::{pg_language, pg_proc, pg_type};
use teseladb_rel_core::{
    Attribute, Datum, Oid, Row, Session, Severity, SqlError, SqlResult, TupleDesc, record,
};
use teseladb_rel_nodes::Node;

use super::Definition;
use super::sql::{self, Reader};
use crate::cast::text_of;
use crate::sql_fn;
use crate::types::{is_polymorphic, is_row_type, type_named};

/// The fields of an error or of a notice, as the vectors have them.
pub fn line(e: &SqlError) -> String {
    let severity = match e.severity {
        Severity::Notice => "NOTICE",
        Severity::Warning => "WARNING",
        Severity::Info => "INFO",
        Severity::Error => "ERROR",
        _ => "?",
    };
    let f = &e.fields;
    let position = f.internal_position.map(|p| p.to_string());
    let some = |field: &Option<String>| field.clone().unwrap_or_default();
    let fields = [
        severity.to_owned(),
        e.code.as_str().to_owned(),
        e.message.clone(),
        some(&f.detail),
        some(&f.hint),
        f.context.join("\n"),
        some(&f.column),
        some(&f.constraint),
        some(&f.data_type),
        some(&f.table),
        some(&f.schema),
        position.unwrap_or_default(),
        some(&f.internal_query),
    ];
    format!("=> {}", fields.join("\t").replace('\n', "\\n"))
}

/// `a int, b text` as names, types and modes.
pub fn columns(s: &mut Session, text: &str) -> Vec<(String, Oid, u8)> {
    let mut found = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (mode, part) = match part.split_once(' ') {
            Some(("out", rest)) => (pg_proc::PROARGMODE_OUT, rest),
            Some(("inout", rest)) => (pg_proc::PROARGMODE_INOUT, rest),
            _ => (pg_proc::PROARGMODE_IN, part),
        };
        let (name, of) = part.split_once(' ').expect("a name and a type");
        found.push((name.to_owned(), type_named(s, of).expect("a type").0, mode));
    }
    found
}

/// Defines `f(a int) returns text` with a body.
pub fn define(s: &mut Session, language: Oid, kind: u8, head: &str, body: &str) -> Oid {
    let (name, rest) = head.split_once('(').expect("arguments");
    let (arguments, returns) = rest.rsplit_once(')').expect("arguments");
    let arguments = columns(s, arguments);
    let arguments: Vec<_> = arguments.iter().map(|(n, t, m)| (&**n, *t, *m)).collect();
    let returns = returns.trim().trim_start_matches("returns ");
    let (returns, stable) = match returns.strip_suffix(" stable") {
        Some(returns) => (returns, true),
        None => (returns, false),
    };
    let (set, returns) = match returns.strip_prefix("setof ") {
        Some(of) => (true, of),
        None => (false, returns),
    };
    let mut outputs = arguments.iter().filter(|a| a.2 != pg_proc::PROARGMODE_IN);
    let result = match returns {
        "" if arguments.iter().filter(|a| a.2 != pg_proc::PROARGMODE_IN).count() == 1 => {
            outputs.next().expect("an argument").1
        }
        "" if arguments.iter().any(|a| a.2 != pg_proc::PROARGMODE_IN) => pg_type::RECORDOID,
        "" => pg_type::VOIDOID,
        of => type_named(s, of).expect("a type").0,
    };
    Definition { name, arguments: &arguments, result, set, kind, body, language, stable }.create(s)
}

/// The rows of `select * from f(1) as t(a int)` or the value of `select f()`.
pub fn select(s: &mut Session, text: &str) -> SqlResult<Vec<Vec<String>>> {
    let from = text.strip_prefix("select * from ");
    let text = from.unwrap_or_else(|| text.strip_prefix("select ").expect("a query"));
    let (call, listed) = text.split_once(" as t(").unwrap_or((text, ""));
    let listed = columns(s, listed.trim_end_matches(')'));
    let listed = listed.iter().map(|(n, t, _)| Attribute::new(&**n, *t, -1, Oid::INVALID));
    let listed = TupleDesc::new(listed.collect());
    let value = Reader::new(s, call, &[])?.expression()?;
    let Node::FuncExpr(function) = value.node else { panic!("{text}") };
    let info = s.function(function.funcid)?;
    if from.is_none() && info.language == pg_language::SQLLANGUAGE_ID && !info.returns_set {
        // The planner looks at the body first.
        let within =
            |e: SqlError| e.within(format!("SQL function \"{}\" during inlining", info.name));
        if let Some(query) = sql_fn::body(s, &function).map_err(within)? {
            assert_eq!(query.target_list.len(), 1);
        }
    }
    let mut args = Vec::new();
    let mut types = Vec::new();
    for arg in &function.args {
        args.push(sql::evaluate(s, arg, &Row(Vec::new()))?);
        types.push(sql::type_of(arg));
    }
    let polymorphic = info.arg_types.iter().any(|t| is_polymorphic(*t));
    let info = FnInfo {
        arg_types: if polymorphic { types.clone() } else { info.arg_types.clone() },
        result_type: function.funcresulttype,
        ..(*info).clone()
    };
    let mut state = FnState::default();
    if !listed.is_empty() {
        state.set.desc = Some(Rc::new(listed.clone()));
    }
    let collation = Oid::INVALID;
    let mut call = FnCall { args: &args, collation, info: &info, state: &mut state };
    let mut result = s.invoke(&mut call)?;
    let is_row = is_row_type(s, info.result_type)?;
    let mut each = Vec::new();
    while info.returns_set && call.state.set.rows.is_none() {
        if call.state.set.done {
            // It gave its rows one by one.
            let column = Attribute::new("f", info.result_type, -1, collation);
            let mut desc = Rc::new(TupleDesc::new(vec![column]));
            let mut rows = Vec::new();
            for value in each {
                rows.push(match value {
                    Some(value) if is_row => {
                        let (of, row) = record::deform(s, &value)?;
                        desc = of;
                        row
                    }
                    value => Row(vec![value]),
                });
            }
            call.state.set.desc = Some(desc);
            call.state.set.rows = Some(rows);
            break;
        }
        each.push(result.take());
        result = s.invoke(&mut call)?;
    }
    let (desc, rows) = match state.set.rows.take() {
        // One that returns `void` has no columns to say.
        Some(rows) => (state.set.desc.take().unwrap_or_default(), rows),
        None if from.is_some() && is_row => match &result {
            Some(value) => {
                let (desc, row) = record::deform(s, value)?;
                (desc, vec![row])
            }
            None => (Rc::new(listed.clone()), vec![Row(vec![None; listed.len()])]),
        },
        None => {
            let column = Attribute::new("f", info.result_type, -1, collation);
            (Rc::new(TupleDesc::new(vec![column])), vec![Row(vec![result])])
        }
    };
    let mut texts = Vec::new();
    for row in rows {
        assert_eq!(row.0.len(), desc.len());
        let mut line = Vec::new();
        for (value, column) in row.0.iter().zip(&desc.attributes) {
            let text = |v: &Datum| text_of(s, v, column.type_oid);
            line.push(value.as_ref().map(text).transpose()?.unwrap_or_else(|| "<null>".into()));
        }
        texts.push(line);
    }
    Ok(texts)
}
