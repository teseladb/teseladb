//! Translated from src/pl/plpgsql/src/pl_gram.y of the reference (see NOTICE), as a parser by recursive descent. Each
//! function reads what a rule of the grammar does, and the errors are at the token where the rule cannot go on.

mod cursor;
mod declare;
mod loops;
mod query;
mod statement;
#[cfg(test)]
mod tests;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::RawParseMode;

use super::ast::{
    Block, Condition, Conflict, Expr, Handler, Handlers, Several, Slot, Stmt, StmtKind,
};
use super::compile::build::{Builder, conditions_named, sqlstate};
use super::expr::PlanCell;
use super::lexer::{Lexer, Named, Tok, VarRef, unreserved};

/// The most variables of an `INTO`.
const MOST_TARGETS: usize = 1024;

/// Reads the body of a function.
pub struct Parser<'a, 'b> {
    /// The session.
    pub s: &'b mut Session,
    /// The text.
    pub lexer: Lexer<'a>,
    /// The function.
    pub builder: &'b mut Builder,
}

/// Whether a token is a word of the language, or a variable with the same name.
fn is_word(tok: &Tok, word: &str) -> bool {
    match tok {
        Tok::Kw(kw) => *kw == word,
        Tok::Var(var) => !var.quoted && var.simple() == Some(word),
        _ => false,
    }
}

fn syntax(message: impl Into<String>) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, message)
}

fn mismatch(message: impl Into<String>) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, message)
}

impl Parser<'_, '_> {
    fn next(&mut self) -> SqlResult<Tok> {
        self.lexer.next(self.s, self.builder)
    }

    fn peek(&mut self) -> SqlResult<Tok> {
        let tok = self.next()?;
        self.lexer.push(tok.clone());
        Ok(tok)
    }

    /// An error at the last token.
    fn fail<T>(&self, message: &str) -> SqlResult<T> {
        Err(self.lexer.error(message))
    }

    /// Reads a token that has to be there.
    fn expect(&mut self, wanted: &Tok) -> SqlResult<()> {
        if self.next()? == *wanted { Ok(()) } else { self.fail("syntax error") }
    }

    fn expect_kw(&mut self, word: &'static str) -> SqlResult<()> {
        self.expect(&Tok::Kw(word))
    }

    /// Reads a token if it is the next one.
    fn take(&mut self, wanted: &Tok) -> SqlResult<bool> {
        let tok = self.next()?;
        let found = tok == *wanted;
        if !found {
            self.lexer.push(tok);
        }
        Ok(found)
    }

    /// The line of the last token.
    fn line(&mut self) -> u32 {
        self.lexer.line_of(self.lexer.span.start)
    }

    fn end_of_function<T>(&self) -> SqlResult<T> {
        self.fail("unexpected end of function definition")
    }

    fn unknown_variable(&self, name: &str, at: usize) -> SqlError {
        self.lexer.at(at, syntax(format!("\"{name}\" is not a known variable")))
    }

    /// The error of a token where a variable has to be.
    fn not_a_variable(&self, tok: &Tok) -> SqlError {
        let at = self.lexer.span.start;
        match tok {
            Tok::Word { name, .. } => self.unknown_variable(name, at),
            Tok::Words(names) => self.unknown_variable(&names.join("."), at),
            _ => self.lexer.error("syntax error"),
        }
    }

    fn check_assignable(&self, var: usize, at: usize) -> SqlResult<()> {
        self.builder.check_assignable(var).map_err(|e| self.lexer.at(at, e))
    }

    /// The whole text.
    pub fn function(&mut self) -> SqlResult<()> {
        while self.take(&Tok::Char('#'))? {
            self.option()?;
        }
        let label = self.label()?;
        let (block, line) = self.block(label)?;
        self.builder.function.action = block;
        self.builder.function.line = line;
        self.take(&Tok::Char(';'))?;
        self.expect(&Tok::End)
    }

    /// `#option value`, before the first block.
    fn option(&mut self) -> SqlResult<()> {
        let tok = self.next()?;
        if tok == Tok::Kw("option") {
            // It writes the tree of the function where the server runs, which nobody reads here.
            return self.expect_kw("dump");
        }
        if tok == Tok::Kw("print_strict_params") {
            let value = match self.next()? {
                Tok::Word { name, .. } => name,
                Tok::Kw(word) if unreserved(word) => word.to_owned(),
                _ => return self.fail("syntax error"),
            };
            self.builder.function.print_strict_params = match &*value {
                "on" => true,
                "off" => false,
                _ => {
                    let message = format!("unrecognized print_strict_params option {value}");
                    return Err(SqlError::internal(message));
                }
            };
            return Ok(());
        }
        if tok != Tok::Kw("variable_conflict") {
            return self.fail("syntax error");
        }
        self.builder.function.conflict = match self.next()? {
            Tok::Kw("error") => Conflict::Error,
            Tok::Kw("use_variable") => Conflict::Variable,
            Tok::Kw("use_column") => Conflict::Column,
            _ => return self.fail("syntax error"),
        };
        Ok(())
    }

    /// `<<label>>`, if it is there.
    fn label(&mut self) -> SqlResult<Option<String>> {
        if !self.take(&Tok::LessLess)? {
            return Ok(None);
        }
        let name = self.identifier()?;
        self.expect(&Tok::GreaterGreater)?;
        Ok(Some(name))
    }

    /// A name, whatever it is of.
    fn identifier(&mut self) -> SqlResult<String> {
        let tok = self.next()?;
        self.as_identifier(tok)
    }

    fn as_identifier(&self, tok: Tok) -> SqlResult<String> {
        match tok {
            Tok::Word { name, .. } => Ok(name),
            Tok::Kw(word) if unreserved(word) => Ok(word.to_owned()),
            Tok::Var(VarRef { names, .. }) if names.len() == 1 => Ok(names.concat()),
            _ => self.fail("syntax error"),
        }
    }

    /// A name after `END` or `EXIT`, and where it is.
    fn end_label(&mut self) -> SqlResult<Option<(String, usize)>> {
        let tok = self.next()?;
        match &tok {
            Tok::Word { .. } | Tok::Var(_) => {}
            Tok::Kw(word) if unreserved(word) => {}
            _ => {
                self.lexer.push(tok);
                return Ok(None);
            }
        }
        let at = self.lexer.span.start;
        Ok(Some((self.as_identifier(tok)?, at)))
    }

    /// Checks that the label after an `END` is that of the start.
    fn compare_labels(&self, label: Option<&str>, end: Option<(String, usize)>) -> SqlResult<()> {
        let Some((end, at)) = end else { return Ok(()) };
        let message = match label {
            None => format!("end label \"{end}\" specified for unlabeled block"),
            Some(label) if label != end => {
                format!("end label \"{end}\" differs from block's label \"{label}\"")
            }
            Some(_) => return Ok(()),
        };
        Err(self.lexer.at(at, syntax(message)))
    }

    /// A block, whose label was read, and its line.
    fn block(&mut self, label: Option<String>) -> SqlResult<(Block, u32)> {
        self.lexer.names.push(label.as_deref(), Named::Block);
        let variables = if self.take(&Tok::Kw("declare"))? {
            self.declarations()?
        } else {
            self.expect_kw("begin")?;
            Vec::new()
        };
        // The last token is `BEGIN`.
        let begin = self.lexer.span.start;
        let body = self.statements()?;
        let handlers =
            if self.take(&Tok::Kw("exception"))? { Some(self.handlers()?) } else { None };
        self.expect_kw("end")?;
        let line = self.lexer.line_of(begin);
        let end = self.end_label()?;
        self.compare_labels(label.as_deref(), end)?;
        self.lexer.names.pop();
        Ok((Block { label, variables, body, handlers }, line))
    }

    fn handlers(&mut self) -> SqlResult<Handlers> {
        let line = self.line();
        let collation = self.builder.function.collation;
        let mut message_var = |name: &str| {
            let names = &mut self.lexer.names;
            let of = (pg_type::TEXTOID, collation);
            let var = self.builder.builtin(self.s, name, line, of, names)?;
            if let Slot::Scalar(v) = &mut self.builder.function.slots[var] {
                v.constant = true;
            }
            SqlResult::Ok(var)
        };
        let (sqlstate, sqlerrm) = (message_var("sqlstate")?, message_var("sqlerrm")?);
        let mut list = Vec::new();
        self.expect_kw("when")?;
        loop {
            let mut conditions = self.condition()?;
            while self.take(&Tok::Kw("or"))? {
                conditions.extend(self.condition()?);
            }
            self.expect_kw("then")?;
            list.push(Handler { conditions, action: self.statements()? });
            if !self.take(&Tok::Kw("when"))? {
                return Ok(Handlers { sqlstate, sqlerrm, list });
            }
        }
    }

    fn condition(&mut self) -> SqlResult<Vec<Condition>> {
        let name = self.identifier()?;
        if name != "sqlstate" {
            return conditions_named(&name);
        }
        Ok(vec![Condition::State(self.code()?.1)])
    }

    /// The text of a code.
    fn code(&mut self) -> SqlResult<(String, teseladb_rel_core::SqlState)> {
        let Tok::Text(text) = self.next()? else { return self.fail("syntax error") };
        match sqlstate(&text) {
            Some(code) => Ok((text, code)),
            None => self.fail("invalid SQLSTATE code"),
        }
    }

    fn expr(&self, text: String, mode: RawParseMode) -> Expr {
        Expr { text, mode, names: self.lexer.names.clone(), plan: PlanCell::default() }
    }

    /// The target of an `INTO`, and whether it is `STRICT` when that can be.
    fn read_into(&mut self, can_be_strict: bool) -> SqlResult<(usize, bool)> {
        let mut tok = self.next()?;
        let strict = can_be_strict && is_word(&tok, "strict");
        if strict {
            tok = self.next()?;
        }
        let Tok::Var(var) = tok else { return Err(self.not_a_variable(&tok)) };
        let at = self.lexer.span.start;
        if !self.builder.is_row(var.number) {
            return Ok((self.scalars(var, at)?, strict));
        }
        self.check_assignable(var.number, at)?;
        let tok = self.next()?;
        if tok == Tok::Char(',') {
            let e = syntax("record variable cannot be part of multiple-item INTO list");
            return Err(self.lexer.at(self.lexer.span.start, e));
        }
        self.lexer.push(tok);
        Ok((var.number, strict))
    }

    /// The scalar variables after the first one, as one row.
    fn scalars(&mut self, first: VarRef, at: usize) -> SqlResult<usize> {
        self.check_assignable(first.number, at)?;
        let (mut names, mut vars) = (vec![first.full()], vec![first.number]);
        loop {
            let tok = self.next()?;
            if tok != Tok::Char(',') {
                self.lexer.push(tok);
                break;
            }
            if vars.len() >= MOST_TARGETS {
                let e = SqlError::new(
                    states::PROGRAM_LIMIT_EXCEEDED,
                    "too many INTO variables specified",
                );
                return Err(self.lexer.at(self.lexer.span.start, e));
            }
            let tok = self.next()?;
            let Tok::Var(var) = tok else { return Err(self.not_a_variable(&tok)) };
            let here = self.lexer.span.start;
            self.check_assignable(var.number, here)?;
            if self.builder.is_row(var.number) {
                let e = syntax(format!("\"{}\" is not a scalar variable", var.full()));
                return Err(self.lexer.at(here, e));
            }
            names.push(var.full());
            vars.push(var.number);
        }
        let line = self.lexer.line_of(at);
        Ok(self.builder.add(Slot::Several(Several { line, names, vars, desc: None })))
    }

    /// The statements until a word that ends them.
    fn statements(&mut self) -> SqlResult<Vec<Stmt>> {
        let mut list = Vec::new();
        loop {
            let tok = self.next()?;
            if tok == Tok::Kw("null") {
                self.expect(&Tok::Char(';'))?;
                continue;
            }
            match self.statement(tok)? {
                Some(stmt) => list.push(stmt),
                None => return Ok(list),
            }
        }
    }

    /// A block or a loop.
    fn labelled(&mut self, label: Option<String>) -> SqlResult<Stmt> {
        let tok = self.peek()?;
        match tok {
            Tok::Kw("begin" | "declare") => {
                let (block, line) = self.block(label)?;
                self.expect(&Tok::Char(';'))?;
                Ok(Stmt { line, kind: StmtKind::Block(block) })
            }
            Tok::Kw("loop" | "while" | "for" | "foreach") => self.a_loop(label),
            _ => {
                self.next()?;
                self.fail("syntax error")
            }
        }
    }
}
