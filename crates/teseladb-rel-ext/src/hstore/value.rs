//! What a `hstore` is as a value: how many pairs it has, where each key and each value ends, and the text of them all. The
//! pairs go in the order of the length of their keys and then of their bytes, without repeated ones.
//!
//! These are the bytes of the reference, because the order and the hash of the type are those of its bytes.

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, SqlError, SqlResult, states};

/// Set in the number of pairs since the second format of the type, the only one there is here.
const VERSION: u32 = 0x8000_0000;
const COUNT: u32 = 0x0fff_ffff;
/// Set in the end of the first key.
const FIRST: u32 = 0x8000_0000;
/// Set in the end of a value that is null.
const NULL: u32 = 0x4000_0000;
const END: u32 = 0x3fff_ffff;

/// The most pairs a list can have, from the memory the reference has for one.
const MAX_PAIRS: i64 = 26_843_545;
/// The most bytes of a value of any type.
const MAX_BYTES: usize = 0x3fff_ffff;

/// A key and its value.
pub(super) type Pair<'a> = (&'a [u8], Option<&'a [u8]>);

/// The pairs of a value.
#[derive(Clone, Copy, Debug)]
pub(super) struct Pairs<'a> {
    ends: &'a [u8],
    text: &'a [u8],
}

fn broken() -> SqlError {
    SqlError::internal("invalid hstore value found")
}

/// The order of the keys.
pub(super) fn order(a: &[u8], b: &[u8]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

impl<'a> Pairs<'a> {
    pub(super) fn new(value: &'a Datum) -> SqlResult<Pairs<'a>> {
        let (header, rest) = value.as_bytes()?.split_first_chunk().ok_or_else(broken)?;
        let count = (u32::from_le_bytes(*header) & COUNT) as usize;
        let (ends, text) = rest.split_at_checked(count * 8).ok_or_else(broken)?;
        let pairs = Pairs { ends, text };
        let last = if count == 0 { 0 } else { pairs.end(count * 2 - 1) & END };
        if last as usize == text.len() { Ok(pairs) } else { Err(broken()) }
    }

    pub(super) fn len(self) -> usize {
        self.ends.len() / 8
    }

    fn end(self, i: usize) -> u32 {
        let bytes = self.ends.get(i * 4..i * 4 + 4).and_then(|b| b.try_into().ok());
        u32::from_le_bytes(bytes.unwrap_or_default())
    }

    fn part(self, i: usize) -> &'a [u8] {
        let start = if i == 0 { 0 } else { self.end(i - 1) & END };
        self.text.get(start as usize..(self.end(i) & END) as usize).unwrap_or_default()
    }

    fn key(self, i: usize) -> &'a [u8] {
        self.part(i * 2)
    }

    fn value(self, i: usize) -> Option<&'a [u8]> {
        (self.end(i * 2 + 1) & NULL == 0).then(|| self.part(i * 2 + 1))
    }

    /// The pairs, in order.
    pub(super) fn iter(self) -> impl DoubleEndedIterator<Item = Pair<'a>> + Clone {
        (0..self.len()).map(move |i| (self.key(i), self.value(i)))
    }

    /// The value of a key, that can be null, if the key is there.
    pub(super) fn get(self, key: &[u8]) -> Option<Option<&'a [u8]>> {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            match order(self.key(middle), key) {
                Ordering::Equal => return Some(self.value(middle)),
                Ordering::Less => low = middle + 1,
                Ordering::Greater => high = middle,
            }
        }
        None
    }

    /// Whether every pair of the other one is here.
    pub(super) fn contains(self, other: Pairs<'_>) -> bool {
        other.iter().all(|(key, value)| self.get(key) == Some(value))
    }

    /// The order of the type, that only has to be one: first that of all the text.
    pub(super) fn compare(self, other: Pairs<'_>) -> Ordering {
        if self.len() == 0 || other.len() == 0 {
            return self.len().min(1).cmp(&other.len().min(1));
        }
        let parts = |p: Pairs<'a>| (0..p.len() * 2).map(move |i| (p.end(i) & END, p.end(i) & NULL));
        let others = (0..other.len() * 2).map(|i| (other.end(i) & END, other.end(i) & NULL));
        let by_text = self.text.cmp(other.text).then(self.len().cmp(&other.len()));
        by_text.then_with(|| parts(self).cmp(others))
    }
}

/// Fails with a number of pairs that a list cannot have.
pub(super) fn check_count(count: i64) -> SqlResult<()> {
    if (0..=MAX_PAIRS).contains(&count) {
        return Ok(());
    }
    let message = format!("number of pairs ({count}) exceeds the maximum allowed ({MAX_PAIRS})");
    Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message))
}

/// Fails with a value larger than any can be.
fn check_size(bytes: usize) -> SqlResult<()> {
    if bytes <= MAX_BYTES {
        return Ok(());
    }
    Err(SqlError::internal(format!("invalid memory alloc request size {bytes}")))
}

/// The keys in order and once each; of those that are repeated, the first.
pub(super) fn sorted(mut pairs: Vec<Pair<'_>>) -> Vec<Pair<'_>> {
    pairs.sort_by(|a, b| order(a.0, b.0));
    pairs.dedup_by(|a, b| a.0 == b.0);
    pairs
}

/// The value with some pairs that are in order.
pub(super) fn write<'a>(pairs: impl Iterator<Item = Pair<'a>> + Clone) -> SqlResult<Datum> {
    let (mut count, mut bytes) = (0usize, 0);
    for (key, value) in pairs.clone() {
        count += 1;
        bytes += key.len() + value.map_or(0, <[u8]>::len);
    }
    check_count(count as i64)?;
    let length = 4 + count * 8 + bytes;
    check_size(length)?;
    let mut out = Vec::with_capacity(length);
    out.extend_from_slice(&(count as u32 | VERSION).to_le_bytes());
    let mut end = 0;
    for (i, (key, value)) in pairs.clone().enumerate() {
        end += key.len() as u32;
        let first = if i == 0 { FIRST } else { 0 };
        out.extend_from_slice(&(end | first).to_le_bytes());
        end += value.map_or(0, <[u8]>::len) as u32;
        let null = if value.is_none() { NULL } else { 0 };
        out.extend_from_slice(&(end | null).to_le_bytes());
    }
    for (key, value) in pairs {
        out.extend_from_slice(key);
        out.extend_from_slice(value.unwrap_or_default());
    }
    Ok(out.into())
}

/// The value with some pairs in any order.
pub(super) fn make(pairs: Vec<Pair<'_>>) -> SqlResult<Datum> {
    check_count(pairs.len() as i64)?;
    write(sorted(pairs).into_iter())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_are_those_of_the_reference() {
        assert!(check_count(MAX_PAIRS).is_ok() && check_size(MAX_BYTES).is_ok());
        assert!(check_count(-1).is_err());
        let error = check_count(MAX_PAIRS + 1).unwrap_err();
        assert_eq!(error.code, states::PROGRAM_LIMIT_EXCEEDED);
        let message = "number of pairs (26843546) exceeds the maximum allowed (26843545)";
        assert_eq!(error.message, message);
        let error = check_size(MAX_BYTES + 1).unwrap_err();
        assert_eq!(error.message, "invalid memory alloc request size 1073741824");
    }

    #[test]
    fn what_is_not_a_value_is_an_error() {
        let good = make(vec![(b"b", Some(b"1")), (b"a", None), (b"b", Some(b"2"))]).unwrap();
        let pairs = Pairs::new(&good).unwrap();
        let expected: [Pair<'_>; 2] = [(b"a", None), (b"b", Some(b"1"))];
        assert!(pairs.iter().eq(expected));
        let bytes = good.as_bytes().unwrap();
        for wrong in [&bytes[..3], &bytes[..12], &bytes[..bytes.len() - 1], b""] {
            assert!(Pairs::new(&Datum::bytes(wrong)).is_err());
        }
    }
}
