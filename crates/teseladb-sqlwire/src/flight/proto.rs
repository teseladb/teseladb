//! The binary encoding of Protocol Buffers, as far as the messages of Flight and Flight SQL use it (025 FR-076):
//! varints, 64-bit fields and length-delimited fields, written and read by hand. A field the reader does not know
//! is skipped, as the encoding asks, and every length is checked against the bytes, so damaged input gives an error.

use std::fmt;

/// The wire types.
const VARINT: u8 = 0;
const FIXED64: u8 = 1;
const LEN: u8 = 2;
const FIXED32: u8 = 5;
/// The most bytes of a varint.
const MAX_VARINT: usize = 10;

/// Why bytes are not a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError(pub &'static str);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid message: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}

/// Writes the fields of a message.
#[derive(Default)]
pub struct Writer {
    /// The bytes written.
    pub out: Vec<u8>,
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

impl Writer {
    fn tag(&mut self, field: u32, wire: u8) {
        varint(&mut self.out, (u64::from(field) << 3) | u64::from(wire));
    }

    /// An unsigned integer field; zero is the default and not written.
    pub fn uint(&mut self, field: u32, v: u64) -> &mut Self {
        if v != 0 {
            self.tag(field, VARINT);
            varint(&mut self.out, v);
        }
        self
    }

    /// A signed integer field of type `int64`/`int32`, two's complement as a varint.
    pub fn int(&mut self, field: u32, v: i64) -> &mut Self {
        self.uint(field, v.cast_unsigned())
    }

    /// A signed integer field written even when zero: an `optional` one that is set.
    pub fn present_int(&mut self, field: u32, v: i64) -> &mut Self {
        self.tag(field, VARINT);
        varint(&mut self.out, v.cast_unsigned());
        self
    }

    /// A `double` field written even when zero: an `optional` one that is set.
    pub fn present_double(&mut self, field: u32, v: f64) -> &mut Self {
        self.tag(field, FIXED64);
        self.out.extend_from_slice(&v.to_bits().to_le_bytes());
        self
    }

    /// A boolean field.
    pub fn bool(&mut self, field: u32, v: bool) -> &mut Self {
        self.uint(field, u64::from(v))
    }

    /// A bytes field; empty is the default and not written.
    pub fn bytes(&mut self, field: u32, v: &[u8]) -> &mut Self {
        if !v.is_empty() {
            self.present_bytes(field, v);
        }
        self
    }

    /// A bytes field written even when empty: an element of a repeated field, or an `optional` one that is set.
    pub fn present_bytes(&mut self, field: u32, v: &[u8]) -> &mut Self {
        self.tag(field, LEN);
        varint(&mut self.out, v.len() as u64);
        self.out.extend_from_slice(v);
        self
    }

    /// A repeated number, packed: its varints in one field, which is not written when there are none.
    pub fn packed_uints(&mut self, field: u32, values: impl Iterator<Item = u64>) -> &mut Self {
        let mut packed = Vec::new();
        for v in values {
            varint(&mut packed, v);
        }
        self.bytes(field, &packed)
    }

    /// A string field; empty is the default and not written.
    pub fn str(&mut self, field: u32, v: &str) -> &mut Self {
        self.bytes(field, v.as_bytes())
    }

    /// A message field, written even when empty because its presence means something.
    pub fn message(&mut self, field: u32, v: &[u8]) -> &mut Self {
        self.present_bytes(field, v)
    }
}

/// A field read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value<'a> {
    /// A varint.
    Varint(u64),
    /// Length-delimited bytes.
    Bytes(&'a [u8]),
    /// A fixed 64-bit or 32-bit value.
    Fixed(u64),
}

impl<'a> Value<'a> {
    /// The value as unsigned, if it is a varint.
    pub fn uint(self) -> Result<u64, DecodeError> {
        match self {
            Value::Varint(v) => Ok(v),
            _ => Err(DecodeError("a field of another wire type")),
        }
    }

    /// The value as signed (`int64`, `int32`).
    pub fn int(self) -> Result<i64, DecodeError> {
        self.uint().map(u64::cast_signed)
    }

    /// The value as bytes.
    pub fn bytes(self) -> Result<&'a [u8], DecodeError> {
        match self {
            Value::Bytes(b) => Ok(b),
            _ => Err(DecodeError("a field of another wire type")),
        }
    }

    /// The value as a UTF-8 string.
    pub fn str(self) -> Result<&'a str, DecodeError> {
        std::str::from_utf8(self.bytes()?).map_err(|_| DecodeError("a string that is not UTF-8"))
    }
}

/// The varints of a packed repeated field.
pub fn packed_varints(bytes: &[u8]) -> Result<Vec<u64>, DecodeError> {
    let mut r = Reader::new(bytes);
    let mut out = Vec::new();
    while !r.bytes.is_empty() {
        out.push(r.varint()?);
    }
    Ok(out)
}

/// The fields of a message, in their order.
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    /// A reader of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes }
    }

    fn varint(&mut self) -> Result<u64, DecodeError> {
        let mut v = 0u64;
        for (i, b) in self.bytes.iter().take(MAX_VARINT).enumerate() {
            v |= u64::from(b & 0x7f) << (7 * i);
            if b & 0x80 == 0 {
                self.bytes = &self.bytes[i + 1..];
                return Ok(v);
            }
        }
        Err(DecodeError("a varint that does not end"))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.bytes.len() < n {
            return Err(DecodeError("a field longer than its message"));
        }
        let (head, rest) = self.bytes.split_at(n);
        self.bytes = rest;
        Ok(head)
    }

    /// The next field and its number, or `None` at the end.
    pub fn next_field(&mut self) -> Result<Option<(u32, Value<'a>)>, DecodeError> {
        if self.bytes.is_empty() {
            return Ok(None);
        }
        let key = self.varint()?;
        let field = u32::try_from(key >> 3).map_err(|_| DecodeError("a field number"))?;
        if field == 0 {
            return Err(DecodeError("field number zero"));
        }
        let value = match (key & 7) as u8 {
            VARINT => Value::Varint(self.varint()?),
            FIXED64 => {
                Value::Fixed(u64::from_le_bytes(self.take(8)?.try_into().expect("eight bytes")))
            }
            FIXED32 => Value::Fixed(u64::from(u32::from_le_bytes(
                self.take(4)?.try_into().expect("four bytes"),
            ))),
            LEN => {
                let n = usize::try_from(self.varint()?).map_err(|_| DecodeError("a length"))?;
                Value::Bytes(self.take(n)?)
            }
            _ => return Err(DecodeError("a wire type of groups or unknown")),
        };
        Ok(Some((field, value)))
    }
}
