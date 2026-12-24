//! `tsvector`: the lexemes of a text and where they are. Translated from tsearch/ts_type.h of the reference (see NOTICE).
//!
//! A value is the number of lexemes, one word for each (whether it has places in the first bit, its length in the next 11
//! and where its bytes start in the other 20), and then, for each, its bytes and, at an even offset, how many places it has
//! and those places. The lexemes are in the order of their bytes.

mod edit;
pub(crate) mod io;
mod stat;
mod trigger;
pub mod words;

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, FnTable, SqlError, SqlResult, states};

/// The longest lexeme, in bytes.
pub const MAX_WORD: usize = (1 << 11) - 1;
/// The most bytes of all the lexemes and their places.
pub const MAX_BYTES: usize = (1 << 20) - 1;
/// One more than the last place.
pub const MAX_PLACE: u16 = 1 << 14;
/// The most places of a lexeme.
pub const MAX_PLACES: usize = 256;

const HEADER: usize = 4;
const WORD: usize = 4;

/// A place in a text, and the weight of the lexeme there: from 0, which is `D`, to 3, which is `A`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Place(pub u16);

impl Place {
    /// A place with its weight.
    pub fn new(at: u16, weight: u8) -> Place {
        Place(u16::from(weight) << 14 | at & (MAX_PLACE - 1))
    }

    /// Where it is.
    pub fn at(self) -> u16 {
        self.0 & (MAX_PLACE - 1)
    }

    /// Its weight.
    pub fn weight(self) -> u8 {
        (self.0 >> 14) as u8
    }

    /// The same place with another weight.
    #[must_use]
    pub fn weighted(self, weight: u8) -> Place {
        Place::new(self.at(), weight)
    }

    /// The bit of its weight in a set of weights.
    pub fn bit(self) -> u8 {
        1 << self.weight()
    }
}

/// The place of a number, or the last one if it is past it.
pub fn limited(at: i32) -> u16 {
    if at >= i32::from(MAX_PLACE) { MAX_PLACE - 1 } else { at as u16 }
}

/// A lexeme of a vector.
#[derive(Clone, Copy, Debug)]
pub struct Lexeme<'a> {
    /// Its bytes.
    pub word: &'a [u8],
    /// Its places as they are kept, or `None` if it has none.
    places: Option<&'a [u8]>,
}

impl<'a> Lexeme<'a> {
    /// Its places; none if it does not keep them.
    pub fn places(
        &self,
    ) -> impl DoubleEndedIterator<Item = Place> + ExactSizeIterator + Clone + use<'a> {
        let bytes = self.places.unwrap_or_default();
        bytes.as_chunks().0.iter().map(|b| Place(u16::from_le_bytes(*b)))
    }

    /// Whether it keeps its places.
    pub fn has_places(&self) -> bool {
        self.places.is_some()
    }
}

/// A `tsvector`.
#[derive(Clone, Copy, Debug)]
pub struct Vector<'a> {
    bytes: &'a [u8],
    len: usize,
}

fn corrupted() -> SqlError {
    SqlError::new(states::DATA_CORRUPTED, "a tsvector ends before its lexemes do")
}

fn word_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

impl<'a> Vector<'a> {
    /// The vector of a value.
    pub fn new(value: &'a Datum) -> SqlResult<Vector<'a>> {
        let bytes = value.as_bytes()?;
        let len = word_at(bytes, 0).ok_or_else(corrupted)? as usize;
        if len > MAX_BYTES || bytes.len() < HEADER + len * WORD {
            return Err(corrupted());
        }
        Ok(Vector { bytes, len })
    }

    /// How many lexemes it has.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it has none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The lexeme `n`. One that is not whole is empty.
    pub fn get(&self, n: usize) -> Lexeme<'a> {
        let entry = word_at(self.bytes, HEADER + n * WORD).unwrap_or(0);
        let data = self.bytes.get(HEADER + self.len * WORD..).unwrap_or_default();
        let from = (entry >> 12) as usize;
        let to = from + (entry >> 1 & MAX_WORD as u32) as usize;
        let word = data.get(from..to).unwrap_or_default();
        let places = (entry & 1 == 1).then(|| {
            let start = to.next_multiple_of(2);
            let count = data.get(start..start + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
            data.get(start + 2..start + 2 + usize::from(count) * 2).unwrap_or_default()
        });
        Lexeme { word, places }
    }

    /// The lexemes in their order.
    pub fn iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = Lexeme<'a>> + ExactSizeIterator + use<'a> {
        let vector = *self;
        (0..self.len).map(move |n| vector.get(n))
    }

    /// The place of a lexeme, or the one it would have.
    pub fn search(&self, word: &[u8]) -> Result<usize, usize> {
        let (mut low, mut high) = (0, self.len);
        while low < high {
            let middle = (low + high) / 2;
            match word.cmp(self.get(middle).word) {
                Ordering::Less => high = middle,
                Ordering::Greater => low = middle + 1,
                Ordering::Equal => return Ok(middle),
            }
        }
        Err(low)
    }

    /// The lexemes that match a word, or start with it if `prefix`: the first and the one after the last.
    pub fn matches(&self, word: &[u8], prefix: bool) -> std::ops::Range<usize> {
        let found = self.search(word);
        let (Ok(from) | Err(from)) = found;
        if !prefix {
            return from..from + usize::from(found.is_ok());
        }
        let more = (from..self.len).take_while(|n| self.get(*n).word.starts_with(word)).count();
        from..from + more
    }

    /// The order of the values of the type.
    pub fn order(&self, other: &Vector<'_>) -> Ordering {
        let sizes = self.bytes.len().cmp(&other.bytes.len()).then(self.len.cmp(&other.len));
        sizes.then_with(|| {
            self.iter()
                .zip(other.iter())
                .map(|(a, b)| lexeme_order(&a, &b))
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        })
    }
}

fn lexeme_order(a: &Lexeme<'_>, b: &Lexeme<'_>) -> Ordering {
    // Those with places, with more of them and with later ones come first.
    b.has_places().cmp(&a.has_places()).then_with(|| a.word.cmp(b.word)).then_with(|| {
        let (a, b) = (a.places(), b.places());
        b.len().cmp(&a.len()).then_with(|| {
            let one =
                |(a, b): (Place, Place)| b.at().cmp(&a.at()).then(b.weight().cmp(&a.weight()));
            a.zip(b).map(one).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
        })
    })
}

/// The error of a vector with too many bytes.
#[cold]
pub fn too_long(bytes: usize) -> SqlError {
    let message = format!("string is too long for tsvector ({bytes} bytes, max {MAX_BYTES} bytes)");
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message)
}

/// The error of a lexeme with too many bytes.
#[cold]
pub fn word_too_long(bytes: usize) -> SqlError {
    let message = format!("word is too long ({bytes} bytes, max {MAX_WORD} bytes)");
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message)
}

/// Writes a vector from its lexemes, which come in their order.
#[derive(Debug, Default)]
pub struct Writer {
    entries: Vec<u32>,
    data: Vec<u8>,
}

impl Writer {
    /// Adds a lexeme; `None` is one that does not keep its places.
    pub fn push(&mut self, word: &[u8], places: Option<impl IntoIterator<Item = Place>>) {
        let entry =
            (self.data.len() as u32) << 12 | (word.len() as u32) << 1 | u32::from(places.is_some());
        self.entries.push(entry);
        self.data.extend_from_slice(word);
        let Some(places) = places else { return };
        if !self.data.len().is_multiple_of(2) {
            self.data.push(0);
        }
        let at = self.data.len();
        self.data.extend_from_slice(&[0; 2]);
        let mut count = 0_u16;
        for place in places {
            self.data.extend_from_slice(&place.0.to_le_bytes());
            count += 1;
        }
        self.data[at..at + 2].copy_from_slice(&count.to_le_bytes());
    }

    /// Adds a lexeme of another vector.
    pub fn copy(&mut self, lexeme: &Lexeme<'_>) {
        self.push(lexeme.word, lexeme.has_places().then(|| lexeme.places()));
    }

    /// The bytes of the lexemes and their places so far.
    pub fn bytes(&self) -> usize {
        self.data.len()
    }

    /// Puts the lexemes in their order, if they came in another. Their bytes stay where they are.
    pub fn sort(&mut self) {
        let Writer { entries, data } = self;
        let word = |entry: &u32| {
            let from = (entry >> 12) as usize;
            &data[from..from + (entry >> 1) as usize % (MAX_WORD + 1)]
        };
        entries.sort_by(|a, b| word(a).cmp(word(b)));
    }

    /// The value, or an error if it has too many bytes.
    pub fn finish(self) -> SqlResult<Datum> {
        if self.data.len() > MAX_BYTES {
            return Err(too_long(self.data.len()));
        }
        let mut out = Vec::with_capacity(HEADER + self.entries.len() * WORD + self.data.len());
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        self.entries.iter().for_each(|e| out.extend_from_slice(&e.to_le_bytes()));
        out.extend_from_slice(&self.data);
        Ok(Datum::bytes(out))
    }
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    io::register(table);
    edit::register(table);
    stat::register(table);
    trigger::register(table);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vector_that_is_not_whole_is_an_error_or_empty() {
        assert!(Vector::new(&Datum::bytes([1, 0])).is_err());
        assert!(Vector::new(&Datum::bytes([1, 0, 0, 0])).is_err());
        let entry = (7_u32 << 12 | 9 << 1 | 1).to_le_bytes();
        let value = Datum::bytes([&[1, 0, 0, 0][..], &entry].concat());
        let lexeme = Vector::new(&value).unwrap().get(0);
        assert!(lexeme.word.is_empty() && lexeme.places().len() == 0);
    }
}
