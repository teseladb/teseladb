//! Reading the internal layouts of the types held as bytes: little-endian numbers, checked against the end.

use crate::error::{SqlError, SqlResult};

/// A cursor over bytes.
#[derive(Clone, Debug)]
pub struct ByteReader<'a> {
    bytes: &'a [u8],
    at: usize,
}

macro_rules! read {
    ($($name:ident: $type:ty),*) => {
        $(/// The next number.
        pub fn $name(&mut self) -> SqlResult<$type> {
            Ok(<$type>::from_le_bytes(self.array()?))
        })*
    };
}

impl<'a> ByteReader<'a> {
    /// A cursor at the start of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Self {
        ByteReader { bytes, at: 0 }
    }

    /// Where it is.
    pub fn position(&self) -> usize {
        self.at
    }

    /// What is left.
    pub fn rest(&self) -> &'a [u8] {
        self.bytes.get(self.at..).unwrap_or(&[])
    }

    /// The next `n` bytes.
    pub fn take(&mut self, n: usize) -> SqlResult<&'a [u8]> {
        let end = self.at.checked_add(n).ok_or_else(truncated)?;
        let out = self.bytes.get(self.at..end).ok_or_else(truncated)?;
        self.at = end;
        Ok(out)
    }

    /// The next `N` bytes.
    pub fn array<const N: usize>(&mut self) -> SqlResult<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| truncated())
    }

    /// Moves to the next multiple of `n`.
    pub fn align(&mut self, n: usize) {
        self.at = self.at.next_multiple_of(n.max(1));
    }

    read!(u8: u8, i8: i8, u16: u16, i16: i16, u32: u32, i32: i32, u64: u64, i64: i64, f32: f32, f64: f64);
}

#[cold]
fn truncated() -> SqlError {
    SqlError::new(crate::states::DATA_CORRUPTED, "a value ends before its layout does")
}

/// Pads `out` with zeros to a multiple of `n`.
pub fn pad(out: &mut Vec<u8>, n: usize) {
    out.resize(out.len().next_multiple_of(n.max(1)), 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_stop_at_the_end() {
        let mut r = ByteReader::new(&[1, 0, 9, 9, 5, 0, 0, 0]);
        assert_eq!(r.u16().unwrap(), 1);
        r.align(4);
        assert_eq!(r.i32().unwrap(), 5);
        assert!(r.u8().is_err());
        assert!(r.take(usize::MAX).is_err());
    }
}
