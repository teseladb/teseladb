//! Reads the text of a `tsquery`. Translated from utils/adt/tsquery.c of the reference (see NOTICE).

use teseladb_rel_core::error::Severity;
use teseladb_rel_core::{Session, SqlError, states};

use super::{Node, Op, Operand, clean, crc};
use crate::fts::vector::words::{Source, Words, is_operator};
use crate::fts::vector::{MAX_BYTES, MAX_PLACE, MAX_WORD};
use crate::support::{Read, is_space, soft};
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_types::collation::{Class, locale};

/// The most operators that wait for an argument.
const MAX_WAITING: usize = 32;

/// How a text is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// With the operators of the type.
    Operators,
    /// As a person writes to search.
    Web,
    /// The whole text is one operand.
    Plain,
}

/// Puts what an operand means in the query: `add_word`, `add_operator` and `add_stop` leave a whole expression.
pub type Add<'f> = dyn FnMut(&mut Session, &mut Parser<'_>, &[u8], u8, bool) -> Read<()> + 'f;

enum Item {
    Operand(Operand<Vec<u8>>),
    Stop,
    Operator(Op, i16),
}

enum Token {
    Operand(Vec<u8>, u8, bool),
    Operator(Op, i16),
    Open,
    Close,
    End,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    FirstOperand,
    Operand,
    Operator,
}

/// Reads a query.
pub struct Parser<'a> {
    text: &'a str,
    at: usize,
    style: Style,
    state: State,
    open: i32,
    /// The items, each operator after its arguments.
    items: Vec<Item>,
    bytes: usize,
}

impl Parser<'_> {
    fn next(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn syntax<T>(&self) -> Read<T> {
        let message = format!("syntax error in tsquery: \"{}\"", self.text);
        soft(SqlError::new(states::SYNTAX_ERROR, message))
    }

    /// Adds a word.
    pub fn add_word(&mut self, word: &[u8], weights: u8, prefix: bool) -> Read<()> {
        let limit = |what: &str| {
            let message = format!("{what} in tsquery: \"{}\"", self.text);
            soft(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message))
        };
        if word.len() > MAX_WORD {
            return limit("word is too long");
        }
        if self.bytes > MAX_BYTES {
            return limit("value is too big");
        }
        self.bytes += word.len() + 1;
        let operand = Operand { weights, prefix, crc: crc(word), word: word.to_vec() };
        self.items.push(Item::Operand(operand));
        Ok(())
    }

    /// Adds an operator over the two last expressions, or over the last one if it is `!`.
    pub fn add_operator(&mut self, op: Op, distance: i16) {
        self.items.push(Item::Operator(op, if op == Op::Phrase { distance } else { 0 }));
    }

    /// Adds a word that is not looked for.
    pub fn add_stop(&mut self) {
        self.items.push(Item::Stop);
    }

    /// The word that starts here, read as those of a vector are, or `None` at the end.
    fn word(&mut self, source: Source) -> Read<Option<Vec<u8>>> {
        let mut words = Words::new(self.text, source);
        words.at = self.at;
        let word = words.read()?;
        self.at = words.at;
        Ok(word.map(|w| w.0))
    }

    /// The weights and the mark of a prefix after a word.
    fn modifiers(&mut self) -> (u8, bool) {
        let (mut weights, mut prefix) = (0, false);
        if self.next() != Some(b':') {
            return (weights, prefix);
        }
        self.at += 1;
        while let Some(b) = self.next() {
            match b {
                b'a' | b'A' => weights |= 1 << 3,
                b'b' | b'B' => weights |= 1 << 2,
                b'c' | b'C' => weights |= 1 << 1,
                b'd' | b'D' => weights |= 1,
                b'*' => prefix = true,
                _ => break,
            }
            self.at += 1;
        }
        (weights, prefix)
    }

    /// The distance of the phrase operator that starts here, if there is one.
    fn phrase(&mut self) -> Read<Option<i16>> {
        let rest = &self.text.as_bytes()[self.at..];
        if rest.first() != Some(&b'<') {
            return Ok(None);
        }
        let (mut at, mut distance) = (1, 1);
        if rest.get(at) == Some(&b'-') {
            at += 1;
        } else {
            let digits = rest[at..].iter().take_while(|b| b.is_ascii_digit()).count();
            if digits == 0 {
                return Ok(None);
            }
            let number = self.text[self.at + at..self.at + at + digits].parse().ok();
            let Some(number) = number.filter(|n| *n <= MAX_PLACE as i16) else {
                let message = format!(
                    "distance in phrase operator must be an integer value between zero and {MAX_PLACE} inclusive"
                );
                return soft(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
            };
            distance = number;
            at += digits;
        }
        // An operator at the very end is not one.
        if rest.get(at) != Some(&b'>') || rest.len() == at + 1 {
            return Ok(None);
        }
        self.at += at + 1;
        Ok(Some(distance))
    }

    /// Whether an `OR` that is an operator starts here.
    fn or(&mut self, s: &mut Session) -> Read<bool> {
        let rest = &self.text[self.at..];
        if !rest.get(..2).is_some_and(|or| or.eq_ignore_ascii_case("or")) {
            return Ok(false);
        }
        let Some(after) = rest[2..].chars().next() else { return Ok(false) };
        let locale = locale(s, DEFAULT_COLLATION_OID)?;
        if matches!(after, '-' | '_') || locale.is(after as u32, Class::Alnum) {
            return Ok(false);
        }
        let operand = rest.as_bytes()[2 + after.len_utf8()..].iter().any(|b| !is_space(*b));
        if operand {
            self.at += 2;
        }
        Ok(operand)
    }

    fn token(&mut self, s: &mut Session) -> Read<Token> {
        match self.style {
            Style::Operators => self.operators_token(),
            Style::Web => self.web_token(s),
            Style::Plain => {
                let word = self.text.as_bytes()[self.at..].to_vec();
                self.at = self.text.len();
                Ok(if word.is_empty() { Token::End } else { Token::Operand(word, 0, false) })
            }
        }
    }

    fn operator(&mut self, bytes: usize, op: Op, distance: i16) -> Read<Token> {
        self.at += bytes;
        self.state = State::Operand;
        Ok(Token::Operator(op, distance))
    }

    fn operators_token(&mut self) -> Read<Token> {
        loop {
            let next = self.next();
            if next.is_some_and(is_space) {
                self.at += 1;
                continue;
            }
            if self.state != State::Operator {
                return match next {
                    Some(b'!') => self.operator(1, Op::Not, 0),
                    Some(b'(') => {
                        self.at += 1;
                        self.state = State::Operand;
                        self.open += 1;
                        Ok(Token::Open)
                    }
                    Some(b':') => self.syntax(),
                    _ => self.operand(),
                };
            }
            match next {
                Some(b'&') => return self.operator(1, Op::And, 0),
                Some(b'|') => return self.operator(1, Op::Or, 0),
                _ => {}
            }
            if let Some(distance) = self.phrase()? {
                return self.operator(0, Op::Phrase, distance);
            }
            return match next {
                Some(b')') if self.open > 0 => {
                    self.at += 1;
                    self.open -= 1;
                    Ok(Token::Close)
                }
                None if self.open == 0 => Ok(Token::End),
                _ => self.syntax(),
            };
        }
    }

    fn operand(&mut self) -> Read<Token> {
        if let Some(word) = self.word(Source::Query)? {
            let (weights, prefix) = self.modifiers();
            self.state = State::Operator;
            return Ok(Token::Operand(word, weights, prefix));
        }
        if self.state == State::FirstOperand {
            return Ok(Token::End);
        }
        let message = format!("no operand in tsquery: \"{}\"", self.text);
        soft(SqlError::new(states::SYNTAX_ERROR, message))
    }

    fn web_token(&mut self, s: &mut Session) -> Read<Token> {
        loop {
            let next = self.next();
            if self.state == State::Operator {
                if next.is_none() {
                    return Ok(Token::End);
                }
                if self.or(s)? {
                    return self.operator(0, Op::Or, 0);
                }
                if !next.is_some_and(|b| is_operator(b) || is_space(b)) {
                    return self.operator(0, Op::And, 0);
                }
                self.at += 1;
                continue;
            }
            match next {
                Some(b'-') => return self.operator(1, Op::Not, 0),
                Some(b'"') => {
                    let rest = &self.text.as_bytes()[self.at + 1..];
                    let len = rest.iter().take_while(|b| **b != b'"').count();
                    let word = rest[..len].to_vec();
                    self.at += 1 + len + usize::from(len < rest.len());
                    self.state = State::Operator;
                    return Ok(Token::Operand(word, 0, false));
                }
                Some(b) if is_operator(b) => self.state = State::Operand,
                Some(b) if is_space(b) => {}
                _ => {
                    if let Some(word) = self.word(Source::Web)? {
                        self.state = State::Operator;
                        return Ok(Token::Operand(word, 0, false));
                    }
                    if self.state != State::FirstOperand {
                        // The last operator still needs an argument.
                        self.add_stop();
                    }
                    return Ok(Token::End);
                }
            }
            self.at += 1;
        }
    }

    /// Adds the operators that wait and bind at least as tightly as one.
    fn release(&mut self, waiting: &mut Vec<(Op, i16)>, op: Op) {
        while let Some((last, distance)) = waiting.last().copied() {
            let (new, old) = (op.priority(), last.priority());
            // `!` takes its argument from the right.
            if new > old || op == Op::Not && new == old {
                break;
            }
            waiting.pop();
            self.add_operator(last, distance);
        }
    }

    fn expression(&mut self, s: &mut Session, add: &mut Add<'_>) -> Read<()> {
        s.check_stack()?;
        let mut waiting = Vec::new();
        loop {
            match self.token(s)? {
                Token::Operand(word, weights, prefix) => add(s, self, &word, weights, prefix)?,
                Token::Operator(op, distance) => {
                    self.release(&mut waiting, op);
                    if waiting.len() >= MAX_WAITING {
                        let message = "tsquery is too complex";
                        return soft(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
                    }
                    waiting.push((op, distance));
                }
                Token::Open => self.expression(s, add)?,
                Token::Close | Token::End => break,
            }
        }
        self.release(&mut waiting, Op::Or);
        Ok(())
    }

    /// The expression that the last items make.
    fn tree(&mut self, s: &mut Session) -> Read<Node> {
        s.check_stack()?;
        Ok(match self.items.pop() {
            None => return Err(SqlError::internal("malformed tsquery: operand not found").into()),
            Some(Item::Operand(operand)) => Node::Operand(operand),
            Some(Item::Stop) => Node::Stop,
            Some(Item::Operator(op, distance)) => {
                let mut children = vec![self.tree(s)?];
                if op != Op::Not {
                    children.push(self.tree(s)?);
                }
                Node::Operator { op, distance, children }
            }
        })
    }
}

/// The query of a text; `None` is one without items. `noisy` says so to the client.
pub fn parse(
    s: &mut Session,
    text: &str,
    style: Style,
    noisy: bool,
    add: &mut Add<'_>,
) -> Read<Option<Node>> {
    let state = State::FirstOperand;
    let mut parser = Parser { text, at: 0, style, state, open: 0, items: Vec::new(), bytes: 0 };
    parser.expression(s, add)?;
    if parser.items.is_empty() {
        if noisy {
            notice(s, format!("text-search query doesn't contain lexemes: \"{text}\""));
        }
        return Ok(None);
    }
    let stops = parser.items.iter().any(|item| matches!(item, Item::Stop));
    let tree = parser.tree(s)?;
    if !parser.items.is_empty() {
        return Err(SqlError::internal("malformed tsquery: extra nodes").into());
    }
    if !stops {
        return Ok(Some(tree));
    }
    let left = clean::without_stops(tree);
    if left.is_none() && noisy {
        let message =
            "text-search query contains only stop words or doesn't contain lexemes, ignored";
        notice(s, message.into());
    }
    Ok(left)
}

fn notice(s: &mut Session, message: String) {
    s.notice(SqlError::message(Severity::Notice, states::SUCCESSFUL_COMPLETION, message));
}
