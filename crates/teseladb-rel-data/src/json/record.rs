//! The functions that make rows from documents.

use std::borrow::Cow;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::record::{Record, bless, deform, row_type};
use teseladb_rel_core::row::TupleDesc;
use teseladb_rel_core::{
    Datum, FnCall, FnTable, HashMap, Oid, Row, Session, SqlError, SqlResult, states,
};

use super::get::invalid;
use super::jsonb::{Container, Item};
use super::lexer::{Lexer, Token};
use super::parse::{Visitor, parse};
use super::populate::{Fields, Object, Value, composite, record, whole};
use super::text::arg_type;
use crate::composite::domain;
use crate::support::{Fail, Read, finish};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("json_populate_record", |s, call| Ok(one(s, call, "json_populate_record", true, true)?)),
        ("jsonb_populate_record", |s, call| {
            Ok(one(s, call, "jsonb_populate_record", false, true)?)
        }),
        ("jsonb_populate_record_valid", |s, call| {
            match one(s, call, "jsonb_populate_record", false, true) {
                Ok(_) => Ok(Some(true.into())),
                Err(Fail::Soft(_)) => Ok(Some(false.into())),
                Err(Fail::Hard(e)) => Err(e),
            }
        }),
        ("json_to_record", |s, call| Ok(one(s, call, "json_to_record", true, false)?)),
        ("jsonb_to_record", |s, call| Ok(one(s, call, "jsonb_to_record", false, false)?)),
        ("json_populate_recordset", |s, call| many(s, call, "json_populate_recordset", true, true)),
        ("jsonb_populate_recordset", |s, call| {
            many(s, call, "jsonb_populate_recordset", false, true)
        }),
        ("json_to_recordset", |s, call| many(s, call, "json_to_recordset", true, false)),
        ("jsonb_to_recordset", |s, call| many(s, call, "jsonb_to_recordset", false, false)),
        // What the evaluator of expressions asks for by name.
        ("json_populate_type", |s, call| {
            let omit_quotes = match call.arg(1)? {
                Datum::Int4(v) => *v != 0,
                v => v.as_bool()?,
            };
            let wanted = (call.info.result_type, call.arg_i32(2)?);
            let json = arg_type(call, 0) == t::JSONOID;
            let value = whole(s, call.arg_opt(0), json, wanted, omit_quotes);
            finish(call, value)
        }),
    ]);
}

/// The rows a function makes: their columns, the row it starts from and the domain it was asked for.
struct Wanted {
    desc: Rc<TupleDesc>,
    /// The type of the argument, or that of the columns the query asks for.
    type_oid: Oid,
    default: Option<Datum>,
}

/// The columns the query asks for.
fn from_query(s: &mut Session, call: &FnCall<'_>, function: &str) -> SqlResult<Rc<TupleDesc>> {
    if let Some(desc) = &call.state.set.desc {
        return Ok(bless(s, desc));
    }
    let result = call.info.result_type;
    if result.is_valid() && s.type_info(result)?.kind == t::TYPTYPE_COMPOSITE {
        return row_type(s, result, -1);
    }
    Err(SqlError::new(
        states::FEATURE_NOT_SUPPORTED,
        format!("could not determine row type for result of {function}"),
    )
    .hint(
        "Provide a non-null record argument, or call the function in the FROM clause using a \
         column definition list.",
    ))
}

fn wanted(s: &mut Session, call: &FnCall<'_>, function: &str, has_row: bool) -> SqlResult<Wanted> {
    if !has_row {
        let desc = from_query(s, call, function)?;
        return Ok(Wanted { type_oid: desc.type_oid, desc, default: None });
    }
    let type_oid = arg_type(call, 0);
    let default = call.arg_opt(0).cloned();
    let info = s.type_info(type_oid)?;
    let (mut base, mut base_mod) = (type_oid, -1);
    if info.kind == t::TYPTYPE_DOMAIN {
        (base, base_mod) = domain::base(s, type_oid)?;
    }
    if type_oid != t::RECORDOID && s.type_info(base)?.kind != t::TYPTYPE_COMPOSITE {
        let message = format!("first argument of {function} must be a row type");
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message));
    }
    let desc = match &default {
        // Only the row itself says which one it is.
        Some(row) if type_oid == t::RECORDOID => {
            let (_, own, own_mod) = Record::header(row)?;
            row_type(s, own, own_mod)?
        }
        None if type_oid == t::RECORDOID => from_query(s, call, function)?,
        _ => row_type(s, base, base_mod)?,
    };
    Ok(Wanted { desc, type_oid, default })
}

fn one(
    s: &mut Session,
    call: &FnCall<'_>,
    function: &str,
    json: bool,
    has_row: bool,
) -> Read<Option<Datum>> {
    let Wanted { desc, type_oid, default } = wanted(s, call, function, has_row)?;
    let Some(document) = call.arg_opt(usize::from(has_row)) else { return Ok(default) };
    let value = if json {
        Value::Json(Cow::Borrowed(document.as_bytes()?), None)
    } else {
        Value::Jsonb(Item::Container(Container::new(document)?))
    };
    composite(s, type_oid, &desc, default.as_ref(), &value)
}

/// Adds the row of each object of an array.
struct Rows<'a, 'f> {
    function: &'f str,
    wanted: Wanted,
    fields: Fields<'a>,
    out: Vec<Row>,
}

impl Rows<'_, '_> {
    fn add(&mut self, s: &mut Session, object: &Object<'_>) -> SqlResult<()> {
        let Wanted { desc, type_oid, default } = &self.wanted;
        let row = record(s, desc, default.as_ref(), object)?;
        if s.type_info(*type_oid)?.kind == t::TYPTYPE_DOMAIN {
            domain::check(s, *type_oid, Some(row.clone()))?;
        }
        self.out.push(deform(s, &row)?.1);
        Ok(())
    }

    fn fail<T>(&self, message: impl FnOnce(&str) -> String) -> Read<T> {
        Err(Fail::Hard(invalid(message(self.function))))
    }
}

impl<'a> Visitor<'a> for Rows<'a, '_> {
    fn object_start(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        match lex.level {
            0 => self.fail(|function| format!("cannot call {function} on an object")),
            _ => Ok(()),
        }
    }

    fn object_end(&mut self, s: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        if lex.level == 1 {
            let fields: HashMap<_, _> = std::mem::take(&mut self.fields.fields);
            self.add(s, &Object::Json(fields))?;
        }
        Ok(())
    }

    fn element_start(&mut self, _: &mut Session, lex: &Lexer<'a>, _: bool) -> Read<()> {
        if lex.level == 1 && lex.token != Token::ObjectStart {
            return self
                .fail(|function| format!("argument of {function} must be an array of objects"));
        }
        Ok(())
    }

    fn scalar(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        _: Token,
    ) -> Read<()> {
        if lex.level == 0 {
            return self.fail(|function| format!("cannot call {function} on a scalar"));
        }
        self.fields.scalar(lex, text);
        Ok(())
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        _: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        self.fields.start(lex);
        Ok(())
    }

    fn field_end(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        self.fields.end(lex, &name);
        Ok(())
    }
}

fn many(
    s: &mut Session,
    call: &mut FnCall<'_>,
    function: &str,
    json: bool,
    has_row: bool,
) -> SqlResult<Option<Datum>> {
    let wanted = wanted(s, call, function, has_row)?;
    let desc = wanted.desc.clone();
    let fields = Fields::at(1);
    let mut rows = Rows { function, wanted, fields, out: Vec::new() };
    match call.arg_opt(usize::from(has_row)) {
        None => {}
        Some(document) if json => {
            parse(s, &mut Lexer::new(document.as_bytes()?, true), &mut rows)?;
        }
        Some(document) => {
            let root = Container::new(document)?;
            if root.is_scalar() || !root.is_array() {
                return Err(invalid(format!("cannot call {function} on a non-array")));
            }
            for item in root.elements() {
                let object = match item {
                    Item::Container(c) if c.is_object() => c,
                    _ => {
                        return Err(invalid(format!(
                            "argument of {function} must be an array of objects"
                        )));
                    }
                };
                rows.add(s, &Object::Jsonb(object))?;
            }
        }
    }
    let out = rows.out;
    call.state.set.desc = Some(desc);
    call.state.set.rows = Some(out);
    call.state.set.done = true;
    Ok(None)
}
