//! The bytes of a row (032, contracts/row-format.md), without the types of SQL, so that the store and the ranges read
//! them as the relational layer does.
//!
//! ```text
//! version and marks(u8) · transaction(varint) · row number(varint) · columns(varint)
//! [nulls: a bit for each column] · ends of the columns of variable length(u16 or u32)
//! columns of fixed length · columns of variable length
//! ```
//!
//! The two high bits of an end are the [`form`](crate::rel::row::Cell::Var) of its column. All numbers are little-endian.

use super::{put_varint, take_varint};

/// The first version of the format, with a bit that sets it apart from the values of the documents.
pub const VERSION: u8 = 0x11;
const NULLS: u8 = 0x40;
const WIDE: u8 = 0x80;
/// The bytes of variable length that ends of two bytes reach.
const NARROW: usize = 1 << 14;
/// The most bytes of variable length of a row.
pub const MAX_VARIABLE: usize = (1 << 30) - 1;

/// The bytes of a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One byte, 0 or 1.
    Bool,
    /// One byte.
    Char,
    /// Two bytes with a sign.
    Int2,
    /// Four bytes with a sign.
    Int4,
    /// Four bytes without a sign.
    Uint4,
    /// Eight bytes with a sign.
    Int8,
    /// Four bytes.
    Float4,
    /// Eight bytes.
    Float8,
    /// Some bytes, always as many.
    Fixed(u16),
    /// Bytes of any length.
    Var,
    /// A column of the primary key, which is not in the row.
    InKey,
}

impl Kind {
    /// Its bytes, when they are always as many.
    pub fn width(self) -> Option<usize> {
        match self {
            Kind::Bool | Kind::Char => Some(1),
            Kind::Int2 => Some(2),
            Kind::Int4 | Kind::Uint4 | Kind::Float4 => Some(4),
            Kind::Int8 | Kind::Float8 => Some(8),
            Kind::Fixed(n) => Some(usize::from(n)),
            Kind::Var => None,
            Kind::InKey => Some(0),
        }
    }
}

/// A column of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cell<'a> {
    /// It is null.
    Null,
    /// The row was written before the column came, or the column is in the key.
    Absent,
    /// Its bytes.
    Fixed(&'a [u8]),
    /// Its bytes and the form they are in, from 0 to 3, which is of who writes the row.
    Var(u8, &'a [u8]),
}

/// Who wrote a row, and which it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Head {
    /// The transaction.
    pub xid: u64,
    /// The number of the row.
    pub number: u64,
}

/// Writes a row. `None` when its columns do not match their kinds or it is too large.
pub fn write(head: Head, kinds: &[Kind], cells: &[Cell<'_>]) -> Option<Vec<u8>> {
    if kinds.len() != cells.len() {
        return None;
    }
    let variable: usize =
        cells.iter().map(|c| if let Cell::Var(_, b) = c { b.len() } else { 0 }).sum();
    if variable > MAX_VARIABLE {
        return None;
    }
    let nulls = cells.contains(&Cell::Null);
    let wide = variable >= NARROW;
    let mut out = Vec::with_capacity(16 + variable + cells.len() * 8);
    out.push(VERSION | if nulls { NULLS } else { 0 } | if wide { WIDE } else { 0 });
    put_varint(head.xid, &mut out);
    put_varint(head.number, &mut out);
    put_varint(cells.len() as u64, &mut out);
    if nulls {
        let at = out.len();
        out.resize(at + cells.len().div_ceil(8), 0);
        for (i, _) in cells.iter().enumerate().filter(|(_, c)| **c == Cell::Null) {
            out[at + i / 8] |= 1 << (i % 8);
        }
    }
    let mut end = 0;
    for cell in cells {
        let Cell::Var(form, bytes) = cell else { continue };
        end += bytes.len();
        if wide {
            out.extend_from_slice(&(end as u32 | u32::from(*form) << 30).to_le_bytes());
        } else {
            out.extend_from_slice(&(end as u16 | u16::from(*form) << 14).to_le_bytes());
        }
    }
    for (kind, cell) in kinds.iter().zip(cells) {
        match (kind.width(), cell) {
            (Some(width), Cell::Fixed(bytes)) if bytes.len() == width => {
                out.extend_from_slice(bytes);
            }
            (None, Cell::Var(form, _)) if *form < 4 => {}
            (_, Cell::Null) => {}
            (Some(0), Cell::Absent) => {}
            _ => return None,
        }
    }
    for cell in cells {
        if let Cell::Var(_, bytes) = cell {
            out.extend_from_slice(bytes);
        }
    }
    Some(out)
}

/// A row, open to read its columns.
#[derive(Clone, Copy, Debug)]
pub struct RowView<'a> {
    /// Who wrote it.
    pub head: Head,
    /// How many columns it has.
    pub columns: usize,
    nulls: Option<&'a [u8]>,
    wide: bool,
    body: &'a [u8],
}

impl<'a> RowView<'a> {
    /// Opens a row; `None` for bytes that are not one.
    pub fn open(mut bytes: &'a [u8]) -> Option<RowView<'a>> {
        let (first, rest) = bytes.split_first()?;
        if first & !(NULLS | WIDE) != VERSION {
            return None;
        }
        bytes = rest;
        let head = Head { xid: take_varint(&mut bytes)?, number: take_varint(&mut bytes)? };
        let columns = usize::try_from(take_varint(&mut bytes)?).ok().filter(|n| *n <= 1 << 16)?;
        let nulls = if first & NULLS != 0 {
            let (nulls, rest) = bytes.split_at_checked(columns.div_ceil(8))?;
            bytes = rest;
            Some(nulls)
        } else {
            None
        };
        Some(RowView { head, columns, nulls, wide: first & WIDE != 0, body: bytes })
    }

    fn is_null(&self, i: usize) -> bool {
        self.nulls.is_some_and(|n| n[i / 8] & 1 << (i % 8) != 0)
    }

    /// The columns of a row of a table whose columns are of these kinds. Those the row does not have are
    /// [`Cell::Absent`]. `None` when the bytes end before the columns do.
    pub fn cells(&self, kinds: &[Kind], out: &mut Vec<Cell<'a>>) -> Option<()> {
        out.clear();
        let push = |_, cell| {
            out.push(cell);
            Ok::<_, ()>(())
        };
        self.each(kinds, push).and_then(Result::ok)
    }

    /// Shows the same columns one by one, until something goes wrong with one.
    pub fn each<E>(
        &self,
        kinds: &[Kind],
        mut see: impl FnMut(usize, Cell<'a>) -> Result<(), E>,
    ) -> Option<Result<(), E>> {
        let mine = &kinds[..self.columns.min(kinds.len())];
        // A row can have more columns than a description read before they came: all are needed to place the rest.
        if self.columns > kinds.len() {
            return None;
        }
        let present = |i: usize| !self.is_null(i);
        let variable =
            mine.iter().enumerate().filter(|(i, k)| **k == Kind::Var && present(*i)).count();
        let width = if self.wide { 4 } else { 2 };
        let (ends, mut fixed) = self.body.split_at_checked(variable * width)?;
        let widths: usize = mine
            .iter()
            .enumerate()
            .filter(|(i, _)| present(*i))
            .filter_map(|(_, k)| k.width())
            .sum();
        let data = fixed.get(widths..)?;
        let mut ends = ends.chunks_exact(width);
        let mut start = 0;
        for (i, kind) in mine.iter().enumerate() {
            let cell = if !present(i) {
                Cell::Null
            } else {
                match kind.width() {
                    Some(0) => Cell::Absent,
                    Some(width) => {
                        let (bytes, rest) = fixed.split_at_checked(width)?;
                        fixed = rest;
                        Cell::Fixed(bytes)
                    }
                    None => {
                        let (end, form) = match *ends.next()? {
                            [a, b] => {
                                let n = u16::from_le_bytes([a, b]);
                                (usize::from(n & 0x3FFF), n >> 14)
                            }
                            [a, b, c, d] => {
                                let n = u32::from_le_bytes([a, b, c, d]);
                                ((n & 0x3FFF_FFFF) as usize, (n >> 30) as u16)
                            }
                            _ => return None,
                        };
                        let bytes = data.get(start..end)?;
                        start = end;
                        Cell::Var(form as u8, bytes)
                    }
                }
            };
            if let Err(e) = see(i, cell) {
                return Some(Err(e));
            }
        }
        for i in mine.len()..kinds.len() {
            if let Err(e) = see(i, Cell::Absent) {
                return Some(Err(e));
            }
        }
        Some(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [Kind; 6] =
        [Kind::Int4, Kind::Var, Kind::InKey, Kind::Bool, Kind::Var, Kind::Fixed(3)];

    fn round(cells: &[Cell<'_>]) {
        let head = Head { xid: 731, number: 1 << 40 };
        let bytes = write(head, &KINDS[..cells.len()], cells).unwrap();
        let row = RowView::open(&bytes).unwrap();
        assert_eq!((row.head, row.columns), (head, cells.len()));
        let mut out = Vec::new();
        row.cells(&KINDS, &mut out).unwrap();
        assert_eq!(&out[..cells.len()], cells);
        assert!(out[cells.len()..].iter().all(|c| *c == Cell::Absent));
        for cut in 0..bytes.len() {
            // No cut row is read past its end.
            if let Some(row) = RowView::open(&bytes[..cut]) {
                let _ = row.cells(&KINDS, &mut out);
            }
        }
    }

    #[test]
    fn rows_come_back() {
        let four = 7i32.to_le_bytes();
        let large = vec![b'x'; 70_000];
        round(&[]);
        round(&[Cell::Fixed(&four), Cell::Var(0, b"hola")]);
        round(&[
            Cell::Fixed(&four),
            Cell::Var(2, &large),
            Cell::Absent,
            Cell::Fixed(&[1]),
            Cell::Var(3, b""),
            Cell::Fixed(b"abc"),
        ]);
        round(&[
            Cell::Null,
            Cell::Null,
            Cell::Absent,
            Cell::Null,
            Cell::Var(1, b"z"),
            Cell::Fixed(b"abc"),
        ]);
    }

    #[test]
    fn a_row_that_does_not_match_is_refused() {
        let head = Head::default();
        assert!(write(head, &KINDS, &[]).is_none());
        assert!(write(head, &[Kind::Int4], &[Cell::Fixed(&[1])]).is_none());
        assert!(write(head, &[Kind::Var], &[Cell::Var(4, b"")]).is_none());
        assert!(RowView::open(&[1, 2, 3]).is_none());
        let bytes = write(head, &[Kind::Bool, Kind::Bool], &[Cell::Fixed(&[1]); 2]).unwrap();
        assert!(RowView::open(&bytes).unwrap().cells(&[Kind::Bool], &mut Vec::new()).is_none());
    }
}
