//! The binary layout of the metadata of the exchange format (FlatBuffers), written and read by hand for the few
//! tables the format has (025 FR-074): no generated code and no third-party crate.
//!
//! A buffer starts with an unsigned offset to its root table. A table starts with a signed offset back to its
//! vtable, which lists where each field is in the table (0 for a field left at its default). An offset to another
//! object (table, vector or string) is unsigned and counts from where the offset itself is, so the object is always
//! after it. Vectors and strings start with their length; a string ends with a zero byte.
//!
//! The writer builds a tree of [`Node`]s and lays it out front to back: each object is written before the objects
//! it refers to, and their offsets are filled in once those are placed. The reader checks every position and length
//! against the buffer, so damaged bytes give an error and never a read outside it.

use crate::error::ArrowError;

/// A value of a field of a table.
#[derive(Debug)]
pub(crate) enum Field {
    /// A byte, or a boolean.
    U8(u8),
    /// A 16-bit integer.
    I16(i16),
    /// A 32-bit integer.
    I32(i32),
    /// A 64-bit integer.
    I64(i64),
    /// An offset to another object.
    Ref(Node),
}

/// An object of the buffer.
#[derive(Debug)]
pub(crate) enum Node {
    /// A table: each field with its slot.
    Table(Vec<(u16, Field)>),
    /// A vector of offsets to objects.
    Vector(Vec<Node>),
    /// A vector of 64-bit integers.
    I64s(Vec<i64>),
    /// A vector of 32-bit integers.
    I32s(Vec<i32>),
    /// A vector of structs of 16 bytes: two 64-bit integers each (field nodes and buffers of a batch).
    Pairs(Vec<(i64, i64)>),
    /// A string.
    Str(String),
}

struct Writer {
    out: Vec<u8>,
}

impl Writer {
    fn pad_to(&mut self, align: usize) {
        while !self.out.len().is_multiple_of(align) {
            self.out.push(0);
        }
    }

    fn patch(&mut self, at: usize, target: usize) {
        let delta = u32::try_from(target - at).expect("a buffer of the format fits 32-bit offsets");
        self.out[at..at + 4].copy_from_slice(&delta.to_le_bytes());
    }

    /// Writes an object and gives where it starts.
    fn node(&mut self, node: Node) -> usize {
        match node {
            Node::Str(s) => {
                self.pad_to(4);
                let at = self.out.len();
                let len = u32::try_from(s.len()).expect("a string of the format fits 32 bits");
                self.out.extend_from_slice(&len.to_le_bytes());
                self.out.extend_from_slice(s.as_bytes());
                self.out.push(0);
                at
            }
            Node::I64s(values) => {
                // The length goes 4 bytes before an 8-aligned start of the elements.
                self.pad_to(8);
                self.out.extend_from_slice(&[0; 4]);
                let at = self.out.len();
                let len = u32::try_from(values.len()).expect("a vector of the format fits 32 bits");
                self.out.extend_from_slice(&len.to_le_bytes());
                for v in values {
                    self.out.extend_from_slice(&v.to_le_bytes());
                }
                at
            }
            Node::I32s(values) => {
                self.pad_to(4);
                let at = self.out.len();
                let len = u32::try_from(values.len()).expect("a vector of the format fits 32 bits");
                self.out.extend_from_slice(&len.to_le_bytes());
                for v in values {
                    self.out.extend_from_slice(&v.to_le_bytes());
                }
                at
            }
            Node::Pairs(pairs) => {
                self.pad_to(8);
                self.out.extend_from_slice(&[0; 4]);
                let at = self.out.len();
                let len = u32::try_from(pairs.len()).expect("a vector of the format fits 32 bits");
                self.out.extend_from_slice(&len.to_le_bytes());
                for (a, b) in pairs {
                    self.out.extend_from_slice(&a.to_le_bytes());
                    self.out.extend_from_slice(&b.to_le_bytes());
                }
                at
            }
            Node::Vector(items) => {
                self.pad_to(4);
                let at = self.out.len();
                let len = u32::try_from(items.len()).expect("a vector of the format fits 32 bits");
                self.out.extend_from_slice(&len.to_le_bytes());
                let slots: Vec<usize> = items
                    .iter()
                    .map(|_| {
                        let slot = self.out.len();
                        self.out.extend_from_slice(&[0; 4]);
                        slot
                    })
                    .collect();
                for (slot, item) in slots.into_iter().zip(items) {
                    let target = self.node(item);
                    self.patch(slot, target);
                }
                at
            }
            Node::Table(fields) => self.table(fields),
        }
    }

    fn table(&mut self, mut fields: Vec<(u16, Field)>) -> usize {
        // Wider fields first, so that each is aligned with the least padding.
        fields.sort_by_key(|(_, f)| std::cmp::Reverse(width(f)));
        let slots = fields.iter().map(|(s, _)| usize::from(*s) + 1).max().unwrap_or(0);
        // The vtable, then the table aligned to 8: its fields' places are known once the table's start is.
        self.pad_to(2);
        let vtable = self.out.len();
        self.out.resize(vtable + 4 + 2 * slots, 0);
        // The table's 4-byte back offset sits 4 bytes before an 8-aligned position for its first wide field.
        while !(self.out.len() + 4).is_multiple_of(8) {
            self.out.push(0);
        }
        let start = self.out.len();
        let back = i32::try_from(start - vtable).expect("a vtable is near its table");
        self.out.extend_from_slice(&back.to_le_bytes());
        let mut refs = Vec::new();
        for (slot, field) in fields {
            let w = width(&field);
            self.pad_to(w);
            let at = self.out.len();
            let place = u16::try_from(at - start).expect("a table of the format is small");
            let entry = vtable + 4 + 2 * usize::from(slot);
            self.out[entry..entry + 2].copy_from_slice(&place.to_le_bytes());
            match field {
                Field::U8(v) => self.out.push(v),
                Field::I16(v) => self.out.extend_from_slice(&v.to_le_bytes()),
                Field::I32(v) => self.out.extend_from_slice(&v.to_le_bytes()),
                Field::I64(v) => self.out.extend_from_slice(&v.to_le_bytes()),
                Field::Ref(node) => {
                    self.out.extend_from_slice(&[0; 4]);
                    refs.push((at, node));
                }
            }
        }
        let size = u16::try_from(self.out.len() - start).expect("a table of the format is small");
        let vt_size = u16::try_from(4 + 2 * slots).expect("a vtable of the format is small");
        self.out[vtable..vtable + 2].copy_from_slice(&vt_size.to_le_bytes());
        self.out[vtable + 2..vtable + 4].copy_from_slice(&size.to_le_bytes());
        for (at, node) in refs {
            let target = self.node(node);
            self.patch(at, target);
        }
        start
    }
}

fn width(field: &Field) -> usize {
    match field {
        Field::U8(_) => 1,
        Field::I16(_) => 2,
        Field::I32(_) | Field::Ref(_) => 4,
        Field::I64(_) => 8,
    }
}

/// The buffer of a root table, its length a multiple of 8.
pub(crate) fn finish(root: Node) -> Vec<u8> {
    let mut w = Writer { out: vec![0; 4] };
    let target = w.node(root);
    w.patch(0, target);
    w.pad_to(8);
    w.out
}

fn damaged(what: &str) -> ArrowError {
    ArrowError::IpcError(format!("damaged metadata of the exchange format: {what}"))
}

/// A table of a buffer being read.
#[derive(Clone, Copy)]
pub(crate) struct Table<'a> {
    buf: &'a [u8],
    at: usize,
    vtable: usize,
    vt_size: usize,
}

fn read<const N: usize>(buf: &[u8], at: usize) -> Result<[u8; N], ArrowError> {
    at.checked_add(N)
        .and_then(|end| buf.get(at..end))
        .map(|b| b.try_into().expect("a slice of N bytes"))
        .ok_or_else(|| damaged("a position outside the buffer"))
}

fn u32_at(buf: &[u8], at: usize) -> Result<usize, ArrowError> {
    Ok(u32::from_le_bytes(read::<4>(buf, at)?) as usize)
}

/// The root table of a buffer.
pub(crate) fn root(buf: &[u8]) -> Result<Table<'_>, ArrowError> {
    Table::at(buf, u32_at(buf, 0)?)
}

impl<'a> Table<'a> {
    fn at(buf: &'a [u8], at: usize) -> Result<Table<'a>, ArrowError> {
        let back = i32::from_le_bytes(read::<4>(buf, at)?);
        let vtable = i64::try_from(at)
            .ok()
            .and_then(|a| a.checked_sub(i64::from(back)))
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| damaged("a vtable outside the buffer"))?;
        let vt_size = usize::from(u16::from_le_bytes(read::<2>(buf, vtable)?));
        if vt_size < 4 || vt_size % 2 != 0 || vtable + vt_size > buf.len() {
            return Err(damaged("a vtable of a wrong size"));
        }
        Ok(Table { buf, at, vtable, vt_size })
    }

    /// Where the field of `slot` is, or `None` when it is left at its default.
    fn field(&self, slot: u16) -> Result<Option<usize>, ArrowError> {
        let entry = 4 + 2 * usize::from(slot);
        if entry + 2 > self.vt_size {
            return Ok(None);
        }
        let place = usize::from(u16::from_le_bytes(read::<2>(self.buf, self.vtable + entry)?));
        Ok((place != 0).then_some(self.at + place))
    }

    /// A byte field, or its default.
    pub(crate) fn u8(&self, slot: u16, default: u8) -> Result<u8, ArrowError> {
        self.field(slot)?.map_or(Ok(default), |at| Ok(read::<1>(self.buf, at)?[0]))
    }

    /// A boolean field, or its default.
    pub(crate) fn bool(&self, slot: u16, default: bool) -> Result<bool, ArrowError> {
        Ok(self.u8(slot, u8::from(default))? != 0)
    }

    /// A 16-bit field, or its default.
    pub(crate) fn i16(&self, slot: u16, default: i16) -> Result<i16, ArrowError> {
        self.field(slot)?.map_or(Ok(default), |at| Ok(i16::from_le_bytes(read(self.buf, at)?)))
    }

    /// A 32-bit field, or its default.
    pub(crate) fn i32(&self, slot: u16, default: i32) -> Result<i32, ArrowError> {
        self.field(slot)?.map_or(Ok(default), |at| Ok(i32::from_le_bytes(read(self.buf, at)?)))
    }

    /// A 64-bit field, or its default.
    pub(crate) fn i64(&self, slot: u16, default: i64) -> Result<i64, ArrowError> {
        self.field(slot)?.map_or(Ok(default), |at| Ok(i64::from_le_bytes(read(self.buf, at)?)))
    }

    fn target(&self, slot: u16) -> Result<Option<usize>, ArrowError> {
        match self.field(slot)? {
            None => Ok(None),
            Some(at) => {
                at.checked_add(u32_at(self.buf, at)?).map(Some).ok_or_else(|| damaged("an offset"))
            }
        }
    }

    /// A table field.
    pub(crate) fn table(&self, slot: u16) -> Result<Option<Table<'a>>, ArrowError> {
        self.target(slot)?.map(|at| Table::at(self.buf, at)).transpose()
    }

    /// A string field.
    pub(crate) fn str(&self, slot: u16) -> Result<Option<&'a str>, ArrowError> {
        let Some(at) = self.target(slot)? else {
            return Ok(None);
        };
        let len = u32_at(self.buf, at)?;
        let bytes = (at + 4).checked_add(len).and_then(|end| self.buf.get(at + 4..end));
        let bytes = bytes.ok_or_else(|| damaged("a string outside the buffer"))?;
        std::str::from_utf8(bytes).map(Some).map_err(|_| damaged("a string that is not UTF-8"))
    }

    fn vector(&self, slot: u16, element: usize) -> Result<Option<(usize, usize)>, ArrowError> {
        let Some(at) = self.target(slot)? else {
            return Ok(None);
        };
        let len = u32_at(self.buf, at)?;
        let end = len.checked_mul(element).and_then(|n| n.checked_add(at + 4));
        if end.is_none_or(|e| e > self.buf.len()) {
            return Err(damaged("a vector outside the buffer"));
        }
        Ok(Some((at + 4, len)))
    }

    /// A vector of tables.
    pub(crate) fn tables(&self, slot: u16) -> Result<Vec<Table<'a>>, ArrowError> {
        let Some((start, len)) = self.vector(slot, 4)? else {
            return Ok(Vec::new());
        };
        (0..len)
            .map(|i| {
                let at = start + 4 * i;
                Table::at(self.buf, at + u32_at(self.buf, at)?)
            })
            .collect()
    }

    /// A vector of 64-bit integers.
    pub(crate) fn i64s(&self, slot: u16) -> Result<Vec<i64>, ArrowError> {
        let Some((start, len)) = self.vector(slot, 8)? else {
            return Ok(Vec::new());
        };
        (0..len).map(|i| Ok(i64::from_le_bytes(read(self.buf, start + 8 * i)?))).collect()
    }

    /// A vector of 32-bit integers.
    pub(crate) fn i32s(&self, slot: u16) -> Result<Vec<i32>, ArrowError> {
        let Some((start, len)) = self.vector(slot, 4)? else {
            return Ok(Vec::new());
        };
        (0..len).map(|i| Ok(i32::from_le_bytes(read(self.buf, start + 4 * i)?))).collect()
    }

    /// A vector of structs of two 64-bit integers.
    pub(crate) fn pairs(&self, slot: u16) -> Result<Vec<(i64, i64)>, ArrowError> {
        let Some((start, len)) = self.vector(slot, 16)? else {
            return Ok(Vec::new());
        };
        (0..len)
            .map(|i| {
                let at = start + 16 * i;
                Ok((
                    i64::from_le_bytes(read(self.buf, at)?),
                    i64::from_le_bytes(read(self.buf, at + 8)?),
                ))
            })
            .collect()
    }
}
