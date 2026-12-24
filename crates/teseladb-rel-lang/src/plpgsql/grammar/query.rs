//! Translated from src/pl/plpgsql/src/pl_gram.y of the reference (see NOTICE): the pieces of SQL inside a function.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::hooks::{ParseContext, RawParseMode};
use teseladb_rel_nodes::pipeline::Pipeline;

use super::{Parser, syntax};
use crate::plpgsql::ast::{Expr, Slot, Stmt, StmtKind};
use crate::plpgsql::lexer::{Lookup, Tok};
use crate::types;

/// How a piece of SQL is read.
pub(super) struct Piece<'t> {
    /// The tokens that end it.
    pub until: &'t [Tok],
    /// What the error of its absence calls them.
    pub expected: &'t str,
    /// What the text is.
    pub mode: RawParseMode,
    /// Whether the errors call it an expression or a statement.
    pub is_expression: bool,
    /// Whether the text is valid as it is.
    pub valid: bool,
}

impl Parser<'_, '_> {
    /// A piece of SQL, the token that ends it and where it starts.
    pub(super) fn piece(&mut self, piece: &Piece<'_>) -> SqlResult<(Expr, Tok, usize)> {
        let before = std::mem::replace(&mut self.lexer.lookup, Lookup::Expression);
        let (mut start, mut end, mut depth) = (None, 0, 0);
        let last = loop {
            let tok = self.next()?;
            start.get_or_insert(self.lexer.span.start);
            // With fewer than three ends, the end of the text is one too; what follows finds it.
            let ends = piece.until.contains(&tok) || (tok == Tok::End && piece.until.len() < 3);
            if ends && depth == 0 {
                break tok;
            }
            match tok {
                Tok::Char('(' | '[') => depth += 1,
                Tok::Char(')' | ']') => {
                    depth -= 1;
                    if depth < 0 {
                        return self.fail("mismatched parentheses");
                    }
                }
                Tok::End | Tok::Char(';') => {
                    if depth != 0 {
                        return self.fail("mismatched parentheses");
                    }
                    let what = if piece.is_expression { "expression" } else { "statement" };
                    let message = format!("missing \"{}\" at end of SQL {what}", piece.expected);
                    return Err(self.lexer.at(self.lexer.span.start, syntax(message)));
                }
                _ => {}
            }
            end = self.lexer.span.end;
        };
        self.lexer.lookup = before;
        let start = start.unwrap_or(end);
        if start >= end {
            let what = if piece.is_expression { "expression" } else { "SQL statement" };
            return self.fail(&format!("missing {what}"));
        }
        let expr = self.expr(self.lexer.text()[start..end].to_owned(), piece.mode);
        if piece.valid {
            self.check_sql(&expr, start)?;
        }
        Ok((expr, last, start))
    }

    /// An expression until one of some tokens, and the token.
    pub(super) fn expression(&mut self, until: &[Tok], expected: &str) -> SqlResult<(Expr, Tok)> {
        let mode = RawParseMode::PlpgsqlExpr;
        let piece = Piece { until, expected, mode, is_expression: true, valid: true };
        self.piece(&piece).map(|(expr, tok, _)| (expr, tok))
    }

    /// An expression until a token.
    pub(super) fn expression_until(&mut self, until: &Tok, expected: &str) -> SqlResult<Expr> {
        Ok(self.expression(std::slice::from_ref(until), expected)?.0)
    }

    /// A statement of SQL until its semicolon.
    pub(super) fn query_until_semicolon(&mut self) -> SqlResult<Expr> {
        let piece = Piece {
            until: &[Tok::Char(';')],
            expected: ";",
            mode: RawParseMode::Default,
            is_expression: false,
            valid: true,
        };
        Ok(self.piece(&piece)?.0)
    }

    /// Reads the text as the statement of SQL it is, when the function is only checked.
    pub(super) fn check_sql(&mut self, expr: &Expr, at: usize) -> SqlResult<()> {
        if !self.builder.check_syntax {
            return Ok(());
        }
        let parse = self.s.slot::<Pipeline>().parse;
        let context = ParseContext { mode: expr.mode, hooks: None };
        context
            .scope(self.s, |s| parse(s, &expr.text))
            .map(|_| ())
            .map_err(|e| self.of_statement(e, at))
    }

    /// Moves the place of an error of a statement to the text of the function.
    pub(super) fn of_statement(&self, mut error: SqlError, at: usize) -> SqlError {
        let inside = error.fields.position.take();
        let mut error = self.lexer.at(at, error);
        if let (Some(inside), Some(start)) = (inside, error.fields.internal_position) {
            error.fields.internal_position = Some(start + inside - 1);
        }
        error
    }

    /// A statement of SQL, whose first token was read. An `INTO` is taken out of its text.
    pub(super) fn sql_statement(&mut self, first: &Tok) -> SqlResult<Stmt> {
        let start = self.lexer.span.start;
        let before = std::mem::replace(&mut self.lexer.lookup, Lookup::Expression);
        let mut into: Option<(usize, bool, usize, usize)> = None;
        let mut waiting = None;
        let (mut parens, mut begins) = (0, 0);
        let mut routine = RoutineStart::new(first);
        let mut previous = first.clone();
        let mut tok = first.clone();
        loop {
            let prior = std::mem::replace(&mut previous, tok);
            drop(prior);
            tok = self.next()?;
            if let Some((target, strict, from)) = waiting.take() {
                // The text goes on where the target ends.
                into = Some((target, strict, from, self.lexer.span.start));
            }
            routine.see(&tok);
            match &tok {
                Tok::Char('(') => parens += 1,
                Tok::Char(')') if parens > 0 => parens -= 1,
                _ => {}
            }
            if routine.is_definition && parens == 0 {
                match &tok {
                    Tok::Kw("begin" | "case") => begins += 1,
                    Tok::Kw("end") if begins > 0 => begins -= 1,
                    _ => {}
                }
            }
            if tok == Tok::Char(';') && parens == 0 && begins == 0 {
                break;
            }
            if tok == Tok::End {
                return self.end_of_function();
            }
            let of_the_statement =
                matches!(previous, Tok::Kw("insert" | "merge")) || *first == Tok::Kw("import");
            if tok == Tok::Kw("into") && !of_the_statement {
                if into.is_some() {
                    return self.fail("INTO specified more than once");
                }
                let from = self.lexer.span.start;
                self.lexer.lookup = Lookup::Normal;
                let (target, strict) = self.read_into(true)?;
                self.lexer.lookup = Lookup::Expression;
                waiting = Some((target, strict, from));
            }
        }
        self.lexer.lookup = before;
        let (source, end) = (self.lexer.text(), self.lexer.span.start);
        let text = match into {
            Some((_, _, from, to)) => {
                format!("{}{}{}", &source[start..from], " ".repeat(to - from), &source[to..end])
            }
            None => source[start..end].to_owned(),
        };
        let text = text.trim_end_matches([' ', '\t', '\n', '\r', '\x0c', '\x0b']).to_owned();
        let query = self.expr(text, RawParseMode::Default);
        self.check_sql(&query, start)?;
        let line = self.lexer.line_of(start);
        let (into, strict) = into.map_or((None, false), |(t, strict, ..)| (Some(t), strict));
        Ok(Stmt { line, kind: StmtKind::Sql { query, into, strict } })
    }

    /// The arguments of a cursor declared with some, until a token.
    pub(super) fn cursor_call(&mut self, cursor: usize, until: &Tok) -> SqlResult<Option<Expr>> {
        let slots = &self.builder.function.slots;
        let (name, arguments) = match &slots[cursor] {
            Slot::Scalar(v) => (v.name.clone(), v.cursor.as_ref().and_then(|c| c.arguments)),
            _ => return Err(SqlError::internal("a cursor is not a variable")),
        };
        let names = arguments.map(|a| match &slots[a] {
            Slot::Several(several) => several.names.clone(),
            _ => Vec::new(),
        });
        let tok = self.next()?;
        let Some(names) = names else {
            if tok == Tok::Char('(') {
                return Err(self.here(format!("cursor \"{name}\" has no arguments")));
            }
            return if tok == *until { Ok(None) } else { self.fail("syntax error") };
        };
        if tok != Tok::Char('(') {
            return Err(self.here(format!("cursor \"{name}\" has arguments")));
        }
        let mut values: Vec<Option<String>> = vec![None; names.len()];
        let mut any_named = false;
        for i in 0..names.len() {
            let (first, second, at) = self.lexer.peek_raw2(self.s)?;
            let mut place = i;
            if matches!(first, Tok::Ident { .. })
                && matches!(second, Tok::ColonEquals | Tok::EqualsGreater)
            {
                place = self.named_argument(&name, &names)?;
                any_named = true;
            }
            if values[place].is_some() {
                let message = format!(
                    "value for parameter \"{}\" of cursor \"{name}\" specified more than once",
                    names[place]
                );
                return Err(self.lexer.at(at, syntax(message)));
            }
            let ends = [Tok::Char(','), Tok::Char(')')];
            let (value, end) = self.expression(&ends, ",\" or \")")?;
            values[place] = Some(value.text);
            let is_last = i + 1 == names.len();
            if end == Tok::Char(')') && !is_last {
                return Err(self.here(format!("not enough arguments for cursor \"{name}\"")));
            }
            if end == Tok::Char(',') && is_last {
                return Err(self.here(format!("too many arguments for cursor \"{name}\"")));
            }
        }
        let mut parts = Vec::with_capacity(names.len());
        for (value, name) in values.into_iter().flatten().zip(&names) {
            parts.push(if any_named {
                format!("{value} AS {}", types::quote_identifier(self.s, name)?)
            } else {
                value
            });
        }
        let expr = self.expr(parts.join(", "), RawParseMode::PlpgsqlExpr);
        if self.next()? != *until {
            return self.fail("syntax error");
        }
        Ok(Some(expr))
    }

    /// `name :=` or `name =>`
    fn named_argument(&mut self, cursor: &str, names: &[String]) -> SqlResult<usize> {
        let before = std::mem::replace(&mut self.lexer.lookup, Lookup::Declare);
        let tok = self.next()?;
        self.lexer.lookup = before;
        let argument = self.as_identifier(tok)?;
        let Some(place) = names.iter().position(|n| *n == argument) else {
            let message = format!("cursor \"{cursor}\" has no argument named \"{argument}\"");
            return Err(self.here(message));
        };
        match self.next()? {
            Tok::ColonEquals | Tok::EqualsGreater => Ok(place),
            _ => self.fail("syntax error"),
        }
    }

    /// A syntax error at the last token, with its own words.
    fn here(&self, message: String) -> SqlError {
        self.lexer.at(self.lexer.span.start, syntax(message))
    }
}

/// Tells a statement that creates a function, whose body can have semicolons between `BEGIN` and `END`.
struct RoutineStart {
    seen: Vec<char>,
    is_definition: bool,
}

impl RoutineStart {
    fn new(first: &Tok) -> RoutineStart {
        let creates = matches!(first, Tok::Word { name, .. } if name == "create");
        RoutineStart { seen: vec![if creates { 'c' } else { ' ' }], is_definition: false }
    }

    fn see(&mut self, tok: &Tok) {
        if self.seen[0] != 'c' || self.seen.len() >= 4 {
            return;
        }
        self.seen.push(match tok {
            Tok::Kw("or") => 'o',
            Tok::Word { name, .. } if name == "replace" => 'r',
            Tok::Word { name, .. } if name == "function" || name == "procedure" => 'f',
            _ => ' ',
        });
        self.is_definition |= matches!(self.seen[..], ['c', 'f', ..] | ['c', 'o', 'r', 'f']);
    }
}
