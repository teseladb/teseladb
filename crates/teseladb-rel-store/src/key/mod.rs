//! The columns of a key: each value becomes bytes that sort as the comparison function of its class of operators does
//! (FR-003). A comparison without an encoding, such as one a user wrote, keeps the bytes of the value and its order is
//! worked out when it is read ([`KeyColumn::ordered`]).

pub mod builtin;
pub mod resolve;
mod scalar;
mod shown;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_keys::rel::order::{
    END, NULL_FIRST, NULL_LAST, VALUE, invert, put_bytes, put_float, put_int, put_uint, take_bytes,
    take_int, take_uint,
};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::ids::pg_enum;
use teseladb_rel_core::record;
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlError, SqlResult, states};

pub use resolve::{
    codec, compare_function, default_class, default_compare, orders_by_bytes, support_function,
};

/// The kind of encoding of a value.
#[derive(Clone, Debug, PartialEq)]
pub enum Codec {
    /// Numbers with a sign of any width.
    Int,
    /// `bigint` read without a sign.
    Uint,
    /// `boolean`, `"char"` and identifiers.
    Small,
    /// Floats.
    Float,
    /// `numeric`.
    Numeric,
    /// Bytes as they are.
    Bytes,
    /// Text without the spaces at its end, by its bytes.
    Trimmed,
    /// Text of a collation.
    Text {
        /// The collation.
        collation: Oid,
        /// Whether the spaces at the end do not count.
        trim: bool,
        /// Whether two different texts are never equal.
        deterministic: bool,
    },
    /// Always this number of bytes.
    Raw(u16),
    /// `interval`.
    Interval,
    /// `time with time zone`.
    TimeTz,
    /// `inet` and `cidr`.
    Network,
    /// `bit` and `varbit`.
    Bits,
    /// `tid`.
    Tid,
    /// `oidvector`.
    OidVector,
    /// An enumeration.
    Enum,
    /// An array of these elements.
    Array(Rc<Codec>, ElementLayout),
    /// A row, whose columns say how they are encoded.
    Record,
    /// A range of these values.
    Range(Rc<Codec>, ElementLayout),
    /// Bytes without order: this function has it.
    Compared(Oid),
}

/// A column of a key.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyColumn {
    /// How its values are encoded.
    pub codec: Codec,
    /// Its type.
    pub type_oid: Oid,
    /// The collation it is compared with.
    pub collation: Oid,
    /// The comparison function of its class.
    pub compare: Oid,
    /// Whether its order is turned.
    pub descending: bool,
    /// Whether its nulls come first.
    pub nulls_first: bool,
    /// How `Datum` holds its values.
    pub storage: Storage,
}

#[cold]
pub(crate) fn corrupted(what: &str) -> SqlError {
    SqlError::new(states::DATA_CORRUPTED, format!("{what} is damaged"))
}

impl KeyColumn {
    /// Whether the bytes of the key give the order.
    pub fn ordered(&self) -> bool {
        self.codec.ordered()
    }

    /// Whether the value comes back from the key as it was.
    pub fn reversible(&self) -> bool {
        self.codec.reversible()
    }

    /// Whether values of another type, the right side of an operator, are encoded as those of the column.
    pub fn takes(&self, subtype: Oid) -> bool {
        !subtype.is_valid()
            || subtype == self.type_oid
            || resolve::same_order(self.type_oid, subtype)
    }

    /// Appends a value, or a null.
    pub fn encode(
        &self,
        s: &mut Session,
        value: Option<&Datum>,
        out: &mut Vec<u8>,
    ) -> SqlResult<()> {
        let Some(value) = value else {
            out.push(self.null());
            return Ok(());
        };
        out.push(VALUE);
        let from = out.len();
        self.codec.encode(s, value, out)?;
        if self.descending {
            invert(out, from);
        }
        Ok(())
    }

    /// What a null of the column is.
    pub fn null(&self) -> u8 {
        if self.nulls_first { NULL_FIRST } else { NULL_LAST }
    }

    /// Reads the next value and moves `bytes` past it. Only for a column whose values come back ([`Self::reversible`]).
    pub fn decode(&self, bytes: &mut &[u8]) -> SqlResult<Option<Datum>> {
        let (first, rest) = bytes.split_first().ok_or_else(|| corrupted("a key"))?;
        *bytes = rest;
        if *first != VALUE {
            return Ok(None);
        }
        if !self.descending {
            return self.codec.decode(bytes, self.storage);
        }
        let turned: Vec<u8> = bytes.iter().map(|b| !b).collect();
        let mut left = turned.as_slice();
        let value = self.codec.decode(&mut left, self.storage)?;
        *bytes = &bytes[bytes.len() - left.len()..];
        Ok(value)
    }
}

impl Codec {
    /// Whether the bytes give the order.
    pub fn ordered(&self) -> bool {
        match self {
            Codec::Compared(_) => false,
            Codec::Array(element, _) | Codec::Range(element, _) => element.ordered(),
            _ => true,
        }
    }

    /// Whether the value comes back from its bytes as it was.
    pub fn reversible(&self) -> bool {
        match self {
            Codec::Int | Codec::Uint | Codec::Small | Codec::Bytes | Codec::Raw(_) => true,
            Codec::TimeTz | Codec::Tid | Codec::Enum => true,
            Codec::Text { trim, deterministic, .. } => !trim && *deterministic,
            _ => false,
        }
    }

    /// Appends the bytes of a value.
    pub fn encode(&self, s: &mut Session, value: &Datum, out: &mut Vec<u8>) -> SqlResult<()> {
        match self {
            Codec::Int => put_int(
                match value {
                    Datum::Int2(n) => i64::from(*n),
                    Datum::Int4(n) => i64::from(*n),
                    other => other.as_i64()?,
                },
                out,
            ),
            Codec::Uint => put_uint(value.as_i64()? as u64, out),
            Codec::Small => put_uint(
                match value {
                    Datum::Bool(b) => u64::from(*b),
                    Datum::Char(c) => u64::from(*c),
                    other => u64::from(other.as_oid()?.0),
                },
                out,
            ),
            Codec::Float => put_float(
                match value {
                    Datum::Float4(n) => f64::from(*n),
                    other => other.as_f64()?,
                },
                out,
            ),
            Codec::Numeric => scalar::put_numeric(value.as_bytes()?, out)?,
            Codec::Bytes => put_bytes(value.as_bytes()?, out),
            Codec::Trimmed => put_bytes(scalar::trimmed(value.as_bytes()?), out),
            Codec::Text { collation, trim, deterministic } => {
                let bytes = value.as_bytes()?;
                let bytes = if *trim { scalar::trimmed(bytes) } else { bytes };
                put_text(s, *collation, *deterministic, bytes, out)?;
            }
            Codec::Raw(length) => {
                let bytes = value.as_bytes()?;
                if bytes.len() != usize::from(*length) {
                    return Err(corrupted("a value of fixed length"));
                }
                out.extend_from_slice(bytes);
            }
            Codec::Interval => scalar::put_interval(value.as_bytes()?, out)?,
            Codec::TimeTz => scalar::put_timetz(value.as_bytes()?, out)?,
            Codec::Network => scalar::put_network(value.as_bytes()?, out)?,
            Codec::Bits => scalar::put_bits(value.as_bytes()?, out)?,
            Codec::Tid => scalar::put_tid(value.as_bytes()?, out)?,
            Codec::OidVector => {
                let oids = teseladb_rel_core::session::oid_vector(value.as_bytes()?)?;
                put_uint(oids.len() as u64, out);
                oids.iter().for_each(|o| put_uint(u64::from(o.0), out));
            }
            Codec::Enum => {
                let oid = value.as_oid()?;
                let row = s.need(CacheId::Enumoid, &[oid.into()])?;
                put_float(f64::from(row.need(pg_enum::ENUMSORTORDER)?.as_f32()?), out);
                out.extend_from_slice(&oid.0.to_be_bytes());
            }
            Codec::Array(element, layout) => put_array(s, element, *layout, value, out)?,
            Codec::Record => put_record(s, value, out)?,
            Codec::Range(element, layout) => put_range(s, element, *layout, value, out)?,
            Codec::Compared(_) => put_bytes(&image(value), out),
        }
        Ok(())
    }

    /// Reads a value back.
    fn decode(&self, bytes: &mut &[u8], storage: Storage) -> SqlResult<Option<Datum>> {
        let cut = || corrupted("a key");
        Ok(Some(match self {
            Codec::Int => {
                let n = take_int(bytes).ok_or_else(cut)?;
                match storage {
                    Storage::Int2 => Datum::Int2(n as i16),
                    Storage::Int4 => Datum::Int4(n as i32),
                    _ => Datum::Int8(n),
                }
            }
            Codec::Uint => Datum::Int8(take_uint(bytes).ok_or_else(cut)? as i64),
            Codec::Small => {
                let n = take_uint(bytes).ok_or_else(cut)?;
                match storage {
                    Storage::Bool => Datum::Bool(n != 0),
                    Storage::Char => Datum::Char(n as u8),
                    _ => Datum::Oid(Oid(n as u32)),
                }
            }
            Codec::Bytes => Datum::from(take_bytes(bytes).ok_or_else(cut)?),
            Codec::Text { .. } => {
                let (mark, rest) = bytes.split_first().ok_or_else(cut)?;
                *bytes = rest;
                let first = take_bytes(bytes).ok_or_else(cut)?;
                match *mark {
                    TEXT_BYTES => Datum::from(first),
                    _ => Datum::from(take_bytes(bytes).ok_or_else(cut)?),
                }
            }
            Codec::Raw(_) | Codec::TimeTz | Codec::Tid | Codec::Enum => {
                return scalar::take(self, bytes).map(Some);
            }
            _ => {
                return Err(SqlError::internal("a key that does not keep its value was read back"));
            }
        }))
    }
}

/// Before a text whose bytes are its order.
const TEXT_BYTES: u8 = 0;
/// Before the key of a text in its collation, with the text after it.
const TEXT_KEY: u8 = 1;

fn put_text(
    s: &mut Session,
    collation: Oid,
    deterministic: bool,
    bytes: &[u8],
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    let key = if resolve::orders_by_bytes(collation) {
        SortKey::Bytes
    } else {
        let text = std::str::from_utf8(bytes).map_err(|_| corrupted("a text"))?;
        let SortKeys(sort_key) = *s.slot::<SortKeys>();
        sort_key(s, collation, text)?
    };
    match key {
        SortKey::Bytes => {
            out.push(TEXT_BYTES);
            put_bytes(bytes, out);
        }
        SortKey::Key(key) => {
            out.push(TEXT_KEY);
            put_bytes(&key, out);
            // Two texts that a collation does not tell apart are the same value only when it says so. The text of the
            // others is with the entry.
            put_bytes(if deterministic { bytes } else { &[] }, out);
        }
    }
    Ok(())
}

fn put_array(
    s: &mut Session,
    element: &Codec,
    layout: ElementLayout,
    value: &Datum,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    let array = Array::from_datum(value, layout)?;
    for value in &array.values {
        match value {
            Some(value) => {
                out.push(VALUE);
                element.encode(s, value, out)?;
            }
            None => out.push(NULL_LAST),
        }
    }
    out.push(END);
    put_uint(array.lengths.len() as u64, out);
    array.lengths.iter().chain(&array.lower).for_each(|n| put_int(i64::from(*n), out));
    Ok(())
}

fn put_record(s: &mut Session, value: &Datum, out: &mut Vec<u8>) -> SqlResult<()> {
    s.check_stack()?;
    let (desc, row) = record::deform(s, value)?;
    for (attribute, value) in desc.attributes.iter().zip(&row.0).filter(|(a, _)| !a.dropped) {
        match value {
            Some(value) => {
                out.push(VALUE);
                let codec = resolve::default_codec(s, attribute.type_oid, attribute.collation)?;
                codec.encode(s, value, out)?;
            }
            None => out.push(NULL_LAST),
        }
    }
    out.push(END);
    Ok(())
}

/// The marks of a range, in its last byte.
mod range_flag {
    pub const EMPTY: u8 = 0x01;
    pub const LOWER_INCLUSIVE: u8 = 0x02;
    pub const UPPER_INCLUSIVE: u8 = 0x04;
    pub const LOWER_INFINITE: u8 = 0x08;
    pub const UPPER_INFINITE: u8 = 0x10;
}

fn put_range(
    s: &mut Session,
    element: &Codec,
    layout: ElementLayout,
    value: &Datum,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    use range_flag as f;
    let bytes = value.as_bytes()?;
    let flags = *bytes.last().ok_or_else(|| corrupted("a range"))?;
    if flags & f::EMPTY != 0 {
        out.push(END);
        return Ok(());
    }
    out.push(VALUE);
    let mut r = ByteReader::new(&bytes[..bytes.len() - 1]);
    r.u32()?;
    // A lower bound that takes its value is below one that does not, and an upper bound the other way round.
    let bounds = [
        (f::LOWER_INFINITE, NULL_FIRST, u8::from(flags & f::LOWER_INCLUSIVE == 0)),
        (f::UPPER_INFINITE, NULL_LAST, u8::from(flags & f::UPPER_INCLUSIVE != 0)),
    ];
    for (infinite, beyond, side) in bounds {
        if flags & infinite != 0 {
            out.push(beyond);
            continue;
        }
        out.push(VALUE);
        element.encode(s, &layout.read(&mut r)?, out)?;
        out.push(side);
    }
    Ok(())
}

/// The bytes of a value of any type, which tell it from another.
pub fn image(value: &Datum) -> Vec<u8> {
    match value {
        Datum::Bool(v) => vec![u8::from(*v)],
        Datum::Char(v) => vec![*v],
        Datum::Int2(v) => v.to_le_bytes().to_vec(),
        Datum::Int4(v) => v.to_le_bytes().to_vec(),
        Datum::Int8(v) => v.to_le_bytes().to_vec(),
        Datum::Oid(v) => v.0.to_le_bytes().to_vec(),
        Datum::Float4(v) => v.to_le_bytes().to_vec(),
        Datum::Float8(v) => v.to_le_bytes().to_vec(),
        Datum::Bytes(v) => v.to_vec(),
    }
}
