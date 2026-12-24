//! Goes over the values of a document, for the search of text.

use std::borrow::Cow;

use teseladb_rel_core::{Datum, Session, SqlResult};

use super::get::invalid;
use super::jsonb::{Builder, Container, Item, Token as Piece, Walk};
use super::lexer::{Lexer, Token};
use super::parse::{Visitor, parse};
use super::write::escape;
use crate::support::Read;

/// Which values are wanted.
#[derive(Clone, Copy, Debug, Default)]
pub struct Kinds {
    /// The keys.
    pub key: bool,
    /// The strings.
    pub string: bool,
    /// The numbers.
    pub numeric: bool,
    /// The booleans.
    pub boolean: bool,
}

const HINT: &str =
    "Possible values are: \"string\", \"numeric\", \"boolean\", \"key\", and \"all\".";

impl Kinds {
    /// Only the strings.
    pub const STRINGS: Kinds = Kinds { key: false, string: true, numeric: false, boolean: false };

    /// Those an array of names says.
    pub fn parse(names: &Datum) -> SqlResult<Kinds> {
        let root = Container::new(names)?;
        if !root.is_array() {
            return Err(invalid("wrong flag type, only arrays and scalars are allowed"));
        }
        let mut kinds = Kinds::default();
        for item in root.elements() {
            let Item::String(name) = item else {
                return Err(invalid("flag array element is not a string").hint(HINT));
            };
            match name.to_ascii_lowercase().as_slice() {
                b"all" => kinds = Kinds { key: true, string: true, numeric: true, boolean: true },
                b"key" => kinds.key = true,
                b"string" => kinds.string = true,
                b"numeric" => kinds.numeric = true,
                b"boolean" => kinds.boolean = true,
                _ => {
                    let name = String::from_utf8_lossy(name);
                    return Err(invalid(format!("wrong flag in flag array: \"{name}\"")).hint(HINT));
                }
            }
        }
        Ok(kinds)
    }
}

/// What is done with each value.
pub type Action<'f> = dyn FnMut(&mut Session, &[u8]) -> SqlResult<()> + 'f;

/// Goes over the values of a `jsonb`.
pub fn of_jsonb(
    s: &mut Session,
    value: &Datum,
    kinds: Kinds,
    action: &mut Action<'_>,
) -> SqlResult<()> {
    let mut walk = Walk::new(Container::new(value)?);
    while let Some(piece) = walk.next(false) {
        match piece {
            Piece::Key(key) if kinds.key => action(s, key)?,
            Piece::Item(Item::String(text)) if kinds.string => action(s, text)?,
            Piece::Item(item @ Item::Numeric(_)) if kinds.numeric => {
                action(s, &item.to_text()?)?;
            }
            Piece::Item(Item::Bool(v)) if kinds.boolean => {
                action(s, if v { b"true" } else { b"false" })?;
            }
            _ => {}
        }
    }
    Ok(())
}

struct Each<'x, 'f> {
    kinds: Kinds,
    action: &'x mut Action<'f>,
}

impl<'a> Visitor<'a> for Each<'_, '_> {
    fn field_start(
        &mut self,
        s: &mut Session,
        _: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        if self.kinds.key {
            (self.action)(s, &name)?;
        }
        Ok(())
    }

    fn scalar(
        &mut self,
        s: &mut Session,
        _: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        token: Token,
    ) -> Read<()> {
        let wanted = match token {
            Token::String => self.kinds.string,
            Token::Number => self.kinds.numeric,
            Token::True | Token::False => self.kinds.boolean,
            _ => false,
        };
        if wanted {
            (self.action)(s, &text)?;
        }
        Ok(())
    }
}

/// Goes over the values of a `json`.
pub fn of_json(
    s: &mut Session,
    text: &[u8],
    kinds: Kinds,
    action: &mut Action<'_>,
) -> SqlResult<()> {
    parse(s, &mut Lexer::new(text, true), &mut Each { kinds, action })?;
    Ok(())
}

/// What makes a string from another.
pub type Change<'f> = dyn FnMut(&mut Session, &[u8]) -> SqlResult<Vec<u8>> + 'f;

/// A `jsonb` with its strings changed.
pub fn change_jsonb(s: &mut Session, value: &Datum, change: &mut Change<'_>) -> SqlResult<Datum> {
    let mut walk = Walk::new(Container::new(value)?);
    let mut out = Builder::default();
    while let Some(piece) = walk.next(false) {
        match piece {
            Piece::Item(Item::String(text)) => out.string(change(s, text)?)?,
            piece => out.push(piece)?,
        }
    }
    out.finish()
}

struct Rewrite<'x, 'f> {
    out: Vec<u8>,
    change: &'x mut Change<'f>,
}

impl Rewrite<'_, '_> {
    fn separate(&mut self) {
        if self.out.last().is_some_and(|b| !matches!(b, b'{' | b'[')) {
            self.out.push(b',');
        }
    }
}

impl<'a> Visitor<'a> for Rewrite<'_, '_> {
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
        _: bool,
    ) -> Read<()> {
        self.separate();
        escape(&name, &mut self.out);
        self.out.push(b':');
        Ok(())
    }

    fn element_start(&mut self, _: &mut Session, _: &Lexer<'a>, _: bool) -> Read<()> {
        self.separate();
        Ok(())
    }

    fn scalar(
        &mut self,
        s: &mut Session,
        _: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        token: Token,
    ) -> Read<()> {
        match token {
            Token::String => escape(&(self.change)(s, &text)?, &mut self.out),
            _ => self.out.extend_from_slice(&text),
        }
        Ok(())
    }
}

/// A `json` with its strings changed.
pub fn change_json(s: &mut Session, text: &[u8], change: &mut Change<'_>) -> SqlResult<Datum> {
    let mut rewrite = Rewrite { out: Vec::new(), change };
    parse(s, &mut Lexer::new(text, true), &mut rewrite)?;
    Ok(rewrite.out.into())
}
