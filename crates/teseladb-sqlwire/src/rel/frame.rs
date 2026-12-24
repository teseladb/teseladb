//! What the client sends, cut into messages. A type or a length that cannot be ends the connection as soon as the header
//! is here, without waiting for the rest.

use teseladb_rel_core::{Severity, SqlError, SqlResult, states};

use super::{AUTH_MESSAGE, LARGE_MESSAGE, SMALL_MESSAGE, tag};

const HEADER: usize = 5;

/// A message of the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Its type, of [`tag`].
    pub tag: u8,
    /// Its body.
    pub body: Vec<u8>,
}

/// The bytes received that are not a whole message yet.
#[derive(Debug, Default)]
pub struct Frames {
    bytes: Vec<u8>,
    start: usize,
    /// Whether the connection is still authenticating.
    pub authenticating: bool,
}

#[cold]
fn fatal(message: impl Into<String>) -> SqlError {
    SqlError::message(Severity::Fatal, states::PROTOCOL_VIOLATION, message)
}

/// The most bytes the body of a message of a type may have, or `None` for a type that is not of the protocol.
fn limit(tag: u8) -> Option<usize> {
    match tag {
        tag::QUERY | tag::FUNCTION_CALL | tag::BIND | tag::PARSE | tag::COPY_DATA => {
            Some(LARGE_MESSAGE)
        }
        tag::TERMINATE
        | tag::CLOSE
        | tag::DESCRIBE
        | tag::EXECUTE
        | tag::FLUSH
        | tag::SYNC
        | tag::COPY_DONE
        | tag::COPY_FAIL => Some(SMALL_MESSAGE),
        _ => None,
    }
}

impl Frames {
    /// Adds what was received.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.start > 0 {
            self.bytes.drain(..self.start);
            self.start = 0;
        }
        self.bytes.extend_from_slice(bytes);
    }

    /// The bytes that wait.
    pub fn waiting(&self) -> &[u8] {
        &self.bytes[self.start..]
    }

    /// Takes bytes that were read by hand.
    pub fn consume(&mut self, n: usize) {
        self.start = (self.start + n).min(self.bytes.len());
    }

    /// The next message, or `None` while it is not whole.
    pub fn read(&mut self) -> SqlResult<Option<Message>> {
        let waiting = self.waiting();
        let Some(tag) = waiting.first().copied() else { return Ok(None) };
        let limit = if self.authenticating {
            if tag != tag::AUTH {
                return Err(fatal(format!("expected password response, got message type {tag}")));
            }
            AUTH_MESSAGE
        } else {
            limit(tag).ok_or_else(|| fatal(format!("invalid frontend message type {tag}")))?
        };
        let Some(length) = waiting.get(1..HEADER) else { return Ok(None) };
        let declared = length.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b));
        let length = usize::try_from(declared).unwrap_or(usize::MAX);
        if length < 4 || length - 4 > limit {
            return Err(fatal("invalid message length"));
        }
        let Some(body) = waiting.get(HEADER..length + 1) else { return Ok(None) };
        let message = Message { tag, body: body.to_vec() };
        self.consume(length + 1);
        if self.start == self.bytes.len() {
            // What a large message took is given back.
            self.start = 0;
            self.bytes.clear();
            self.bytes.shrink_to(64 * 1024);
        }
        Ok(Some(message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_come_out_whole_however_they_were_cut() {
        let sent = b"Q\0\0\0\x0dselect 1\0S\0\0\0\x04X\0\0\0\x04";
        for cut in 1..sent.len() {
            let (mut frames, mut out) = (Frames::default(), Vec::new());
            for piece in sent.chunks(cut) {
                frames.push(piece);
                while let Some(m) = frames.read().unwrap() {
                    out.push(m);
                }
            }
            assert_eq!(out.iter().map(|m| m.tag).collect::<Vec<_>>(), b"QSX", "cut {cut}");
            assert_eq!(out[0].body, b"select 1\0");
            assert!(frames.waiting().is_empty());
        }
    }

    #[test]
    fn a_false_length_and_an_unknown_type_end_the_connection() {
        let fail = |bytes: &[u8], authenticating| {
            let mut frames = Frames { authenticating, ..Frames::default() };
            frames.push(bytes);
            let e = frames.read().unwrap_err();
            assert_eq!((e.severity, e.code), (Severity::Fatal, states::PROTOCOL_VIOLATION));
            e.message
        };
        assert_eq!(fail(b"z", false), "invalid frontend message type 122");
        assert_eq!(fail(b"Q\0\0\0\x03", false), "invalid message length");
        assert_eq!(fail(b"S\0\0\x40\x00", false), "invalid message length");
        assert_eq!(fail(b"Q\xff\xff\xff\xff", false), "invalid message length");
        assert_eq!(fail(b"Q", true), "expected password response, got message type 81");
        assert_eq!(fail(b"p\0\x01\0\x04", true), "invalid message length");
    }
}
