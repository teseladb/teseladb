//! The column block of a data block of rows of SQL (032 FR-013): each column with its type, in the buffers a vectorized
//! scan reads as they are. The bytes of a row do not say the types of its columns, so the writer asks [`RowKinds`].
//!
//! ```text
//! rows   := 0(u8) · 1(u8) · count(u32) · database(u32) · table(u32) · part(u32) · columns(u32)
//!           kind(u8 · u16)* · end(u32)*               the end of each section, from the first one on
//!           names · keys · column*
//! names  := name(16 bytes)*                           the write that left each row
//! keys   := end(u32)* · bytes                         what the key of each row has after its part
//! column := marks(u8) · [nulls] · [absents] · values  marks bit 0: nulls; bit 1: absents; bit 2: forms
//! values := value*                                    of the width of its kind, zeros where there is none
//!         | end(u32)* · [form(u8)*] · bytes           of any length
//! ```
//!
//! All numbers are little-endian. `nulls` and `absents` have a bit for each row; a row is absent from a column that came
//! after it, whose value then is that of the description of the table. A column of the key has no values: they are in the
//! key. The block starts with a zero, which no column block of documents does as it has a document.

use std::ops::Range;

use teseladb_keys::rel::row::{Cell, Kind, RowView};
use teseladb_keys::rel::{PART_LEN, TableSpace, split};

/// Bytes of the name of a write, which a stored row has before its columns.
pub const NAME: usize = 16;
const MARK: [u8; 2] = [0, 1];
const HEAD: usize = 2 + 5 * 4;
const KIND: usize = 3;
const NULLS: u8 = 1;
const ABSENTS: u8 = 2;
const FORMS: u8 = 4;

/// Who knows the columns of the tables: the node, from their catalog. A column is never taken out of the description of a
/// storage nor changes its kind there: new ones go at the end.
pub trait RowKinds: std::fmt::Debug + Send + Sync {
    /// The kinds of the columns of the rows of a part of a table; `None` when it is not known or it has no rows.
    fn kinds(&self, table: TableSpace, part: u32) -> Option<Vec<Kind>>;
}

/// Whether the payload of a column block is one of rows.
pub(crate) fn is_rows(payload: &[u8]) -> bool {
    payload.first() == Some(&MARK[0])
}

fn put(out: &mut Vec<u8>, n: usize) {
    // A block, and a run of them, is far shorter than 4 GiB.
    out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
}

fn word(bytes: &[u8], i: usize) -> Option<usize> {
    let b = bytes.get(i * 4..)?.first_chunk::<4>()?;
    Some(u32::from_le_bytes(*b) as usize)
}

fn code(kind: Kind) -> [u8; KIND] {
    let (code, width) = match kind {
        Kind::Bool => (0, 0),
        Kind::Char => (1, 0),
        Kind::Int2 => (2, 0),
        Kind::Int4 => (3, 0),
        Kind::Uint4 => (4, 0),
        Kind::Int8 => (5, 0),
        Kind::Float4 => (6, 0),
        Kind::Float8 => (7, 0),
        Kind::Fixed(n) => (8, n),
        Kind::Var => (9, 0),
        Kind::InKey => (10, 0),
    };
    let [low, high] = width.to_le_bytes();
    [code, low, high]
}

fn kind(bytes: &[u8]) -> Option<Kind> {
    let [code, low, high] = *bytes.first_chunk::<KIND>()?;
    Some(match code {
        0 => Kind::Bool,
        1 => Kind::Char,
        2 => Kind::Int2,
        3 => Kind::Int4,
        4 => Kind::Uint4,
        5 => Kind::Int8,
        6 => Kind::Float4,
        7 => Kind::Float8,
        8 => Kind::Fixed(u16::from_le_bytes([low, high])),
        9 => Kind::Var,
        10 => Kind::InKey,
        _ => return None,
    })
}

/// Bits that are written only when one of them is set.
#[derive(Clone, Debug, Default)]
struct Bits {
    bytes: Vec<u8>,
    any: bool,
}

impl Bits {
    fn push(&mut self, at: usize, on: bool) {
        if at.is_multiple_of(8) {
            self.bytes.push(0);
        }
        if let Some(last) = self.bytes.last_mut().filter(|_| on) {
            *last |= 1 << (at % 8);
            self.any = true;
        }
    }
}

/// A column while it is written.
#[derive(Clone, Debug, Default)]
struct Filling {
    nulls: Bits,
    absents: Bits,
    ends: Vec<u32>,
    forms: Vec<u8>,
    bytes: Vec<u8>,
}

impl Filling {
    fn push(&mut self, at: usize, kind: Kind, cell: Cell<'_>) {
        self.nulls.push(at, cell == Cell::Null);
        self.absents.push(at, cell == Cell::Absent && kind != Kind::InKey);
        let (form, bytes) = match cell {
            Cell::Fixed(bytes) => (0, bytes),
            Cell::Var(form, bytes) => (form, bytes),
            Cell::Null | Cell::Absent => (0, &[][..]),
        };
        self.bytes.extend_from_slice(bytes);
        match kind.width() {
            Some(width) => self.bytes.resize((at + 1) * width, 0),
            None => {
                self.ends.push(self.bytes.len() as u32);
                self.forms.push(form);
            }
        }
    }

    fn write(&self, kind: Kind, out: &mut Vec<u8>) {
        let forms = self.forms.iter().any(|f| *f != 0);
        let marks = [(self.nulls.any, NULLS), (self.absents.any, ABSENTS), (forms, FORMS)];
        out.push(marks.iter().filter(|(on, _)| *on).fold(0, |all, (_, bit)| all | bit));
        for bits in [&self.nulls, &self.absents].into_iter().filter(|b| b.any) {
            out.extend_from_slice(&bits.bytes);
        }
        if kind == Kind::Var {
            self.ends.iter().for_each(|end| out.extend_from_slice(&end.to_le_bytes()));
            if forms {
                out.extend_from_slice(&self.forms);
            }
        }
        out.extend_from_slice(&self.bytes);
    }
}

/// Builds the block of some rows of a part of a table.
#[derive(Clone, Debug)]
pub struct RowsBuilder {
    table: TableSpace,
    part: u32,
    kinds: Vec<Kind>,
    rows: usize,
    names: Vec<u8>,
    key_ends: Vec<u32>,
    keys: Vec<u8>,
    columns: Vec<Filling>,
}

impl RowsBuilder {
    /// A block without rows for those of a part, whose columns are of these kinds.
    #[must_use]
    pub fn new(table: TableSpace, part: u32, kinds: Vec<Kind>) -> RowsBuilder {
        let columns = vec![Filling::default(); kinds.len()];
        let (names, key_ends, keys) = Default::default();
        RowsBuilder { table, part, kinds, rows: 0, names, key_ends, keys, columns }
    }

    /// Adds a row by its key and its value, the name of its write and its bytes. `false`, and the block is of no use, when
    /// it is not a row of the part or it has columns nobody told of.
    pub fn add(&mut self, key: &[u8], value: &[u8]) -> bool {
        let Some((name, row)) = value.split_at_checked(NAME) else { return false };
        let Some((_, _, suffix)) =
            split(key).filter(|(table, part, _)| *table == self.table && *part == self.part)
        else {
            return false;
        };
        let mut cells = Vec::with_capacity(self.kinds.len());
        if RowView::open(row).and_then(|r| r.cells(&self.kinds, &mut cells)).is_none() {
            return false;
        }
        self.push(name, suffix, &cells);
        true
    }

    fn push(&mut self, name: &[u8], suffix: &[u8], cells: &[Cell<'_>]) {
        self.names.extend_from_slice(name);
        self.keys.extend_from_slice(suffix);
        self.key_ends.push(self.keys.len() as u32);
        for ((column, kind), cell) in self.columns.iter_mut().zip(&self.kinds).zip(cells) {
            column.push(self.rows, *kind, *cell);
        }
        self.rows += 1;
    }

    /// How many rows it has.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// The payload of the block; `None` without rows.
    #[must_use]
    pub fn finish(&self) -> Option<Vec<u8>> {
        if self.rows == 0 {
            return None;
        }
        let mut out = MARK.to_vec();
        put(&mut out, self.rows);
        out.extend_from_slice(&self.table.database.to_le_bytes());
        out.extend_from_slice(&self.table.table.to_le_bytes());
        out.extend_from_slice(&self.part.to_le_bytes());
        put(&mut out, self.kinds.len());
        self.kinds.iter().for_each(|k| out.extend_from_slice(&code(*k)));
        let mut end = out.len();
        out.resize(end + (self.columns.len() + 2) * 4, 0);
        let mut close = |out: &mut Vec<u8>| {
            let len = (out.len() as u32).to_le_bytes();
            out[end..end + 4].copy_from_slice(&len);
            end += 4;
        };
        out.extend_from_slice(&self.names);
        close(&mut out);
        self.key_ends.iter().for_each(|end| out.extend_from_slice(&end.to_le_bytes()));
        out.extend_from_slice(&self.keys);
        close(&mut out);
        for (column, kind) in self.columns.iter().zip(&self.kinds) {
            column.write(*kind, &mut out);
            close(&mut out);
        }
        Some(out)
    }
}

/// Bytes of any length, each one's end after the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Texts<'a> {
    /// The ends, four bytes each.
    pub ends: &'a [u8],
    /// The bytes.
    pub bytes: &'a [u8],
}

impl<'a> Texts<'a> {
    fn cut(section: &'a [u8], rows: usize, between: usize) -> Option<(Texts<'a>, &'a [u8])> {
        let (ends, rest) = section.split_at_checked(rows * 4)?;
        let (forms, bytes) = rest.split_at_checked(between)?;
        let mut last = 0;
        for i in 0..rows {
            let end = word(ends, i)?;
            if end < last {
                return None;
            }
            last = end;
        }
        (last == bytes.len()).then_some((Texts { ends, bytes }, forms))
    }

    /// The bytes of a row of the block.
    fn at(&self, i: usize) -> &'a [u8] {
        let start = i.checked_sub(1).and_then(|before| word(self.ends, before)).unwrap_or(0);
        let end = word(self.ends, i).unwrap_or(start);
        self.bytes.get(start..end).unwrap_or_default()
    }
}

/// The values of a column, for all the rows of its block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Values<'a> {
    /// As many bytes for each row as its kind has.
    Fixed(&'a [u8]),
    /// Bytes of any length, and the form each one is in, when there is one that is not in the first.
    Var(Texts<'a>, Option<&'a [u8]>),
    /// They are in the key.
    InKey,
}

/// A column. Its buffers are those of the whole block, whose row `rows.start` is the first one of the batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedColumn<'a> {
    /// What its values are.
    pub kind: Kind,
    /// The rows of the block the batch has.
    pub rows: Range<usize>,
    /// A bit for each row that is null; `None` when none is.
    pub nulls: Option<&'a [u8]>,
    /// A bit for each row written before the column came; `None` when none was.
    pub absents: Option<&'a [u8]>,
    /// The values.
    pub values: Values<'a>,
}

fn bit(bits: Option<&[u8]>, i: usize) -> bool {
    bits.and_then(|b| b.get(i / 8)).is_some_and(|b| b & 1 << (i % 8) != 0)
}

impl<'a> TypedColumn<'a> {
    fn open(kind: Kind, section: &'a [u8], rows: usize) -> Option<TypedColumn<'a>> {
        let (marks, mut rest) = section.split_first()?;
        if marks & !(NULLS | ABSENTS | FORMS) != 0 {
            return None;
        }
        let mut bits = |on: u8| {
            if marks & on == 0 {
                return Some(None);
            }
            let (bits, after) = rest.split_at_checked(rows.div_ceil(8))?;
            rest = after;
            Some(Some(bits))
        };
        let (nulls, absents) = (bits(NULLS)?, bits(ABSENTS)?);
        let values = match (kind, kind.width()) {
            (Kind::InKey, _) if rest.is_empty() => Values::InKey,
            (Kind::InKey, _) => return None,
            (_, Some(width)) if width * rows == rest.len() => Values::Fixed(rest),
            (_, Some(_)) => return None,
            (_, None) => {
                let has_forms = marks & FORMS != 0;
                let (texts, forms) = Texts::cut(rest, rows, if has_forms { rows } else { 0 })?;
                Values::Var(texts, has_forms.then_some(forms))
            }
        };
        Some(TypedColumn { kind, rows: 0..rows, nulls, absents, values })
    }

    /// The value of a row of the batch.
    #[must_use]
    pub fn cell(&self, row: usize) -> Cell<'a> {
        let i = self.rows.start + row;
        if bit(self.nulls, i) {
            return Cell::Null;
        }
        if bit(self.absents, i) {
            return Cell::Absent;
        }
        match self.values {
            Values::InKey => Cell::Absent,
            Values::Fixed(bytes) => {
                let width = self.kind.width().unwrap_or(0);
                Cell::Fixed(bytes.get(i * width..(i + 1) * width).unwrap_or_default())
            }
            Values::Var(texts, forms) => {
                Cell::Var(forms.and_then(|f| f.get(i)).copied().unwrap_or(0), texts.at(i))
            }
        }
    }
}

/// A block of rows, or some that follow one another in it, open to read its columns.
#[derive(Clone, Debug)]
pub struct RowsView<'a> {
    /// The table.
    pub table: TableSpace,
    /// The part its rows are in.
    pub part: u32,
    bytes: &'a [u8],
    kinds: &'a [u8],
    ends: &'a [u8],
    count: usize,
    rows: Range<usize>,
}

impl<'a> RowsView<'a> {
    /// Opens a block and checks all of it; `None` for bytes that are not one.
    #[must_use]
    pub fn parse(bytes: &'a [u8]) -> Option<RowsView<'a>> {
        let view = RowsView::checked(bytes)?;
        if view.section(0)?.len() != view.count * NAME {
            return None;
        }
        Texts::cut(view.section(1)?, view.count, 0)?;
        (0..view.columns()).try_for_each(|i| view.column(i).map(drop))?;
        // Nothing is left after its last section.
        let last = word(view.ends, view.columns() + 1)?;
        (last == bytes.len()).then_some(view)
    }

    /// Opens a block that was checked before.
    #[must_use]
    pub fn checked(bytes: &'a [u8]) -> Option<RowsView<'a>> {
        let head = bytes.get(..HEAD).filter(|h| h[..2] == MARK)?;
        let field = |i: usize| word(&head[2..], i);
        let (count, columns) = (field(0).filter(|n| *n > 0)?, field(4)?);
        let table = TableSpace { database: field(1)? as u32, table: field(2)? as u32 };
        let (kinds, rest) = bytes[HEAD..].split_at_checked(columns.checked_mul(KIND)?)?;
        let ends = rest.get(..(columns + 2).checked_mul(4)?)?;
        let part = field(3)? as u32;
        Some(RowsView { table, part, bytes, kinds, ends, count, rows: 0..count })
    }

    fn section(&self, i: usize) -> Option<&'a [u8]> {
        let start = match i.checked_sub(1) {
            Some(before) => word(self.ends, before)?,
            None => HEAD + self.kinds.len() + self.ends.len(),
        };
        self.bytes.get(start..word(self.ends, i)?)
    }

    /// The same block with some of its rows alone.
    #[must_use]
    pub fn of(self, rows: Range<usize>) -> RowsView<'a> {
        let start = (self.rows.start + rows.start).min(self.rows.end);
        let end = (self.rows.start + rows.end).clamp(start, self.rows.end);
        RowsView { rows: start..end, ..self }
    }

    /// How many rows it has.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows.len()
    }

    /// How many columns were known when it was written. A table with more has given them since.
    #[must_use]
    pub fn columns(&self) -> usize {
        self.kinds.len() / KIND
    }

    /// A column, from 0; `None` when the block does not have it.
    #[must_use]
    pub fn column(&self, i: usize) -> Option<TypedColumn<'a>> {
        let kind = kind(self.kinds.get(i * KIND..)?)?;
        let column = TypedColumn::open(kind, self.section(i + 2)?, self.count)?;
        Some(TypedColumn { rows: self.rows.clone(), ..column })
    }

    /// The name of the write that left a row.
    #[must_use]
    pub fn name(&self, row: usize) -> Option<&'a [u8; NAME]> {
        self.section(0)?.get((self.rows.start + row) * NAME..)?.first_chunk()
    }

    /// What the key of a row has after its part.
    #[must_use]
    pub fn suffix(&self, row: usize) -> &'a [u8] {
        let section = self.section(1).unwrap_or_default();
        let (ends, bytes) = section.split_at_checked(self.count * 4).unwrap_or_default();
        Texts { ends, bytes }.at(self.rows.start + row)
    }

    /// The key of a row.
    #[must_use]
    pub fn key(&self, row: usize) -> Vec<u8> {
        let suffix = self.suffix(row);
        let mut key = self.table.part(self.part);
        debug_assert_eq!(key.len(), PART_LEN);
        key.extend_from_slice(suffix);
        key
    }
}

/// Joins the blocks of data blocks that follow one another, in their order.
#[derive(Debug)]
pub(crate) struct RowsRun {
    /// A run of one block is that block, byte for byte.
    first: Vec<u8>,
    blocks: usize,
    rows: usize,
    joined: Option<RowsBuilder>,
}

fn builder_of(view: &RowsView<'_>) -> Option<RowsBuilder> {
    let kinds =
        view.kinds.as_chunks::<KIND>().0.iter().map(|k| kind(k)).collect::<Option<Vec<Kind>>>()?;
    let mut builder = RowsBuilder::new(view.table, view.part, kinds);
    append(&mut builder, view)?;
    Some(builder)
}

fn append(to: &mut RowsBuilder, view: &RowsView<'_>) -> Option<()> {
    let columns = (0..view.columns()).map(|i| view.column(i)).collect::<Option<Vec<_>>>()?;
    let mut cells = Vec::with_capacity(columns.len());
    for row in 0..view.rows() {
        cells.clear();
        cells.extend(columns.iter().map(|c| c.cell(row)));
        to.push(view.name(row)?, view.suffix(row), &cells);
    }
    Some(())
}

impl RowsRun {
    /// A run that starts with a block.
    pub(crate) fn new(first: Vec<u8>, rows: usize) -> RowsRun {
        RowsRun { first, blocks: 1, rows, joined: None }
    }

    pub(crate) fn blocks(&self) -> usize {
        self.blocks
    }

    /// Puts a block after the others; whether it joined: it does while there is room and it is of the same table with
    /// the same columns.
    pub(crate) fn push(&mut self, block: &[u8]) -> bool {
        if self.rows >= teseladb_keys::columns::RUN_DOCS {
            return false;
        }
        let (Some(first), Some(next)) = (RowsView::checked(&self.first), RowsView::checked(block))
        else {
            return false;
        };
        if (first.table, first.part, first.kinds) != (next.table, next.part, next.kinds) {
            return false;
        }
        let mut joined = match self.joined.take() {
            Some(joined) => joined,
            None => match builder_of(&first) {
                Some(joined) => joined,
                None => return false,
            },
        };
        let done = append(&mut joined, &next).is_some();
        self.joined = Some(joined);
        if done {
            self.blocks += 1;
            self.rows += next.rows();
        }
        done
    }

    /// The column block of the run.
    pub(crate) fn finish(self) -> Vec<u8> {
        self.joined.and_then(|j| j.finish()).unwrap_or(self.first)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
