//! One statement with its parameters for a session of this node, whose answers come whole: what the HTTP port asks a session
//! and what it reads (036 FR-013).

use teseladb_rel_core::SqlError;
use teseladb_rel_core::remote::RemoteColumn;

use super::conversation::{columns, disagrees, parse, read_error, row, sync, text};
use crate::rel::frame::Message;
use crate::rel::message::Body;
use crate::rel::out::{self, Writer};
use crate::rel::tag;

const HEADER: usize = 5;

/// The statement and its first rows, at most `limit` of them; 0 for all. Its transaction goes on until [`end`].
#[must_use]
pub fn ask(statement: &str, values: &[Option<&str>], limit: i32) -> Vec<Message> {
    let mut bytes = Vec::new();
    parse(&mut bytes, "", statement, &[]);
    let mut w = Writer::new(&mut bytes, tag::BIND);
    w.string(b"").string(b"").count(0).count(values.len());
    for value in values {
        w.value(value.map(str::as_bytes));
    }
    w.count(0);
    drop(w);
    Writer::new(&mut bytes, tag::DESCRIBE).byte(b'P').string(b"");
    execute(&mut bytes, limit);
    messages(&bytes)
}

/// The next rows of the statement.
#[must_use]
pub fn more(limit: i32) -> Vec<Message> {
    let mut bytes = Vec::new();
    execute(&mut bytes, limit);
    messages(&bytes)
}

/// The end of the statement and of its transaction, if it is of its own.
#[must_use]
pub fn end() -> Vec<Message> {
    let mut bytes = Vec::new();
    sync(&mut bytes);
    messages(&bytes)
}

fn execute(bytes: &mut Vec<u8>, limit: i32) {
    Writer::new(bytes, tag::EXECUTE).string(b"").i32(limit);
    out::empty(bytes, tag::FLUSH);
}

/// The next message of some whole ones.
fn next<'a>(bytes: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
    let (header, rest) = bytes.split_at_checked(HEADER)?;
    let length = u32::from_be_bytes(header[1..].try_into().ok()?);
    let (body, rest) = rest.split_at_checked(usize::try_from(length).ok()?.checked_sub(4)?)?;
    *bytes = rest;
    Some((header[0], body))
}

fn messages(mut bytes: &[u8]) -> Vec<Message> {
    std::iter::from_fn(|| next(&mut bytes))
        .map(|(tag, body)| Message { tag, body: body.to_vec() })
        .collect()
}

/// What a session answered.
#[derive(Clone, Debug, Default)]
pub struct Page {
    /// The columns, if they were told.
    pub columns: Option<Vec<RemoteColumn>>,
    /// The rows, each value as a text.
    pub rows: Vec<Vec<Option<Vec<u8>>>>,
    /// What the statement did, once it is over.
    pub tag: Option<String>,
    /// Whether there may be more rows.
    pub is_suspended: bool,
    /// Its notices.
    pub notices: Vec<SqlError>,
    /// The first error.
    pub error: Option<SqlError>,
}

impl Page {
    /// Adds what a session sent.
    ///
    /// # Errors
    ///
    /// A message that is not as it should be, and a copy, which has no answer here.
    pub fn read(&mut self, mut bytes: &[u8]) -> Result<(), SqlError> {
        while !bytes.is_empty() {
            let (kind, body) = next(&mut bytes).ok_or_else(|| disagrees(0))?;
            let bad = || disagrees(kind);
            match kind {
                b'T' => self.columns = Some(columns(body).ok_or_else(bad)?),
                b'D' => self.rows.push(row(body).ok_or_else(bad)?),
                b'C' => self.tag = Some(text(Body::new(body).string()?)),
                b's' => self.is_suspended = true,
                b'E' => {
                    self.error.get_or_insert(read_error(body).ok_or_else(bad)?);
                }
                b'N' => self.notices.push(read_error(body).ok_or_else(bad)?),
                b'G' | b'H' | b'W' => {
                    return Err(SqlError::unsupported("COPY needs a connection of its own"));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rel::out::Field;

    #[test]
    fn a_statement_is_asked_with_its_values_as_texts() {
        let sent = ask("select $1", &[Some("a"), None], 5);
        let tags: Vec<u8> = sent.iter().map(|m| m.tag).collect();
        assert_eq!(tags, [tag::PARSE, tag::BIND, tag::DESCRIBE, tag::EXECUTE, tag::FLUSH]);
        assert_eq!(sent[0].body, b"\0select $1\0\0\0");
        assert_eq!(sent[1].body, b"\0\0\0\0\0\x02\0\0\0\x01a\xff\xff\xff\xff\0\0");
        assert_eq!(sent[3].body, b"\0\0\0\0\x05");
        assert_eq!(end(), [Message { tag: tag::SYNC, body: Vec::new() }]);
        assert_eq!(more(2)[0].body, b"\0\0\0\0\x02");
    }

    #[test]
    fn the_answers_of_a_session_are_read_until_an_error() {
        let mut bytes = Vec::new();
        out::parse_complete(&mut bytes);
        out::bind_complete(&mut bytes);
        let field = Field {
            name: b"a",
            table: 0,
            column: 0,
            type_oid: 23,
            type_len: 4,
            type_mod: -1,
            format: 0,
        };
        out::row_description(&mut bytes, &[field]);
        Writer::new(&mut bytes, b'D').count(1).value(Some(b"7"));
        out::portal_suspended(&mut bytes);
        let mut page = Page::default();
        page.read(&bytes).expect("whole messages");
        assert_eq!(
            page.columns.as_ref().map(|c| (c[0].name.as_str(), c[0].kind.0)),
            Some(("a", 23))
        );
        assert_eq!(page.rows, [[Some(b"7".to_vec())]]);
        assert!(page.is_suspended && page.tag.is_none());

        let mut bytes = Vec::new();
        out::command_complete(&mut bytes, "SELECT 1");
        for text in ["first", "second"] {
            out::error(&mut bytes, &SqlError::internal(text), &|t| t.as_bytes().to_vec());
        }
        page.read(&bytes).expect("whole messages");
        assert_eq!(page.tag.as_deref(), Some("SELECT 1"));
        assert_eq!(page.error.map(|e| e.message).as_deref(), Some("first"));

        assert!(Page::default().read(b"D\0\0\0\x09").is_err());
        assert!(Page::default().read(b"G\0\0\0\x04").is_err());
    }
}
