//! `connectby`: the rows of a table that has the key of its parent in each row, from one of them down.

use teseladb_rel_core::ids::pg_type::{INT4OID, TEXTOID};
use teseladb_rel_core::quote::quote_literal;
use teseladb_rel_core::{Datum, FnCall, Oid, Session, SqlError, SqlResult, TupleDesc, states};

use super::{Source, Target, Text, expected, query, unlike, wrong_query, wrong_return};

/// What is asked for in a call.
struct Tree {
    table: String,
    key: String,
    parent: String,
    /// The column that orders the children, when they are numbered.
    order: Option<String>,
    delimiter: String,
    show_branch: bool,
    max_depth: i32,
    /// The number of the next row.
    serial: i32,
    target: Target,
}

/// Gives a row and those under it.
pub(super) fn connectby(
    s: &mut Session,
    c: &mut FnCall<'_>,
    serial: bool,
) -> SqlResult<Option<Datum>> {
    let desc = expected(c)?;
    let after = 3 + usize::from(serial);
    let show_branch = c.args.len() > after + 2;
    let delimiter = if show_branch { c.arg_str(after + 2)? } else { "~" };
    check_result(&desc, show_branch, serial)?;
    let mut tree = Tree {
        table: c.arg_str(0)?.to_owned(),
        key: c.arg_str(1)?.to_owned(),
        parent: c.arg_str(2)?.to_owned(),
        order: serial.then(|| c.arg_str(3).map(str::to_owned)).transpose()?,
        delimiter: delimiter.to_owned(),
        show_branch,
        max_depth: c.arg_i32(after + 1)?,
        serial: 1,
        target: Target::new(s, desc)?,
    };
    let start = c.arg_str(after)?;
    tree.push(s, Some(start.as_bytes().into()), None, 0, start)?;
    tree.descend(s, start, start, 1)?;
    tree.target.finish(c);
    Ok(None)
}

/// Whether the columns that do not depend on the table are of their types.
fn check_result(desc: &TupleDesc, show_branch: bool, serial: bool) -> SqlResult<()> {
    let wrong = |detail| Err(wrong_return("connectby", detail));
    let columns = 3 + usize::from(show_branch) + usize::from(serial);
    if desc.len() != columns {
        return wrong(format!("Return row must have {columns} columns, not {}.", desc.len()));
    }
    let is = |at: usize, oid: Oid| desc.attributes[at].type_oid == oid;
    if !is(2, INT4OID) {
        return wrong("Third return column (depth) must be type integer.".to_owned());
    }
    if show_branch && !is(3, TEXTOID) {
        return wrong("Fourth return column (branch) must be type text.".to_owned());
    }
    if serial && !is(columns - 1, INT4OID) {
        let place = if show_branch { "Fifth" } else { "Fourth" };
        return wrong(format!("{place} return column (serial) must be type integer."));
    }
    Ok(())
}

impl Tree {
    fn push(
        &mut self,
        s: &mut Session,
        key: Text,
        parent: Text,
        level: i32,
        branch: &str,
    ) -> SqlResult<()> {
        let text = |text: &str| -> Text { Some(text.as_bytes().into()) };
        let mut texts = vec![key, parent, text(&level.to_string())];
        if self.show_branch {
            texts.push(text(branch));
        }
        if self.order.is_some() {
            texts.push(text(&self.serial.to_string()));
            self.serial += 1;
        }
        self.target.push(s, &texts)
    }

    fn statement(&self, of: &str) -> String {
        let Tree { table, key, parent, .. } = self;
        let of = quote_literal(of);
        let order = self.order.as_ref().map(|o| format!(" ORDER BY {o}")).unwrap_or_default();
        format!(
            "SELECT {key}, {parent} FROM {table} WHERE {parent} = {of} AND {key} IS NOT NULL AND {key} <> {parent}{order}"
        )
    }

    /// Adds the rows under a key, each one followed by its own.
    fn descend(&mut self, s: &mut Session, of: &str, branch: &str, level: i32) -> SqlResult<()> {
        if self.max_depth > 0 && level > self.max_depth {
            return Ok(());
        }
        s.check_stack()?;
        let Some(result) = query(s, &self.statement(of))? else { return Ok(()) };
        self.check_source(s, &result.desc)?;
        let mut source = Source::new(s, result)?;
        let delimiter = self.delimiter.clone();
        let above = format!("{delimiter}{branch}{delimiter}");
        for row in 0..source.rows.len() {
            let (key, parent) = (source.text(s, row, 0)?, source.text(s, row, 1)?);
            let Some(bytes) = key.clone() else {
                self.push(s, None, parent, level, branch)?;
                continue;
            };
            let name = std::str::from_utf8(&bytes)
                .map_err(|_| SqlError::internal("the text of a key is not UTF-8"))?;
            if above.contains(&format!("{delimiter}{name}{delimiter}")) {
                let message = "infinite recursion detected";
                return Err(SqlError::new(states::INVALID_RECURSION, message));
            }
            let branch = format!("{branch}{delimiter}{name}");
            self.push(s, key, parent, level, &branch)?;
            self.descend(s, name, &branch, level + 1)?;
        }
        Ok(())
    }

    /// Whether the first two columns of the result can take those of the table.
    fn check_source(&self, s: &mut Session, source: &TupleDesc) -> SqlResult<()> {
        if source.len() < 2 {
            let detail = "The query must return at least two columns.";
            return Err(wrong_query("connectby source data", detail));
        }
        for (at, what) in ["key", "parent key"].into_iter().enumerate() {
            let result = &self.target.desc.attributes[at];
            if let Some((from, to)) = unlike(s, &source.attributes[at], result)? {
                let detail =
                    format!("Source {what} type {from} does not match return {what} type {to}.");
                return Err(wrong_return("connectby", detail));
            }
        }
        Ok(())
    }
}
