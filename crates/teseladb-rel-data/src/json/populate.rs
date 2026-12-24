//! Makes a value of any type from a part of a document: arrays from arrays, rows from objects, and the rest with the
//! function that reads the text of the type.

use std::borrow::Cow;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::record::{deform, form, row_type};
use teseladb_rel_core::row::TupleDesc;
use teseladb_rel_core::{Datum, HashMap, Oid, Row, Session, SqlError, functions as f, states};

use super::get::invalid;
use super::jsonb::{Container, Item, Tree, to_text, unquote};
use super::lexer::{Lexer, Token};
use super::parse::{Visitor, parse};
use super::write::escape;
use crate::array::{construct, put_together};
use crate::composite::domain;
use crate::support::call::IoKind;
use crate::support::{Fail, Io, Read, soft};

/// A part of a document.
#[derive(Clone, Debug)]
pub enum Value<'a> {
    /// Nothing, or a null.
    Null,
    /// A part of a `json`: a string without its quotes, or the text of something else. The kind of a whole document is
    /// not known.
    Json(Cow<'a, [u8]>, Option<Token>),
    /// A part of a `jsonb`. One alone that is the whole document goes in its container.
    Jsonb(Item<'a>),
}

impl Value<'_> {
    fn is_null(&self) -> bool {
        matches!(self, Value::Null | Value::Json(_, Some(Token::Null)) | Value::Jsonb(Item::Null))
    }

    fn is_string(&self) -> bool {
        matches!(self, Value::Json(_, Some(Token::String)) | Value::Jsonb(Item::String(_)))
    }
}

/// The values of the keys of an object.
pub(super) enum Object<'a> {
    Json(HashMap<Vec<u8>, Value<'a>>),
    Jsonb(Container<'a>),
}

impl<'a> Object<'a> {
    fn is_empty(&self) -> bool {
        match self {
            Object::Json(fields) => fields.is_empty(),
            Object::Jsonb(c) => c.is_empty(),
        }
    }

    fn get(&self, name: &str) -> Option<Value<'a>> {
        match self {
            Object::Json(fields) => fields.get(name.as_bytes()).cloned(),
            Object::Jsonb(c) => c.find(name.as_bytes()).map(Value::Jsonb),
        }
    }
}

/// What the errors call this.
const COMPOSITE: &str = "populate_composite";

/// Makes a value of a type from a whole document.
pub fn whole(
    s: &mut Session,
    document: Option<&Datum>,
    json: bool,
    (type_oid, type_mod): (Oid, i32),
    omit_quotes: bool,
) -> Read<Option<Datum>> {
    let text;
    let value = match document {
        None => Value::Null,
        Some(v) if json => Value::Json(Cow::Borrowed(v.as_bytes()?), None),
        Some(v) if omit_quotes => {
            text = unquote(Container::new(v)?)?;
            Value::Jsonb(Item::String(&text))
        }
        Some(v) => Value::Jsonb(Item::Container(Container::new(v)?)),
    };
    field(s, (type_oid, type_mod), None, None, &value, omit_quotes)
}

/// Makes a value of a type. `default` is the row an object changes, and `column` is for the errors.
fn field(
    s: &mut Session,
    (type_oid, type_mod): (Oid, i32),
    column: Option<&str>,
    default: Option<&Datum>,
    value: &Value<'_>,
    omit_quotes: bool,
) -> Read<Option<Datum>> {
    s.check_stack()?;
    let info = s.type_info(type_oid)?;
    let null = value.is_null();
    if info.kind == t::TYPTYPE_DOMAIN {
        let (base, base_mod) = domain::base(s, type_oid)?;
        if s.type_info(base)?.kind != t::TYPTYPE_COMPOSITE {
            let made = match null {
                true => None,
                false => field(s, (base, base_mod), column, None, value, omit_quotes)?,
            };
            return domain::check(s, type_oid, made);
        }
        if !value.is_string() {
            let desc = row_type(s, base, base_mod)?;
            return composite(s, type_oid, &desc, default, value);
        }
    }
    if null {
        return Ok(None);
    }
    if !value.is_string() {
        if info.kind == t::TYPTYPE_COMPOSITE || type_oid == t::RECORDOID {
            let desc = row_type(s, type_oid, type_mod)?;
            return composite(s, type_oid, &desc, default, value);
        }
        let subscripts = info.row.need(t::TYPSUBSCRIPT)?.as_oid()?;
        if info.element.is_valid() && subscripts == f::F_ARRAY_SUBSCRIPT_HANDLER {
            return array(s, (info.element, type_mod), column, value).map(Some);
        }
    }
    scalar(s, type_oid, type_mod, value, omit_quotes)
}

fn scalar(
    s: &mut Session,
    type_oid: Oid,
    type_mod: i32,
    value: &Value<'_>,
    omit_quotes: bool,
) -> Read<Option<Datum>> {
    let text = match value {
        Value::Null => return Ok(None),
        // For a document the string goes as one of it.
        Value::Json(text, Some(Token::String))
            if type_oid == t::JSONOID || type_oid == t::JSONBOID =>
        {
            let mut out = Vec::new();
            escape(text, &mut out);
            Cow::Owned(out)
        }
        Value::Json(text, _) => Cow::Borrowed(&**text),
        Value::Jsonb(Item::String(text)) if omit_quotes => Cow::Borrowed(*text),
        Value::Jsonb(item) if type_oid == t::JSONBOID => {
            return Ok(Some(Tree::from(*item).to_datum()?));
        }
        Value::Jsonb(item @ Item::String(_)) if type_oid == t::JSONOID => {
            let document = Tree::from(*item).to_datum()?;
            Cow::Owned(to_text(Container::new(&document)?)?)
        }
        Value::Jsonb(item) => Cow::Owned(item.to_text()?),
    };
    Io::new(s, type_oid, IoKind::Input)?.read(s, Some(&text), type_mod)
}

/// The keys of an object. `level` is that of the object in its document.
#[derive(Default)]
pub(super) struct Fields<'a> {
    level: usize,
    pub(super) fields: HashMap<Vec<u8>, Value<'a>>,
    start: usize,
    token: Option<Token>,
    scalar: Cow<'a, [u8]>,
}

impl<'a> Fields<'a> {
    pub(super) fn at(level: usize) -> Fields<'a> {
        Fields { level, ..Fields::default() }
    }

    pub(super) fn start(&mut self, lex: &Lexer<'a>) {
        if lex.level == self.level + 1 {
            self.start = lex.start;
            self.token = Some(lex.token);
        }
    }

    pub(super) fn scalar(&mut self, lex: &Lexer<'a>, text: Cow<'a, [u8]>) {
        if lex.level == self.level + 1 {
            self.scalar = text;
        }
    }

    pub(super) fn end(&mut self, lex: &Lexer<'a>, name: &[u8]) {
        if lex.level != self.level + 1 {
            return;
        }
        let text = match self.token {
            Some(Token::ObjectStart | Token::ArrayStart) => {
                Cow::Borrowed(&lex.input[self.start..lex.previous_end])
            }
            _ => std::mem::take(&mut self.scalar),
        };
        // A later key replaces the one before.
        self.fields.insert(name.to_vec(), Value::Json(text, self.token));
    }
}

fn wrong_kind<T>(kind: &str) -> Read<T> {
    Err(Fail::Hard(invalid(format!("cannot call {COMPOSITE} on {kind}"))))
}

impl<'a> Visitor<'a> for Fields<'a> {
    fn array_start(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        if lex.level == 0 { wrong_kind("an array") } else { Ok(()) }
    }

    fn scalar(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        _: Token,
    ) -> Read<()> {
        if lex.level == 0 {
            return wrong_kind("a scalar");
        }
        Fields::scalar(self, lex, text);
        Ok(())
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        _: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        self.start(lex);
        Ok(())
    }

    fn field_end(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        self.end(lex, &name);
        Ok(())
    }
}

/// Makes a row from an object, and tests it if `type_oid` is a domain.
pub(super) fn composite(
    s: &mut Session,
    type_oid: Oid,
    desc: &TupleDesc,
    default: Option<&Datum>,
    value: &Value<'_>,
) -> Read<Option<Datum>> {
    let made = if value.is_null() {
        None
    } else {
        let object = match value {
            Value::Json(text, _) => {
                let mut fields = Fields::default();
                parse(s, &mut Lexer::new(text, true), &mut fields)?;
                Object::Json(fields.fields)
            }
            Value::Jsonb(Item::Container(c)) if c.is_object() => Object::Jsonb(*c),
            Value::Jsonb(Item::Container(c)) if !c.is_scalar() => {
                return soft(invalid(format!("cannot call {COMPOSITE} on an array")));
            }
            _ => return soft(invalid(format!("cannot call {COMPOSITE} on a scalar"))),
        };
        Some(record(s, desc, default, &object)?)
    };
    if type_oid != desc.type_oid && type_oid != t::RECORDOID {
        return domain::check(s, type_oid, made);
    }
    Ok(made)
}

/// Makes a row from the values of the keys with the names of its columns.
pub(super) fn record(
    s: &mut Session,
    desc: &TupleDesc,
    default: Option<&Datum>,
    object: &Object<'_>,
) -> Read<Datum> {
    let mut values = match default {
        Some(row) if object.is_empty() => return Ok(row.clone()),
        Some(row) => deform(s, row)?.1.0,
        None => Vec::new(),
    };
    values.resize(desc.len(), None);
    for (column, slot) in desc.attributes.iter().zip(&mut values) {
        if column.dropped {
            *slot = None;
            continue;
        }
        let found = object.get(&column.name);
        // The columns of a row that was given are right. In a new one a null has to pass its domain too.
        if default.is_some() && found.is_none() {
            continue;
        }
        let value = found.unwrap_or(Value::Null);
        let wanted = (column.type_oid, column.type_mod);
        *slot = field(s, wanted, Some(&column.name), slot.as_ref(), &value, false)?;
    }
    Ok(form(s, desc, Row(values))?)
}

/// An array while its elements come.
struct Elements<'c> {
    element: (Oid, i32),
    column: Option<&'c str>,
    /// The length of each dimension, once known. There are none until the first element that is not an array.
    lengths: Vec<Option<i32>>,
    /// How many there are in the part that is open of each dimension.
    sizes: Vec<i32>,
    values: Vec<Option<Datum>>,
}

impl Elements<'_> {
    /// The error of something that is not an array where one is needed.
    #[cold]
    fn expected<T>(&self, dimension: usize) -> Read<T> {
        let error = SqlError::new(states::INVALID_TEXT_REPRESENTATION, "expected JSON array");
        let place: String =
            self.sizes.iter().take(dimension).map(|size| format!("[{size}]")).collect();
        soft(match (self.column, dimension) {
            (None, 0) => error,
            (Some(column), 0) => error.hint(format!("See the value of key \"{column}\".")),
            (None, _) => error.hint(format!("See the array element {place}.")),
            (Some(column), _) => {
                error.hint(format!("See the array element {place} of key \"{column}\"."))
            }
        })
    }

    fn known(&self) -> bool {
        !self.lengths.is_empty()
    }

    fn set_dimensions(&mut self, count: usize) -> Read<()> {
        if count == 0 {
            return self.expected(0);
        }
        self.lengths = vec![None; count];
        self.sizes = vec![0; count];
        Ok(())
    }

    /// An array of a dimension ends.
    fn close(&mut self, dimension: usize) -> Read<()> {
        let size = std::mem::take(&mut self.sizes[dimension]);
        if *self.lengths[dimension].get_or_insert(size) != size {
            let detail = "Multidimensional arrays must have sub-arrays with matching dimensions.";
            let message = "malformed JSON array";
            return soft(
                SqlError::new(states::INVALID_TEXT_REPRESENTATION, message).detail(detail),
            );
        }
        if let Some(outer) = dimension.checked_sub(1) {
            self.sizes[outer] += 1;
        }
        Ok(())
    }

    fn add(&mut self, s: &mut Session, dimension: usize, value: &Value<'_>) -> Read<()> {
        let value = field(s, self.element, None, None, value, false)?;
        self.values.push(value);
        self.sizes[dimension - 1] += 1;
        Ok(())
    }

    fn add_all(&mut self, s: &mut Session, item: Item<'_>, dimension: usize) -> Read<()> {
        s.check_stack()?;
        let array = match item {
            Item::Container(c) if c.is_array() && !c.is_scalar() => c,
            _ => return self.expected(dimension - 1),
        };
        let nested = matches!(array.get(0), Some(Item::Container(c)) if c.is_array());
        if !self.known() && !nested {
            self.set_dimensions(dimension)?;
        }
        for item in array.elements() {
            if self.known() && dimension >= self.lengths.len() {
                self.add(s, dimension, &Value::Jsonb(item))?;
            } else {
                self.add_all(s, item, dimension + 1)?;
                self.close(dimension)?;
            }
        }
        Ok(())
    }
}

/// Reads an array of a text.
struct Reader<'x, 'c, 'a> {
    to: &'x mut Elements<'c>,
    start: usize,
    token: Option<Token>,
    scalar: Option<Cow<'a, [u8]>>,
}

impl<'a> Visitor<'a> for Reader<'_, '_, 'a> {
    fn object_start(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        if !self.to.known() {
            return self.to.set_dimensions(lex.level);
        }
        if lex.level < self.to.lengths.len() { self.to.expected(lex.level) } else { Ok(()) }
    }

    fn array_end(&mut self, _: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        if !self.to.known() {
            self.to.set_dimensions(lex.level + 1)?;
        }
        if lex.level < self.to.lengths.len() { self.to.close(lex.level) } else { Ok(()) }
    }

    fn element_start(&mut self, _: &mut Session, lex: &Lexer<'a>, _: bool) -> Read<()> {
        if !self.to.known() || lex.level == self.to.lengths.len() {
            (self.start, self.token, self.scalar) = (lex.start, Some(lex.token), None);
        }
        Ok(())
    }

    fn element_end(&mut self, s: &mut Session, lex: &Lexer<'a>, null: bool) -> Read<()> {
        if lex.level != self.to.lengths.len() {
            return Ok(());
        }
        let value = match self.scalar.take() {
            _ if null => Value::Null,
            Some(text) => Value::Json(text, self.token),
            None => {
                Value::Json(Cow::Borrowed(&lex.input[self.start..lex.previous_end]), self.token)
            }
        };
        self.to.add(s, lex.level, &value)
    }

    fn scalar(
        &mut self,
        _: &mut Session,
        lex: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        _: Token,
    ) -> Read<()> {
        if !self.to.known() {
            self.to.set_dimensions(lex.level)?;
        } else if lex.level < self.to.lengths.len() {
            return self.to.expected(lex.level);
        }
        if lex.level == self.to.lengths.len() {
            self.scalar = Some(text);
        }
        Ok(())
    }
}

fn array(
    s: &mut Session,
    element: (Oid, i32),
    column: Option<&str>,
    value: &Value<'_>,
) -> Read<Datum> {
    let mut to = Elements { element, column, lengths: vec![], sizes: vec![], values: vec![] };
    match value {
        Value::Null => return to.expected(0),
        Value::Json(text, _) => {
            let mut reader = Reader { to: &mut to, start: 0, token: None, scalar: None };
            parse(s, &mut Lexer::new(text, true), &mut reader)?;
        }
        Value::Jsonb(item) => {
            to.add_all(s, *item, 1)?;
            to.lengths[0] = to.sizes.first().copied();
        }
    }
    let lengths: Vec<i32> = to.lengths.iter().map(|length| length.unwrap_or(0)).collect();
    let lower = vec![1; lengths.len()];
    let array = construct(element.0, lengths, lower, to.values)?;
    Ok(put_together(s, &array)?)
}
