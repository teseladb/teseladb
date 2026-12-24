//! Translated from get_func_sql_syntax of utils/adt/ruleutils.c of the reference (see NOTICE): the functions that the
//! standard writes in its own way.

use teseladb_rel_core::functions::*;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{FuncExpr, Node};

use super::simple::is_overlaps;
use super::writer::{Writer, nth};

/// The word an argument has, which the grammar gives as a constant.
fn word(node: &Node) -> SqlResult<&str> {
    match node {
        Node::Const(value) => match &value.constvalue {
            Some(text) => text.as_str(),
            None => Err(SqlError::internal("a word of a call is null")),
        },
        other => Err(SqlError::internal(format!("unrecognized node type: {}", other.tag()))),
    }
}

impl<'q> Writer<'q, '_> {
    /// Some texts and, after each one, an argument.
    fn woven(&mut self, args: &'q [Node], parts: &[(&str, usize)], end: &str) -> SqlResult<()> {
        for (text, place) in parts {
            self.put(text);
            self.expr(nth(args, *place)?, false)?;
        }
        self.put(end);
        Ok(())
    }

    /// Whether the call was written: some of these functions have forms without a syntax of their own.
    pub fn sql_syntax(&mut self, node: &'q Node, call: &'q FuncExpr) -> SqlResult<bool> {
        let args = &call.args[..];
        let trim = |w: &mut Self, side: &str| {
            w.put(side);
            if let Some(characters) = args.get(1) {
                w.put(" ");
                w.expr(characters, false)?;
            }
            w.woven(args, &[(" FROM ", 0)], ")")
        };
        match call.funcid {
            F_TIMEZONE_INTERVAL_TIMESTAMP
            | F_TIMEZONE_INTERVAL_TIMESTAMPTZ
            | F_TIMEZONE_INTERVAL_TIMETZ
            | F_TIMEZONE_TEXT_TIMESTAMP
            | F_TIMEZONE_TEXT_TIMESTAMPTZ
            | F_TIMEZONE_TEXT_TIMETZ => {
                self.put("(");
                self.inner(nth(args, 1)?, false, node)?;
                self.put(" AT TIME ZONE ");
                self.inner(nth(args, 0)?, false, node)?;
                self.put(")");
            }
            F_TIMEZONE_TIMESTAMP | F_TIMEZONE_TIMESTAMPTZ | F_TIMEZONE_TIMETZ => {
                self.put("(");
                self.inner(nth(args, 0)?, false, node)?;
                self.put(" AT LOCAL)");
            }
            F_EXTRACT_TEXT_DATE
            | F_EXTRACT_TEXT_TIME
            | F_EXTRACT_TEXT_TIMETZ
            | F_EXTRACT_TEXT_TIMESTAMP
            | F_EXTRACT_TEXT_TIMESTAMPTZ
            | F_EXTRACT_TEXT_INTERVAL => {
                self.put("EXTRACT(");
                self.quoted(word(nth(args, 0)?)?);
                self.woven(args, &[(" FROM ", 1)], ")")?;
            }
            F_IS_NORMALIZED => {
                self.put("(");
                self.inner(nth(args, 0)?, false, node)?;
                self.put(" IS");
                if let Some(form) = args.get(1) {
                    self.put(" ");
                    self.put(word(form)?);
                }
                self.put(" NORMALIZED)");
            }
            F_PG_COLLATION_FOR => self.woven(args, &[("COLLATION FOR (", 0)], ")")?,
            F_NORMALIZE => {
                self.woven(args, &[("NORMALIZE(", 0)], "")?;
                if let Some(form) = args.get(1) {
                    self.put(", ");
                    self.put(word(form)?);
                }
                self.put(")");
            }
            F_OVERLAY_BIT_BIT_INT4
            | F_OVERLAY_BIT_BIT_INT4_INT4
            | F_OVERLAY_BYTEA_BYTEA_INT4
            | F_OVERLAY_BYTEA_BYTEA_INT4_INT4
            | F_OVERLAY_TEXT_TEXT_INT4
            | F_OVERLAY_TEXT_TEXT_INT4_INT4 => {
                let parts = [("OVERLAY(", 0), (" PLACING ", 1), (" FROM ", 2), (" FOR ", 3)];
                self.woven(args, &parts[..args.len().clamp(3, 4)], ")")?;
            }
            F_POSITION_BIT_BIT | F_POSITION_BYTEA_BYTEA | F_POSITION_TEXT_TEXT => {
                // The arguments of the function go the other way round.
                self.woven(args, &[("POSITION((", 1), (") IN (", 0)], "))")?;
            }
            F_SUBSTRING_BIT_INT4
            | F_SUBSTRING_BIT_INT4_INT4
            | F_SUBSTRING_BYTEA_INT4
            | F_SUBSTRING_BYTEA_INT4_INT4
            | F_SUBSTRING_TEXT_INT4
            | F_SUBSTRING_TEXT_INT4_INT4 => {
                let parts = [("SUBSTRING(", 0), (" FROM ", 1), (" FOR ", 2)];
                self.woven(args, &parts[..args.len().clamp(2, 3)], ")")?;
            }
            F_SUBSTRING_TEXT_TEXT_TEXT => {
                let parts = [("SUBSTRING(", 0), (" SIMILAR ", 1), (" ESCAPE ", 2)];
                self.woven(args, &parts, ")")?;
            }
            F_BTRIM_BYTEA_BYTEA | F_BTRIM_TEXT | F_BTRIM_TEXT_TEXT => trim(self, "TRIM(BOTH")?,
            F_LTRIM_BYTEA_BYTEA | F_LTRIM_TEXT | F_LTRIM_TEXT_TEXT => trim(self, "TRIM(LEADING")?,
            F_RTRIM_BYTEA_BYTEA | F_RTRIM_TEXT | F_RTRIM_TEXT_TEXT => {
                trim(self, "TRIM(TRAILING")?;
            }
            F_SYSTEM_USER => self.put("SYSTEM_USER"),
            F_XMLEXISTS => {
                self.woven(args, &[("XMLEXISTS((", 0), (") PASSING (", 1)], "))")?;
            }
            function if is_overlaps(function) => {
                let parts = [("((", 0), (", ", 1), (") OVERLAPS (", 2), (", ", 3)];
                self.woven(args, &parts, "))")?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}
