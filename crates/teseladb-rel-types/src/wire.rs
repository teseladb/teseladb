//! The binary format of the protocol (029 FR-012): big-endian numbers read from a message. A function that receives takes
//! the whole value as bytes and fails if some are left.

use teseladb_rel_core::{SqlError, SqlResult, states};

/// A cursor over a message.
pub struct Message<'a> {
    bytes: &'a [u8],
}

macro_rules! read {
    ($($name:ident: $type:ty),*) => {
        $(/// The next number.
        pub fn $name(&mut self) -> SqlResult<$type> {
            Ok(<$type>::from_be_bytes(self.array()?))
        })*
    };
}

impl<'a> Message<'a> {
    /// A cursor at the start.
    pub fn new(bytes: &'a [u8]) -> Self {
        Message { bytes }
    }

    /// The next `n` bytes.
    pub fn take(&mut self, n: usize) -> SqlResult<&'a [u8]> {
        let (head, rest) = self.bytes.split_at_checked(n).ok_or_else(|| {
            SqlError::new(states::PROTOCOL_VIOLATION, "insufficient data left in message")
        })?;
        self.bytes = rest;
        Ok(head)
    }

    /// The next `N` bytes.
    pub fn array<const N: usize>(&mut self) -> SqlResult<[u8; N]> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    /// Everything left.
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.bytes)
    }

    read!(u8: u8, i8: i8, u16: u16, i16: i16, u32: u32, i32: i32, u64: u64, i64: i64, f32: f32, f64: f64);

    /// Fails if something is left.
    pub fn end(self) -> SqlResult<()> {
        if self.bytes.is_empty() {
            return Ok(());
        }
        Err(SqlError::new(states::INVALID_BINARY_REPRESENTATION, "incorrect binary data format"))
    }

    /// Reads a whole value.
    pub fn whole<T>(
        bytes: &'a [u8],
        read: impl FnOnce(&mut Message<'a>) -> SqlResult<T>,
    ) -> SqlResult<T> {
        let mut message = Message::new(bytes);
        let value = read(&mut message)?;
        message.end()?;
        Ok(value)
    }
}

/// The error of a value that is not one of its type.
#[cold]
pub fn bad_binary(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_BINARY_REPRESENTATION, message)
}

/// The receive and send functions of a number.
macro_rules! binary {
    ($type:ty, $method:ident, $recv:literal, $send:literal) => {
        [
            ($recv, f!(|m: &[u8]| $crate::wire::Message::whole(m, |m| m.$method())?)),
            ($send, f!(|v: $type| v.to_be_bytes().to_vec())),
        ]
    };
}
pub(crate) use binary;
