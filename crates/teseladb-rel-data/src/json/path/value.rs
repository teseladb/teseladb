//! What a path gives while it runs: a value with the document it is in, so that nothing is copied to go down into it.

use std::borrow::Cow;
use std::ops::Deref;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::{Datum, Oid, Session, SqlError, SqlResult};
use teseladb_rel_types::numeric::Numeric;

use crate::json::jsonb::{Container, Item, Tree, type_name};
use crate::support::Io;
use crate::support::call::IoKind;

/// Part of the bytes of a document or of a path.
#[derive(Clone, Debug)]
pub(in crate::json) struct Span {
    bytes: Rc<[u8]>,
    from: usize,
    to: usize,
}

impl Span {
    /// A part of `bytes`, which has to be taken from them.
    pub fn of(bytes: &Rc<[u8]>, part: &[u8]) -> Span {
        let from = (part.as_ptr() as usize).wrapping_sub(bytes.as_ptr() as usize);
        if bytes.get(from..from.saturating_add(part.len())).is_some() {
            return Span { bytes: bytes.clone(), from, to: from + part.len() };
        }
        Span::whole(part.into())
    }

    pub fn whole(bytes: Rc<[u8]>) -> Span {
        let to = bytes.len();
        Span { bytes, from: 0, to }
    }

    /// Where it starts.
    pub fn start(&self) -> usize {
        self.from
    }
}

impl AsRef<[u8]> for Span {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl Deref for Span {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes[self.from..self.to]
    }
}

/// A date or an instant, with the seconds west of its zone.
#[derive(Clone, Debug)]
pub(in crate::json) struct Moment {
    pub value: Datum,
    pub type_oid: Oid,
    pub offset: i32,
}

/// An item of the sequence a path gives.
#[derive(Clone, Debug)]
pub(in crate::json) enum Value {
    Null,
    Bool(bool),
    /// The bytes of a `numeric`.
    Number(Span),
    String(Span),
    Moment(Moment),
    /// An array or an object.
    Container(Span),
}

impl From<Numeric> for Value {
    fn from(number: Numeric) -> Value {
        Value::Number(Span::whole(number.to_bytes().into()))
    }
}

impl Value {
    pub fn text(text: impl Into<Rc<[u8]>>) -> Value {
        Value::String(Span::whole(text.into()))
    }

    /// An item of a document.
    pub fn of(document: &Rc<[u8]>, item: &Item<'_>) -> Value {
        match item {
            Item::Null => Value::Null,
            Item::Bool(v) => Value::Bool(*v),
            Item::Numeric(bytes) => Value::Number(Span::of(document, bytes)),
            Item::String(bytes) => Value::String(Span::of(document, bytes)),
            Item::Container(c) => match c.scalar() {
                Some(item) => Value::of(document, &item),
                None => Value::Container(Span::of(document, c.bytes())),
            },
        }
    }

    /// A whole document.
    pub fn document(document: &Datum) -> SqlResult<Value> {
        let Datum::Bytes(bytes) = document else {
            return Err(SqlError::internal("a jsonb value without bytes"));
        };
        Ok(Value::of(bytes, &Container::new(document)?.as_item()))
    }

    /// The array or the object, if it is one.
    pub fn container(&self) -> Option<Container<'_>> {
        match self {
            Value::Container(span) => Some(Container::of(span)),
            _ => None,
        }
    }

    /// The array, if it is one.
    pub fn array(&self) -> Option<Container<'_>> {
        self.container().filter(Container::is_array)
    }

    /// The object, if it is one.
    pub fn object(&self) -> Option<Container<'_>> {
        self.container().filter(Container::is_object)
    }

    /// The number, if it is one.
    pub fn number(&self) -> SqlResult<Option<Numeric>> {
        match self {
            Value::Number(bytes) => Numeric::from_bytes(bytes).map(Some),
            _ => Ok(None),
        }
    }

    /// An item taken from this one.
    pub fn inner(&self, item: &Item<'_>) -> Value {
        match self {
            Value::Container(span) => Value::of(&span.bytes, item),
            _ => Value::Null,
        }
    }

    /// What `.type()` gives.
    pub fn type_name(&self) -> SqlResult<&'static str> {
        Ok(match self {
            Value::Null => type_name(&Item::Null),
            Value::Bool(_) => type_name(&Item::Bool(true)),
            Value::Number(_) => type_name(&Item::Numeric(&[])),
            Value::String(_) => type_name(&Item::String(&[])),
            Value::Container(span) => type_name(&Item::Container(Container::of(span))),
            Value::Moment(moment) => match moment.type_oid {
                t::DATEOID => "date",
                t::TIMEOID => "time without time zone",
                t::TIMETZOID => "time with time zone",
                t::TIMESTAMPOID => "timestamp without time zone",
                t::TIMESTAMPTZOID => "timestamp with time zone",
                other => {
                    return Err(SqlError::internal(format!(
                        "unrecognized jsonb value datetime type: {}",
                        other.0
                    )));
                }
            },
        })
    }

    /// What to write in a document.
    pub fn tree(&self, s: &mut Session) -> SqlResult<Tree<'_>> {
        Ok(match self {
            Value::Null => Tree::Null,
            Value::Bool(v) => Tree::Bool(*v),
            Value::Number(bytes) => Tree::Numeric(Cow::Borrowed(bytes)),
            Value::String(bytes) => Tree::String(Cow::Borrowed(bytes)),
            Value::Container(bytes) => Tree::Written(Cow::Borrowed(bytes)),
            Value::Moment(moment) => Tree::String(Cow::Owned(super::datetime::to_text(s, moment)?)),
        })
    }

    /// The text of a value alone, as its type writes it.
    pub fn to_text(&self, s: &mut Session) -> SqlResult<Vec<u8>> {
        match self {
            Value::Bool(v) => Ok(if *v { b"t".to_vec() } else { b"f".to_vec() }),
            Value::Moment(moment) => {
                let mut output = Io::new(s, moment.type_oid, IoKind::Output)?;
                Ok(output.write(s, &moment.value)?.to_vec())
            }
            Value::Number(bytes) => Item::Numeric(bytes).to_text(),
            Value::String(bytes) => Ok(bytes.to_vec()),
            Value::Container(bytes) => crate::json::jsonb::to_text(Container::of(bytes)),
            Value::Null => Item::Null.to_text(),
        }
    }

    /// The document with this value.
    pub fn to_datum(&self, s: &mut Session) -> SqlResult<Datum> {
        self.tree(s)?.to_datum()
    }
}

/// An array with some items.
pub(in crate::json) fn wrap(s: &mut Session, items: &[Value]) -> SqlResult<Datum> {
    let items = items.iter().map(|v| v.tree(s)).collect::<SqlResult<_>>()?;
    Tree::Array(items, false).to_datum()
}
