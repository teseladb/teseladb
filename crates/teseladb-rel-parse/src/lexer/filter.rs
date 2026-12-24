//! Translated from `base_yylex` in parser/parser.c of the reference (see NOTICE): the tokens whose kind depends on the
//! next one, so that one token ahead is enough for the grammar.

use teseladb_rel_core::{Session, SqlResult};

use super::unicode::{can_escape, unescape};
use super::{Lexeme, Scanner, Token, keywords, syntax_error, truncate_identifier};
use crate::grammar::generated::tables::token as t;

/// The tokens the grammar reads.
pub struct Filter<'a> {
    text: &'a str,
    scanner: Scanner<'a>,
    ahead: Option<Token>,
}

impl<'a> Filter<'a> {
    /// The tokens of a text; `first` goes before them and tells the grammar what to read.
    pub fn new(text: &'a str, first: Option<u16>) -> Filter<'a> {
        let ahead = first.map(|kind| Token { kind, ..Token::default() });
        Filter { text, scanner: Scanner::new(text, keywords()), ahead }
    }

    /// The next token.
    pub fn next(&mut self, s: &Session) -> SqlResult<Token> {
        let mut token = match self.ahead.take() {
            Some(token) => token,
            None => self.scanner.next(s)?,
        };
        if !matches!(
            token.kind,
            t::FORMAT | t::NOT | t::NULLS_P | t::WITH | t::WITHOUT | t::UIDENT | t::USCONST
        ) {
            return Ok(token);
        }
        let next = self.scanner.next(s)?;
        token.kind = match (token.kind, next.kind) {
            (t::FORMAT, t::JSON) => t::FORMAT_LA,
            (t::NOT, t::BETWEEN | t::IN_P | t::LIKE | t::ILIKE | t::SIMILAR) => t::NOT_LA,
            (t::NULLS_P, t::FIRST_P | t::LAST_P) => t::NULLS_LA,
            (t::WITH, t::TIME | t::ORDINALITY) => t::WITH_LA,
            (t::WITHOUT, t::TIME) => t::WITHOUT_LA,
            (t::UIDENT | t::USCONST, _) => return self.unicode(s, token, next),
            (kind, _) => kind,
        };
        self.ahead = Some(next);
        Ok(token)
    }

    /// Solves the escapes of a `U&` token, with the character `UESCAPE` gives if it follows.
    fn unicode(&mut self, s: &Session, mut token: Token, next: Token) -> SqlResult<Token> {
        let mut escape = '\\';
        if next.kind == t::UESCAPE {
            let given = self.scanner.next(s)?;
            let fail = |message| Err(syntax_error(self.text, message, given.start, given.end));
            let Lexeme::Str(text) = &given.value else {
                return fail("UESCAPE must be followed by a simple string literal");
            };
            if given.kind != t::SCONST {
                return fail("UESCAPE must be followed by a simple string literal");
            }
            match text.as_bytes() {
                [c] if can_escape(*c) => escape = char::from(*c),
                _ => return fail("invalid Unicode escape character"),
            }
            token.end = given.end;
        } else {
            self.ahead = Some(next);
        }
        if let Lexeme::Str(text) = &token.value {
            let text = unescape(text, escape, self.text, token.start)?;
            let name = token.kind == t::UIDENT;
            token.kind = if name { t::IDENT } else { t::SCONST };
            token.value = Lexeme::Str(if name { truncate_identifier(s, text) } else { text });
        }
        Ok(token)
    }
}
