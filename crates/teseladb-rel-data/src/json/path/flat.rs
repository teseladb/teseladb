//! The bytes of a value of type `jsonpath`: a header with the version and the mode, and then each item, which has its
//! kind, where the next one is and what it is about. The places are counted from the item that has them.

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_types::numeric::Numeric;

use super::kind::Kind;
use super::parse::{Content, Id, Parsed};
use super::regex::Flags;
use crate::support::{Read, soft};

const VERSION: u32 = 1;
const LAX: u32 = 0x8000_0000;
const HEADER: usize = 4;
const NUMBER_HEADER: usize = 4;

struct Writer<'a> {
    items: &'a Parsed,
    /// The bytes after the header.
    out: Vec<u8>,
}

/// The bytes of a path.
pub(super) fn write(s: &mut Session, path: &Parsed) -> Read<Vec<u8>> {
    let mut writer = Writer { items: path, out: Vec::new() };
    writer.path(s, path.first, 0, false)?;
    let header = VERSION | if path.lax { LAX } else { 0 };
    Ok([&header.to_le_bytes()[..], &writer.out].concat())
}

impl Writer<'_> {
    fn word(&mut self, value: u32) -> usize {
        self.out.extend_from_slice(&value.to_le_bytes());
        self.out.len() - 4
    }

    fn patch(&mut self, at: usize, value: usize) {
        self.out[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes());
    }

    fn text(&mut self, text: &[u8]) {
        self.word(text.len() as u32);
        self.out.extend_from_slice(text);
        self.out.push(0);
    }

    /// Writes an item and those after it, and says where it starts. `depth` counts the filters around it.
    fn path(&mut self, s: &mut Session, first: Id, depth: usize, subscript: bool) -> Read<usize> {
        s.check_stack()?;
        s.check()?;
        let start = self.out.len();
        let mut place = first;
        let mut before: Option<(usize, usize)> = None;
        loop {
            let pos = self.out.len();
            if let Some((link, from)) = before {
                self.patch(link, pos - from);
            }
            let item = &self.items.items[place];
            self.out.push(item.kind as u8);
            self.out.resize(self.out.len().next_multiple_of(4), 0);
            let link = self.word(0);
            self.item(s, item.kind, &item.content, pos, depth, subscript)?;
            let Some(next) = item.next else { return Ok(start) };
            before = Some((link, pos));
            place = next;
        }
    }

    fn item(
        &mut self,
        s: &mut Session,
        kind: Kind,
        content: &Content,
        pos: usize,
        depth: usize,
        subscript: bool,
    ) -> Read<()> {
        match content {
            Content::None => {}
            Content::Text(text) => self.text(text),
            Content::Number(number) => {
                let bytes = number.to_bytes();
                self.word(((bytes.len() + NUMBER_HEADER) << 2) as u32);
                self.out.extend_from_slice(&bytes);
            }
            Content::Bool(value) => self.out.push(u8::from(*value)),
            Content::Two(left, right) => {
                let places = [self.word(0), self.word(0)];
                for (at, arg) in places.into_iter().zip([left, right]) {
                    if let Some(arg) = arg {
                        let arg = self.path(s, *arg, depth, subscript)?;
                        self.patch(at, arg - pos);
                    }
                }
            }
            Content::One(arg) => {
                let at = self.word(0);
                if let Some(arg) = arg {
                    let depth = depth + usize::from(kind == Kind::Filter);
                    let arg = self.path(s, *arg, depth, subscript)?;
                    self.patch(at, arg - pos);
                }
            }
            Content::Subscripts(list) => {
                self.word(list.len() as u32);
                let at = self.out.len();
                self.out.resize(at + list.len() * 8, 0);
                for (n, (from, to)) in list.iter().enumerate() {
                    let from = self.path(s, *from, depth, true)?;
                    self.patch(at + n * 8, from - pos);
                    if let Some(to) = to {
                        let to = self.path(s, *to, depth, true)?;
                        self.patch(at + n * 8 + 4, to - pos);
                    }
                }
            }
            Content::Levels(from, to) => {
                self.word(*from);
                self.word(*to);
            }
            Content::Regex { expr, pattern, flags } => {
                self.word(flags.0);
                let at = self.word(0);
                self.text(pattern);
                let expr = self.path(s, *expr, depth, subscript)?;
                self.patch(at, expr - pos);
            }
        }
        let message = match kind {
            Kind::Current if depth == 0 => "@ is not allowed in root expressions",
            Kind::Last if !subscript => "LAST is allowed only in array subscripts",
            _ => return Ok(()),
        };
        soft(SqlError::new(states::SYNTAX_ERROR, message))
    }
}

/// An item of a path as it is in its bytes.
#[derive(Clone, Copy, Debug)]
pub(in crate::json) struct Node<'a> {
    data: &'a [u8],
    pos: usize,
    /// Where what it is about starts.
    at: usize,
    pub kind: Kind,
    next: u32,
}

fn broken() -> SqlError {
    SqlError::internal("a jsonpath value is not complete")
}

/// Whether the mode of a path is lax, and its first item.
pub(in crate::json) fn open(bytes: &[u8]) -> SqlResult<(bool, Node<'_>)> {
    let (header, data) = bytes.split_first_chunk::<HEADER>().ok_or_else(broken)?;
    let header = u32::from_le_bytes(*header);
    if header & !LAX != VERSION {
        return Err(SqlError::internal("a jsonpath value has another version"));
    }
    Ok((header & LAX != 0, Node::read(data, 0)?))
}

impl<'a> Node<'a> {
    fn read(data: &'a [u8], pos: usize) -> SqlResult<Node<'a>> {
        let kind = Kind::from_byte(*data.get(pos).ok_or_else(broken)?)?;
        let at = (pos + 1).next_multiple_of(4);
        let mut node = Node { data, pos, at, kind, next: 0 };
        node.next = node.word(0)?;
        node.at += 4;
        Ok(node)
    }

    fn word(&self, n: usize) -> SqlResult<u32> {
        let bytes = self.data.get(self.at + n * 4..).and_then(|b| b.first_chunk::<4>());
        bytes.map(|b| u32::from_le_bytes(*b)).ok_or_else(broken)
    }

    /// The item some bytes after this one, if there is one.
    fn relative(&self, offset: u32) -> SqlResult<Option<Node<'a>>> {
        if offset == 0 {
            Ok(None)
        } else {
            Node::read(self.data, self.pos + offset as usize).map(Some)
        }
    }

    fn argument(&self, n: usize) -> SqlResult<Option<Node<'a>>> {
        self.relative(self.word(n)?)
    }

    /// Whether another item goes after it.
    pub fn has_next(&self) -> bool {
        self.next != 0
    }

    /// The item after it.
    pub fn next(&self) -> SqlResult<Option<Node<'a>>> {
        self.relative(self.next)
    }

    /// The argument of an operator or of a method that has one, and the first of one that has two.
    pub fn left(&self) -> SqlResult<Option<Node<'a>>> {
        self.argument(0)
    }

    /// The second argument.
    pub fn right(&self) -> SqlResult<Option<Node<'a>>> {
        self.argument(1)
    }

    /// The argument, when there is always one.
    pub fn arg(&self) -> SqlResult<Node<'a>> {
        self.left()?.ok_or_else(broken)
    }

    /// Both arguments, when there are always two.
    pub fn args(&self) -> SqlResult<(Node<'a>, Node<'a>)> {
        Ok((self.arg()?, self.right()?.ok_or_else(broken)?))
    }

    fn part(&self, start: usize, len: usize) -> SqlResult<&'a [u8]> {
        self.data.get(start..start + len).ok_or_else(broken)
    }

    /// A string, a key or the name of a variable.
    pub fn text(&self) -> SqlResult<&'a [u8]> {
        self.part(self.at + 4, self.word(0)? as usize)
    }

    pub fn boolean(&self) -> SqlResult<bool> {
        Ok(self.part(self.at, 1)?[0] != 0)
    }

    /// The bytes of a `numeric`.
    pub fn number_bytes(&self) -> SqlResult<&'a [u8]> {
        let len = (self.word(0)? >> 2) as usize;
        self.part(self.at + NUMBER_HEADER, len.saturating_sub(NUMBER_HEADER))
    }

    pub fn number(&self) -> SqlResult<Numeric> {
        Numeric::from_bytes(self.number_bytes()?)
    }

    /// The first and the last level of `**`.
    pub fn levels(&self) -> SqlResult<(u32, u32)> {
        Ok((self.word(0)?, self.word(1)?))
    }

    /// The subscripts of an array, each with the end of its range if it is one.
    pub fn subscripts(
        &self,
    ) -> SqlResult<impl Iterator<Item = SqlResult<(Node<'a>, Option<Node<'a>>)>> + use<'a>> {
        let this = *self;
        Ok((0..self.word(0)? as usize).map(move |n| {
            let from = this.argument(1 + n * 2)?.ok_or_else(broken)?;
            Ok((from, this.argument(2 + n * 2)?))
        }))
    }

    /// The expression, the pattern and the flags of `like_regex`.
    pub fn regex(&self) -> SqlResult<(Node<'a>, &'a [u8], Flags)> {
        let expr = self.right()?.ok_or_else(broken)?;
        let pattern = self.part(self.at + 12, self.word(2)? as usize)?;
        Ok((expr, pattern, Flags(self.word(0)?)))
    }
}
