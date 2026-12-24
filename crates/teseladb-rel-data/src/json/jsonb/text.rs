//! The text of a `jsonb`.

use std::borrow::Cow;

use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_types::numeric;

use super::build::{Builder, Tree};
use super::container::{Container, Item, LENGTH, Token as Step, Walk};
use crate::json::lexer::{Lexer, Token};
use crate::json::parse::{Visitor, parse};
use crate::json::write::escape;
use crate::support::{Fail, Read, soft};

struct Reader<'a> {
    out: Builder<'a>,
    unique: bool,
}

/// Checks that a string fits in its entry.
pub(super) fn check_length(text: &[u8]) -> Read<()> {
    if text.len() <= LENGTH as usize {
        return Ok(());
    }
    soft(
        SqlError::new(
            states::PROGRAM_LIMIT_EXCEEDED,
            "string too long to represent as jsonb string",
        )
        .detail(format!(
            "Due to an implementation restriction, jsonb strings cannot exceed {LENGTH} bytes."
        )),
    )
}

impl<'a> Visitor<'a> for Reader<'a> {
    fn object_start(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.out.begin_object_with(self.unique, false);
        Ok(())
    }

    fn object_end(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        Ok(self.out.end()?)
    }

    fn array_start(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        self.out.begin_array();
        Ok(())
    }

    fn array_end(&mut self, _: &mut Session, _: &Lexer<'a>) -> Read<()> {
        Ok(self.out.end()?)
    }

    fn field_start(
        &mut self,
        _: &mut Session,
        _: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        _: bool,
    ) -> Read<()> {
        check_length(&name)?;
        Ok(self.out.key(name)?)
    }

    fn scalar(
        &mut self,
        _: &mut Session,
        _: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        token: Token,
    ) -> Read<()> {
        let tree = match token {
            Token::String => {
                check_length(&text)?;
                Tree::String(text)
            }
            Token::Number => {
                let text = String::from_utf8_lossy(&text);
                let number = numeric::parse(&text, -1).map_err(Fail::Soft)?;
                Tree::Numeric(Cow::Owned(number.to_bytes()))
            }
            Token::True => Tree::Bool(true),
            Token::False => Tree::Bool(false),
            _ => Tree::Null,
        };
        Ok(self.out.add(tree)?)
    }
}

/// Reads a text. With `unique` a repeated key is an error.
pub fn from_text<'a>(s: &mut Session, text: &'a [u8], unique: bool) -> Read<Tree<'a>> {
    let mut reader = Reader { out: Builder::default(), unique };
    parse(s, &mut Lexer::new(text, true), &mut reader)?;
    Ok(reader.out.tree()?)
}

/// Writes a document.
pub fn to_text(container: Container<'_>) -> SqlResult<Vec<u8>> {
    write(container, false)
}

/// Writes a document with a line for each element.
pub fn pretty(container: Container<'_>) -> SqlResult<Vec<u8>> {
    write(container, true)
}

fn put(item: &Item<'_>, out: &mut Vec<u8>) -> SqlResult<()> {
    match item {
        Item::String(text) => escape(text, out),
        item => out.extend_from_slice(&item.to_text()?),
    }
    Ok(())
}

fn write(container: Container<'_>, lines: bool) -> SqlResult<Vec<u8>> {
    let mut out = Vec::with_capacity(container.bytes().len());
    let separator: &[u8] = if lines { b"," } else { b", " };
    let line = |out: &mut Vec<u8>, wanted: bool, level: usize| {
        if wanted {
            out.push(b'\n');
            out.resize(out.len() + level * 4, b' ');
        }
    };
    let mut walk = Walk::new(container);
    let (mut level, mut first, mut alone) = (0, true, false);
    // Nothing goes to a new line before the first step, nor a value after its key.
    let (mut started, mut after_key) = (false, false);
    while let Some(step) = walk.next(false) {
        let indent = lines && started && !after_key;
        started = true;
        let opens = !matches!(step, Step::ArrayEnd | Step::ObjectEnd);
        if opens && !first && !after_key {
            out.extend_from_slice(separator);
        }
        after_key = false;
        match step {
            Step::ArrayStart(_, raw) => {
                alone |= raw;
                if !raw {
                    line(&mut out, indent, level);
                    out.push(b'[');
                }
                first = true;
                level += 1;
            }
            Step::ObjectStart(_) => {
                line(&mut out, indent, level);
                out.push(b'{');
                first = true;
                level += 1;
            }
            Step::Key(key) => {
                line(&mut out, indent, level);
                escape(key, &mut out);
                out.extend_from_slice(b": ");
                after_key = true;
            }
            Step::Item(item) => {
                line(&mut out, indent && !alone, level);
                put(&item, &mut out)?;
                first = false;
            }
            end => {
                level -= 1;
                if !alone {
                    line(&mut out, lines, level);
                    out.push(if end == Step::ArrayEnd { b']' } else { b'}' });
                }
                first = false;
            }
        }
    }
    Ok(out)
}

/// The name `jsonb_typeof` gives a value.
pub fn type_name(item: &Item<'_>) -> &'static str {
    match item {
        Item::Null => "null",
        Item::String(_) => "string",
        Item::Numeric(_) => "number",
        Item::Bool(_) => "boolean",
        Item::Container(c) => match c.scalar() {
            Some(item) => type_name(&item),
            None if c.is_array() => "array",
            None => "object",
        },
    }
}

/// The text of a document, without quotes if it is a string.
pub fn unquote(container: Container<'_>) -> SqlResult<Vec<u8>> {
    container.as_item().to_text()
}
