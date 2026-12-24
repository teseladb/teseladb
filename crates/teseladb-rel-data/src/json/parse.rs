//! Goes over a JSON text and tells a visitor what it finds, without keeping anything.

use std::borrow::Cow;

use teseladb_rel_core::Session;

use super::lexer::{Lexer, Token, Wrong};
use crate::support::Read;

/// What is told of a text. The level of the lexer is that of the container the thing is in: 0 for the whole document.
/// At the start of something the lexer is at its first token, and at the end the token before its own is the last of it.
#[allow(unused_variables)]
pub trait Visitor<'a> {
    /// An object starts.
    fn object_start(&mut self, s: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        Ok(())
    }
    /// It ends.
    fn object_end(&mut self, s: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        Ok(())
    }
    /// An array starts.
    fn array_start(&mut self, s: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        Ok(())
    }
    /// It ends.
    fn array_end(&mut self, s: &mut Session, lex: &Lexer<'a>) -> Read<()> {
        Ok(())
    }
    /// The value of a key starts.
    fn field_start(
        &mut self,
        s: &mut Session,
        lex: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        null: bool,
    ) -> Read<()> {
        Ok(())
    }
    /// It ends.
    fn field_end(
        &mut self,
        s: &mut Session,
        lex: &Lexer<'a>,
        name: Cow<'a, [u8]>,
        null: bool,
    ) -> Read<()> {
        Ok(())
    }
    /// An element of an array starts.
    fn element_start(&mut self, s: &mut Session, lex: &Lexer<'a>, null: bool) -> Read<()> {
        Ok(())
    }
    /// It ends.
    fn element_end(&mut self, s: &mut Session, lex: &Lexer<'a>, null: bool) -> Read<()> {
        Ok(())
    }
    /// A value that is not an object or an array.
    fn scalar(
        &mut self,
        s: &mut Session,
        lex: &Lexer<'a>,
        text: Cow<'a, [u8]>,
        token: Token,
    ) -> Read<()> {
        Ok(())
    }
}

/// Only checks the text.
pub struct Nothing;

impl Visitor<'_> for Nothing {}

/// Goes over a text. The errors of the text are of the data.
pub fn parse<'a>(s: &mut Session, lex: &mut Lexer<'a>, visitor: &mut dyn Visitor<'a>) -> Read<()> {
    let mut p = Parser { s, lex, visitor };
    p.next()?;
    p.value()?;
    match p.lex.token {
        Token::End => Ok(()),
        _ => Err(p.wrong(Wrong::ExpectedEnd)),
    }
}

/// The number of elements of the array the lexer is at, without moving it.
pub fn count_elements(s: &mut Session, lex: &Lexer<'_>) -> Read<usize> {
    let mut lex = lex.clone();
    lex.unescape = false;
    lex.level += 1;
    let mut p = Parser { s, lex: &mut lex, visitor: &mut Nothing };
    p.next()?;
    let mut count = 0;
    if p.lex.token != Token::ArrayEnd {
        loop {
            count += 1;
            p.element()?;
            if p.lex.token != Token::Comma {
                break;
            }
            p.next()?;
        }
    }
    p.expect(Token::ArrayEnd, Wrong::ExpectedArrayNext)?;
    Ok(count)
}

struct Parser<'p, 'a> {
    s: &'p mut Session,
    lex: &'p mut Lexer<'a>,
    visitor: &'p mut dyn Visitor<'a>,
}

impl<'a> Parser<'_, 'a> {
    fn next(&mut self) -> Read<()> {
        self.lex.advance().map_err(|wrong| self.lex.error(wrong))
    }

    /// The error of a token that is not the expected one.
    #[cold]
    fn wrong(&self, wrong: Wrong) -> crate::support::Fail {
        let ended = self.lex.token == Token::End;
        self.lex.error(if ended { Wrong::ExpectedMore } else { wrong })
    }

    fn expect(&mut self, token: Token, wrong: Wrong) -> Read<()> {
        if self.lex.token == token { self.next() } else { Err(self.wrong(wrong)) }
    }

    fn value(&mut self) -> Read<()> {
        match self.lex.token {
            Token::ObjectStart => self.object(),
            Token::ArrayStart => self.array(),
            token @ (Token::String | Token::Number | Token::True | Token::False | Token::Null) => {
                let text = self.lex.take_text();
                self.next()?;
                self.visitor.scalar(self.s, self.lex, text, token)
            }
            _ => Err(self.wrong(Wrong::ExpectedJson)),
        }
    }

    fn field(&mut self) -> Read<()> {
        if self.lex.token != Token::String {
            return Err(self.wrong(Wrong::ExpectedString));
        }
        let name = self.lex.take_text();
        self.next()?;
        self.expect(Token::Colon, Wrong::ExpectedColon)?;
        let null = self.lex.token == Token::Null;
        self.visitor.field_start(self.s, self.lex, name.clone(), null)?;
        self.value()?;
        self.visitor.field_end(self.s, self.lex, name, null)
    }

    fn object(&mut self) -> Read<()> {
        self.s.check_stack()?;
        self.visitor.object_start(self.s, self.lex)?;
        self.lex.level += 1;
        self.next()?;
        match self.lex.token {
            Token::String => {
                self.field()?;
                while self.lex.token == Token::Comma {
                    self.next()?;
                    self.field()?;
                }
            }
            Token::ObjectEnd => {}
            _ => return Err(self.wrong(Wrong::ExpectedObjectFirst)),
        }
        self.expect(Token::ObjectEnd, Wrong::ExpectedObjectNext)?;
        self.lex.level -= 1;
        self.visitor.object_end(self.s, self.lex)
    }

    fn element(&mut self) -> Read<()> {
        let null = self.lex.token == Token::Null;
        self.visitor.element_start(self.s, self.lex, null)?;
        self.value()?;
        self.visitor.element_end(self.s, self.lex, null)
    }

    fn array(&mut self) -> Read<()> {
        self.s.check_stack()?;
        self.visitor.array_start(self.s, self.lex)?;
        self.lex.level += 1;
        self.next()?;
        if self.lex.token != Token::ArrayEnd {
            self.element()?;
            while self.lex.token == Token::Comma {
                self.next()?;
                self.element()?;
            }
        }
        self.expect(Token::ArrayEnd, Wrong::ExpectedArrayNext)?;
        self.lex.level -= 1;
        self.visitor.array_end(self.s, self.lex)
    }
}
