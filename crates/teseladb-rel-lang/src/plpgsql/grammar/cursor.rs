//! Translated from src/pl/plpgsql/src/pl_gram.y of the reference (see NOTICE): the cursors.

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::services::FetchDirection;
use teseladb_rel_core::{SqlError, SqlResult};

use super::statement::SEMICOLON;
use super::{Parser, is_word, mismatch};
use crate::plpgsql::ast::{CursorSource, Dynamic, Fetch, Slot, StmtKind};
use crate::plpgsql::lexer::Tok;

impl Parser<'_, '_> {
    /// The cursor variable a token is, if it is one.
    pub(super) fn as_cursor(&self, tok: &Tok) -> Option<usize> {
        let Tok::Var(var) = tok else { return None };
        match &self.builder.function.slots[var.number] {
            Slot::Scalar(v) if v.promise.is_none() => {
                (v.var_type.oid == pg_type::REFCURSOROID).then_some(var.number)
            }
            _ => None,
        }
    }

    pub(super) fn is_bound(&self, cursor: usize) -> bool {
        matches!(&self.builder.function.slots[cursor], Slot::Scalar(v) if v.cursor.is_some())
    }

    pub(super) fn cursor_variable(&mut self) -> SqlResult<usize> {
        let tok = self.next()?;
        let at = self.lexer.span.start;
        let Tok::Var(var) = &tok else { return Err(self.not_a_variable(&tok)) };
        let subscripted = self.lexer.peek_raw(self.s)? == Tok::Char('[');
        let message = match &self.builder.function.slots[var.number] {
            Slot::Scalar(v) if v.promise.is_none() && !subscripted => {
                if v.var_type.oid == pg_type::REFCURSOROID {
                    return Ok(var.number);
                }
                format!("variable \"{}\" must be of type cursor or refcursor", v.name)
            }
            _ => "cursor variable must be a simple variable".to_owned(),
        };
        Err(self.lexer.at(at, mismatch(message)))
    }

    pub(super) fn open(&mut self) -> SqlResult<StmtKind> {
        let cursor = self.cursor_variable()?;
        if self.is_bound(cursor) {
            let source = CursorSource::Bound(self.cursor_call(cursor, &SEMICOLON)?);
            return Ok(StmtKind::Open { cursor, source, scroll: None });
        }
        let mut scroll = None;
        let mut tok = self.next()?;
        if is_word(&tok, "no") {
            tok = self.next()?;
            if is_word(&tok, "scroll") {
                scroll = Some(false);
                tok = self.next()?;
            }
        } else if is_word(&tok, "scroll") {
            scroll = Some(true);
            tok = self.next()?;
        }
        if tok != Tok::Kw("for") {
            return self.fail("syntax error, expected \"FOR\"");
        }
        let tok = self.next()?;
        if !is_word(&tok, "execute") {
            self.lexer.push(tok);
            let source = CursorSource::Query(self.query_until_semicolon()?);
            return Ok(StmtKind::Open { cursor, source, scroll });
        }
        let ends = [Tok::Kw("using"), SEMICOLON];
        let (query, end) = self.expression(&ends, "USING or ;")?;
        let params = if end == Tok::Kw("using") {
            self.expressions(&SEMICOLON, ", or ;")?
        } else {
            Vec::new()
        };
        let source = CursorSource::Dynamic(Dynamic { query, params });
        Ok(StmtKind::Open { cursor, source, scroll })
    }

    pub(super) fn fetch(&mut self, only_move: bool, at: usize) -> SqlResult<StmtKind> {
        let (mut fetch, multiple) = self.fetch_direction()?;
        fetch.cursor = self.cursor_variable()?;
        if only_move {
            self.expect(&SEMICOLON)?;
            return Ok(StmtKind::Fetch(fetch));
        }
        self.expect_kw("into")?;
        fetch.target = Some(self.read_into(false)?.0);
        self.expect(&SEMICOLON)?;
        if multiple {
            let e = SqlError::unsupported("FETCH statement cannot return multiple rows");
            return Err(self.lexer.at(at, e));
        }
        Ok(StmtKind::Fetch(fetch))
    }

    /// What goes before the cursor, and whether it can be more than one row.
    fn fetch_direction(&mut self) -> SqlResult<(Fetch, bool)> {
        let mut fetch = Fetch {
            cursor: 0,
            target: None,
            direction: FetchDirection::Forward,
            count: 1,
            count_expr: None,
        };
        let from = [Tok::Kw("from"), Tok::Kw("in")];
        let tok = self.next()?;
        if tok == Tok::End {
            return self.end_of_function();
        }
        let mut multiple = false;
        if is_word(&tok, "next") {
        } else if is_word(&tok, "prior") {
            fetch.direction = FetchDirection::Backward;
        } else if is_word(&tok, "first") {
            fetch.direction = FetchDirection::Absolute;
        } else if is_word(&tok, "last") {
            (fetch.direction, fetch.count) = (FetchDirection::Absolute, -1);
        } else if is_word(&tok, "absolute") || is_word(&tok, "relative") {
            fetch.direction = if is_word(&tok, "absolute") {
                FetchDirection::Absolute
            } else {
                FetchDirection::Relative
            };
            fetch.count_expr = Some(self.expression(&from, "FROM or IN")?.0);
            return Ok((fetch, false));
        } else if is_word(&tok, "all") {
            (fetch.count, multiple) = (i64::MAX, true);
        } else if is_word(&tok, "forward") || is_word(&tok, "backward") {
            if is_word(&tok, "backward") {
                fetch.direction = FetchDirection::Backward;
            }
            let tok = self.next()?;
            if tok == Tok::End {
                return self.end_of_function();
            }
            if from.contains(&tok) {
                return Ok((fetch, false));
            }
            if tok != Tok::Kw("all") {
                self.lexer.push(tok);
                fetch.count_expr = Some(self.expression(&from, "FROM or IN")?.0);
                return Ok((fetch, true));
            }
            (fetch.count, multiple) = (i64::MAX, true);
        } else if from.contains(&tok) {
            return Ok((fetch, false));
        } else if matches!(tok, Tok::Var(_)) {
            self.lexer.push(tok);
            return Ok((fetch, false));
        } else {
            self.lexer.push(tok);
            fetch.count_expr = Some(self.expression(&from, "FROM or IN")?.0);
            return Ok((fetch, true));
        }
        if !from.contains(&self.next()?) {
            return self.fail("expected FROM or IN");
        }
        Ok((fetch, multiple))
    }
}
