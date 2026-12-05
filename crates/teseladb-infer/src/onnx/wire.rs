// Origin: a05cfbcd1370608b809c5b84c44e3198d3369036458e0b5f297e76ceaf9c4e1b
//! The wire encoding of the format's files over borrowed bytes (026 FR-090, FR-130).
//!
//! A file is a sequence of fields, each a key (field number and wire type, as a variable-length integer) and its
//! value: a variable-length integer (type 0), eight bytes (type 1), a length followed by that many bytes (type 2) or
//! four bytes (type 5). Groups (types 3 and 4) are not in the format and are refused. Every read checks the bytes that
//! are left before it takes them, a length is compared with what is left before anything is reserved for it, and a
//! variable-length integer longer than ten bytes or that overflows 64 bits is refused. Nothing here panics on any
//! input.

use super::OnnxError;

/// The wire type of a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WireType {
    Varint,
    Fixed64,
    Len,
    Fixed32,
}

impl WireType {
    fn from_bits(bits: u8) -> Option<WireType> {
        match bits {
            0 => Some(WireType::Varint),
            1 => Some(WireType::Fixed64),
            2 => Some(WireType::Len),
            5 => Some(WireType::Fixed32),
            _ => None,
        }
    }
}

/// A field's value as it lies in the bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Value<'a> {
    Varint(u64),
    Fixed64([u8; 8]),
    Len(&'a [u8]),
    Fixed32([u8; 4]),
}

/// Most bytes of a variable-length integer: ten hold 64 bits.
const MAX_VARINT_LEN: usize = 10;

/// A reader of the fields of one message.
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pos >= self.data.len()
    }

    /// A variable-length integer.
    pub(crate) fn varint(&mut self) -> Result<u64, OnnxError> {
        let mut value = 0u64;
        for i in 0..MAX_VARINT_LEN {
            let byte = *self.data.get(self.pos).ok_or(OnnxError::Truncated)?;
            self.pos += 1;
            let low = u64::from(byte & 0x7f);
            // The tenth byte ends the integer and holds the single last bit of a 64-bit value.
            if i == MAX_VARINT_LEN - 1 {
                if byte & 0x80 != 0 {
                    return Err(OnnxError::VarintTooLong);
                }
                if low > 1 {
                    return Err(OnnxError::VarintOverflow);
                }
            }
            value |= low << (7 * i);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(OnnxError::VarintTooLong)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], OnnxError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or(OnnxError::Truncated)?;
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    /// The next field: its number and its value, or `None` at the end of the message.
    pub(crate) fn field(&mut self) -> Result<Option<(u32, Value<'a>)>, OnnxError> {
        if self.is_empty() {
            return Ok(None);
        }
        let key = self.varint()?;
        let wire = u8::try_from(key & 7).unwrap_or(u8::MAX);
        let number = u32::try_from(key >> 3).map_err(|_| OnnxError::BadFieldNumber)?;
        if number == 0 || number > (1 << 29) - 1 {
            return Err(OnnxError::BadFieldNumber);
        }
        let wire_type = WireType::from_bits(wire)
            .ok_or(OnnxError::BadWireType { field: number, wire_type: wire })?;
        let value = match wire_type {
            WireType::Varint => Value::Varint(self.varint()?),
            WireType::Fixed64 => {
                let mut b = [0u8; 8];
                b.copy_from_slice(self.take(8)?);
                Value::Fixed64(b)
            }
            WireType::Fixed32 => {
                let mut b = [0u8; 4];
                b.copy_from_slice(self.take(4)?);
                Value::Fixed32(b)
            }
            WireType::Len => {
                let len = self.varint()?;
                let left = self.data.len() - self.pos;
                let len = usize::try_from(len)
                    .ok()
                    .filter(|&l| l <= left)
                    .ok_or(OnnxError::LengthPastEnd { len, left })?;
                Value::Len(self.take(len)?)
            }
        };
        Ok(Some((number, value)))
    }
}

impl<'a> Value<'a> {
    fn wire_type(&self) -> u8 {
        match self {
            Value::Varint(_) => 0,
            Value::Fixed64(_) => 1,
            Value::Len(_) => 2,
            Value::Fixed32(_) => 5,
        }
    }

    fn mismatch(&self, field: u32) -> OnnxError {
        OnnxError::BadWireType { field, wire_type: self.wire_type() }
    }

    /// The value of an integer field (`int32`, `int64`, `uint64`, an enum or a bool), as its 64 bits.
    pub(crate) fn as_u64(&self, field: u32) -> Result<u64, OnnxError> {
        match self {
            Value::Varint(v) => Ok(*v),
            _ => Err(self.mismatch(field)),
        }
    }

    /// The value of an `int64` field.
    pub(crate) fn as_i64(&self, field: u32) -> Result<i64, OnnxError> {
        // Two's complement: a negative int64 is written as its 64 bits.
        self.as_u64(field).map(|v| v as i64)
    }

    /// The value of an `int32` field: a negative one is written sign-extended to 64 bits.
    pub(crate) fn as_i32(&self, field: u32) -> Result<i32, OnnxError> {
        let v = self.as_i64(field)?;
        i32::try_from(v).map_err(|_| OnnxError::IntOutOfRange { field })
    }

    /// The value of a `float` field.
    pub(crate) fn as_f32(&self, field: u32) -> Result<f32, OnnxError> {
        match self {
            Value::Fixed32(b) => Ok(f32::from_le_bytes(*b)),
            _ => Err(self.mismatch(field)),
        }
    }

    /// The bytes of a `bytes`, `string` or message field.
    pub(crate) fn as_bytes(&self, field: u32) -> Result<&'a [u8], OnnxError> {
        match self {
            Value::Len(b) => Ok(b),
            _ => Err(self.mismatch(field)),
        }
    }

    /// The text of a `string` field, which must be UTF-8.
    pub(crate) fn as_str(&self, field: u32) -> Result<&'a str, OnnxError> {
        std::str::from_utf8(self.as_bytes(field)?).map_err(|_| OnnxError::InvalidUtf8 { field })
    }
}

/// The elements of a repeated scalar field, packed (one length-delimited field) or not (one field each), as a parser
/// of the format accepts both.
pub(crate) enum Repeated<'a> {
    One(Value<'a>),
    Packed(&'a [u8]),
}

impl<'a> Repeated<'a> {
    pub(crate) fn of(value: Value<'a>) -> Repeated<'a> {
        match value {
            Value::Len(b) => Repeated::Packed(b),
            other => Repeated::One(other),
        }
    }

    /// Number of variable-length integers in the field, counted without decoding them: a byte without its top bit
    /// ends one. A packed field whose last integer has no end is refused.
    pub(crate) fn count_varints(&self) -> Result<usize, OnnxError> {
        match self {
            Repeated::One(_) => Ok(1),
            Repeated::Packed(b) => {
                if b.last().is_some_and(|&x| x & 0x80 != 0) {
                    return Err(OnnxError::Truncated);
                }
                Ok(b.iter().filter(|&&x| x & 0x80 == 0).count())
            }
        }
    }

    /// The integers of the field.
    pub(crate) fn varints(&self, field: u32, mut each: impl FnMut(u64)) -> Result<(), OnnxError> {
        match self {
            Repeated::One(v) => {
                each(v.as_u64(field)?);
                Ok(())
            }
            Repeated::Packed(b) => {
                let mut r = Reader::new(b);
                while !r.is_empty() {
                    each(r.varint()?);
                }
                Ok(())
            }
        }
    }

    /// Number of fixed-width elements of `width` bytes in the field.
    pub(crate) fn count_fixed(&self, field: u32, width: usize) -> Result<usize, OnnxError> {
        match self {
            Repeated::One(v) => match (v, width) {
                (Value::Fixed32(_), 4) | (Value::Fixed64(_), 8) => Ok(1),
                _ => Err(v.mismatch(field)),
            },
            Repeated::Packed(b) => {
                if b.len() % width != 0 {
                    return Err(OnnxError::Truncated);
                }
                Ok(b.len() / width)
            }
        }
    }

    /// The fixed-width elements of `width` bytes of the field, as their little-endian bytes.
    pub(crate) fn fixed(
        &self,
        field: u32,
        width: usize,
        mut each: impl FnMut(&[u8]),
    ) -> Result<(), OnnxError> {
        self.count_fixed(field, width)?;
        match self {
            Repeated::One(Value::Fixed32(b)) => each(b),
            Repeated::One(Value::Fixed64(b)) => each(b),
            Repeated::One(v) => return Err(v.mismatch(field)),
            Repeated::Packed(b) => b.chunks_exact(width).for_each(each),
        }
        Ok(())
    }
}

/// A writer of the wire encoding, for the tests: the executor reads files of the format and never writes one.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(crate) struct Writer {
    out: Vec<u8>,
}

#[cfg(test)]
impl Writer {
    pub(crate) fn new() -> Writer {
        Writer::default()
    }

    pub(crate) fn raw_varint(&mut self, mut v: u64) -> &mut Writer {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.out.push(byte);
                return self;
            }
            self.out.push(byte | 0x80);
        }
    }

    fn key(&mut self, field: u32, wire: u8) -> &mut Writer {
        self.raw_varint((u64::from(field) << 3) | u64::from(wire))
    }

    pub(crate) fn varint(&mut self, field: u32, v: u64) -> &mut Writer {
        self.key(field, 0).raw_varint(v)
    }

    pub(crate) fn int(&mut self, field: u32, v: i64) -> &mut Writer {
        self.varint(field, v as u64)
    }

    pub(crate) fn float(&mut self, field: u32, v: f32) -> &mut Writer {
        self.key(field, 5);
        self.out.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub(crate) fn bytes(&mut self, field: u32, b: &[u8]) -> &mut Writer {
        self.key(field, 2).raw_varint(b.len() as u64);
        self.out.extend_from_slice(b);
        self
    }

    pub(crate) fn string(&mut self, field: u32, s: &str) -> &mut Writer {
        self.bytes(field, s.as_bytes())
    }

    pub(crate) fn message(&mut self, field: u32, m: &Writer) -> &mut Writer {
        self.bytes(field, &m.out)
    }

    pub(crate) fn packed_ints(&mut self, field: u32, values: &[i64]) -> &mut Writer {
        let mut inner = Writer::new();
        for &v in values {
            inner.raw_varint(v as u64);
        }
        self.bytes(field, &inner.out)
    }

    pub(crate) fn packed_floats(&mut self, field: u32, values: &[f32]) -> &mut Writer {
        let b: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.bytes(field, &b)
    }

    pub(crate) fn packed_doubles(&mut self, field: u32, values: &[f64]) -> &mut Writer {
        let b: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.bytes(field, &b)
    }

    pub(crate) fn finish(&self) -> Vec<u8> {
        self.out.clone()
    }
}
