//! The grammar of SQL: `*.lalr` has the rules and `tools/teseladb-lalrgen` makes `generated` from them. Here is the loop
//! that reads the tables, translated from what the generator of parsers of the reference gives with parser/gram.y (see
//! NOTICE).

pub(crate) mod build;
mod checks;
pub(crate) mod generated;
pub(crate) mod prelude;

#[cfg(test)]
mod tests;

use teseladb_rel_core::{Session, Severity, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::hooks::RawParseMode;

use crate::lexer::{Filter, Lexeme, Token, location, syntax_error};
use generated::PARTS;
use generated::tables::{
    ACCEPT, BASE, CHECK, DEFAULTS, FLAT, GOTO_BASE, GOTO_DEFAULTS, LHS, NO_ROW, SIZE, TABLE, token,
};
use generated::values::Value;

/// What a rule makes with the values of its symbols and their places.
pub(crate) type Action = fn(&mut Parser<'_>, &mut [Value], &[i32]) -> SqlResult<Value>;

/// The states the parser can have open at once, as in the reference.
const MAX_OPEN: usize = 10_000;
/// The nodes that can be one inside the other. A deeper tree could not be walked nor freed with the stack of a thread.
const MAX_DEPTH: u32 = 2_000;

/// The token that goes before a text that is not statements.
fn mode_token(mode: RawParseMode) -> Option<u16> {
    match mode {
        RawParseMode::Default => None,
        RawParseMode::TypeName => Some(token::MODE_TYPE_NAME),
        RawParseMode::PlpgsqlExpr => Some(token::MODE_PLPGSQL_EXPR),
        RawParseMode::PlpgsqlAssign1 => Some(token::MODE_PLPGSQL_ASSIGN1),
        RawParseMode::PlpgsqlAssign2 => Some(token::MODE_PLPGSQL_ASSIGN2),
        RawParseMode::PlpgsqlAssign3 => Some(token::MODE_PLPGSQL_ASSIGN3),
    }
}

/// What the actions of the rules can use.
pub(crate) struct Parser<'a> {
    s: &'a Session,
    text: &'a str,
    /// The last token read, which an error shows.
    last: (usize, usize),
}

impl Parser<'_> {
    /// An error at a place of the text.
    pub fn error(&self, code: SqlState, message: impl Into<String>, location: i32) -> SqlError {
        SqlError::new(code, message).at(self.text, location)
    }

    /// A message to the client about a place of the text.
    pub fn notice(
        &self,
        severity: Severity,
        code: SqlState,
        message: impl Into<String>,
        location: i32,
    ) {
        self.s.notice(SqlError::message(severity, code, message).at(self.text, location));
    }

    /// The error of a text that is not of the language, at the last token.
    pub fn syntax_error(&self, message: &str) -> SqlError {
        syntax_error(self.text, message, self.last.0, self.last.1)
    }
}

/// The error of a value that is not what its rule says, which the tables do not let happen.
pub(crate) fn mismatch(expected: &str) -> SqlError {
    SqlError::internal(format!("a rule of the grammar did not get a {expected}"))
}

/// The place of a rule: the first of its symbols that has one.
pub(crate) fn first_location(at: &[i32]) -> i32 {
    at.iter().copied().find(|l| *l >= 0).unwrap_or(-1)
}

/// The action of a rule, if it is not to give the value of its first symbol.
fn action(rule: u16) -> Option<Action> {
    let part = PARTS.iter().find(|p| p.last().is_some_and(|last| last.0 >= rule))?;
    let at = part.binary_search_by_key(&rule, |a| a.0).ok()?;
    part.get(at).map(|a| a.1)
}

fn too_deep(s: &Session) -> SqlError {
    match s.check_stack() {
        Err(e) => e,
        Ok(()) => SqlError::new(states::STATEMENT_TOO_COMPLEX, "stack depth limit exceeded"),
    }
}

/// The symbols read, each with the state after it.
struct Stack {
    states: Vec<i16>,
    values: Vec<Value>,
    places: Vec<i32>,
    depths: Vec<u32>,
}

impl Stack {
    fn push(&mut self, state: i16, value: Value, place: i32, depth: u32) {
        self.states.push(state);
        self.values.push(value);
        self.places.push(place);
        self.depths.push(depth);
    }

    /// Puts the symbol of a rule where those of its right side were.
    fn reduce(&mut self, p: &mut Parser<'_>, rule: usize) -> SqlResult<()> {
        let size = usize::from(SIZE[rule]);
        let from = self.values.len() - size;
        let places = &self.places[from..];
        let place = first_location(places);
        let value = match action(rule as u16) {
            Some(action) => action(p, &mut self.values[from..], places)?,
            None => self.values.get_mut(from).map(std::mem::take).unwrap_or_default(),
        };
        // A list and what a rule passes on do not go deeper, nor does `a AND b AND c`, which is one node.
        let deeper = size > 1 && !FLAT[rule] && !matches!(value, Value::List(_));
        let inside = self.depths[from..].iter().copied().max().unwrap_or_default();
        let depth = inside + u32::from(deeper);
        if depth > MAX_DEPTH {
            return Err(too_deep(p.s));
        }
        self.states.truncate(from + 1);
        self.values.truncate(from);
        self.places.truncate(from);
        self.depths.truncate(from);
        let state = self.states.last().copied().unwrap_or_default();
        let symbol = LHS[rule] as usize;
        let at = GOTO_BASE[symbol].wrapping_add(i32::from(state));
        let to = match usize::try_from(at) {
            Ok(at) if CHECK.get(at) == Some(&state) => TABLE[at],
            _ => GOTO_DEFAULTS[symbol],
        };
        self.push(to, value, place, depth);
        Ok(())
    }
}

/// The trees of a text, before any name is looked up.
pub fn raw_parse(s: &Session, text: &str, mode: RawParseMode) -> SqlResult<Vec<Node>> {
    let mut filter = Filter::new(text, mode_token(mode));
    let mut p = Parser { s, text, last: (0, 0) };
    let mut stack =
        Stack { states: vec![0], values: Vec::new(), places: Vec::new(), depths: Vec::new() };
    let mut ahead: Option<Token> = None;
    loop {
        let state = stack.states.last().copied().unwrap_or_default() as usize;
        let mut entry = None;
        if BASE[state] != NO_ROW {
            let token = match &ahead {
                Some(token) => token,
                None => {
                    let token = filter.next(s)?;
                    p.last = (token.start, token.end);
                    ahead.insert(token)
                }
            };
            let at = BASE[state].wrapping_add(i32::from(token.kind));
            entry = match usize::try_from(at) {
                Ok(at) if CHECK.get(at) == Some(&(token.kind as i16)) => Some(TABLE[at]),
                _ => None,
            };
        }
        // An entry of 0 is an error the default rule must not hide: `a = b = c`.
        let entry = entry.unwrap_or(-DEFAULTS[state]);
        if entry == ACCEPT {
            let list = stack.values.first_mut().map(Value::take_list);
            return list.unwrap_or_else(|| Ok(Vec::new()));
        }
        if entry > 0 {
            if stack.states.len() >= MAX_OPEN {
                return Err(too_deep(s));
            }
            let Token { value, start, .. } = ahead.take().unwrap_or_default();
            let value = match value {
                Lexeme::Nothing => Value::Nothing,
                Lexeme::Int(n) => Value::Int(n),
                Lexeme::Str(text) => Value::Str(Some(text)),
                Lexeme::Keyword(word) => Value::Word(word),
            };
            stack.push(entry, value, location(start), 0);
            continue;
        }
        if entry == 0 {
            return Err(p.syntax_error("syntax error"));
        }
        stack.reduce(&mut p, usize::from(entry.unsigned_abs()))?;
    }
}
