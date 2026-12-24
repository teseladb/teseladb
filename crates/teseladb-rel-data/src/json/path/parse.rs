//! The grammar of a path. Translated from utils/adt/jsonpath_gram.y of the reference (see NOTICE). A word is read only
//! when the grammar needs it, so that of two errors the same one comes out.

use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::{Datum, Session, states};
use teseladb_rel_types::numeric::{self, Numeric};
use teseladb_rel_types::numutils::parse_i32;

use super::kind::Kind;
use super::lexer::{Lexeme, Lexer, Token};
use super::regex::{self, Flags};
use crate::support::{Fail, Read, soft};

/// The place of an item in the items of a path.
pub(super) type Id = usize;

/// What an item has.
#[derive(Clone, Debug)]
pub(super) enum Content {
    None,
    /// A string, a key or the name of a variable.
    Text(Vec<u8>),
    Number(Numeric),
    Bool(bool),
    Two(Option<Id>, Option<Id>),
    One(Option<Id>),
    Subscripts(Vec<(Id, Option<Id>)>),
    Levels(u32, u32),
    Regex {
        expr: Id,
        pattern: Vec<u8>,
        flags: Flags,
    },
}

/// An item and the one after it in the path.
#[derive(Clone, Debug)]
pub(super) struct Item {
    pub kind: Kind,
    pub next: Option<Id>,
    pub content: Content,
}

/// A path taken apart. The items refer to one another by their place, so that a deep one is dropped without recursion.
#[derive(Debug)]
pub(super) struct Parsed {
    pub items: Vec<Item>,
    pub first: Id,
    pub lax: bool,
}

/// What an expression gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sort {
    /// Values.
    Values,
    /// Whether something is true.
    Predicate,
}

struct Parser<'a, 's> {
    s: &'s mut Session,
    lexer: Lexer<'a>,
    ahead: Option<Lexeme>,
    items: Vec<Item>,
}

/// Takes a path apart. An empty text gives nothing.
pub(super) fn parse(s: &mut Session, text: &[u8], keep_errors: bool) -> Read<Option<Parsed>> {
    let lexer = Lexer::new(text, keep_errors);
    let mut p = Parser { s, lexer, ahead: None, items: Vec::new() };
    if p.peek()? == Token::End {
        return Ok(None);
    }
    let lax = match p.peek()? {
        Token::Strict => p.skip(false),
        Token::Lax => p.skip(true),
        _ => true,
    };
    let (first, _) = p.either()?;
    if p.peek()? != Token::End {
        return Err(p.unexpected());
    }
    Ok(Some(Parsed { items: p.items, first, lax }))
}

impl Parser<'_, '_> {
    fn peek(&mut self) -> Read<Token> {
        if self.ahead.is_none() {
            self.ahead = Some(self.lexer.next()?);
        }
        Ok(self.ahead.as_ref().map_or(Token::End, |l| l.token))
    }

    fn skip<T>(&mut self, value: T) -> T {
        self.ahead = None;
        value
    }

    /// Takes the word that was looked at, and gives its text.
    fn text(&mut self) -> Vec<u8> {
        self.ahead.take().map(|l| l.text).unwrap_or_default()
    }

    /// The error of a word that cannot go where it is. It was looked at just before.
    fn unexpected(&self) -> Fail {
        self.lexer.error("syntax error")
    }

    fn expect(&mut self, token: Token) -> Read<()> {
        if self.peek()? != token {
            return Err(self.unexpected());
        }
        self.skip(Ok(()))
    }

    fn accept(&mut self, token: Token) -> Read<bool> {
        let found = self.peek()? == token;
        if found {
            self.ahead = None;
        }
        Ok(found)
    }

    fn add(&mut self, kind: Kind, content: Content) -> Id {
        self.items.push(Item { kind, next: None, content });
        self.items.len() - 1
    }

    fn two(&mut self, kind: Kind, left: Id, right: Id) -> Id {
        self.add(kind, Content::Two(Some(left), Some(right)))
    }

    /// The sign of a number alone goes into it.
    fn one(&mut self, kind: Kind, arg: Id) -> Id {
        if let Item { next: None, content: Content::Number(n), .. } = &self.items[arg] {
            match kind {
                Kind::Plus => return arg,
                Kind::Minus => {
                    let negated = n.clone().negated();
                    return self.add(Kind::Numeric, Content::Number(negated));
                }
                _ => {}
            }
        }
        self.add(kind, Content::One(Some(arg)))
    }

    fn number(&mut self) -> Read<Id> {
        let text = self.text();
        let value = numeric::parse(&String::from_utf8_lossy(&text), -1)?;
        Ok(self.add(Kind::Numeric, Content::Number(value)))
    }

    /// `expr_or_predicate`, with `||`.
    fn either(&mut self) -> Read<(Id, Sort)> {
        let (mut left, sort) = self.both()?;
        while sort == Sort::Predicate && self.accept(Token::Or)? {
            let right = self.both()?;
            let right = self.predicate(right)?;
            left = self.two(Kind::Or, left, right);
        }
        Ok((left, sort))
    }

    fn both(&mut self) -> Read<(Id, Sort)> {
        let (mut left, sort) = self.test()?;
        while sort == Sort::Predicate && self.accept(Token::And)? {
            let right = self.test()?;
            let right = self.predicate(right)?;
            left = self.two(Kind::And, left, right);
        }
        Ok((left, sort))
    }

    fn need(&mut self, (id, given): (Id, Sort), sort: Sort) -> Read<Id> {
        if given == sort {
            return Ok(id);
        }
        self.peek()?;
        Err(self.unexpected())
    }

    fn predicate(&mut self, given: (Id, Sort)) -> Read<Id> {
        self.need(given, Sort::Predicate)
    }

    /// `expr`
    fn values(&mut self) -> Read<Id> {
        let given = self.sum()?;
        self.need(given, Sort::Values)
    }

    /// A predicate without `&&` or `||`, or an expression.
    fn test(&mut self) -> Read<(Id, Sort)> {
        let predicate = |id| Ok((id, Sort::Predicate));
        match self.peek()? {
            Token::Not => {
                self.skip(());
                let arg = self.delimited()?;
                return predicate(self.one(Kind::Not, arg));
            }
            Token::Exists => return predicate(self.delimited()?),
            _ => {}
        }
        let (left, sort) = self.sum()?;
        if sort == Sort::Predicate {
            if self.accept(Token::Is)? {
                self.expect(Token::Unknown)?;
                return predicate(self.one(Kind::IsUnknown, left));
            }
            return predicate(left);
        }
        match self.peek()? {
            Token::Compare(kind) => {
                self.skip(());
                let right = self.values()?;
                predicate(self.two(kind, left, right))
            }
            Token::Starts => {
                self.skip(());
                self.expect(Token::With)?;
                let kind = match self.peek()? {
                    Token::String => Kind::String,
                    Token::Variable => Kind::Variable,
                    _ => return Err(self.unexpected()),
                };
                let text = self.text();
                let right = self.add(kind, Content::Text(text));
                predicate(self.two(Kind::StartsWith, left, right))
            }
            Token::LikeRegex => {
                self.skip(());
                predicate(self.like_regex(left)?)
            }
            _ => Ok((left, Sort::Values)),
        }
    }

    /// `(predicate)` or `exists (expr)`.
    fn delimited(&mut self) -> Read<Id> {
        self.s.check_stack()?;
        if self.accept(Token::Exists)? {
            self.expect(Token::Char(b'('))?;
            let arg = self.values()?;
            self.expect(Token::Char(b')'))?;
            return Ok(self.one(Kind::Exists, arg));
        }
        self.expect(Token::Char(b'('))?;
        let inner = self.either()?;
        let inner = self.predicate(inner)?;
        self.expect(Token::Char(b')'))?;
        Ok(inner)
    }

    fn like_regex(&mut self, expr: Id) -> Read<Id> {
        if self.peek()? != Token::String {
            return Err(self.unexpected());
        }
        let pattern = self.text();
        let mut flags = Flags::default();
        if self.accept(Token::Flag)? {
            if self.peek()? != Token::String {
                return Err(self.unexpected());
            }
            let text = self.text();
            for c in String::from_utf8_lossy(&text).chars() {
                if !flags.add(c) {
                    return soft(super::invalid_syntax(states::SYNTAX_ERROR).detail(format!(
                        "Unrecognized flag character \"{c}\" in LIKE_REGEX predicate."
                    )));
                }
            }
        }
        let options = regex::options(flags)?;
        let args = [Some("".into()), Some(Datum::bytes(&pattern)), Some(options.into())];
        let checked = self.s.call(f::F_REGEXP_LIKE_TEXT_TEXT_TEXT, DEFAULT_COLLATION_OID, &args);
        match checked {
            Err(e) if e.code == states::INVALID_REGULAR_EXPRESSION => return soft(e),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        Ok(self.add(Kind::LikeRegex, Content::Regex { expr, pattern, flags }))
    }

    fn sum(&mut self) -> Read<(Id, Sort)> {
        let (mut left, sort) = self.product()?;
        if sort != Sort::Values {
            return Ok((left, sort));
        }
        loop {
            let kind = match self.peek()? {
                Token::Char(b'+') => Kind::Add,
                Token::Char(b'-') => Kind::Sub,
                _ => return Ok((left, sort)),
            };
            self.skip(());
            let right = self.product()?;
            let right = self.need(right, Sort::Values)?;
            left = self.two(kind, left, right);
        }
    }

    fn product(&mut self) -> Read<(Id, Sort)> {
        let (mut left, sort) = self.unary()?;
        if sort != Sort::Values {
            return Ok((left, sort));
        }
        loop {
            let kind = match self.peek()? {
                Token::Char(b'*') => Kind::Mul,
                Token::Char(b'/') => Kind::Div,
                Token::Char(b'%') => Kind::Mod,
                _ => return Ok((left, sort)),
            };
            self.skip(());
            let right = self.unary()?;
            let right = self.need(right, Sort::Values)?;
            left = self.two(kind, left, right);
        }
    }

    fn unary(&mut self) -> Read<(Id, Sort)> {
        let kind = match self.peek()? {
            Token::Char(b'+') => Kind::Plus,
            Token::Char(b'-') => Kind::Minus,
            _ => return self.primary(),
        };
        self.s.check_stack()?;
        self.skip(());
        let arg = self.unary()?;
        let arg = self.need(arg, Sort::Values)?;
        Ok((self.one(kind, arg), Sort::Values))
    }

    /// A value, a variable, the document or something between parentheses, with the accessors after it.
    fn primary(&mut self) -> Read<(Id, Sort)> {
        let first = match self.peek()? {
            Token::Char(b'(') => {
                self.s.check_stack()?;
                self.skip(());
                let (inner, sort) = self.either()?;
                self.expect(Token::Char(b')'))?;
                if !matches!(self.peek()?, Token::Char(b'.' | b'[' | b'?')) {
                    return Ok((inner, sort));
                }
                inner
            }
            Token::String => {
                let text = self.text();
                self.add(Kind::String, Content::Text(text))
            }
            Token::Variable => {
                let text = self.text();
                self.add(Kind::Variable, Content::Text(text))
            }
            Token::Numeric | Token::Int => self.number()?,
            token => {
                let (kind, content) = match token {
                    Token::Null => (Kind::Null, Content::None),
                    Token::True => (Kind::Bool, Content::Bool(true)),
                    Token::False => (Kind::Bool, Content::Bool(false)),
                    Token::Char(b'$') => (Kind::Root, Content::None),
                    Token::Char(b'@') => (Kind::Current, Content::None),
                    Token::Last => (Kind::Last, Content::None),
                    _ => return Err(self.unexpected()),
                };
                self.skip(());
                self.add(kind, content)
            }
        };
        let mut end = first;
        while let Some(next) = self.items[end].next {
            end = next;
        }
        while let Some(accessor) = self.accessor()? {
            self.items[end].next = Some(accessor);
            end = accessor;
        }
        Ok((first, Sort::Values))
    }

    fn accessor(&mut self) -> Read<Option<Id>> {
        match self.peek()? {
            Token::Char(b'.') => {
                self.skip(());
                self.member().map(Some)
            }
            Token::Char(b'[') => {
                self.skip(());
                self.subscripts().map(Some)
            }
            Token::Char(b'?') => {
                self.s.check_stack()?;
                self.skip(());
                self.expect(Token::Char(b'('))?;
                let test = self.either()?;
                let test = self.predicate(test)?;
                self.expect(Token::Char(b')'))?;
                Ok(Some(self.one(Kind::Filter, test)))
            }
            _ => Ok(None),
        }
    }

    fn subscripts(&mut self) -> Read<Id> {
        if self.accept(Token::Char(b'*'))? {
            self.expect(Token::Char(b']'))?;
            return Ok(self.add(Kind::AnyArray, Content::None));
        }
        let mut list = Vec::new();
        loop {
            self.s.check_stack()?;
            let from = self.values()?;
            let to = if self.accept(Token::To)? { Some(self.values()?) } else { None };
            list.push((from, to));
            if !self.accept(Token::Char(b','))? {
                break;
            }
        }
        self.expect(Token::Char(b']'))?;
        Ok(self.add(Kind::IndexArray, Content::Subscripts(list)))
    }

    /// What goes after a dot.
    fn member(&mut self) -> Read<Id> {
        match self.peek()? {
            Token::Char(b'*') => {
                self.skip(());
                Ok(self.add(Kind::AnyKey, Content::None))
            }
            Token::Any => {
                self.skip(());
                self.levels()
            }
            Token::Method(kind) => {
                let name = self.text();
                if self.accept(Token::Char(b'('))? {
                    let content = self.arguments(kind)?;
                    return Ok(self.add(kind, content));
                }
                Ok(self.add(Kind::Key, Content::Text(name)))
            }
            Token::End
            | Token::Char(_)
            | Token::And
            | Token::Or
            | Token::Not
            | Token::Compare(_)
            | Token::Variable
            | Token::Numeric
            | Token::Int => Err(self.unexpected()),
            _ => {
                let name = self.text();
                Ok(self.add(Kind::Key, Content::Text(name)))
            }
        }
    }

    fn levels(&mut self) -> Read<Id> {
        let (mut from, mut to) = (0, u32::MAX);
        if self.accept(Token::Char(b'{'))? {
            from = self.level()?;
            to = if self.accept(Token::To)? { self.level()? } else { from };
            self.expect(Token::Char(b'}'))?;
        }
        Ok(self.add(Kind::Any, Content::Levels(from, to)))
    }

    fn level(&mut self) -> Read<u32> {
        match self.peek()? {
            Token::Last => Ok(self.skip(u32::MAX)),
            Token::Int => {
                let text = self.text();
                let level = parse_i32(&String::from_utf8_lossy(&text))?;
                Ok(u32::try_from(level).unwrap_or(u32::MAX))
            }
            _ => Err(self.unexpected()),
        }
    }

    /// The arguments of a method, up to its closing parenthesis.
    fn arguments(&mut self, kind: Kind) -> Read<Content> {
        let end = Token::Char(b')');
        let content = match kind {
            Kind::Decimal => {
                let mut list = Vec::new();
                if self.peek()? != end {
                    loop {
                        list.push(self.signed_integer()?);
                        if !self.accept(Token::Char(b','))? {
                            break;
                        }
                    }
                }
                self.expect(end)?;
                if list.len() > 2 {
                    return soft(
                        super::invalid_syntax(states::SYNTAX_ERROR)
                            .detail(".decimal() can only have an optional precision[,scale]."),
                    );
                }
                return Ok(Content::Two(list.first().copied(), list.get(1).copied()));
            }
            Kind::Replace => {
                let from = self.string()?;
                self.expect(Token::Char(b','))?;
                Content::Two(Some(from), Some(self.string()?))
            }
            Kind::SplitPart => {
                let separator = self.string()?;
                self.expect(Token::Char(b','))?;
                Content::Two(Some(separator), Some(self.signed_integer()?))
            }
            Kind::Datetime | Kind::Ltrim | Kind::Rtrim | Kind::Btrim => {
                Content::One(if self.peek()? == end { None } else { Some(self.string()?) })
            }
            Kind::Time | Kind::TimeTz | Kind::Timestamp | Kind::TimestampTz => {
                Content::One(match self.peek()? {
                    Token::Int => Some(self.number()?),
                    _ => None,
                })
            }
            _ => Content::None,
        };
        self.expect(end)?;
        Ok(content)
    }

    fn string(&mut self) -> Read<Id> {
        if self.peek()? != Token::String {
            return Err(self.unexpected());
        }
        let text = self.text();
        Ok(self.add(Kind::String, Content::Text(text)))
    }

    fn signed_integer(&mut self) -> Read<Id> {
        let sign = match self.peek()? {
            Token::Char(b'+') => Some(Kind::Plus),
            Token::Char(b'-') => Some(Kind::Minus),
            _ => None,
        };
        if sign.is_some() {
            self.skip(());
        }
        if self.peek()? != Token::Int {
            return Err(self.unexpected());
        }
        let number = self.number()?;
        Ok(sign.map_or(number, |sign| self.one(sign, number)))
    }
}
