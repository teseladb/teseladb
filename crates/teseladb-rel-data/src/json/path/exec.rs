//! Runs a path over a document. Translated from utils/adt/jsonpath_exec.c of the reference (see NOTICE).

use teseladb_rel_core::{Datum, Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_types::numeric::{self, Numeric};

use super::flat::{Node, open};
use super::kind::Kind;
use super::value::{Span, Value};
use super::vars::Vars;
use crate::json::jsonb::Tree;

/// How a path, or a part of it, ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::json) enum Outcome {
    /// It gives something.
    Found,
    /// It gives nothing.
    Nothing,
    /// There was an error, and the caller asked for no errors.
    Failed,
}

pub(in crate::json) type Run = SqlResult<Outcome>;

/// Where the items go. Without it, the path stops when it finds one.
pub(in crate::json) type Sink<'f> = Option<&'f mut Vec<Value>>;

/// The object the identifiers of `.keyvalue()` count from.
#[derive(Clone, Copy, Debug, Default)]
struct Base {
    start: usize,
    id: i64,
}

/// What a path knows while it runs.
pub(super) struct Exec<'a> {
    pub path: &'a Datum,
    pub vars: &'a Vars,
    root: Value,
    current: Value,
    base: Base,
    last_id: i64,
    /// The size of the array whose subscripts are being read, for `last`.
    array_size: Option<usize>,
    /// Whether arrays are opened and values alone are taken as arrays when that is needed.
    pub lax: bool,
    /// Whether what is not in the document is not an error.
    ignore_structure: bool,
    /// Whether errors of the data fail.
    pub throws: bool,
    /// Whether the time zone of the session may be used.
    pub zoned: bool,
}

/// Runs a path. `found` gets the items; without it, it is only known whether there are any.
pub(in crate::json) fn run(
    s: &mut Session,
    path: &Datum,
    vars: &Vars,
    document: &Datum,
    throws: bool,
    found: Sink<'_>,
    zoned: bool,
) -> Run {
    let (lax, first) = open(path.as_bytes()?)?;
    let root = Value::document(document)?;
    let mut exec = Exec {
        path,
        vars,
        current: root.clone(),
        root: root.clone(),
        base: Base::default(),
        last_id: 1 + vars.count()? as i64,
        array_size: None,
        lax,
        ignore_structure: lax,
        throws,
        zoned,
    };
    if !lax && found.is_none() {
        // The whole path has to run to know that there are no errors.
        let mut all = Vec::new();
        return Ok(match exec.item(s, &first, &root, Some(&mut all))? {
            Outcome::Failed => Outcome::Failed,
            _ if all.is_empty() => Outcome::Nothing,
            _ => Outcome::Found,
        });
    }
    exec.item(s, &first, &root, found)
}

pub(super) fn error(code: SqlState, message: impl Into<String>) -> SqlError {
    SqlError::new(code, message)
}

/// Where the first of some accessors of a path has to be applied.
#[derive(Clone, Copy, Debug)]
struct Levels {
    now: u32,
    first: u32,
    last: u32,
}

const ONE_LEVEL: Levels = Levels { now: 1, first: 1, last: 1 };

impl Exec<'_> {
    /// An error of the data, which the caller may have asked not to have.
    pub fn fail(&self, make: impl FnOnce() -> SqlError) -> Run {
        if self.throws { Err(make()) } else { Ok(Outcome::Failed) }
    }

    /// Runs an item, going into the arrays in lax mode.
    pub fn item(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        found: Sink<'_>,
    ) -> Run {
        self.item_with(s, node, value, found, self.lax)
    }

    /// Goes on with the next item, or gives the value if it was the last one.
    pub fn next(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        found: Sink<'_>,
    ) -> Run {
        match node.next()? {
            Some(next) => self.item(s, &next, value, found),
            None => {
                if let Some(found) = found {
                    found.push(value.clone());
                }
                Ok(Outcome::Found)
            }
        }
    }

    fn item_with(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        found: Sink<'_>,
        unwrap: bool,
    ) -> Run {
        s.check_stack()?;
        s.check()?;
        let kind = node.kind;
        // Only its existence is asked for.
        let enough = !node.has_next() && found.is_none();
        match kind {
            Kind::Null | Kind::Bool | Kind::Numeric | Kind::String | Kind::Variable => {
                if enough && kind != Kind::Variable {
                    return Ok(Outcome::Found);
                }
                let base = self.base;
                let constant = self.constant(s, node)?;
                let done = self.next(s, node, &constant, found);
                self.base = base;
                done
            }
            Kind::And
            | Kind::Or
            | Kind::Not
            | Kind::IsUnknown
            | Kind::Equal
            | Kind::NotEqual
            | Kind::Less
            | Kind::Greater
            | Kind::LessOrEqual
            | Kind::GreaterOrEqual
            | Kind::Exists
            | Kind::StartsWith
            | Kind::LikeRegex => {
                let truth = self.test(s, node, value, true)?;
                if enough {
                    return Ok(Outcome::Found);
                }
                self.next(s, node, &truth.map_or(Value::Null, Value::Bool), found)
            }
            Kind::Add => self.arithmetic(s, node, value, numeric::add, found),
            Kind::Sub => self.arithmetic(s, node, value, numeric::sub, found),
            Kind::Mul => self.arithmetic(s, node, value, numeric::mul, found),
            Kind::Div => self.arithmetic(s, node, value, numeric::div, found),
            Kind::Mod => self.arithmetic(s, node, value, numeric::rem, found),
            Kind::Plus | Kind::Minus => self.sign(s, node, value, found),
            Kind::AnyArray => {
                if value.array().is_some() {
                    let next = node.next()?;
                    return self.elements(s, next.as_ref(), value, found, self.lax);
                }
                if self.lax {
                    return self.next(s, node, value, found);
                }
                self.structure(states::SQL_JSON_ARRAY_NOT_FOUND, || {
                    "jsonpath wildcard array accessor can only be applied to an array".into()
                })
            }
            Kind::AnyKey => {
                if value.object().is_some() {
                    let next = node.next()?;
                    let lax = self.lax;
                    return self.any(s, next.as_ref(), value, found, ONE_LEVEL, false, lax);
                }
                if unwrap && value.array().is_some() {
                    return self.elements(s, Some(node), value, found, false);
                }
                self.structure(states::SQL_JSON_OBJECT_NOT_FOUND, || {
                    "jsonpath wildcard member accessor can only be applied to an object".into()
                })
            }
            Kind::IndexArray => self.subscripts(s, node, value, found),
            Kind::Any => self.any_level(s, node, value, found),
            Kind::Key => {
                let key = node.text()?;
                if let Some(object) = value.object() {
                    if let Some(item) = object.find(key) {
                        return self.next(s, node, &value.inner(&item), found);
                    }
                    return self.structure(states::SQL_JSON_MEMBER_NOT_FOUND, || {
                        let key = String::from_utf8_lossy(key);
                        format!("JSON object does not contain key \"{key}\"")
                    });
                }
                if unwrap && value.array().is_some() {
                    return self.elements(s, Some(node), value, found, false);
                }
                self.structure(states::SQL_JSON_MEMBER_NOT_FOUND, || {
                    "jsonpath member accessor can only be applied to an object".into()
                })
            }
            Kind::Current => {
                let current = self.current.clone();
                self.next(s, node, &current, found)
            }
            Kind::Root => {
                let root = self.root.clone();
                let base = self.set_base(&root, 0);
                let done = self.next(s, node, &root, found);
                self.base = base;
                done
            }
            Kind::Filter => {
                if unwrap && value.array().is_some() {
                    return self.elements(s, Some(node), value, found, false);
                }
                let before = std::mem::replace(&mut self.current, value.clone());
                let truth = self.test(s, &node.arg()?, value, false);
                self.current = before;
                if truth? != Some(true) {
                    return Ok(Outcome::Nothing);
                }
                self.next(s, node, value, found)
            }
            Kind::Type => {
                let name = Value::text(value.type_name()?.as_bytes());
                self.next(s, node, &name, found)
            }
            Kind::Size => {
                let size = match value.array() {
                    Some(array) => array.len() as i64,
                    None if self.lax => 1,
                    None => {
                        return self.structure(states::SQL_JSON_ARRAY_NOT_FOUND, || {
                            let name = kind.name();
                            format!(
                                "jsonpath item method .{name}() can only be applied to an array"
                            )
                        });
                    }
                };
                self.next(s, node, &Numeric::from(size).into(), found)
            }
            Kind::Last => {
                let Some(size) = self.array_size else {
                    return Err(SqlError::internal(
                        "evaluating jsonpath LAST outside of array subscript",
                    ));
                };
                if enough {
                    return Ok(Outcome::Found);
                }
                self.next(s, node, &Numeric::from(size as i64 - 1).into(), found)
            }
            Kind::Subscript => {
                Err(SqlError::internal(format!("unrecognized jsonpath item type: {}", kind as u8)))
            }
            _ if unwrap && value.array().is_some() => {
                self.elements(s, Some(node), value, found, false)
            }
            Kind::KeyValue => self.key_value(s, node, value, found),
            _ => self.method(s, node, value, found),
        }
    }

    /// Something that is not in the document.
    fn structure(&self, code: SqlState, message: impl FnOnce() -> String) -> Run {
        if self.ignore_structure {
            return Ok(Outcome::Nothing);
        }
        self.fail(|| error(code, message()))
    }

    /// Runs the rest of the path with each element of an array.
    pub fn elements(
        &mut self,
        s: &mut Session,
        node: Option<&Node<'_>>,
        value: &Value,
        found: Sink<'_>,
        unwrap: bool,
    ) -> Run {
        self.any(s, node, value, found, ONE_LEVEL, false, unwrap)
    }

    /// Runs the rest of a path with what is in an array or an object, and in those inside it, between two levels.
    #[allow(clippy::too_many_arguments)]
    fn any(
        &mut self,
        s: &mut Session,
        node: Option<&Node<'_>>,
        value: &Value,
        mut found: Sink<'_>,
        levels: Levels,
        ignore_structure: bool,
        unwrap: bool,
    ) -> Run {
        s.check_stack()?;
        let mut done = Outcome::Nothing;
        let Some(container) = value.container().filter(|_| levels.now <= levels.last) else {
            return Ok(done);
        };
        let leaves = levels.first == u32::MAX && levels.last == u32::MAX;
        let (elements, pairs);
        let items: &mut dyn Iterator<Item = _> = if container.is_object() {
            pairs = container.pairs().map(|(_, item)| item);
            &mut { pairs }
        } else {
            elements = container.elements();
            &mut { elements }
        };
        for item in items {
            let inner = value.inner(&item);
            let nested = inner.container().is_some();
            if levels.now >= levels.first || (leaves && !nested) {
                match (node, found.as_deref_mut()) {
                    (Some(node), sink) => {
                        let before = self.ignore_structure;
                        self.ignore_structure |= ignore_structure;
                        let result = self.item_with(s, node, &inner, sink, unwrap);
                        self.ignore_structure = before;
                        done = result?;
                        if done == Outcome::Failed || (done == Outcome::Found && found.is_none()) {
                            break;
                        }
                    }
                    (None, Some(found)) => found.push(inner.clone()),
                    (None, None) => return Ok(Outcome::Found),
                }
            }
            if levels.now < levels.last && nested {
                let deeper = Levels { now: levels.now + 1, ..levels };
                let sink = found.as_deref_mut();
                done = self.any(s, node, &inner, sink, deeper, ignore_structure, unwrap)?;
                if done == Outcome::Failed || (done == Outcome::Found && found.is_none()) {
                    break;
                }
            }
        }
        Ok(done)
    }

    /// `.**`
    fn any_level(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        mut found: Sink<'_>,
    ) -> Run {
        let (first, last) = node.levels()?;
        let mut done = Outcome::Nothing;
        if first == 0 {
            let before = std::mem::replace(&mut self.ignore_structure, true);
            let result = self.next(s, node, value, found.as_deref_mut());
            self.ignore_structure = before;
            done = result?;
            if done == Outcome::Found && found.is_none() {
                return Ok(done);
            }
        }
        if value.container().is_some() {
            let levels = Levels { now: 1, first, last };
            let next = node.next()?;
            done = self.any(s, next.as_ref(), value, found, levels, true, self.lax)?;
        }
        Ok(done)
    }

    /// `[subscript, ...]`
    fn subscripts(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        found: Sink<'_>,
    ) -> Run {
        let array = value.array();
        if array.is_none() && !self.lax {
            return self.structure(states::SQL_JSON_ARRAY_NOT_FOUND, || {
                "jsonpath array accessor can only be applied to an array".into()
            });
        }
        let size = array.map_or(1, |a| a.len());
        let before = self.array_size.replace(size);
        let done = self.each_subscript(s, node, value, size, found);
        self.array_size = before;
        done
    }

    fn each_subscript(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        size: usize,
        mut found: Sink<'_>,
    ) -> Run {
        let mut done = Outcome::Nothing;
        for subscript in node.subscripts()? {
            let (from, to) = subscript?;
            let Some(first) = self.index(s, &from, value)? else { return Ok(Outcome::Failed) };
            let last = match to {
                Some(to) => match self.index(s, &to, value)? {
                    Some(last) => last,
                    None => return Ok(Outcome::Failed),
                },
                None => first,
            };
            let last_place = size as i64 - 1;
            let outside = first < 0 || first > last || i64::from(last) > last_place;
            if !self.ignore_structure && outside {
                return self.fail(|| {
                    error(
                        states::INVALID_SQL_JSON_SUBSCRIPT,
                        "jsonpath array subscript is out of bounds",
                    )
                });
            }
            done = Outcome::Nothing;
            for place in i64::from(first.max(0))..=i64::from(last).min(last_place) {
                let element = match value.array() {
                    Some(array) => match array.get(place as usize) {
                        Some(item) => value.inner(&item),
                        None => continue,
                    },
                    None => value.clone(),
                };
                done = self.next(s, node, &element, found.as_deref_mut())?;
                if done == Outcome::Failed || (done == Outcome::Found && found.is_none()) {
                    return Ok(done);
                }
            }
        }
        Ok(done)
    }

    /// The number a subscript gives, without its decimals. `None` is an error the caller asked not to have.
    fn index(&mut self, s: &mut Session, node: &Node<'_>, value: &Value) -> SqlResult<Option<i32>> {
        let mut items = Vec::new();
        if self.item(s, node, value, Some(&mut items))? == Outcome::Failed {
            return Ok(None);
        }
        let message = match &items[..] {
            [Value::Number(bytes)] => {
                let number = numeric::trunc(Numeric::from_bytes(bytes)?, 0)?;
                match number.to_integer::<i32>("integer") {
                    Ok(place) => return Ok(Some(place)),
                    Err(_) => "jsonpath array subscript is out of integer range",
                }
            }
            _ => "jsonpath array subscript is not a single numeric value",
        };
        self.fail(|| error(states::INVALID_SQL_JSON_SUBSCRIPT, message)).map(|_| None)
    }

    fn set_base(&mut self, value: &Value, id: i64) -> Base {
        let start = if let Value::Container(span) = value { span.start() } else { 0 };
        std::mem::replace(&mut self.base, Base { start, id })
    }

    /// The value of a literal or of a variable.
    fn constant(&mut self, s: &mut Session, node: &Node<'_>) -> SqlResult<Value> {
        let part = |bytes: &[u8]| match self.path {
            Datum::Bytes(path) => Span::of(path, bytes),
            _ => Span::whole(bytes.into()),
        };
        Ok(match node.kind {
            Kind::Null => Value::Null,
            Kind::Bool => Value::Bool(node.boolean()?),
            Kind::Numeric => Value::Number(part(node.number_bytes()?)),
            Kind::String => Value::String(part(node.text()?)),
            _ => {
                let name = node.text()?;
                let Some((value, start, id)) = self.vars.get(s, name)? else {
                    let name = String::from_utf8_lossy(name);
                    return Err(error(
                        states::UNDEFINED_OBJECT,
                        format!("could not find jsonpath variable \"{name}\""),
                    ));
                };
                if id > 0 {
                    self.base = Base { start, id };
                }
                value
            }
        })
    }

    /// `.keyvalue()`: an object with the key, the value and an identifier for each pair. The identifier has the number of
    /// the document in its billions, and where the object is in it in the rest.
    fn key_value(
        &mut self,
        s: &mut Session,
        node: &Node<'_>,
        value: &Value,
        mut found: Sink<'_>,
    ) -> Run {
        const EACH_DOCUMENT: i64 = 10_000_000_000;
        let (Value::Container(span), Some(object)) = (value, value.object()) else {
            return self.fail(|| {
                let name = node.kind.name();
                let message =
                    format!("jsonpath item method .{name}() can only be applied to an object");
                error(states::SQL_JSON_OBJECT_NOT_FOUND, message)
            });
        };
        let place = span.start() as i64 - self.base.start as i64;
        let id = Numeric::from(place + self.base.id * EACH_DOCUMENT).to_bytes();
        let mut done = Outcome::Nothing;
        for (key, item) in object.pairs() {
            if !node.has_next() && found.is_none() {
                return Ok(Outcome::Found);
            }
            let pairs = vec![
                (b"id".as_slice().into(), Tree::Numeric(id.as_slice().into())),
                (b"key".as_slice().into(), Tree::String(key.into())),
                (b"value".as_slice().into(), Tree::from(item)),
            ];
            let pair = Value::document(&Tree::Object(pairs).to_datum()?)?;
            let number = self.last_id;
            self.last_id += 1;
            let base = self.set_base(&pair, number);
            let result = self.next(s, node, &pair, found.as_deref_mut());
            self.base = base;
            done = result?;
            if done == Outcome::Failed || (done == Outcome::Found && found.is_none()) {
                return Ok(done);
            }
        }
        Ok(done)
    }
}
