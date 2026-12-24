//! The functions of `json` that take a part of a text out of it, without changing how it is written.

use std::borrow::Cow;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states};

use super::lexer::{Lexer, Token};
use super::parse::{Visitor, count_elements, parse};
use super::write::escape;
use crate::array::take_apart;
use crate::composite::row::anonymous;
use crate::support::{Fail, Read, next_of};

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("json_object_keys", |s, call| next_of(call, |call| keys(s, call.arg_bytes(0)?))),
        ("json_object_field", |s, call| {
            Get::new(vec![Step::name(call.arg_bytes(1)?)], false).run(s, call.arg_bytes(0)?)
        }),
        ("json_object_field_text", |s, call| {
            Get::new(vec![Step::name(call.arg_bytes(1)?)], true).run(s, call.arg_bytes(0)?)
        }),
        ("json_array_element", |s, call| {
            Get::new(vec![Step::index(call.arg_i32(1)?)], false).run(s, call.arg_bytes(0)?)
        }),
        ("json_array_element_text", |s, call| {
            Get::new(vec![Step::index(call.arg_i32(1)?)], true).run(s, call.arg_bytes(0)?)
        }),
        ("json_extract_path", |s, call| extract(s, call, false)),
        ("json_extract_path_text", |s, call| extract(s, call, true)),
        ("json_array_length", array_length),
        ("json_each", |s, call| next_of(call, |call| each(s, call.arg_bytes(0)?, false))),
        ("json_each_text", |s, call| next_of(call, |call| each(s, call.arg_bytes(0)?, true))),
        ("json_array_elements", |s, call| {
            next_of(call, |call| {
                Ok(elements(s, call.arg_bytes(0)?, "json_array_elements", false)?.into_iter())
            })
        }),
        ("json_array_elements_text", |s, call| {
            next_of(call, |call| {
                Ok(elements(s, call.arg_bytes(0)?, "json_array_elements_text", true)?.into_iter())
            })
        }),
        ("json_strip_nulls", strip_nulls),
    ]);
}

pub(super) fn invalid(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// Fails with an error that no caller can ask to keep.
fn hard<T>(message: impl Into<String>) -> Read<T> {
    Err(Fail::Hard(invalid(message)))
}

/// The number an element of a path is, if it is one.
pub(super) fn path_index(text: &[u8]) -> Option<i32> {
    let text = std::str::from_utf8(text).ok()?;
    // Only the spaces before it are allowed, and a sign.
    let digits =
        text.trim_start_matches(|c: char| crate::support::is_space(c as u8) && c.is_ascii());
    digits.parse::<i32>().ok()
}

/// A step of a path: the key it is in an object and the place it is in an array.
#[derive(Default)]
struct Step {
    name: Option<Vec<u8>>,
    index: Option<i32>,
}

impl Step {
    fn name(name: &[u8]) -> Step {
        Step { name: Some(name.to_vec()), index: None }
    }

    fn index(index: i32) -> Step {
        Step { name: None, index: Some(index).filter(|i| *i != i32::MIN) }
    }
}

/// Looks for what a path leads to. When a key is repeated the last one counts.
struct Get {
    path: Vec<Step>,
    /// Whether the strings are wanted without their quotes, and a null as a null.
    as_text: bool,
    /// Which steps were found in the containers that are open.
    found: Vec<bool>,
    /// The place in each open array.
    places: Vec<i32>,
    result: Option<Vec<u8>>,
    start: Option<usize>,
    next_scalar: bool,
}

impl Get {
    fn new(path: Vec<Step>, as_text: bool) -> Get {
        let steps = path.len();
        let mut found = vec![false; steps];
        if let Some(first) = found.first_mut() {
            *first = true;
        }
        Get {
            path,
            as_text,
            found,
            places: vec![-1; steps],
            result: None,
            start: None,
            next_scalar: false,
        }
    }

    fn run(mut self, s: &mut Session, text: &[u8]) -> SqlResult<Option<Datum>> {
        parse(s, &mut Lexer::new(text, true), &mut self)?;
        Ok(self.result.map(Datum::from))
    }

    fn enter(&mut self, lex: &Lexer<'_>, matches: bool) {
        let level = lex.level;
        if !matches {
            return;
        }
        if level < self.path.len() {
            self.found[level] = true;
            return;
        }
        self.result = None;
        self.start = None;
        if self.as_text && lex.token == Token::String {
            self.next_scalar = true;
        } else {
            self.start = Some(lex.start);
        }
    }

    fn leave(&mut self, lex: &Lexer<'_>, matches: bool, null: bool) {
        let level = lex.level;
        if !matches {
            return;
        }
        if level < self.path.len() {
            self.found[level] = false;
            return;
        }
        if let Some(start) = self.start.take() {
            let part = || lex.input[start..lex.previous_end].to_vec();
            self.result = if null && self.as_text { None } else { Some(part()) };
        }
    }

    fn step(&self, lex: &Lexer<'_>) -> Option<&Step> {
        let at = lex.level.checked_sub(1)?;
        self.path.get(at).filter(|_| self.found[at])
    }

    fn is_field(&self, lex: &Lexer<'_>, name: &[u8]) -> bool {
        self.step(lex).is_some_and(|s| s.name.as_deref() == Some(name))
    }

    fn is_element(&self, lex: &Lexer<'_>) -> bool {
        self.step(lex).is_some_and(|s| s.index == Some(self.places[lex.level - 1]))
    }

    /// Without a path, the result is the whole document.
    fn whole_start(&mut self, lex: &Lexer<'_>) {
        if lex.level == 0 && self.path.is_empty() {
            self.start = Some(lex.start);
        }
    }

    fn whole_end(&mut self, lex: &Lexer<'_>) {
        if let Some(start) = self.start.filter(|_| lex.level == 0 && self.path.is_empty()) {
            self.result = Some(lex.input[start..lex.previous_end].to_vec());
        }
    }
}

impl<'a> Visitor<'a> for Get {
    fn object_start(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        self.whole_start(lex);
        Ok(())
    }

    fn object_end(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        self.whole_end(lex);
        Ok(())
    }

    fn array_start(&mut self, s: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        self.whole_start(lex);
        let Some(step) = self.path.get_mut(lex.level) else { return Ok(()) };
        self.places[lex.level] = -1;
        // A place from the end needs the number of elements.
        if let Some(index) = step.index.filter(|i| *i < 0) {
            let count = count_elements(s, lex).map_err(|e| Fail::Hard(e.into()))?;
            if let Ok(from_end) = i32::try_from(i64::from(index) + count as i64) {
                step.index = Some(if from_end >= 0 { from_end } else { index });
            }
        }
        Ok(())
    }

    fn array_end(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        self.whole_end(lex);
        Ok(())
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        self.enter(lex, self.is_field(lex, &name));
        Ok(())
    }

    fn field_end(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        null: bool,
    ) -> Read<()> {
        self.leave(lex, self.is_field(lex, &name), null);
        Ok(())
    }

    fn element_start(&mut self, _: &mut Session, lex: &Lexer<'a>, _: bool) -> Read<()> {
        if let Some(place) = self.places.get_mut(lex.level - 1) {
            *place += 1;
        }
        self.enter(lex, self.is_element(lex));
        Ok(())
    }

    fn element_end(&mut self, _: &mut Session, lex: &Lexer<'a>, null: bool) -> Read<()> {
        self.leave(lex, self.is_element(lex), null);
        Ok(())
    }

    fn scalar(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        token: Token,
    ) -> Read<()> {
        if lex.level == 0 && self.path.is_empty() {
            match token {
                Token::String if self.as_text => self.next_scalar = true,
                Token::Null if self.as_text => self.result = None,
                _ => self.result = Some(lex.input[..lex.previous_end].to_vec()),
            }
        }
        if std::mem::take(&mut self.next_scalar) {
            self.result = Some(text.into_owned());
        }
        Ok(())
    }
}

fn extract(s: &mut Session, call: &FnCall<'_>, as_text: bool) -> SqlResult<Option<Datum>> {
    let (path, _) = take_apart(s, call.arg(1)?)?;
    let mut steps = Vec::with_capacity(path.values.len());
    for step in &path.values {
        let Some(step) = step else { return Ok(None) };
        let step = step.as_bytes()?;
        let index = path_index(step).filter(|i| *i != i32::MIN);
        steps.push(Step { name: Some(step.to_vec()), index });
    }
    Get::new(steps, as_text).run(s, call.arg_bytes(0)?)
}

/// The rows of a function that gives them one by one.
type Values = Vec<SqlResult<Option<Datum>>>;

#[derive(Default)]
struct Keys(Vec<Vec<u8>>);

impl<'a> Visitor<'a> for Keys {
    fn array_start(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        match lex.level {
            0 => hard("cannot call json_object_keys on an array"),
            _ => Ok(()),
        }
    }

    fn scalar(&mut self, _: &mut Session, lex: &Lexer<'a>, _: Cow<'a, [u8]>, _: Token) -> Read<()> {
        match lex.level {
            0 => hard("cannot call json_object_keys on a scalar"),
            _ => Ok(()),
        }
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        if lex.level == 1 {
            self.0.push(name.to_vec());
        }
        Ok(())
    }
}

fn keys(
    s: &mut Session,
    text: &[u8],
) -> SqlResult<impl Iterator<Item = SqlResult<Option<Datum>>> + use<>> {
    let mut keys = Keys::default();
    parse(s, &mut Lexer::new(text, true), &mut keys)?;
    Ok(keys.0.into_iter().map(|k| Ok(Some(k.into()))))
}

#[derive(Default)]
struct Length(i32);

impl<'a> Visitor<'a> for Length {
    fn object_start(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        match lex.level {
            0 => hard("cannot get array length of a non-array"),
            _ => Ok(()),
        }
    }

    fn scalar(&mut self, _: &mut Session, lex: &Lexer<'a>, _: Cow<'a, [u8]>, _: Token) -> Read<()> {
        match lex.level {
            0 => hard("cannot get array length of a scalar"),
            _ => Ok(()),
        }
    }

    fn element_start(&mut self, _: &mut Session, lex: &Lexer<'a>, _: bool) -> Read<()> {
        self.0 += i32::from(lex.level == 1);
        Ok(())
    }
}

fn array_length(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut length = Length::default();
    parse(s, &mut Lexer::new(call.arg_bytes(0)?, false), &mut length)?;
    Ok(Some(length.0.into()))
}

/// Takes out what is at the first level: the values of the keys or the elements.
struct Parts {
    as_text: bool,
    /// What the function is called, when it is of arrays.
    function: Option<&'static str>,
    start: usize,
    string: bool,
    scalar: Vec<u8>,
    out: Vec<(Vec<u8>, Option<Vec<u8>>)>,
}

impl Parts {
    fn start(&mut self, lex: &Lexer<'_>) {
        if lex.level == 1 {
            self.string = self.as_text && lex.token == Token::String;
            self.start = lex.start;
        }
    }

    fn end(&mut self, lex: &Lexer<'_>, name: &[u8], null: bool) {
        if lex.level != 1 {
            return;
        }
        let value = if null && self.as_text {
            None
        } else if self.string {
            Some(std::mem::take(&mut self.scalar))
        } else {
            Some(lex.input[self.start..lex.previous_end].to_vec())
        };
        self.out.push((name.to_vec(), value));
    }
}

impl<'a> Visitor<'a> for Parts {
    fn object_start(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        match self.function {
            Some(function) if lex.level == 0 => {
                hard(format!("cannot call {function} on a non-array"))
            }
            _ => Ok(()),
        }
    }

    fn array_start(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        match self.function {
            None if lex.level == 0 => hard("cannot deconstruct an array as an object"),
            _ => Ok(()),
        }
    }

    fn scalar(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        _: Token,
    ) -> Read<()> {
        if lex.level == 0 {
            return match self.function {
                Some(function) => hard(format!("cannot call {function} on a scalar")),
                None => hard("cannot deconstruct a scalar"),
            };
        }
        if self.string && lex.level == 1 {
            self.scalar = text.into_owned();
        }
        Ok(())
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        _: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        if self.function.is_none() {
            self.start(lex);
        }
        Ok(())
    }

    fn field_end(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        null: bool,
    ) -> Read<()> {
        if self.function.is_none() {
            self.end(lex, &name, null);
        }
        Ok(())
    }

    fn element_start(&mut self, _: &mut Session, lex: &Lexer<'a>, _: bool) -> Read<()> {
        if self.function.is_some() {
            self.start(lex);
        }
        Ok(())
    }

    fn element_end(&mut self, _: &mut Session, lex: &Lexer<'a>, null: bool) -> Read<()> {
        if self.function.is_some() {
            self.end(lex, &[], null);
        }
        Ok(())
    }
}

fn parts(
    s: &mut Session,
    text: &[u8],
    function: Option<&'static str>,
    as_text: bool,
) -> SqlResult<Vec<(Vec<u8>, Option<Vec<u8>>)>> {
    let mut parts =
        Parts { as_text, function, start: 0, string: false, scalar: vec![], out: vec![] };
    let unescape = as_text || function.is_none();
    parse(s, &mut Lexer::new(text, unescape), &mut parts)?;
    Ok(parts.out)
}

fn elements(
    s: &mut Session,
    text: &[u8],
    function: &'static str,
    as_text: bool,
) -> SqlResult<Values> {
    let parts = parts(s, text, Some(function), as_text)?;
    Ok(parts.into_iter().map(|(_, v)| Ok(v.map(Datum::from))).collect())
}

/// The rows of `each`: the keys and the values, whose type is given.
pub(super) fn key_value_rows(
    s: &mut Session,
    value_type: Oid,
    pairs: Vec<(Datum, Option<Datum>)>,
) -> SqlResult<std::vec::IntoIter<SqlResult<Option<Datum>>>> {
    let column = |name, type_oid| {
        let collation = if type_oid == t::TEXTOID { Oid(DEFAULT_COLLATION) } else { Oid::INVALID };
        Attribute::new(name, type_oid, -1, collation)
    };
    let desc = TupleDesc::new(vec![column("key", t::TEXTOID), column("value", value_type)]);
    let mut rows: Values = Vec::with_capacity(pairs.len());
    for (key, value) in pairs {
        rows.push(Ok(Some(anonymous(s, &desc, Row(vec![Some(key), value]))?)));
    }
    Ok(rows.into_iter())
}

/// `DEFAULT_COLLATION_OID`.
const DEFAULT_COLLATION: u32 = 100;

fn each(
    s: &mut Session,
    text: &[u8],
    as_text: bool,
) -> SqlResult<std::vec::IntoIter<SqlResult<Option<Datum>>>> {
    let parts = parts(s, text, None, as_text)?;
    let pairs = parts.into_iter().map(|(k, v)| (k.into(), v.map(Datum::from))).collect();
    key_value_rows(s, if as_text { t::TEXTOID } else { t::JSONOID }, pairs)
}

/// Writes a document again without the keys whose value is null.
struct Strip {
    out: Vec<u8>,
    in_arrays: bool,
    skip: bool,
}

impl Strip {
    fn separate(&mut self) {
        if self.out.last().is_some_and(|b| !matches!(b, b'{' | b'[')) {
            self.out.push(b',');
        }
    }
}

impl<'a> Visitor<'a> for Strip {
    fn object_start(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.out.push(b'{');
        Ok(())
    }

    fn object_end(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.out.push(b'}');
        Ok(())
    }

    fn array_start(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.out.push(b'[');
        Ok(())
    }

    fn array_end(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.out.push(b']');
        Ok(())
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        _: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        null: bool,
    ) -> Read<()> {
        self.skip = null;
        if !null {
            self.separate();
            escape(&name, &mut self.out);
            self.out.push(b':');
        }
        Ok(())
    }

    fn element_start(&mut self, _: &mut Session, _: &Lexer<'a>, null: bool) -> Read<()> {
        self.skip = null && self.in_arrays;
        if !self.skip {
            self.separate();
        }
        Ok(())
    }

    fn scalar(
        &mut self,
        _: &mut Session,
        _: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        token: Token,
    ) -> Read<()> {
        if std::mem::take(&mut self.skip) {
            return Ok(());
        }
        match token {
            Token::String => escape(&text, &mut self.out),
            _ => self.out.extend_from_slice(&text),
        }
        Ok(())
    }
}

fn strip_nulls(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let in_arrays = call.arg_opt(1).map_or(Ok(false), Datum::as_bool)?;
    let mut strip = Strip { out: Vec::new(), in_arrays, skip: false };
    parse(s, &mut Lexer::new(call.arg_bytes(0)?, true), &mut strip)?;
    Ok(Some(strip.out.into()))
}
