//! The binary format of the protocol: big-endian numbers.

use teseladb_rel_core::{SqlError, SqlResult, states};

/// A cursor over a value sent by a client.
pub struct Message<'a> {
    /// What is left.
    pub rest: &'a [u8],
}

macro_rules! read {
    ($($name:ident: $type:ty),*) => {
        $(/// The next number.
        pub fn $name(&mut self) -> SqlResult<$type> {
            let mut out = [0; size_of::<$type>()];
            out.copy_from_slice(self.take(size_of::<$type>())?);
            Ok(<$type>::from_be_bytes(out))
        })*
    };
}

impl<'a> Message<'a> {
    /// A cursor at the start.
    pub fn new(bytes: &'a [u8]) -> Message<'a> {
        Message { rest: bytes }
    }

    /// The next `n` bytes.
    pub fn take(&mut self, n: usize) -> SqlResult<&'a [u8]> {
        let (out, rest) = self.rest.split_at_checked(n).ok_or_else(|| {
            SqlError::new(states::PROTOCOL_VIOLATION, "insufficient data left in message")
        })?;
        self.rest = rest;
        Ok(out)
    }

    read!(u8: u8, i16: i16, u16: u16, i32: i32, u32: u32, i64: i64);

    /// The text up to a zero.
    pub fn string(&mut self) -> SqlResult<&'a [u8]> {
        let end = self.rest.iter().position(|b| *b == 0).ok_or_else(|| {
            SqlError::new(states::PROTOCOL_VIOLATION, "invalid string in message")
        })?;
        let out = self.take(end)?;
        self.take(1)?;
        Ok(out)
    }

    /// Fails when something is left.
    pub fn end(&self) -> SqlResult<()> {
        if self.rest.is_empty() {
            return Ok(());
        }
        Err(SqlError::new(states::INVALID_BINARY_REPRESENTATION, "incorrect binary data format"))
    }
}

/// Appends a length and its bytes.
pub fn put_counted(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
    out.extend_from_slice(bytes);
}
