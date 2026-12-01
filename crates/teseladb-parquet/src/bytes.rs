//! The bytes of a file or of a part of it: a [`Buffer`] of the columns, shared within one thread, that a slice
//! or a clone shares without a copy.
//!
//! Pages, dictionaries and the footer are handed around as `Bytes`; an array built from a page keeps the same
//! memory ([`Bytes::into_buffer`]).

use std::fmt;
use std::io::{self, Read};
use std::ops::{Bound, Deref, RangeBounds};

use teseladb_columns::buffer::Buffer;

/// Bytes shared within one thread: cloning and slicing share the memory.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Bytes {
    buffer: Buffer,
}

impl Bytes {
    /// No bytes.
    pub fn new() -> Self {
        Self::default()
    }

    /// A copy of `data`, which is static.
    pub fn from_static(data: &'static [u8]) -> Self {
        Self::copy_from_slice(data)
    }

    /// A copy of `data`.
    pub fn copy_from_slice(data: &[u8]) -> Self {
        Self { buffer: Buffer::from(data) }
    }

    /// The number of bytes.
    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    /// Whether there are no bytes.
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// The bytes of `range`, sharing the memory.
    ///
    /// # Panics
    ///
    /// If the range is not within the bytes, as slicing a slice does.
    pub fn slice(&self, range: impl RangeBounds<usize>) -> Self {
        let start = match range.start_bound() {
            Bound::Included(&start) => start,
            Bound::Excluded(&start) => start + 1,
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(&end) => end + 1,
            Bound::Excluded(&end) => end,
            Bound::Unbounded => self.len(),
        };
        assert!(
            start <= end && end <= self.len(),
            "range {start}..{end} out of bounds of {} bytes",
            self.len()
        );
        Self { buffer: self.buffer.slice_with_length(start, end - start) }
    }

    /// Splits the bytes at `at`: returns `[0, at)` and keeps `[at, len)`.
    ///
    /// # Panics
    ///
    /// If `at` is past the end.
    pub fn split_to(&mut self, at: usize) -> Self {
        let head = self.slice(..at);
        *self = self.slice(at..);
        head
    }

    /// Keeps the first `len` bytes; nothing changes if there are fewer.
    pub fn truncate(&mut self, len: usize) {
        if len < self.len() {
            *self = self.slice(..len);
        }
    }

    /// A reader of the bytes from the first.
    pub fn reader(self) -> BytesReader {
        BytesReader { bytes: self, at: 0 }
    }

    /// The buffer that holds the bytes, without a copy.
    pub fn into_buffer(self) -> Buffer {
        self.buffer
    }
}

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.buffer.as_slice()
    }
}

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self.buffer.as_slice()
    }
}

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "b\"{}\"", self.as_ref().escape_ascii())
    }
}

impl PartialEq<[u8]> for Bytes {
    fn eq(&self, other: &[u8]) -> bool {
        self.as_ref() == other
    }
}

impl PartialEq<&[u8]> for Bytes {
    fn eq(&self, other: &&[u8]) -> bool {
        self.as_ref() == *other
    }
}

impl<const N: usize> PartialEq<[u8; N]> for Bytes {
    fn eq(&self, other: &[u8; N]) -> bool {
        self.as_ref() == other
    }
}

impl<const N: usize> PartialEq<&[u8; N]> for Bytes {
    fn eq(&self, other: &&[u8; N]) -> bool {
        self.as_ref() == *other
    }
}

impl PartialEq<Vec<u8>> for Bytes {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_ref() == other.as_slice()
    }
}

impl std::hash::Hash for Bytes {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_ref().hash(state);
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(data: Vec<u8>) -> Self {
        Self { buffer: Buffer::from_vec(data) }
    }
}

impl From<&[u8]> for Bytes {
    fn from(data: &[u8]) -> Self {
        Self::copy_from_slice(data)
    }
}

impl<const N: usize> From<&[u8; N]> for Bytes {
    fn from(data: &[u8; N]) -> Self {
        Self::copy_from_slice(data)
    }
}

impl From<&str> for Bytes {
    fn from(data: &str) -> Self {
        Self::copy_from_slice(data.as_bytes())
    }
}

impl From<String> for Bytes {
    fn from(data: String) -> Self {
        Self::from(data.into_bytes())
    }
}

impl From<Box<[u8]>> for Bytes {
    fn from(data: Box<[u8]>) -> Self {
        Self::from(data.into_vec())
    }
}

impl FromIterator<u8> for Bytes {
    fn from_iter<I: IntoIterator<Item = u8>>(iter: I) -> Self {
        Self::from(iter.into_iter().collect::<Vec<u8>>())
    }
}

impl From<Buffer> for Bytes {
    fn from(buffer: Buffer) -> Self {
        Self { buffer }
    }
}

impl From<Bytes> for Buffer {
    fn from(bytes: Bytes) -> Self {
        bytes.buffer
    }
}

impl From<Bytes> for Vec<u8> {
    fn from(bytes: Bytes) -> Self {
        bytes.as_ref().to_vec()
    }
}

/// Reads [`Bytes`] from the first byte to the last.
#[derive(Debug, Clone)]
pub struct BytesReader {
    bytes: Bytes,
    at: usize,
}

impl BytesReader {
    /// The bytes not read yet.
    pub fn remaining(&self) -> &[u8] {
        &self.bytes[self.at..]
    }

    /// The bytes being read.
    pub fn get_ref(&self) -> &Bytes {
        &self.bytes
    }
}

impl Read for BytesReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let rest = self.remaining();
        let n = rest.len().min(out.len());
        out[..n].copy_from_slice(&rest[..n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_slice_and_a_split_share_the_bytes_they_name() {
        let mut bytes = Bytes::from(vec![1u8, 2, 3, 4, 5]);
        assert_eq!(bytes.slice(1..=2).as_ref(), &[2, 3]);
        let head = bytes.split_to(2);
        assert_eq!(head.as_ref(), &[1, 2]);
        assert_eq!(bytes.as_ref(), &[3, 4, 5]);
        bytes.truncate(1);
        assert_eq!(bytes.as_ref(), &[3]);
    }

    #[test]
    fn a_reader_gives_the_bytes_in_order() {
        let mut reader = Bytes::from_static(b"abc").reader();
        let mut out = [0u8; 2];
        assert_eq!(reader.read(&mut out).unwrap(), 2);
        assert_eq!(&out, b"ab");
        assert_eq!(reader.remaining(), b"c");
    }

    #[test]
    fn bytes_compare_equal_to_an_array_reference_of_the_same_bytes() {
        let bytes = Bytes::from(b"xyz");
        let same: &[u8] = b"xyz";
        let zeros = [0u8; 3];
        assert!(PartialEq::<&[u8]>::eq(&bytes, &same) && bytes == b"xyz");
        assert!(PartialEq::<&[u8; 3]>::ne(&bytes, &&zeros));
        assert_eq!(bytes.slice((Bound::Excluded(0), Bound::Unbounded)).as_ref(), b"yz");
    }

    #[test]
    #[should_panic(expected = "range 2..1 out of bounds of 3 bytes")]
    fn a_range_that_ends_before_it_starts_is_refused() {
        let (start, end) = (2, 1);
        let _ = Bytes::from(b"xyz").slice(start..end);
    }

    #[test]
    #[should_panic(expected = "range 0..4 out of bounds of 3 bytes")]
    fn a_range_past_the_end_is_refused() {
        let _ = Bytes::from(b"xyz").slice(..4);
    }
}
