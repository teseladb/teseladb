//! Translated from src/pl/plpgsql/src/pl_gram.y of the reference (see NOTICE): the statements.

use teseladb_rel_core::ids::{pg_proc, pg_type};
use teseladb_rel_core::{Oid, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::RawParseMode;

use super::query::Piece;
use super::{Parser, is_word, mismatch, syntax};
use crate::plpgsql::ast::{
    Diagnostic, Dynamic, Expr, Raise, RaiseOption, Slot, Stmt, StmtKind, When,
};
use crate::plpgsql::compile::build::condition_code;
use crate::plpgsql::lexer::{Named, Tok, unreserved};

pub(super) const SEMICOLON: Tok = Tok::Char(';');
pub(super) const COMMA: Tok = Tok::Char(',');

impl Parser<'_, '_> {
    /// The statement that starts with a token, or `None` if none does; then the token is given back.
    pub(super) fn statement(&mut self, tok: Tok) -> SqlResult<Option<Stmt>> {
        self.s.check_stack()?;
        let at = self.lexer.span.start;
        let kind = match &tok {
            Tok::Var(_) => self.assignment(tok, at)?,
            Tok::LessLess => {
                self.lexer.push(tok);
                let label = self.label()?;
                return self.labelled(label).map(Some);
            }
            Tok::Word { .. } | Tok::Words(_) => {
                let next = self.peek_after()?;
                if matches!(next, Tok::Char('=' | '[' | '.') | Tok::ColonEquals) {
                    return Err(self.not_a_variable(&tok));
                }
                return self.sql_statement(&tok).map(Some);
            }
            Tok::Kw(word) => match *word {
                "declare" | "begin" | "loop" | "while" | "for" | "foreach" => {
                    self.lexer.push(tok);
                    return self.labelled(None).map(Some);
                }
                "import" | "insert" | "merge" => return self.sql_statement(&tok).map(Some),
                "if" => self.an_if()?,
                "case" => self.a_case(at)?,
                "exit" => self.exit(true, at)?,
                "continue" => self.exit(false, at)?,
                "return" => self.a_return(at)?,
                "raise" => {
                    // Its errors without a place say the line of the statement.
                    self.lexer.line_of(at);
                    self.raise()?
                }
                "assert" => self.assert()?,
                "execute" => self.execute()?,
                "perform" => self.perform(tok)?,
                "call" | "do" => {
                    let is_call = *word == "call";
                    self.lexer.push(tok);
                    StmtKind::Call { query: self.query_until_semicolon()?, is_call }
                }
                "get" => self.get_diagnostics(at)?,
                "open" => self.open()?,
                "fetch" => self.fetch(false, at)?,
                "move" => self.fetch(true, at)?,
                "close" => {
                    let cursor = self.cursor_variable()?;
                    self.expect(&SEMICOLON)?;
                    StmtKind::Close { cursor }
                }
                "commit" => StmtKind::Commit { chain: self.chain()? },
                "rollback" => StmtKind::Rollback { chain: self.chain()? },
                _ => {
                    self.lexer.push(tok);
                    return Ok(None);
                }
            },
            _ => {
                self.lexer.push(tok);
                return Ok(None);
            }
        };
        let line = self.lexer.line_of(at);
        Ok(Some(Stmt { line, kind }))
    }

    /// The token after the last one, which stays the last one.
    fn peek_after(&mut self) -> SqlResult<Tok> {
        let span = self.lexer.span;
        let next = self.peek()?;
        self.lexer.span = span;
        Ok(next)
    }

    fn assignment(&mut self, tok: Tok, at: usize) -> SqlResult<StmtKind> {
        let Tok::Var(var) = &tok else { return self.fail("syntax error") };
        let mode = match var.names.len() {
            1 => RawParseMode::PlpgsqlAssign1,
            2 => RawParseMode::PlpgsqlAssign2,
            _ => RawParseMode::PlpgsqlAssign3,
        };
        let target = var.number;
        self.check_assignable(target, at)?;
        self.lexer.push(tok);
        let until = &[SEMICOLON];
        let piece = Piece { until, expected: ";", mode, is_expression: false, valid: true };
        Ok(StmtKind::Assign { target, value: self.piece(&piece)?.0 })
    }

    fn perform(&mut self, tok: Tok) -> SqlResult<StmtKind> {
        self.lexer.push(tok);
        let mode = RawParseMode::Default;
        let until = &[SEMICOLON];
        let piece = Piece { until, expected: ";", mode, is_expression: false, valid: false };
        let (mut expr, _, at) = self.piece(&piece)?;
        // `PERFORM` is `SELECT` with a letter more.
        expr.text.replace_range(.."PERFORM".len(), "SELECT");
        self.check_sql(&expr, at + 1)?;
        Ok(StmtKind::Perform(expr))
    }

    fn an_if(&mut self) -> SqlResult<StmtKind> {
        let then = Tok::Kw("then");
        let mut arms = vec![(self.expression_until(&then, "THEN")?, self.statements()?)];
        loop {
            match self.next()? {
                Tok::Kw("elsif" | "elseif") => {
                    arms.push((self.expression_until(&then, "THEN")?, self.statements()?));
                }
                tok => {
                    self.lexer.push(tok);
                    break;
                }
            }
        }
        let otherwise = if self.take(&Tok::Kw("else"))? { self.statements()? } else { Vec::new() };
        self.expect_kw("end")?;
        self.expect_kw("if")?;
        self.expect(&SEMICOLON)?;
        Ok(StmtKind::If { arms, otherwise })
    }

    fn a_case(&mut self, at: usize) -> SqlResult<StmtKind> {
        let when = Tok::Kw("when");
        let subject =
            if self.take(&when)? { None } else { Some(self.expression_until(&when, "WHEN")?) };
        let mut arms = Vec::new();
        loop {
            let start = self.lexer.span.start;
            let condition = self.expression_until(&Tok::Kw("then"), "THEN")?;
            let body = self.statements()?;
            let line = self.lexer.line_of(start);
            arms.push(When { line, condition, body });
            if !self.take(&when)? {
                break;
            }
        }
        let otherwise = if self.take(&Tok::Kw("else"))? { Some(self.statements()?) } else { None };
        self.expect_kw("end")?;
        self.expect_kw("case")?;
        self.expect(&SEMICOLON)?;
        let Some(subject) = subject else {
            return Ok(StmtKind::Case { subject: None, arms, otherwise });
        };
        // The value goes to a variable of its own, which each arm compares.
        let name = format!("__Case__Variable_{}__", self.builder.function.slots.len());
        let line = self.lexer.line_of(at);
        let of = (pg_type::INT4OID, Oid::INVALID);
        let var = self.builder.builtin(self.s, &name, line, of, &mut self.lexer.names)?;
        for arm in &mut arms {
            let text = format!("\"{name}\" IN ({})", arm.condition.text);
            arm.condition = self.expr(text, RawParseMode::PlpgsqlExpr);
        }
        Ok(StmtKind::Case { subject: Some((subject, var)), arms, otherwise })
    }

    /// Expressions separated by commas until a token.
    pub(super) fn expressions(&mut self, until: &Tok, expected: &str) -> SqlResult<Vec<Expr>> {
        let mut list = Vec::new();
        loop {
            let (expr, end) = self.expression(&[COMMA, until.clone()], expected)?;
            list.push(expr);
            if end != COMMA {
                return Ok(list);
            }
        }
    }

    fn exit(&mut self, exit: bool, at: usize) -> SqlResult<StmtKind> {
        let label = self.end_label()?;
        let condition = match self.next()? {
            Tok::Char(';') => None,
            Tok::Kw("when") => Some(self.expression_until(&SEMICOLON, ";")?),
            _ => return self.fail("syntax error"),
        };
        if let Some((label, at)) = &label {
            let message = match self.lexer.names.label(label) {
                None => format!(
                    "there is no label \"{label}\" attached to any block or loop enclosing this statement"
                ),
                Some(named) if named != Named::Loop && !exit => {
                    format!("block label \"{label}\" cannot be used in CONTINUE")
                }
                Some(_) => String::new(),
            };
            if !message.is_empty() {
                return Err(self.lexer.at(*at, syntax(message)));
            }
        } else if !self.lexer.names.in_loop() {
            let message = if exit {
                "EXIT cannot be used outside a loop, unless it has a label"
            } else {
                "CONTINUE cannot be used outside a loop"
            };
            return Err(self.lexer.at(at, syntax(message)));
        }
        Ok(StmtKind::Exit { exit, label: label.map(|(l, _)| l), condition })
    }

    /// The value of a `RETURN`: a variable alone or an expression.
    fn returned(&mut self) -> SqlResult<(Option<Expr>, Option<usize>)> {
        let tok = self.next()?;
        if let Tok::Var(var) = &tok
            && !matches!(self.builder.function.slots[var.number], Slot::Field(_))
        {
            let number = var.number;
            if self.lexer.peek_raw(self.s)? == SEMICOLON {
                self.next()?;
                return Ok((None, Some(number)));
            }
        }
        self.lexer.push(tok);
        Ok((Some(self.expression_until(&SEMICOLON, ";")?), None))
    }

    /// Reads the semicolon of a `RETURN` that takes no value.
    fn no_value(&mut self, error: impl FnOnce() -> SqlError) -> SqlResult<()> {
        if self.next()? == SEMICOLON {
            return Ok(());
        }
        Err(self.lexer.at(self.lexer.span.start, error()))
    }

    fn a_return(&mut self, at: usize) -> SqlResult<StmtKind> {
        let tok = self.next()?;
        if tok == Tok::End {
            return self.end_of_function();
        }
        let set = self.builder.function.returns_set;
        let output = self.builder.function.output;
        if is_word(&tok, "next") {
            if !set {
                let e = mismatch("cannot use RETURN NEXT in a non-SETOF function");
                return Err(self.lexer.at(at, e));
            }
            if output.is_some() {
                self.no_value(|| {
                    mismatch("RETURN NEXT cannot have a parameter in function with OUT parameters")
                })?;
                return Ok(StmtKind::ReturnNext { value: None, var: output });
            }
            let (value, var) = self.returned()?;
            return Ok(StmtKind::ReturnNext { value, var });
        }
        if is_word(&tok, "query") {
            return self.return_query(at);
        }
        self.lexer.push(tok);
        if set {
            self.no_value(|| {
                mismatch("RETURN cannot have a parameter in function returning set")
                    .hint("Use RETURN NEXT or RETURN QUERY.")
            })?;
            return Ok(StmtKind::Return { value: None, var: None });
        }
        if self.builder.function.result_type == pg_type::VOIDOID {
            let is_procedure = self.builder.function.kind == pg_proc::PROKIND_PROCEDURE;
            self.no_value(|| {
                if is_procedure {
                    syntax("RETURN cannot have a parameter in a procedure")
                } else {
                    mismatch("RETURN cannot have a parameter in function returning void")
                }
            })?;
            return Ok(StmtKind::Return { value: None, var: None });
        }
        if output.is_some() {
            self.no_value(|| {
                mismatch("RETURN cannot have a parameter in function with OUT parameters")
            })?;
            return Ok(StmtKind::Return { value: None, var: output });
        }
        let (value, var) = self.returned()?;
        Ok(StmtKind::Return { value, var })
    }

    fn return_query(&mut self, at: usize) -> SqlResult<StmtKind> {
        if !self.builder.function.returns_set {
            let e = mismatch("cannot use RETURN QUERY in a non-SETOF function");
            return Err(self.lexer.at(at, e));
        }
        let tok = self.next()?;
        if !is_word(&tok, "execute") {
            self.lexer.push(tok);
            return Ok(StmtKind::ReturnQuery(self.query_until_semicolon()?));
        }
        let ends = [SEMICOLON, Tok::Kw("using")];
        let (query, end) = self.expression(&ends, "; or USING")?;
        let params = if end == Tok::Kw("using") {
            self.expressions(&SEMICOLON, ", or ;")?
        } else {
            Vec::new()
        };
        Ok(StmtKind::ReturnExecute(Dynamic { query, params }))
    }

    fn raise(&mut self) -> SqlResult<StmtKind> {
        let mut raise = Raise {
            severity: Severity::Error,
            condition: None,
            message: None,
            params: Vec::new(),
            options: Vec::new(),
        };
        let mut tok = self.next()?;
        if tok == Tok::End {
            return self.end_of_function();
        }
        if tok == SEMICOLON {
            return Ok(StmtKind::Raise(raise));
        }
        let levels = [
            ("exception", Severity::Error),
            ("warning", Severity::Warning),
            ("notice", Severity::Notice),
            ("info", Severity::Info),
            ("log", Severity::Log),
            ("debug", Severity::Debug(1)),
        ];
        if let Some((_, severity)) = levels.iter().find(|(word, _)| is_word(&tok, word)) {
            raise.severity = *severity;
            tok = self.next()?;
        }
        if tok == Tok::End {
            return self.end_of_function();
        }
        let using = Tok::Kw("using");
        if let Tok::Text(message) = tok {
            tok = self.next()?;
            if tok != COMMA && tok != SEMICOLON && tok != using {
                return self.fail("syntax error");
            }
            let ends = [COMMA, SEMICOLON, using.clone()];
            while tok == COMMA {
                let (param, end) = self.expression(&ends, ", or ; or USING")?;
                raise.params.push(param);
                tok = end;
            }
            raise.message = Some(message);
        } else if tok != using {
            raise.condition = Some(if is_word(&tok, "sqlstate") {
                self.code()?.0
            } else {
                let name = match tok {
                    Tok::Word { name, .. } => name,
                    Tok::Kw(word) if unreserved(word) => word.to_owned(),
                    _ => return self.fail("syntax error"),
                };
                condition_code(&name, false)?;
                name
            });
            tok = self.next()?;
            if tok != SEMICOLON && tok != using {
                return self.fail("syntax error");
            }
        }
        if tok == using {
            raise.options = self.raise_options()?;
        }
        check_raise(&raise)?;
        Ok(StmtKind::Raise(raise))
    }

    fn raise_options(&mut self) -> SqlResult<Vec<(RaiseOption, Expr)>> {
        let mut options = Vec::new();
        loop {
            let tok = self.next()?;
            if tok == Tok::End {
                return self.end_of_function();
            }
            let found = RaiseOption::WORDS.iter().find(|(word, _)| is_word(&tok, word));
            let Some((_, option)) = found else {
                return self.fail("unrecognized RAISE statement option");
            };
            if !matches!(self.next()?, Tok::Char('=') | Tok::ColonEquals) {
                return self.fail("syntax error, expected \"=\"");
            }
            let (value, end) = self.expression(&[COMMA, SEMICOLON], ", or ;")?;
            options.push((*option, value));
            if end != COMMA {
                return Ok(options);
            }
        }
    }

    fn assert(&mut self) -> SqlResult<StmtKind> {
        let (condition, end) = self.expression(&[COMMA, SEMICOLON], ", or ;")?;
        let message =
            if end == COMMA { Some(self.expression_until(&SEMICOLON, ";")?) } else { None };
        Ok(StmtKind::Assert { condition, message })
    }

    fn execute(&mut self) -> SqlResult<StmtKind> {
        let (into_word, using) = (Tok::Kw("into"), Tok::Kw("using"));
        let ends = [into_word.clone(), using.clone(), SEMICOLON];
        let (query, mut end) = self.expression(&ends, "INTO or USING or ;")?;
        let (mut into, mut params) = (None, Vec::new());
        loop {
            if end == into_word {
                if into.is_some() {
                    return self.fail("syntax error");
                }
                into = Some(self.read_into(true)?);
                end = self.next()?;
            } else if end == using {
                if !params.is_empty() {
                    return self.fail("syntax error");
                }
                let ends = [COMMA, SEMICOLON, into_word.clone()];
                loop {
                    let (param, after) = self.expression(&ends, ", or ; or INTO")?;
                    params.push(param);
                    end = after;
                    if end != COMMA {
                        break;
                    }
                }
            } else if end == SEMICOLON {
                break;
            } else {
                return self.fail("syntax error");
            }
        }
        let (into, strict) = into.map_or((None, false), |(t, strict)| (Some(t), strict));
        Ok(StmtKind::Execute { query: Dynamic { query, params }, into, strict })
    }

    fn get_diagnostics(&mut self, at: usize) -> SqlResult<StmtKind> {
        let stacked = match self.next()? {
            Tok::Kw("stacked") => true,
            Tok::Kw("current") => false,
            tok => {
                self.lexer.push(tok);
                false
            }
        };
        self.expect_kw("diagnostics")?;
        let mut items = Vec::new();
        loop {
            items.push(self.diagnostic()?);
            match self.next()? {
                Tok::Char(',') => {}
                Tok::Char(';') => break,
                _ => return self.fail("syntax error"),
            }
        }
        for (_, item) in &items {
            let of_current = matches!(item, Diagnostic::RowCount | Diagnostic::RoutineOid);
            let area = match (stacked, of_current, *item) {
                (_, _, Diagnostic::Context) => continue,
                (true, true, _) => "STACKED",
                (false, false, _) => "CURRENT",
                _ => continue,
            };
            let name = item.name();
            let message =
                format!("diagnostics item {name} is not allowed in GET {area} DIAGNOSTICS");
            return Err(self.lexer.at(at, syntax(message)));
        }
        Ok(StmtKind::GetDiagnostics { stacked, items })
    }

    fn diagnostic(&mut self) -> SqlResult<(usize, Diagnostic)> {
        let tok = self.next()?;
        let at = self.lexer.span.start;
        let Tok::Var(var) = tok else { return Err(self.not_a_variable(&tok)) };
        if self.builder.is_row(var.number) || self.lexer.peek_raw(self.s)? == Tok::Char('[') {
            let e = syntax(format!("\"{}\" is not a scalar variable", var.full()));
            return Err(self.lexer.at(at, e));
        }
        self.check_assignable(var.number, at)?;
        if !matches!(self.next()?, Tok::Char('=') | Tok::ColonEquals) {
            return self.fail("syntax error");
        }
        let tok = self.next()?;
        match Diagnostic::WORDS.iter().find(|(word, _)| is_word(&tok, word)) {
            Some((_, item)) => Ok((var.number, *item)),
            None => self.fail("unrecognized GET DIAGNOSTICS item"),
        }
    }

    /// `AND [NO] CHAIN`, and the semicolon.
    fn chain(&mut self) -> SqlResult<bool> {
        let mut chain = false;
        if self.take(&Tok::Kw("and"))? {
            chain = !self.take(&Tok::Kw("no"))?;
            self.expect_kw("chain")?;
        }
        self.expect(&SEMICOLON)?;
        Ok(chain)
    }
}

/// Fails if the message of a `RAISE` does not have the places its parameters need.
fn check_raise(raise: &Raise) -> SqlResult<()> {
    let Some(message) = &raise.message else { return Ok(()) };
    let places = message.replace("%%", "").matches('%').count();
    let message = match places.cmp(&raise.params.len()) {
        std::cmp::Ordering::Less => "too many parameters specified for RAISE",
        std::cmp::Ordering::Greater => "too few parameters specified for RAISE",
        std::cmp::Ordering::Equal => return Ok(()),
    };
    Err(SqlError::new(states::SYNTAX_ERROR, message))
}
