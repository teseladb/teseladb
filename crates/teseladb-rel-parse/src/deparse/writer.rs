//! Translated from the context of utils/adt/ruleutils.c of the reference (see NOTICE): where the text goes and what is
//! known of the query it is of.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult, TupleDesc};
use teseladb_rel_nodes::{Bitmapset, Node};

use super::space::Space;

pub(super) const INDENT_STD: i32 = 8;
pub(super) const INDENT_JOIN: i32 = 4;
pub(super) const INDENT_VAR: i32 = 4;
const INDENT_LIMIT: i32 = 40;

/// How a text is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrettyFlags {
    /// Without the parentheses that are not needed.
    pub paren: bool,
    /// In several lines.
    pub indent: bool,
    /// With the schema of a table only when it is not in the search path.
    pub schema: bool,
}

impl PrettyFlags {
    /// `PRETTYFLAG_INDENT`, what the functions without an argument for it use.
    pub const INDENT: PrettyFlags = PrettyFlags { paren: false, indent: true, schema: false };

    /// `GET_PRETTY_FLAGS`: what the argument of a function asks for.
    pub fn asked(pretty: bool) -> PrettyFlags {
        PrettyFlags { paren: pretty, indent: true, schema: pretty }
    }
}

/// What a query inside another one changes.
#[derive(Clone)]
pub(super) struct Context<'q> {
    /// The queries around, from the outermost to the innermost.
    pub spaces: Vec<Rc<Space<'q>>>,
    /// The columns of the result, when they have a name of their own.
    pub result: Option<Rc<TupleDesc>>,
    pub targets: &'q [Node],
    pub windows: &'q [Node],
    pub flags: PrettyFlags,
    /// How long a line can be; negative for any length and zero for one thing in each line.
    pub wrap: i32,
    pub indent: i32,
    /// Whether the columns go with the name of their table.
    pub prefix: bool,
    /// Whether the names of the columns of the result matter to who reads it.
    pub names_visible: bool,
    pub in_group_by: bool,
    pub in_order_by: bool,
    /// The tables whose children are shown as them.
    pub append_parents: Bitmapset,
}

/// The text of a tree while it is written.
pub(super) struct Writer<'q, 's> {
    pub s: &'s mut Session,
    pub out: String,
    pub at: Context<'q>,
}

pub(super) fn internal<T>(message: impl Into<String>) -> SqlResult<T> {
    Err(SqlError::internal(message.into()))
}

/// A part a node has to have.
pub(super) fn part(node: &Option<Node>) -> SqlResult<&Node> {
    node.as_ref().ok_or_else(|| SqlError::internal("a node lacks a part"))
}

/// One of the arguments a node has to have.
pub(super) fn nth(list: &[Node], place: usize) -> SqlResult<&Node> {
    list.get(place).ok_or_else(|| SqlError::internal("a node lacks an argument"))
}

impl<'q> Context<'q> {
    pub fn new(spaces: Vec<Rc<Space<'q>>>) -> Context<'q> {
        Context {
            spaces,
            result: None,
            targets: &[],
            windows: &[],
            flags: PrettyFlags::default(),
            wrap: 0,
            indent: 0,
            prefix: false,
            names_visible: true,
            in_group_by: false,
            in_order_by: false,
            append_parents: Bitmapset::default(),
        }
    }
}

impl<'q, 's> Writer<'q, 's> {
    pub fn new(s: &'s mut Session, spaces: Vec<Rc<Space<'q>>>) -> Writer<'q, 's> {
        Writer { s, out: String::new(), at: Context::new(spaces) }
    }

    pub fn put(&mut self, text: &str) {
        self.out.push_str(text);
    }

    /// The query that is `up` queries out of this one.
    pub fn space(&self, up: usize) -> Option<&Rc<Space<'q>>> {
        self.at.spaces.iter().rev().nth(up)
    }

    /// The innermost query.
    pub fn here(&self) -> SqlResult<Rc<Space<'q>>> {
        let space = self.at.spaces.last().cloned();
        space.ok_or_else(|| SqlError::internal("an expression has no query around"))
    }

    /// Writes with another context and then goes back to the one there was.
    pub fn within<T>(
        &mut self,
        at: Context<'q>,
        write: impl FnOnce(&mut Self) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let before = std::mem::replace(&mut self.at, at);
        let done = write(self);
        self.at = before;
        done
    }

    /// Writes with other queries around.
    pub fn with_spaces<T>(
        &mut self,
        spaces: Vec<Rc<Space<'q>>>,
        write: impl FnOnce(&mut Self) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let before = std::mem::replace(&mut self.at.spaces, spaces);
        let done = write(self);
        self.at.spaces = before;
        done
    }

    /// Writes with another space in the place of one of them.
    pub fn with_space<T>(
        &mut self,
        up: usize,
        space: Space<'q>,
        write: impl FnOnce(&mut Self) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let mut spaces = self.at.spaces.clone();
        let place = spaces.len().checked_sub(up + 1);
        match place.and_then(|n| spaces.get_mut(n)) {
            Some(slot) => *slot = Rc::new(space),
            None => return internal("a query is missing"),
        }
        self.with_spaces(spaces, write)
    }

    /// Writes something apart and gives it.
    pub fn apart(&mut self, write: impl FnOnce(&mut Self) -> SqlResult<()>) -> SqlResult<String> {
        let before = std::mem::take(&mut self.out);
        let done = write(self);
        let text = std::mem::replace(&mut self.out, before);
        done.map(|()| text)
    }

    /// `appendContextKeyword`: a word that starts a line when the text goes in several.
    pub fn keyword(&mut self, word: &str, before: i32, after: i32, plus: i32) {
        if !self.at.flags.indent {
            return self.put(word);
        }
        self.at.indent += before;
        self.trim();
        self.out.push('\n');
        let indent = self.at.indent;
        let amount = if indent < INDENT_LIMIT {
            indent.max(0) + plus
        } else {
            let deep = (indent - INDENT_LIMIT) / (INDENT_STD / 2);
            (INDENT_LIMIT + deep) % INDENT_LIMIT + plus
        };
        self.out.extend(std::iter::repeat_n(' ', usize::try_from(amount).unwrap_or(0)));
        self.put(word);
        self.at.indent = (indent + after).max(0);
    }

    /// Takes away the spaces at the end.
    pub fn trim(&mut self) {
        while self.out.ends_with(' ') {
            self.out.pop();
        }
    }

    /// An opening parenthesis, left out when only the needed ones are written.
    pub fn open(&mut self) {
        if !self.at.flags.paren {
            self.out.push('(');
        }
    }

    /// Its closing one.
    pub fn close(&mut self) {
        if !self.at.flags.paren {
            self.out.push(')');
        }
    }
}
