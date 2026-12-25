//! A value of SQL (027 FR-008, D-248).

use std::fmt;
use std::rc::Rc;

use crate::error::{SqlError, SqlResult};
use crate::relation::Storage;

/// The identifier of an object of the catalogs; 0 is no object.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Oid(pub u32);

impl Oid {
    /// No object.
    pub const INVALID: Oid = Oid(0);
    /// The first identifier of an object a user makes.
    pub const FIRST_NORMAL: Oid = Oid(16384);

    /// Whether it names an object.
    pub fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl fmt::Debug for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A value that is not null. The type says which variant holds it: the scalars passed by value have their own and every
/// other type is its bytes, in the internal layout of the type without a length header.
#[derive(Clone, PartialEq)]
pub enum Datum {
    /// `boolean`.
    Bool(bool),
    /// `"char"`.
    Char(u8),
    /// `smallint`.
    Int2(i16),
    /// `integer`, `date` and the other types of four bytes with a sign.
    Int4(i32),
    /// `bigint`, `timestamp`, `timestamptz`, `time` and `money`.
    Int8(i64),
    /// `oid` and its aliases, `xid` and `cid`.
    Oid(Oid),
    /// `real`.
    Float4(f32),
    /// `double precision`.
    Float8(f64),
    /// Any other type.
    Bytes(Rc<[u8]>),
}

macro_rules! accessor {
    ($(#[$doc:meta])* $name:ident, $variant:ident, $type:ty) => {
        $(#[$doc])*
        pub fn $name(&self) -> SqlResult<$type> {
            match self {
                Datum::$variant(v) => Ok(*v),
                other => Err(other.mismatch(stringify!($variant))),
            }
        }
    };
}

impl Datum {
    /// A value of a type held as bytes.
    pub fn bytes(bytes: impl AsRef<[u8]>) -> Datum {
        Datum::Bytes(Rc::from(bytes.as_ref()))
    }

    /// A `text`.
    pub fn text(text: impl AsRef<str>) -> Datum {
        Datum::bytes(text.as_ref().as_bytes())
    }

    #[cold]
    fn mismatch(&self, wanted: &str) -> SqlError {
        SqlError::internal(format!("a value of kind {wanted} was expected, not {self:?}"))
    }

    accessor!(/// The boolean.
        as_bool, Bool, bool);
    accessor!(/// The byte of a `"char"`.
        as_char, Char, u8);
    accessor!(/// The two-byte integer.
        as_i16, Int2, i16);
    accessor!(/// The four-byte integer.
        as_i32, Int4, i32);
    accessor!(/// The eight-byte integer.
        as_i64, Int8, i64);
    accessor!(/// The identifier.
        as_oid, Oid, Oid);
    accessor!(/// The four-byte float.
        as_f32, Float4, f32);
    accessor!(/// The eight-byte float.
        as_f64, Float8, f64);

    /// The same bytes held as another type holds its values, which is what a `RelabelType` or a cast without a function makes
    /// of them. What is not a number of the same size stays as it is.
    #[must_use]
    pub fn held_as(self, storage: Storage) -> Datum {
        let four = match self {
            Datum::Int4(v) => v.cast_unsigned(),
            Datum::Oid(v) => v.0,
            Datum::Float4(v) => v.to_bits(),
            Datum::Int8(v) if storage == Storage::Float8 => {
                return Datum::Float8(f64::from_bits(v.cast_unsigned()));
            }
            Datum::Float8(v) if storage == Storage::Int8 => {
                return Datum::Int8(v.to_bits().cast_signed());
            }
            same => return same,
        };
        match storage {
            Storage::Int4 => Datum::Int4(four.cast_signed()),
            Storage::Oid => Datum::Oid(Oid(four)),
            Storage::Float4 => Datum::Float4(f32::from_bits(four)),
            _ => self,
        }
    }

    /// The bytes.
    pub fn as_bytes(&self) -> SqlResult<&[u8]> {
        match self {
            Datum::Bytes(b) => Ok(b),
            other => Err(other.mismatch("Bytes")),
        }
    }

    /// The bytes as text.
    pub fn as_str(&self) -> SqlResult<&str> {
        let bytes = self.as_bytes()?;
        std::str::from_utf8(bytes).map_err(|e| damaged(&bytes[e.valid_up_to()..]))
    }
}

/// The error of bytes that do not start with a character, with as many as the first one says that it has.
#[cold]
fn damaged(bytes: &[u8]) -> SqlError {
    let length = match bytes.first() {
        Some(0xc0..=0xdf) => 2,
        Some(0xe0..=0xef) => 3,
        Some(0xf0..=0xf7) => 4,
        _ => 1,
    };
    let shown: Vec<String> = bytes.iter().take(length).map(|b| format!("0x{b:02x}")).collect();
    let message = format!("invalid byte sequence for encoding \"UTF8\": {}", shown.join(" "));
    SqlError::new(crate::states::CHARACTER_NOT_IN_REPERTOIRE, message)
}

impl fmt::Debug for Datum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Datum::Bool(v) => write!(f, "{v}"),
            Datum::Char(v) => write!(f, "{:?}", *v as char),
            Datum::Int2(v) => write!(f, "{v}i2"),
            Datum::Int4(v) => write!(f, "{v}"),
            Datum::Int8(v) => write!(f, "{v}i8"),
            Datum::Oid(v) => write!(f, "oid {v}"),
            Datum::Float4(v) => write!(f, "{v:?}f4"),
            Datum::Float8(v) => write!(f, "{v:?}"),
            Datum::Bytes(v) => write!(f, "\"{}\"", v.escape_ascii()),
        }
    }
}

macro_rules! from {
    ($($type:ty => $variant:ident),*) => {
        $(impl From<$type> for Datum {
            fn from(v: $type) -> Datum {
                Datum::$variant(v)
            }
        })*
    };
}
from!(bool => Bool, u8 => Char, i16 => Int2, i32 => Int4, i64 => Int8, Oid => Oid, f32 => Float4, f64 => Float8, Rc<[u8]> => Bytes);

impl From<&str> for Datum {
    fn from(v: &str) -> Datum {
        Datum::text(v)
    }
}

impl From<String> for Datum {
    fn from(v: String) -> Datum {
        Datum::text(v)
    }
}

impl From<Vec<u8>> for Datum {
    fn from(v: Vec<u8>) -> Datum {
        Datum::Bytes(Rc::from(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_read_as_its_own_kind_only() {
        assert_eq!(Datum::from(7).as_i32().unwrap(), 7);
        assert_eq!(Datum::from(7).as_i64().unwrap_err().code, crate::states::INTERNAL_ERROR);
        assert_eq!(Datum::text("año").as_str().unwrap(), "año");
        for (bytes, shown) in [
            (&b"a\xff"[..], "0xff"),
            (b"caf\xc3", "0xc3"),
            (b"\xe2\x80", "0xe2 0x80"),
            (b"\xc3\0a", "0xc3 0x00"),
        ] {
            let e = Datum::bytes(bytes).as_str().unwrap_err();
            assert_eq!(e.code, crate::states::CHARACTER_NOT_IN_REPERTOIRE);
            assert_eq!(e.message, format!("invalid byte sequence for encoding \"UTF8\": {shown}"));
        }
    }

    #[test]
    fn an_integer_and_an_identifier_have_the_same_bytes() {
        let big = Datum::Oid(Oid(u32::MAX));
        assert_eq!(big.clone().held_as(Storage::Int4), Datum::Int4(-1));
        assert_eq!(Datum::Int4(-1).held_as(Storage::Oid), big);
        assert_eq!(Datum::Int4(3).held_as(Storage::Int4), Datum::Int4(3));
        assert_eq!(Datum::text("a").held_as(Storage::Bytes), Datum::text("a"));
    }

    #[test]
    fn a_number_and_a_float_of_its_size_have_the_same_bytes() {
        assert_eq!(Datum::Int4(1_065_353_216).held_as(Storage::Float4), Datum::Float4(1.0));
        assert_eq!(Datum::Float4(1.0).held_as(Storage::Oid), Datum::Oid(Oid(1_065_353_216)));
        let one = Datum::Int8(4_607_182_418_800_017_408);
        assert_eq!(one.clone().held_as(Storage::Float8), Datum::Float8(1.0));
        assert_eq!(Datum::Float8(1.0).held_as(Storage::Int8), one);
        assert_eq!(Datum::Int4(1).held_as(Storage::Int8), Datum::Int4(1));
    }

    #[test]
    fn a_value_takes_three_words() {
        assert_eq!(size_of::<Datum>(), 24);
        assert_eq!(size_of::<Option<Datum>>(), 24);
    }
}
