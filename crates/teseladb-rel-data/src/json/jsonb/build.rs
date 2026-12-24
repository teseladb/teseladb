//! Makes the bytes of a `jsonb` from its parts, given in order.

use std::borrow::Cow;

use teseladb_rel_core::{Datum, SqlError, SqlResult, states};

use super::container::{
    ARRAY, CONTAINER, Container, FALSE, HAS_OFFSET, Item, KIND, LENGTH, NULL, NUMBER_HEADER,
    NUMERIC, OBJECT, SCALAR, STRIDE, STRING, TRUE, Token, key_order,
};
use crate::json::unique::duplicate_key;
use crate::support::MAX_VALUE;

/// A value to write.
#[derive(Clone, Debug)]
pub enum Tree<'a> {
    /// `null`
    Null,
    /// A string.
    String(Cow<'a, [u8]>),
    /// The bytes of a `numeric`.
    Numeric(Cow<'a, [u8]>),
    /// `true` or `false`
    Bool(bool),
    /// An array, or a value alone.
    Array(Vec<Tree<'a>>, bool),
    /// An object, its keys in order.
    Object(Vec<(Cow<'a, [u8]>, Tree<'a>)>),
    /// A container already written.
    Written(Cow<'a, [u8]>),
}

impl<'a> From<Item<'a>> for Tree<'a> {
    fn from(item: Item<'a>) -> Tree<'a> {
        match item {
            Item::Null => Tree::Null,
            Item::String(text) => Tree::String(Cow::Borrowed(text)),
            Item::Numeric(bytes) => Tree::Numeric(Cow::Borrowed(bytes)),
            Item::Bool(v) => Tree::Bool(v),
            // A value alone goes without its array.
            Item::Container(c) => match c.scalar() {
                Some(item) => Tree::from(item),
                None => Tree::Written(Cow::Borrowed(c.bytes())),
            },
        }
    }
}

impl Tree<'_> {
    /// The value without what it borrows.
    pub fn into_owned(self) -> Tree<'static> {
        match self {
            Tree::Null => Tree::Null,
            Tree::String(v) => Tree::String(Cow::Owned(v.into_owned())),
            Tree::Numeric(v) => Tree::Numeric(Cow::Owned(v.into_owned())),
            Tree::Bool(v) => Tree::Bool(v),
            Tree::Array(items, raw) => {
                Tree::Array(items.into_iter().map(Tree::into_owned).collect(), raw)
            }
            Tree::Object(pairs) => Tree::Object(
                pairs
                    .into_iter()
                    .map(|(k, v)| (Cow::Owned(k.into_owned()), v.into_owned()))
                    .collect(),
            ),
            Tree::Written(v) => Tree::Written(Cow::Owned(v.into_owned())),
        }
    }

    /// The document with this value.
    pub fn to_datum(&self) -> SqlResult<Datum> {
        self.to_bytes().map(Datum::from)
    }

    fn to_bytes(&self) -> SqlResult<Vec<u8>> {
        let mut out = Vec::new();
        match self {
            Tree::Array(..) | Tree::Object(_) => {
                self.write(&mut out)?;
            }
            Tree::Written(bytes) => out.extend_from_slice(bytes),
            scalar => {
                let header = 1 | ARRAY | SCALAR;
                write_container(&mut out, header, 1, "array", |_, out| scalar.write(out))?;
            }
        }
        if out.len() > MAX_VALUE {
            let message = format!("invalid memory alloc request size {}", out.len());
            return Err(SqlError::internal(message));
        }
        Ok(out)
    }

    /// Writes the value and gives its entry.
    fn write(&self, out: &mut Vec<u8>) -> SqlResult<u32> {
        let start = out.len();
        let kind = match self {
            Tree::Null => NULL,
            Tree::Bool(true) => TRUE,
            Tree::Bool(false) => FALSE,
            Tree::String(text) => {
                out.extend_from_slice(text);
                STRING
            }
            Tree::Numeric(bytes) => {
                align(out);
                let length = (bytes.len() + NUMBER_HEADER) as u32;
                out.extend_from_slice(&(length << 2).to_le_bytes());
                out.extend_from_slice(bytes);
                NUMERIC
            }
            Tree::Written(bytes) => {
                align(out);
                out.extend_from_slice(bytes);
                CONTAINER
            }
            Tree::Array(items, raw) => {
                let header = items.len() as u32 | ARRAY | if *raw { SCALAR } else { 0 };
                write_container(out, header, items.len(), "array", |n, out| items[n].write(out))?;
                CONTAINER
            }
            Tree::Object(pairs) => {
                let count = pairs.len();
                write_container(out, count as u32 | OBJECT, count * 2, "object", |n, out| {
                    if n >= count {
                        return pairs[n - count].1.write(out);
                    }
                    out.extend_from_slice(&pairs[n].0);
                    Ok(STRING | pairs[n].0.len() as u32)
                })?;
                CONTAINER
            }
        };
        Ok(kind | (out.len() - start) as u32)
    }
}

fn align(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(4), 0);
}

fn write_container(
    out: &mut Vec<u8>,
    header: u32,
    entries: usize,
    name: &str,
    mut write: impl FnMut(usize, &mut Vec<u8>) -> SqlResult<u32>,
) -> SqlResult<()> {
    let too_large = || {
        SqlError::new(
            states::PROGRAM_LIMIT_EXCEEDED,
            format!("total size of jsonb {name} elements exceeds the maximum of {LENGTH} bytes"),
        )
    };
    let base = out.len();
    align(out);
    out.extend_from_slice(&header.to_le_bytes());
    let mut at = out.len();
    out.resize(at + entries * 4, 0);
    let mut total = 0usize;
    for n in 0..entries {
        let start = out.len();
        let mut entry = write(n, out)?;
        total += out.len() - start;
        if total > LENGTH as usize {
            return Err(too_large());
        }
        if n % STRIDE == 0 {
            entry = (entry & KIND) | total as u32 | HAS_OFFSET;
        }
        out[at..at + 4].copy_from_slice(&entry.to_le_bytes());
        at += 4;
    }
    if out.len() - base > LENGTH as usize {
        return Err(too_large());
    }
    Ok(())
}

/// The most levels that wait for the end to be written.
const DEPTH: usize = 64;

/// What is being built inside a container.
#[derive(Clone, Debug)]
enum Frame<'a> {
    Array {
        items: Vec<Tree<'a>>,
        raw: bool,
    },
    Object {
        pairs: Vec<(Cow<'a, [u8]>, Tree<'a>)>,
        key: Option<Cow<'a, [u8]>>,
        unique: bool,
        skip_nulls: bool,
    },
}

/// Takes the parts of a document in order.
#[derive(Clone, Debug, Default)]
pub struct Builder<'a> {
    open: Vec<Frame<'a>>,
    result: Option<Tree<'a>>,
}

impl<'a> Builder<'a> {
    /// Whether nothing is open.
    pub fn is_top(&self) -> bool {
        self.open.is_empty()
    }

    /// Starts an array.
    pub fn begin_array(&mut self) {
        self.open.push(Frame::Array { items: Vec::new(), raw: false });
    }

    /// Starts an object.
    pub fn begin_object(&mut self) {
        self.begin_object_with(false, false);
    }

    /// Starts an object that fails with a repeated key, or that leaves the nulls out.
    pub fn begin_object_with(&mut self, unique: bool, skip_nulls: bool) {
        self.open.push(Frame::Object { pairs: Vec::new(), key: None, unique, skip_nulls });
    }

    /// Ends the array or the object that is open.
    pub fn end(&mut self) -> SqlResult<()> {
        let Some(frame) = self.open.pop() else {
            return Err(SqlError::internal("a jsonb container ends without its start"));
        };
        let mut tree = match frame {
            Frame::Array { items, raw } => Tree::Array(items, raw),
            Frame::Object { pairs, unique, skip_nulls, .. } => {
                Tree::Object(sort_pairs(pairs, unique, skip_nulls)?)
            }
        };
        if self.open.is_empty() {
            self.result = Some(tree);
            return Ok(());
        }
        if self.open.len() > DEPTH {
            tree = Tree::Written(Cow::Owned(tree.to_bytes()?));
        }
        self.add(tree)
    }

    /// A key.
    pub fn key(&mut self, name: impl Into<Cow<'a, [u8]>>) -> SqlResult<()> {
        match self.open.last_mut() {
            Some(Frame::Object { key, .. }) => {
                *key = Some(name.into());
                Ok(())
            }
            _ => Err(SqlError::internal("unexpected parent of nested structure")),
        }
    }

    /// A value of a key or an element. One alone is the document.
    pub fn add(&mut self, value: Tree<'a>) -> SqlResult<()> {
        match self.open.last_mut() {
            None => self.result = Some(value),
            Some(Frame::Array { items, .. }) => {
                if items.len() >= LENGTH as usize {
                    return Err(too_many("array elements"));
                }
                items.push(value);
            }
            Some(Frame::Object { pairs, key, .. }) => {
                if pairs.len() >= LENGTH as usize {
                    return Err(too_many("object pairs"));
                }
                let Some(key) = key.take() else {
                    return Err(SqlError::internal("a jsonb value without its key"));
                };
                pairs.push((key, value));
            }
        }
        Ok(())
    }

    /// A string.
    pub fn string(&mut self, text: impl Into<Cow<'a, [u8]>>) -> SqlResult<()> {
        self.add(Tree::String(text.into()))
    }

    /// A step over another document.
    pub fn push(&mut self, token: Token<'a>) -> SqlResult<()> {
        match token {
            Token::ArrayStart(_, raw) => self.open.push(Frame::Array { items: Vec::new(), raw }),
            Token::ObjectStart(_) => self.begin_object(),
            Token::ArrayEnd | Token::ObjectEnd => self.end()?,
            Token::Key(key) => self.key(key)?,
            Token::Item(item) => self.add(item.into())?,
        }
        Ok(())
    }

    /// The value.
    pub fn tree(self) -> SqlResult<Tree<'a>> {
        self.result.ok_or_else(|| SqlError::internal("a jsonb value without its end"))
    }

    /// The document.
    pub fn finish(self) -> SqlResult<Datum> {
        self.tree()?.to_datum()
    }
}

#[cold]
fn too_many(what: &str) -> SqlError {
    let message = format!("number of jsonb {what} exceeds the maximum allowed ({LENGTH})");
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message)
}

/// Sorts the pairs. Of a repeated key, the last one is left, and the last that is not null when those are left out.
fn sort_pairs<'a>(
    mut pairs: Vec<(Cow<'a, [u8]>, Tree<'a>)>,
    unique: bool,
    skip_nulls: bool,
) -> SqlResult<Vec<(Cow<'a, [u8]>, Tree<'a>)>> {
    // The sort keeps the order of the equal ones, so the last written goes first.
    pairs.reverse();
    pairs.sort_by(|a, b| key_order(&a.0, &b.0));
    if unique && pairs.windows(2).any(|two| two[0].0 == two[1].0) {
        return Err(duplicate_key());
    }
    if skip_nulls {
        pairs.retain(|p| !matches!(p.1, Tree::Null));
    }
    pairs.dedup_by(|b, a| a.0 == b.0);
    Ok(pairs)
}

/// The document of a container.
impl From<Container<'_>> for Datum {
    fn from(c: Container<'_>) -> Datum {
        Datum::bytes(c.bytes())
    }
}
