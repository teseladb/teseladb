//! Translated from src/pl/plpgsql/src/pl_gram.y of the reference (see NOTICE): the declarations of a block.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{Oid, Severity, SqlError, SqlResult, states};

use super::{Parser, is_word, mismatch, syntax};
use crate::plpgsql::ast::{BoundCursor, Several, Slot, TypeClass, VarType};
use crate::plpgsql::compile::build::{array_of, var_type};
use crate::plpgsql::lexer::{Lookup, Named, Tok, unreserved};
use crate::transpose::transpose;
use crate::types;

impl Parser<'_, '_> {
    /// The declarations after `DECLARE`, until `BEGIN`, which it reads. Gives the variables they make.
    pub(super) fn declarations(&mut self) -> SqlResult<Vec<usize>> {
        self.builder.take_variables();
        self.lexer.lookup = Lookup::Declare;
        loop {
            match self.next()? {
                Tok::Kw("begin") => break,
                Tok::Kw("declare") => {}
                Tok::LessLess => {
                    let at = self.lexer.span.start;
                    self.identifier()?;
                    self.expect(&Tok::GreaterGreater)?;
                    let e = syntax("block label must be placed before DECLARE, not after");
                    return Err(self.lexer.at(at, e));
                }
                tok => self.declaration(tok)?,
            }
        }
        self.lexer.lookup = Lookup::Normal;
        Ok(self.builder.take_variables())
    }

    /// The name of a new variable, and its line.
    fn new_name(&mut self, tok: Tok) -> SqlResult<(String, u32)> {
        let name = match tok {
            Tok::Word { name, .. } => name,
            Tok::Kw(word) if unreserved(word) => word.to_owned(),
            _ => return self.fail("syntax error"),
        };
        let line = self.line();
        if self.lexer.names.find(true, &[&name]).is_some() {
            return self.fail("duplicate declaration");
        }
        let function = &self.builder.function;
        let (warns, fails) = (function.warnings.shadowed, function.errors.shadowed);
        if (warns || fails) && self.lexer.names.find(false, &[&name]).is_some() {
            let severity = if fails { Severity::Error } else { Severity::Warning };
            let message = format!("variable \"{name}\" shadows a previously defined variable");
            let e = SqlError::message(severity, states::DUPLICATE_ALIAS, message);
            let e = self.lexer.at(self.lexer.span.start, e);
            if fails {
                return Err(e);
            }
            let e = match &self.builder.given_now {
                Some(text) => transpose(self.s, e, text).unwrap_or_else(|e| e),
                None => e,
            };
            self.s.notice(e);
        }
        Ok((name, line))
    }

    fn declaration(&mut self, tok: Tok) -> SqlResult<()> {
        let (name, line) = self.new_name(tok)?;
        let mut scroll = None;
        let tok = match self.next()? {
            Tok::Kw("alias") => return self.alias(&name),
            Tok::Kw("cursor") => return self.cursor(&name, line, scroll),
            Tok::Kw("no") => {
                self.expect_kw("scroll")?;
                scroll = Some(false);
                None
            }
            Tok::Kw("scroll") => {
                scroll = Some(true);
                None
            }
            tok => Some(tok),
        };
        let Some(tok) = tok else {
            self.expect_kw("cursor")?;
            return self.cursor(&name, line, scroll);
        };
        let constant = tok == Tok::Kw("constant");
        let tok = if constant { self.next()? } else { tok };
        let mut of = self.data_type(tok)?;
        let mut tok = self.next()?;
        if tok == Tok::Kw("collate") {
            of = Rc::new(self.collated(&of)?);
            tok = self.next()?;
        }
        let not_null = (tok == Tok::Kw("not")).then_some(self.lexer.span.start);
        if not_null.is_some() {
            self.expect_kw("null")?;
            tok = self.next()?;
        }
        let default = match tok {
            Tok::Char(';') => None,
            Tok::Char('=') | Tok::ColonEquals | Tok::Kw("default") => {
                Some(self.expression_until(&Tok::Char(';'), ";")?)
            }
            _ => return self.fail("syntax error"),
        };
        let number = self.builder.variable(self.s, &name, line, of, Some(&mut self.lexer.names))?;
        if let (Some(at), None) = (not_null, &default) {
            let message = format!(
                "variable \"{name}\" must have a default value, since it's declared NOT NULL"
            );
            let e = SqlError::new(states::NULL_VALUE_NOT_ALLOWED, message);
            return Err(self.lexer.at(at, e));
        }
        match &mut self.builder.function.slots[number] {
            Slot::Scalar(v) => {
                (v.constant, v.not_null, v.default) = (constant, not_null.is_some(), default);
            }
            Slot::Record(r) => {
                (r.constant, r.not_null, r.default) = (constant, not_null.is_some(), default);
            }
            _ => {}
        }
        Ok(())
    }

    fn collated(&mut self, of: &VarType) -> SqlResult<VarType> {
        let names = match self.next()? {
            Tok::Word { name, .. } => vec![name],
            Tok::Kw(word) if unreserved(word) => vec![word.to_owned()],
            Tok::Words(names) => names,
            _ => return self.fail("syntax error"),
        };
        // The place of the clause is that of its word.
        let text = &self.lexer.text()[..self.lexer.span.start];
        let at = text.to_ascii_lowercase().rfind("collate").unwrap_or(self.lexer.span.start);
        let collation = types::collation_named(self.s, &names)?;
        if !of.collation.is_valid() {
            let name = types::format_type(self.s, of.oid)?;
            let e = mismatch(format!("collations are not supported by type {name}"));
            return Err(self.lexer.at(at, e));
        }
        Ok(VarType { collation, ..of.clone() })
    }

    fn alias(&mut self, name: &str) -> SqlResult<()> {
        self.expect_kw("for")?;
        let names = match self.next()? {
            Tok::Word { name, .. } => vec![name],
            Tok::Kw(word) if unreserved(word) => vec![word.to_owned()],
            Tok::Words(names) => names,
            _ => return self.fail("syntax error"),
        };
        let words: Vec<&str> = names.iter().map(String::as_str).collect();
        let Some((named, _)) = self.lexer.names.find(false, &words) else {
            let message = format!("variable \"{}\" does not exist", names.join("."));
            let e = SqlError::new(states::UNDEFINED_OBJECT, message);
            return Err(self.lexer.at(self.lexer.span.start, e));
        };
        self.expect(&Tok::Char(';'))?;
        self.lexer.names.add(named, name);
        Ok(())
    }

    /// `CURSOR [(arguments)] {IS | FOR} query`
    fn cursor(&mut self, name: &str, line: u32, scroll: Option<bool>) -> SqlResult<()> {
        self.lexer.names.push(Some(name), Named::Scope);
        let arguments = self.take(&Tok::Char('('))?;
        let arguments = if arguments { Some(self.cursor_arguments()?) } else { None };
        if !matches!(self.next()?, Tok::Kw("is" | "for")) {
            return self.fail("syntax error");
        }
        let query = self.query_until_semicolon()?;
        self.lexer.names.pop();
        let of = (pg_type::REFCURSOROID, Oid::INVALID);
        let var = self.builder.builtin(self.s, name, line, of, &mut self.lexer.names)?;
        if let Slot::Scalar(v) = &mut self.builder.function.slots[var] {
            v.cursor = Some(BoundCursor { query, arguments, scroll });
        }
        Ok(())
    }

    fn cursor_arguments(&mut self) -> SqlResult<usize> {
        let open = self.lexer.span.start;
        let (mut names, mut vars) = (Vec::new(), Vec::new());
        loop {
            let tok = self.next()?;
            let (name, line) = self.new_name(tok)?;
            let tok = self.next()?;
            let of = self.data_type(tok)?;
            let known = Some(&mut self.lexer.names);
            vars.push(self.builder.variable(self.s, &name, line, of, known)?);
            names.push(name);
            match self.next()? {
                Tok::Char(',') => {}
                Tok::Char(')') => break,
                _ => return self.fail("syntax error"),
            }
        }
        let line = self.lexer.line_of(open);
        Ok(self.builder.add(Slot::Several(Several { line, names, vars, desc: None })))
    }

    /// A type, which starts at the last token.
    fn data_type(&mut self, first: Tok) -> SqlResult<Rc<VarType>> {
        let start = self.lexer.span.start;
        let names = match &first {
            Tok::Word { name, .. } => Some(vec![name.clone()]),
            Tok::Kw(word) if unreserved(word) => Some(vec![(*word).to_owned()]),
            Tok::Words(names) => Some(names.clone()),
            _ => None,
        };
        let mut tok = first;
        if let Some(names) = names {
            tok = self.next()?;
            if tok == Tok::Char('%') {
                tok = self.next()?;
                let known = &self.lexer.names;
                if is_word(&tok, "type") {
                    if let Some(of) = self.builder.type_like(self.s, known, &names)? {
                        return self.maybe_array(of);
                    }
                } else if is_word(&tok, "rowtype") {
                    let of = self.builder.row_type_of(self.s, &names)?;
                    return self.maybe_array(of);
                }
            }
        }
        let mut depth = 0;
        while tok != Tok::Char(';') {
            match &tok {
                Tok::End if depth != 0 => return self.fail("mismatched parentheses"),
                Tok::End => return self.fail("incomplete data type declaration"),
                Tok::Kw("collate" | "not" | "default") | Tok::Char('=') | Tok::ColonEquals => break,
                Tok::Char(',' | ')') if depth == 0 => break,
                Tok::Char('(') => depth += 1,
                Tok::Char(')') => depth -= 1,
                _ => {}
            }
            tok = self.next()?;
        }
        let end = self.lexer.span.start;
        let text = &self.lexer.text()[start..end];
        if text.is_empty() {
            return self.fail("missing data type declaration");
        }
        let (oid, type_mod) =
            types::type_named(self.s, text).map_err(|e| self.of_statement(e, start))?;
        let collation = self.builder.function.collation;
        let mut of = var_type(self.s, oid, type_mod, collation)?;
        of.written = (of.class == TypeClass::Rec).then(|| text.to_owned());
        self.lexer.push(tok);
        Ok(Rc::new(of))
    }

    /// `ARRAY` or `[]` after a type taken from something else.
    fn maybe_array(&mut self, of: Rc<VarType>) -> SqlResult<Rc<VarType>> {
        let mut tok = self.next()?;
        let mut is_array = is_word(&tok, "array");
        if is_array {
            tok = self.next()?;
        }
        while tok == Tok::Char('[') {
            is_array = true;
            tok = self.next()?;
            if matches!(tok, Tok::Int(_)) {
                tok = self.next()?;
            }
            if tok != Tok::Char(']') {
                return self.fail("syntax error, expected \"]\"");
            }
            tok = self.next()?;
        }
        self.lexer.push(tok);
        if is_array { array_of(self.s, &of) } else { Ok(of) }
    }
}
