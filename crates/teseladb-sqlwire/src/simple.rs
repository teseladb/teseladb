//! The simple query of the BI protocol (025 FR-069, `contracts/bi-wire.md`, "Consultas"): one `Query` with one or
//! more statements separated by `;`, run in order with their results in text, until the first error.
//!
//! Some statements the node answers itself: the transaction ones, accepted without effect because tools send them,
//! and the cleaning ones, which close the connection's statements and portals. Copies and writes are refused with
//! `0A000`. The rest goes to the engine.

use crate::connection::{Connection, Paused, Sent, Then};
use crate::engine::{Engine, Outcome};
use crate::errors::{SqlError, sqlstate};
use crate::messages::{Backend, FieldDescription, TxStatus};

/// What the connection does with a statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Nothing but blanks and comments.
    Empty,
    /// Opens a transaction block, without effect; its completion tag.
    Begin(&'static str),
    /// Ends the block, without effect; its tag.
    End(&'static str),
    /// `SAVEPOINT`, `RELEASE [SAVEPOINT]` or `ROLLBACK TO [SAVEPOINT]`: without effect inside a block, as the SQL of
    /// the node writes nothing to undo; refused outside one, as the protocol does. Its tag.
    Savepoint(&'static str),
    /// Closes every statement and portal of the connection and resets the session's variables.
    DiscardAll,
    /// Closes one prepared statement, or all of them with `None`.
    Deallocate(Option<String>),
    /// A statement the node does not run: copies and writes.
    Refused(String),
    /// A statement for the engine.
    Run,
}

/// The first words of the statements the node refuses: copies and writes of any kind.
const REFUSED: &[&str] = &[
    "copy",
    "insert",
    "update",
    "delete",
    "merge",
    "upsert",
    "create",
    "drop",
    "alter",
    "truncate",
    "grant",
    "revoke",
    "vacuum",
    "analyze",
    "cluster",
    "reindex",
    "comment",
    "call",
    "do",
    "lock",
    "listen",
    "notify",
    "unlisten",
    "refresh",
    "import",
    "security",
    "load",
    "checkpoint",
    "prepare",
    "execute",
    "declare",
    "fetch",
    "move",
    "close",
    "reassign",
    "replace",
];

/// The statements of a query, split at each `;` outside quotes, identifiers, dollar quotes and comments; a text
/// with none gives one empty statement.
pub fn split(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == quote {
                        // A doubled quote is one quote inside.
                        if bytes.get(i + 1) == Some(&quote) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let mut depth = 1;
                i += 2;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'$' => {
                // `$tag$ ... $tag$`, the tag made of letters, digits and underscores.
                let tag_end = bytes[i + 1..]
                    .iter()
                    .position(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
                    .map(|n| i + 1 + n);
                match tag_end {
                    Some(end)
                        if bytes[end] == b'$'
                            && !bytes[i + 1..end].first().is_some_and(u8::is_ascii_digit) =>
                    {
                        let tag = &text[i..=end];
                        let body = end + 1;
                        i = text[body..].find(tag).map_or(bytes.len(), |n| body + n + tag.len());
                    }
                    _ => i += 1,
                }
            }
            b';' => {
                out.push(&text[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    let last = &text[start..];
    if out.is_empty() || !is_blank(last) {
        out.push(last);
    }
    out
}

/// Whether a statement holds only blanks and comments. A statement of symbols alone is not blank: it is the
/// engine's to refuse as an error of syntax.
pub fn is_blank(statement: &str) -> bool {
    skip_blanks(statement).is_empty()
}

/// `text` after its leading blanks and comments; a comment that does not end takes the rest.
fn skip_blanks(mut rest: &str) -> &str {
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, r)| r);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, r)| r);
        } else {
            return rest;
        }
    }
}

/// The words of a statement outside its comments, lowercased, up to its first quote or symbol.
fn words(statement: &str) -> impl Iterator<Item = String> + '_ {
    let mut rest = statement;
    std::iter::from_fn(move || {
        rest = skip_blanks(rest);
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        let word = rest[..end].to_ascii_lowercase();
        rest = &rest[end..];
        Some(word)
    })
}

/// What the connection does with a statement.
pub fn classify(statement: &str) -> Kind {
    let w: Vec<String> = words(statement).take(3).collect();
    let first = w.first().map(String::as_str);
    let second = w.get(1).map(String::as_str);
    let third = w.get(2).map(String::as_str);
    // `ROLLBACK [WORK | TRANSACTION] TO [SAVEPOINT] name` stays in its block.
    let rollback_to = second == Some("to")
        || (matches!(second, Some("work" | "transaction")) && third == Some("to"));
    match (first, second) {
        (None, _) if is_blank(statement) => Kind::Empty,
        // Symbols without a word: the engine refuses them with their syntax error.
        (None, _) => Kind::Run,
        (Some("savepoint"), _) => Kind::Savepoint("SAVEPOINT"),
        (Some("release"), _) => Kind::Savepoint("RELEASE"),
        (Some("rollback"), _) if rollback_to => Kind::Savepoint("ROLLBACK"),
        (Some("begin"), _) => Kind::Begin("BEGIN"),
        (Some("start"), Some("transaction")) => Kind::Begin("START TRANSACTION"),
        (Some("commit" | "end"), _) => Kind::End("COMMIT"),
        (Some("rollback" | "abort"), _) => Kind::End("ROLLBACK"),
        (Some("discard"), Some("all")) => Kind::DiscardAll,
        (Some("deallocate"), _) => {
            let name = if second == Some("prepare") { w.get(2) } else { w.get(1) };
            match name.map(String::as_str) {
                None | Some("all") => Kind::Deallocate(None),
                Some(n) => Kind::Deallocate(Some(n.to_owned())),
            }
        }
        (Some(word), _) if REFUSED.contains(&word) => Kind::Refused(word.to_ascii_uppercase()),
        _ => Kind::Run,
    }
}

/// A `NoticeResponse` of severity `WARNING`, which the clients log and the statement goes on after.
fn warning(code: &str, message: &str) -> Backend {
    Backend::NoticeResponse(vec![
        (b'S', "WARNING".to_owned()),
        (b'V', "WARNING".to_owned()),
        (b'C', code.to_owned()),
        (b'M', message.to_owned()),
    ])
}

/// The error of a statement the node does not run.
pub fn refused(what: &str) -> SqlError {
    SqlError::error(
        sqlstate::FEATURE_NOT_SUPPORTED,
        format!("{what} is not supported: the SQL of the node only reads"),
    )
}

/// The completion tag of a statement the connection answers itself, or `None` for one the engine runs. Changes
/// the connection's state as the statement says.
pub(crate) fn answer_itself(
    conn: &mut Connection,
    kind: &Kind,
    engine: &mut dyn Engine,
) -> Result<Option<String>, SqlError> {
    let in_block = conn.tx == TxStatus::InTransaction;
    Ok(Some(match kind {
        Kind::Begin(tag) => {
            if in_block {
                conn.send(&warning(
                    sqlstate::ACTIVE_TRANSACTION,
                    "there is already a transaction in progress",
                ));
            }
            conn.tx = TxStatus::InTransaction;
            (*tag).to_owned()
        }
        Kind::End(tag) => {
            if !in_block {
                conn.send(&warning(
                    sqlstate::NO_ACTIVE_TRANSACTION,
                    "there is no transaction in progress",
                ));
            }
            conn.tx = TxStatus::Idle;
            (*tag).to_owned()
        }
        Kind::Savepoint(tag) => {
            if !in_block {
                let what = match *tag {
                    "RELEASE" => "RELEASE SAVEPOINT",
                    "ROLLBACK" => "ROLLBACK TO SAVEPOINT",
                    other => other,
                };
                return Err(SqlError::error(
                    sqlstate::NO_ACTIVE_TRANSACTION,
                    format!("{what} can only be used in transaction blocks"),
                ));
            }
            (*tag).to_owned()
        }
        Kind::DiscardAll => {
            conn.statements.clear();
            conn.portals.clear();
            conn.tx = TxStatus::Idle;
            // The session's variables go back to their values at the start.
            conn.run("RESET ALL", &[], engine)?;
            "DISCARD ALL".to_owned()
        }
        Kind::Deallocate(None) => {
            conn.statements.clear();
            "DEALLOCATE ALL".to_owned()
        }
        Kind::Deallocate(Some(name)) => {
            if conn.statements.remove(name).is_none() {
                return Err(SqlError::error(
                    sqlstate::INVALID_STATEMENT_NAME,
                    format!("prepared statement \"{name}\" does not exist"),
                ));
            }
            "DEALLOCATE".to_owned()
        }
        Kind::Refused(what) => return Err(refused(what)),
        Kind::Empty | Kind::Run => return Ok(None),
    }))
}

/// The description of a row of these columns, in these formats.
pub(crate) fn row_description(columns: &[crate::engine::Column], formats: &[i16]) -> Backend {
    Backend::RowDescription(
        columns
            .iter()
            .enumerate()
            .map(|(i, c)| FieldDescription {
                name: c.name.clone(),
                table_oid: 0,
                column: 0,
                type_oid: c.ty.oid(),
                type_size: c.ty.size(),
                type_modifier: -1,
                format: crate::connection::format_of(formats, i),
            })
            .collect(),
    )
}

impl Connection {
    /// Runs a simple query and ends it with `ReadyForQuery`.
    pub(crate) fn simple_query(&mut self, text: &str, engine: &mut dyn Engine) {
        let statements = split(text);
        if statements.iter().all(|s| is_blank(s)) {
            self.send(&Backend::EmptyQueryResponse);
            let tx = self.tx;
            self.send(&Backend::ReadyForQuery(tx));
            return;
        }
        let statements =
            statements.into_iter().filter(|s| !is_blank(s)).map(str::to_owned).collect();
        self.simple_statements(statements, engine);
    }

    /// Runs `statements` of a simple query in order until the first error, and ends the query with
    /// `ReadyForQuery`; a result that fills the output pauses them, and [`Connection`] goes on with the rest.
    pub(crate) fn simple_statements(&mut self, statements: Vec<String>, engine: &mut dyn Engine) {
        let mut rest = statements.into_iter();
        while let Some(statement) = rest.next() {
            match self.simple_statement(&statement, engine) {
                Ok(None) => {}
                Ok(Some(paused)) => {
                    self.paused = Some(Paused { then: Then::Simple(rest.collect()), ..paused });
                    return;
                }
                Err(e) => {
                    self.send(&e.response());
                    break;
                }
            }
        }
        let tx = self.tx;
        self.send(&Backend::ReadyForQuery(tx));
    }

    /// Runs one statement of a simple query; the result whose rows stopped at a full output, if they did.
    fn simple_statement(
        &mut self,
        statement: &str,
        engine: &mut dyn Engine,
    ) -> Result<Option<Paused>, SqlError> {
        let kind = classify(statement);
        if let Some(tag) = answer_itself(self, &kind, engine)? {
            self.send(&Backend::CommandComplete(tag));
            return Ok(None);
        }
        match self.run(statement, &[], engine)? {
            Outcome::Command(tag) => self.send(&Backend::CommandComplete(tag)),
            Outcome::Rows { columns, mut rows } => {
                crate::connection::check_columns(&columns)?;
                self.send(&row_description(&columns, &[]));
                let ctx = self.context(engine);
                let (mut sent, mut this_time) = (0, 0);
                let stop = self.send_rows(
                    rows.as_mut(),
                    &columns,
                    &[],
                    0,
                    &mut sent,
                    &mut this_time,
                    ctx,
                )?;
                if stop == Sent::Full {
                    let then = Then::Simple(Vec::new());
                    let formats = Vec::new();
                    return Ok(Some(Paused { rows, columns, formats, sent, this_time, then }));
                }
                self.send(&Backend::CommandComplete(format!("SELECT {sent}")));
            }
        }
        Ok(None)
    }
}
