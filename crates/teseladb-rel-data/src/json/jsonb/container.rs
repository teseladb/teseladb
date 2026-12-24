//! The bytes of a `jsonb`: a header with the number of elements, an entry with the kind and the length of each one, and
//! their bytes. An object has first the entries of its keys and then those of its values. One of every few entries has
//! where the element ends in place of its length, so that an element is found without adding all the lengths before it.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, SqlError, SqlResult};
use teseladb_rel_types::numeric::Numeric;

/// The bits of the length in an entry.
pub(super) const LENGTH: u32 = 0x0fff_ffff;
pub(super) const KIND: u32 = 0x7000_0000;
/// The entry has where the element ends.
pub(super) const HAS_OFFSET: u32 = 0x8000_0000;
pub(super) const STRING: u32 = 0;
pub(super) const NUMERIC: u32 = 0x1000_0000;
pub(super) const FALSE: u32 = 0x2000_0000;
pub(super) const TRUE: u32 = 0x3000_0000;
pub(super) const NULL: u32 = 0x4000_0000;
pub(super) const CONTAINER: u32 = 0x5000_0000;
/// One of this many entries has an offset.
pub(super) const STRIDE: usize = 32;

/// The bits of the number of elements in a header.
pub(super) const COUNT: u32 = 0x0fff_ffff;
/// A value alone goes as an array of one element with this mark.
pub(super) const SCALAR: u32 = 0x1000_0000;
/// The header of an object.
pub const OBJECT: u32 = 0x2000_0000;
/// The header of an array.
pub const ARRAY: u32 = 0x4000_0000;

/// The numbers go with their length before them, as they go in a row.
pub(super) const NUMBER_HEADER: usize = 4;

/// An array or an object. Its bytes are those this module wrote: what is out of them reads as nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Container<'a>(pub(super) &'a [u8]);

/// An element.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item<'a> {
    /// `null`
    Null,
    /// A string.
    String(&'a [u8]),
    /// The bytes of a `numeric`.
    Numeric(&'a [u8]),
    /// `true` or `false`
    Bool(bool),
    /// An array or an object.
    Container(Container<'a>),
}

impl Item<'_> {
    /// Whether it is not an array or an object.
    pub fn is_scalar(&self) -> bool {
        !matches!(self, Item::Container(_))
    }

    /// The order of the kinds.
    pub(super) fn rank(&self) -> u8 {
        match self {
            Item::Null => 0,
            Item::String(_) => 1,
            Item::Numeric(_) => 2,
            Item::Bool(_) => 3,
            Item::Container(c) if c.is_array() => ARRAY_RANK,
            Item::Container(_) => OBJECT_RANK,
        }
    }

    /// The number.
    pub fn numeric(&self) -> SqlResult<Numeric> {
        match self {
            Item::Numeric(bytes) => Numeric::from_bytes(bytes),
            _ => Err(SqlError::internal("a jsonb value is not a number")),
        }
    }

    /// Its text: that of a string without quotes, and that of the document of a container.
    pub fn to_text(&self) -> SqlResult<Vec<u8>> {
        Ok(match self {
            Item::Null => b"null".to_vec(),
            Item::String(text) => text.to_vec(),
            Item::Numeric(_) => self.numeric()?.to_text().into_bytes(),
            Item::Bool(true) => b"true".to_vec(),
            Item::Bool(false) => b"false".to_vec(),
            Item::Container(c) => super::to_text(*c)?,
        })
    }
}

/// `jbvArray` goes after the values alone, and `jbvObject` after it.
pub(super) const ARRAY_RANK: u8 = 0x10;
pub(super) const OBJECT_RANK: u8 = 0x11;

/// The order of the keys of an object: the shorter ones first.
pub fn key_order(a: &[u8], b: &[u8]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

impl<'a> Container<'a> {
    /// The document of a value.
    pub fn new(value: &'a Datum) -> SqlResult<Container<'a>> {
        let root = Container(value.as_bytes()?);
        let entries = root.len() * if root.is_object() { 2 } else { 1 };
        if root.0.len() < 4 + entries * 4 || !(root.is_object() || root.is_array()) {
            return Err(SqlError::internal("unknown type of jsonb container"));
        }
        Ok(root)
    }

    /// An array or an object from the bytes of another one.
    pub(in crate::json) fn of(bytes: &'a [u8]) -> Container<'a> {
        Container(bytes)
    }

    /// Its bytes.
    pub fn bytes(&self) -> &'a [u8] {
        self.0
    }

    fn word(&self, n: usize) -> u32 {
        let at = n * 4;
        self.0.get(at..at + 4).and_then(|b| b.try_into().ok()).map_or(0, u32::from_le_bytes)
    }

    fn header(&self) -> u32 {
        self.word(0)
    }

    /// The number of elements, or of pairs.
    pub fn len(&self) -> usize {
        (self.header() & COUNT) as usize
    }

    /// Whether it has nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether it is an array, or a value alone.
    pub fn is_array(&self) -> bool {
        self.header() & ARRAY != 0
    }

    /// Whether it is an object.
    pub fn is_object(&self) -> bool {
        self.header() & OBJECT != 0
    }

    /// Whether it is a value alone.
    pub fn is_scalar(&self) -> bool {
        self.header() & SCALAR != 0
    }

    fn entry(&self, n: usize) -> u32 {
        self.word(n + 1)
    }

    /// Where an element starts.
    fn offset(&self, n: usize) -> usize {
        let mut offset = 0;
        for i in (0..n).rev() {
            let entry = self.entry(i);
            offset += (entry & LENGTH) as usize;
            if entry & HAS_OFFSET != 0 {
                break;
            }
        }
        offset
    }

    fn data(&self) -> &'a [u8] {
        let entries = self.len() * if self.is_object() { 2 } else { 1 };
        self.0.get(4 + entries * 4..).unwrap_or_default()
    }

    /// The element that starts at an offset, and where it ends.
    fn item(&self, n: usize, offset: usize) -> (Item<'a>, usize) {
        let entry = self.entry(n);
        let length = (entry & LENGTH) as usize;
        let end = if entry & HAS_OFFSET != 0 { length } else { offset + length };
        let aligned = offset.next_multiple_of(4);
        let part = |start: usize| self.data().get(start..end).unwrap_or_default();
        let item = match entry & KIND {
            STRING => Item::String(part(offset)),
            NUMERIC => Item::Numeric(part(aligned + NUMBER_HEADER)),
            FALSE => Item::Bool(false),
            TRUE => Item::Bool(true),
            CONTAINER => Item::Container(Container(part(aligned))),
            _ => Item::Null,
        };
        (item, end)
    }

    /// An element of an array.
    pub fn get(&self, n: usize) -> Option<Item<'a>> {
        (n < self.len()).then(|| self.item(n, self.offset(n)).0)
    }

    /// The value of a key of an object.
    pub fn find(&self, key: &[u8]) -> Option<Item<'a>> {
        let count = self.len();
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = low + (high - low) / 2;
            let Item::String(found) = self.item(middle, self.offset(middle)).0 else { return None };
            match key_order(found, key) {
                Ordering::Less => low = middle + 1,
                Ordering::Greater => high = middle,
                Ordering::Equal => {
                    let at = middle + count;
                    return Some(self.item(at, self.offset(at)).0);
                }
            }
        }
        None
    }

    /// The elements of an array.
    pub fn elements(&self) -> impl Iterator<Item = Item<'a>> + use<'a> {
        let (this, mut offset) = (*self, 0);
        (0..self.len()).map(move |n| {
            let (item, end) = this.item(n, offset);
            offset = end;
            item
        })
    }

    /// The keys and the values of an object.
    pub fn pairs(&self) -> impl Iterator<Item = (&'a [u8], Item<'a>)> + use<'a> {
        let (this, count, mut offset) = (*self, self.len(), 0);
        let mut value_offset = self.offset(count);
        (0..count).map(move |n| {
            let (key, end) = this.item(n, offset);
            let (value, value_end) = this.item(n + count, value_offset);
            (offset, value_offset) = (end, value_end);
            (if let Item::String(key) = key { key } else { &[] }, value)
        })
    }

    /// The value, if it is one alone.
    pub fn scalar(&self) -> Option<Item<'a>> {
        if self.is_array() && self.is_scalar() { self.get(0) } else { None }
    }

    /// The value alone, or the container.
    pub fn as_item(&self) -> Item<'a> {
        self.scalar().unwrap_or(Item::Container(*self))
    }
}

/// A step over a document.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Token<'a> {
    /// An array starts. It says its length and whether it is a value alone.
    ArrayStart(usize, bool),
    /// It ends.
    ArrayEnd,
    /// An object starts. It says how many pairs it has.
    ObjectStart(usize),
    /// It ends.
    ObjectEnd,
    /// A key.
    Key(&'a [u8]),
    /// A value of a key or an element of an array.
    Item(Item<'a>),
}

struct Level<'a> {
    container: Container<'a>,
    next: usize,
    offset: usize,
    value_offset: usize,
    started: bool,
    /// The key was given and its value was not.
    in_value: bool,
}

/// Goes over a document in depth, without using more stack for the deeper ones.
pub struct Walk<'a> {
    levels: Vec<Level<'a>>,
}

impl<'a> Walk<'a> {
    /// At the start of a container.
    pub fn new(container: Container<'a>) -> Walk<'a> {
        let mut walk = Walk { levels: Vec::new() };
        walk.enter(container);
        walk
    }

    fn enter(&mut self, container: Container<'a>) {
        let value_offset =
            if container.is_object() { container.offset(container.len()) } else { 0 };
        self.levels.push(Level {
            container,
            next: 0,
            offset: 0,
            value_offset,
            started: false,
            in_value: false,
        });
    }

    /// The container it is in.
    pub fn container(&self) -> Option<Container<'a>> {
        self.levels.last().map(|l| l.container)
    }

    /// The next step. `whole` gives the arrays and the objects that are values as one, without going into them.
    pub fn next(&mut self, whole: bool) -> Option<Token<'a>> {
        let level = self.levels.last_mut()?;
        let (container, count) = (level.container, level.container.len());
        if !level.started {
            level.started = true;
            return Some(if container.is_object() {
                Token::ObjectStart(count)
            } else {
                Token::ArrayStart(count, container.is_scalar())
            });
        }
        if level.next >= count {
            self.levels.pop();
            let object = container.is_object();
            return Some(if object { Token::ObjectEnd } else { Token::ArrayEnd });
        }
        let item = if !container.is_object() {
            let (item, end) = container.item(level.next, level.offset);
            level.offset = end;
            item
        } else if !level.in_value {
            let (key, end) = container.item(level.next, level.offset);
            level.offset = end;
            level.in_value = true;
            return Some(Token::Key(if let Item::String(key) = key { key } else { &[] }));
        } else {
            let (item, end) = container.item(level.next + count, level.value_offset);
            level.value_offset = end;
            level.in_value = false;
            item
        };
        level.next += 1;
        match item {
            Item::Container(inner) if !whole => {
                self.enter(inner);
                self.next(false)
            }
            item => Some(Token::Item(item)),
        }
    }
}
