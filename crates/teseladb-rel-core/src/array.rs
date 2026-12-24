//! The layout of arrays, which the catalogs use too.
//!
//! `ndim(i32) · data offset(i32, 0 without nulls) · element type(u32) · lengths(i32 each) · lower bounds(i32 each) ·
//! [bitmap of values present] · elements`. The header is padded to 8 bytes. An element of fixed length is its bytes at its
//! alignment; one of variable length is its length (u32) and its bytes, at its alignment too.

use std::rc::Rc;

use crate::bytes::{ByteReader, pad};
use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::relation::{ElementLayout, Storage};
use crate::states;

/// The most dimensions an array has.
pub const MAX_DIMENSIONS: usize = 6;
/// The most elements an array has.
pub const MAX_ELEMENTS: usize = 0x3fff_ffff / 8;

/// An array taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Array {
    /// The type of its elements.
    pub element: Oid,
    /// The length of each dimension; none for an empty array.
    pub lengths: Vec<i32>,
    /// The lower bound of each dimension.
    pub lower: Vec<i32>,
    /// The elements, the last dimension running fastest.
    pub values: Vec<Option<Datum>>,
}

impl Array {
    /// An array of one dimension from 1.
    pub fn vector(element: Oid, values: Vec<Option<Datum>>) -> Array {
        let (lengths, lower) =
            if values.is_empty() { (vec![], vec![]) } else { (vec![values.len() as i32], vec![1]) };
        Array { element, lengths, lower, values }
    }

    /// The array as a value.
    pub fn to_datum(&self, layout: ElementLayout) -> SqlResult<Datum> {
        if self.values.len() > MAX_ELEMENTS {
            return Err(SqlError::new(
                states::PROGRAM_LIMIT_EXCEEDED,
                format!("array size exceeds the maximum allowed ({MAX_ELEMENTS})"),
            ));
        }
        let nulls = self.values.iter().any(Option::is_none);
        let mut out = Vec::with_capacity(16 + self.values.len() * 8);
        out.extend_from_slice(&(self.lengths.len() as i32).to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&self.element.0.to_le_bytes());
        for n in self.lengths.iter().chain(&self.lower) {
            out.extend_from_slice(&n.to_le_bytes());
        }
        if nulls {
            let mut bitmap = vec![0u8; self.values.len().div_ceil(8)];
            for (i, _) in self.values.iter().enumerate().filter(|(_, v)| v.is_some()) {
                bitmap[i / 8] |= 1 << (i % 8);
            }
            out.extend_from_slice(&bitmap);
        }
        pad(&mut out, 8);
        if nulls {
            let offset = out.len() as i32;
            out[4..8].copy_from_slice(&offset.to_le_bytes());
        }
        for value in self.values.iter().flatten() {
            layout.write(value, &mut out)?;
        }
        Ok(Datum::from(out))
    }

    /// Takes an array apart.
    pub fn from_datum(value: &Datum, layout: ElementLayout) -> SqlResult<Array> {
        let bytes = value.as_bytes()?;
        let mut r = ByteReader::new(bytes);
        let (dims, offset, element) = (r.i32()?, r.i32()?, Oid(r.u32()?));
        let dims = usize::try_from(dims)
            .ok()
            .filter(|d| *d <= MAX_DIMENSIONS)
            .ok_or_else(|| corrupted("dimensions"))?;
        let lengths = (0..dims).map(|_| r.i32()).collect::<SqlResult<Vec<_>>>()?;
        let lower = (0..dims).map(|_| r.i32()).collect::<SqlResult<Vec<_>>>()?;
        let count = count(&lengths)?;
        let bitmap = if offset != 0 { Some(r.take(count.div_ceil(8))?) } else { None };
        r.align(8);
        let mut values = Vec::with_capacity(count.min(bytes.len()));
        for i in 0..count {
            let present = bitmap.is_none_or(|b| b[i / 8] & (1 << (i % 8)) != 0);
            values.push(if present { Some(layout.read(&mut r)?) } else { None });
        }
        Ok(Array { element, lengths, lower, values })
    }
}

/// The number of elements of an array of these lengths.
pub fn count(lengths: &[i32]) -> SqlResult<usize> {
    if lengths.is_empty() {
        return Ok(0);
    }
    lengths
        .iter()
        .try_fold(1usize, |n, l| usize::try_from(*l).ok().and_then(|l| n.checked_mul(l)))
        .filter(|n| *n <= MAX_ELEMENTS)
        .ok_or_else(|| {
            SqlError::new(
                states::PROGRAM_LIMIT_EXCEEDED,
                format!("array size exceeds the maximum allowed ({MAX_ELEMENTS})"),
            )
        })
}

#[cold]
fn corrupted(what: &str) -> SqlError {
    SqlError::new(states::DATA_CORRUPTED, format!("invalid number of {what} in an array"))
}

impl ElementLayout {
    /// Appends a value at its alignment.
    pub fn write(self, value: &Datum, out: &mut Vec<u8>) -> SqlResult<()> {
        if self.length == -1 {
            pad(out, 4);
            let bytes = value.as_bytes()?;
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            pad(out, self.align as usize);
            out.extend_from_slice(bytes);
            return Ok(());
        }
        pad(out, self.align as usize);
        match value {
            Datum::Bool(v) => out.push(u8::from(*v)),
            Datum::Char(v) => out.push(*v),
            Datum::Int2(v) => out.extend_from_slice(&v.to_le_bytes()),
            Datum::Int4(v) => out.extend_from_slice(&v.to_le_bytes()),
            Datum::Int8(v) => out.extend_from_slice(&v.to_le_bytes()),
            Datum::Oid(v) => out.extend_from_slice(&v.0.to_le_bytes()),
            Datum::Float4(v) => out.extend_from_slice(&v.to_le_bytes()),
            Datum::Float8(v) => out.extend_from_slice(&v.to_le_bytes()),
            Datum::Bytes(v) if self.length == -2 => {
                out.extend_from_slice(v);
                out.push(0);
            }
            Datum::Bytes(v) => {
                // A `name` is held without its padding.
                let length = self.length as usize;
                out.extend_from_slice(&v[..v.len().min(length)]);
                out.resize(out.len() + length.saturating_sub(v.len()), 0);
            }
        }
        Ok(())
    }

    /// Reads the next value at its alignment.
    pub fn read(self, r: &mut ByteReader<'_>) -> SqlResult<Datum> {
        if self.length == -1 {
            r.align(4);
            let length = r.u32()? as usize;
            r.align(self.align as usize);
            return Ok(Datum::Bytes(Rc::from(r.take(length)?)));
        }
        r.align(self.align as usize);
        Ok(match self.storage {
            Storage::Bool => Datum::Bool(r.u8()? != 0),
            Storage::Char => Datum::Char(r.u8()?),
            Storage::Int2 => Datum::Int2(r.i16()?),
            Storage::Int4 => Datum::Int4(r.i32()?),
            Storage::Int8 => Datum::Int8(r.i64()?),
            Storage::Oid => Datum::Oid(Oid(r.u32()?)),
            Storage::Float4 => Datum::Float4(r.f32()?),
            Storage::Float8 => Datum::Float8(r.f64()?),
            Storage::Bytes if self.length == -2 => {
                let length =
                    r.rest().iter().position(|b| *b == 0).ok_or_else(|| corrupted("bytes"))?;
                let out = Datum::bytes(r.take(length)?);
                r.take(1)?;
                out
            }
            Storage::Name => {
                let bytes = r.take(self.length as usize)?;
                Datum::bytes(bytes.split(|b| *b == 0).next().unwrap_or(&[]))
            }
            Storage::Bytes => Datum::bytes(r.take(self.length as usize)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::pg_type;

    fn round(element: Oid, values: Vec<Option<Datum>>) {
        let layout = ElementLayout::builtin(element).unwrap();
        let array = Array::vector(element, values);
        assert_eq!(Array::from_datum(&array.to_datum(layout).unwrap(), layout).unwrap(), array);
    }

    #[test]
    fn arrays_come_back_as_they_were() {
        round(pg_type::INT4OID, vec![Some(1.into()), None, Some(3.into())]);
        round(pg_type::INT8OID, vec![Some(1i64.into())]);
        round(
            pg_type::TEXTOID,
            vec![Some("a".into()), Some("".into()), None, Some("largo".into())],
        );
        round(pg_type::NAMEOID, vec![Some("uno".into()), Some("dos".into())]);
        round(pg_type::BOOLOID, vec![]);
    }

    #[test]
    fn a_damaged_array_is_an_error() {
        let layout = ElementLayout::builtin(pg_type::INT4OID).unwrap();
        assert!(Array::from_datum(&Datum::bytes([9, 0, 0, 0]), layout).is_err());
        let mut bytes = 1i32.to_le_bytes().to_vec();
        bytes.extend([0; 8]);
        bytes.extend(i32::MAX.to_le_bytes());
        bytes.extend(1i32.to_le_bytes());
        assert!(Array::from_datum(&Datum::from(bytes), layout).is_err());
    }
}
