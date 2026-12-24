//! `tsquery`: the words that are looked for in a text and how they are put together. Translated from tsearch/ts_type.h and
//! utils/adt/tsquery_util.c of the reference (see NOTICE).
//!
//! A value is the number of items, the items, of 12 bytes each and in prefix order with the right argument of an operator
//! before the left one, and the words, each one ended by a zero. An operand is the byte 1, its weights, whether it is a
//! prefix, a byte that is not used, the check sum of its word, and the length (12 bits) and the place (20) of the word. An
//! operator is the byte 2, which one it is, its distance (16 bits), how far its left argument is, and four bytes that are not
//! used.

mod clean;
pub mod execute;
mod io;
mod ops;
pub mod parse;
mod rewrite;

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnTable, Session, SqlError, SqlResult, states};

use super::vector::{MAX_BYTES, MAX_WORD};
use crate::support::qsort::qsort;

const HEADER: usize = 4;
const ITEM: usize = 12;
const OPERAND: u8 = 1;
const OPERATOR: u8 = 2;
/// The most bytes of a value.
const MAX_SIZE: usize = 0x3fff_ffff;

/// An operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Op {
    /// `!`.
    Not = 1,
    /// `&`.
    And = 2,
    /// `|`.
    Or = 3,
    /// `<->` and `<n>`.
    Phrase = 4,
}

impl Op {
    fn of(code: u8) -> Option<Op> {
        [Op::Not, Op::And, Op::Or, Op::Phrase].into_iter().find(|op| *op as u8 == code)
    }

    /// How tightly it binds.
    fn priority(self) -> i32 {
        match self {
            Op::Or => 1,
            Op::And => 2,
            Op::Phrase => 3,
            Op::Not => 4,
        }
    }
}

/// A word that is looked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operand<W> {
    /// The weights it has to have, a bit for each; 0 is any.
    pub weights: u8,
    /// Whether what starts with it does.
    pub prefix: bool,
    /// The check sum of the word.
    pub crc: i32,
    /// The word.
    pub word: W,
}

/// An item of a query.
#[derive(Clone, Copy, Debug)]
pub enum Item<'a> {
    /// A word.
    Operand(Operand<&'a [u8]>),
    /// An operator. Its right argument, or the only one, is the item that follows it.
    Operator {
        /// Which one.
        op: Op,
        /// The distance of a phrase.
        distance: i16,
        /// The item of its left argument.
        left: usize,
    },
}

/// A `tsquery`, whose items are all right.
#[derive(Clone, Copy, Debug)]
pub struct Query<'a> {
    bytes: &'a [u8],
    len: usize,
}

fn corrupted() -> SqlError {
    SqlError::new(states::DATA_CORRUPTED, "a tsquery ends before its items do")
}

impl<'a> Query<'a> {
    /// The query of a value.
    pub fn new(value: &'a Datum) -> SqlResult<Query<'a>> {
        let bytes = value.as_bytes()?;
        let len = bytes.first_chunk().map_or(usize::MAX, |b| u32::from_le_bytes(*b) as usize);
        let query = Query { bytes, len };
        if len > (bytes.len().saturating_sub(HEADER)) / ITEM {
            return Err(corrupted());
        }
        for n in 0..len {
            let right = match query.read(n).ok_or_else(corrupted)? {
                Item::Operand(_) => true,
                Item::Operator { op, left, .. } => {
                    n + 1 < len && (op == Op::Not || left > n + 1 && left < len)
                }
            };
            if !right {
                return Err(corrupted());
            }
        }
        Ok(query)
    }

    /// How many items it has.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it has none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn read(&self, n: usize) -> Option<Item<'a>> {
        let item = self.bytes.get(HEADER + n * ITEM..)?.first_chunk::<ITEM>()?;
        let word =
            |at: usize| u32::from_le_bytes([item[at], item[at + 1], item[at + 2], item[at + 3]]);
        match item[0] {
            OPERAND => {
                let place = word(8);
                let from = HEADER + self.len * ITEM + (place >> 12) as usize;
                let word_bytes = self.bytes.get(from..from + (place & 0xfff) as usize)?;
                let (weights, prefix) = (item[1], item[2] != 0);
                let crc = word(4) as i32;
                Some(Item::Operand(Operand { weights, prefix, crc, word: word_bytes }))
            }
            OPERATOR => {
                let distance = i16::from_le_bytes([item[2], item[3]]);
                Some(Item::Operator { op: Op::of(item[1])?, distance, left: n + word(4) as usize })
            }
            _ => None,
        }
    }

    /// The item `n`.
    pub fn item(&self, n: usize) -> Item<'a> {
        let nothing = Operand { weights: 0, prefix: false, crc: 0, word: &[][..] };
        self.read(n).unwrap_or(Item::Operand(nothing))
    }

    /// The items in their order.
    pub fn items(&self) -> impl Iterator<Item = Item<'a>> + use<'a> {
        let query = *self;
        (0..self.len).map(move |n| query.item(n))
    }

    /// The query as a tree, or `None` if it is empty.
    pub fn tree(&self, s: &mut Session) -> SqlResult<Option<Node>> {
        if self.is_empty() { Ok(None) } else { self.node(s, 0).map(Some) }
    }

    fn node(&self, s: &mut Session, n: usize) -> SqlResult<Node> {
        s.check_stack()?;
        Ok(match self.item(n) {
            Item::Operand(Operand { weights, prefix, crc, word }) => {
                Node::Operand(Operand { weights, prefix, crc, word: word.to_vec() })
            }
            Item::Operator { op, distance, left } => {
                let mut children = vec![self.node(s, n + 1)?];
                if op != Op::Not {
                    children.push(self.node(s, left)?);
                }
                Node::Operator { op, distance, children }
            }
        })
    }

    /// The order of the values of the type.
    pub fn order(&self, s: &mut Session, other: &Query<'_>) -> SqlResult<Ordering> {
        let sizes = self.len.cmp(&other.len).then(self.bytes.len().cmp(&other.bytes.len()));
        if sizes.is_ne() {
            return Ok(sizes);
        }
        Ok(match (self.tree(s)?, other.tree(s)?) {
            (Some(a), Some(b)) => a.order(&b),
            _ => Ordering::Equal,
        })
    }
}

/// A query as a tree.
#[derive(Clone, Debug)]
pub enum Node {
    /// A word.
    Operand(Operand<Vec<u8>>),
    /// A word that is not looked for, which goes away before the query is a value.
    Stop,
    /// What took the place of a part of the query while it is rewritten, which is not looked at again.
    Kept(Box<Node>),
    /// An operator and its arguments, the right one first. `&` and `|` have more than two while a query is rewritten.
    Operator {
        /// Which one.
        op: Op,
        /// The distance of a phrase.
        distance: i16,
        /// The arguments.
        children: Vec<Node>,
    },
}

impl Node {
    /// An arbitrary order in which the arguments of `&` and `|` are kept while a query is rewritten.
    fn order(&self, other: &Node) -> Ordering {
        match (self, other) {
            (
                Node::Operator { op: a, distance: d, children: m },
                Node::Operator { op: b, distance: e, children: n },
            ) => {
                let children = || m.iter().zip(n).map(|(a, b)| a.order(b)).find(|o| o.is_ne());
                b.cmp(a)
                    .then_with(|| n.len().cmp(&m.len()))
                    .then_with(|| children().unwrap_or(Ordering::Equal))
                    .then_with(|| if *a == Op::Phrase { e.cmp(d) } else { Ordering::Equal })
            }
            (Node::Operand(a), Node::Operand(b)) => {
                b.crc.cmp(&a.crc).then_with(|| a.word.cmp(&b.word))
            }
            (Node::Kept(a), b) => a.order(b),
            (a, Node::Kept(b)) => a.order(b),
            (a, b) => b.rank().cmp(&a.rank()),
        }
    }

    fn rank(&self) -> u8 {
        match self {
            Node::Operand(_) => OPERAND,
            Node::Operator { .. } => OPERATOR,
            Node::Stop | Node::Kept(_) => 3,
        }
    }

    /// Puts the arguments of every `&` and `|` in their order.
    fn sort(&mut self) {
        let (op, children) = match self {
            Node::Operator { op, children, .. } => (op, children),
            Node::Kept(node) => return node.sort(),
            _ => return,
        };
        children.iter_mut().for_each(Node::sort);
        if *op != Op::Phrase {
            qsort(children, &Node::order);
        }
    }

    /// Puts the arguments of an `&` or an `|` that is an argument of another one in the other.
    fn flatten(&mut self) {
        let Node::Operator { op, children, .. } = self else { return };
        children.iter_mut().for_each(Node::flatten);
        if !matches!(op, Op::And | Op::Or) {
            return;
        }
        let mut all = Vec::with_capacity(children.len());
        for child in std::mem::take(children) {
            match child {
                Node::Operator { op: inner, children, .. } if inner == *op => all.extend(children),
                child => all.push(child),
            }
        }
        *children = all;
    }

    /// Gives every operator two arguments at most again.
    fn unflatten(&mut self) {
        let Node::Operator { op, children, .. } = self else { return };
        children.iter_mut().for_each(Node::unflatten);
        while children.len() > 2 {
            // The last argument takes the second place each time.
            let last = children.pop();
            let second = std::mem::replace(&mut children[1], last.unwrap_or(Node::Stop));
            let first = std::mem::replace(&mut children[0], Node::Stop);
            children[0] = Node::Operator { op: *op, distance: 0, children: vec![first, second] };
        }
    }

    /// The query as a value.
    pub fn value(&self) -> SqlResult<Datum> {
        let mut out = Flat::default();
        out.write(self)?;
        let size = HEADER + out.items.len() + out.words.len();
        if size > MAX_SIZE {
            return Err(too_large());
        }
        let mut value = Vec::with_capacity(size);
        value.extend_from_slice(&((out.items.len() / ITEM) as u32).to_le_bytes());
        value.append(&mut out.items);
        value.append(&mut out.words);
        Ok(Datum::bytes(value))
    }
}

/// The value of a query without items.
pub fn empty() -> Datum {
    Datum::bytes([0; HEADER])
}

/// The value of a tree, if there is one.
pub fn value_or_empty(node: Option<&Node>) -> SqlResult<Datum> {
    node.map_or_else(|| Ok(empty()), Node::value)
}

#[cold]
fn too_large() -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "tsquery is too large")
}

#[derive(Default)]
struct Flat {
    items: Vec<u8>,
    words: Vec<u8>,
}

impl Flat {
    fn write(&mut self, node: &Node) -> SqlResult<()> {
        match node {
            Node::Operand(o) => {
                if self.words.len() > MAX_BYTES {
                    return Err(too_large());
                }
                let place = (self.words.len() as u32) << 12 | (o.word.len() & MAX_WORD) as u32;
                self.items.extend_from_slice(&[OPERAND, o.weights, u8::from(o.prefix), 0]);
                self.items.extend_from_slice(&o.crc.to_le_bytes());
                self.items.extend_from_slice(&place.to_le_bytes());
                self.words.extend_from_slice(&o.word);
                self.words.push(0);
            }
            Node::Operator { op, distance, children } => {
                let start = self.items.len();
                let distance = distance.to_le_bytes();
                self.items.extend_from_slice(&[OPERATOR, *op as u8, distance[0], distance[1]]);
                self.items.extend_from_slice(&[0; 8]);
                for (n, child) in children.iter().enumerate() {
                    if n < 2 {
                        let left = ((self.items.len() - start) / ITEM) as u32;
                        self.items[start + 4..start + 8].copy_from_slice(&left.to_le_bytes());
                    }
                    self.write(child)?;
                }
            }
            Node::Stop | Node::Kept(_) => {
                return Err(SqlError::internal("a stop word is left in a tsquery"));
            }
        }
        Ok(())
    }
}

const CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut n = 0;
    while n < 256 {
        let (mut crc, mut bit) = (n as u32, 0);
        while bit < 8 {
            crc = if crc & 1 == 1 { crc >> 1 ^ 0xedb8_8320 } else { crc >> 1 };
            bit += 1;
        }
        table[n] = crc;
        n += 1;
    }
    table
};

/// The check sum of a word. It goes through the table of a reflected sum as if it were not one, and the order of the queries
/// depends on that.
pub fn crc(word: &[u8]) -> i32 {
    let step = |crc: u32, b: &u8| CRC[(crc >> 24) as usize ^ usize::from(*b)] ^ crc << 8;
    !word.iter().fold(u32::MAX, step) as i32
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    io::register(table);
    ops::register(table);
    execute::register(table);
    rewrite::register(table);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_that_is_not_whole_is_an_error() {
        let operator = [&[1, 0, 0, 0, OPERATOR, 2, 0, 0, 5, 0, 0, 0][..], &[0; 4]].concat();
        let operand = [&[1, 0, 0, 0, OPERAND, 0, 0, 0][..], &[0; 4], &[3, 0, 0, 0]].concat();
        for bytes in [vec![], vec![1, 0, 0, 0], operator, operand] {
            assert!(Query::new(&Datum::bytes(bytes)).is_err());
        }
        assert!(Query::new(&empty()).unwrap().is_empty());
    }
}
