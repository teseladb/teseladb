//! Translated from libpq/pqformat.c of the reference (see the NOTICE of teseladb-rel-session): the fields of a message, read with its errors.

use teseladb_rel_core::{SqlError, SqlResult, states};

/// The body of a message and how much of it was read.
#[derive(Clone, Copy, Debug)]
pub struct Body<'a> {
    bytes: &'a [u8],
}

#[cold]
fn violation(message: &str) -> SqlError {
    SqlError::new(states::PROTOCOL_VIOLATION, message)
}

impl<'a> Body<'a> {
    /// The body of a message.
    pub fn new(bytes: &'a [u8]) -> Body<'a> {
        Body { bytes }
    }

    /// How many bytes are left.
    pub fn left(&self) -> usize {
        self.bytes.len()
    }

    /// The next `n` bytes.
    pub fn take(&mut self, n: usize) -> SqlResult<&'a [u8]> {
        let Some((head, rest)) = self.bytes.split_at_checked(n) else {
            return Err(violation("insufficient data left in message"));
        };
        self.bytes = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> SqlResult<[u8; N]> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    /// A byte.
    pub fn byte(&mut self) -> SqlResult<u8> {
        match self.bytes.split_first() {
            Some((first, rest)) => {
                self.bytes = rest;
                Ok(*first)
            }
            None => Err(violation("no data left in message")),
        }
    }

    /// An integer of two bytes.
    pub fn i16(&mut self) -> SqlResult<i16> {
        self.array().map(i16::from_be_bytes)
    }

    /// A count of two bytes, which has no sign.
    pub fn count(&mut self) -> SqlResult<usize> {
        self.array().map(u16::from_be_bytes).map(usize::from)
    }

    /// An integer of four bytes.
    pub fn i32(&mut self) -> SqlResult<i32> {
        self.array().map(i32::from_be_bytes)
    }

    /// An identifier.
    pub fn u32(&mut self) -> SqlResult<u32> {
        self.array().map(u32::from_be_bytes)
    }

    /// An integer of eight bytes.
    pub fn i64(&mut self) -> SqlResult<i64> {
        self.array().map(i64::from_be_bytes)
    }

    /// The bytes of a text that ends in a zero, in the encoding of the client.
    pub fn string(&mut self) -> SqlResult<&'a [u8]> {
        let end = self.bytes.iter().position(|b| *b == 0);
        let end = end.ok_or_else(|| violation("invalid string in message"))?;
        let text = self.take(end)?;
        self.take(1)?;
        Ok(text)
    }

    /// As many formats as the count before them says.
    pub fn formats(&mut self) -> SqlResult<Vec<i16>> {
        let count = self.count()?;
        (0..count).map(|_| self.i16()).collect()
    }

    /// What is left.
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.bytes)
    }

    /// Fails if something is left.
    pub fn end(&self) -> SqlResult<()> {
        if self.bytes.is_empty() { Ok(()) } else { Err(violation("invalid message format")) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_read_in_order_and_a_short_message_is_told() {
        let mut b = Body::new(b"ab\0\x00\x02\x00\x01\x00\x00\x00\x07z");
        assert_eq!(b.string().unwrap(), b"ab");
        assert_eq!(b.formats().unwrap(), [1, 0]);
        assert_eq!(b.end().unwrap_err().message, "invalid message format");
        assert_eq!(b.i16().unwrap(), 7);
        assert_eq!(b.byte().unwrap(), b'z');
        assert_eq!(b.byte().unwrap_err().message, "no data left in message");
        let short = b.i32().unwrap_err();
        assert_eq!(short.message, "insufficient data left in message");
        assert_eq!(short.code, states::PROTOCOL_VIOLATION);
        assert_eq!(Body::new(b"x").string().unwrap_err().message, "invalid string in message");
        assert!(b.end().is_ok());
    }
}
