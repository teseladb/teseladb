//! Rows as bytes (FR-001, FR-002, FR-010; contracts/row-format.md): which columns a table stores and how, and the way
//! from the values of a row to its bytes and back.

pub mod compress;
pub mod pglz;
#[cfg(test)]
mod tests;

use teseladb_keys::rel::row::{self, Cell, Head, Kind, RowView};
use teseladb_keys::rel::{put_varint, take_varint};
use teseladb_rel_core::ids::{pg_attribute, pg_type};
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{CacheId, Datum, Oid, Relation, Row, Session, SqlError, SqlResult, states};

use crate::key::{corrupted, image};
use compress::Method;

/// The forms of a column of variable length.
const PLAIN: u8 = 0;
const COMPRESSED: u8 = 1;
const EXTERNAL: u8 = 2;

/// The bytes a row aims at: above them its largest columns are compressed.
pub const TARGET: usize = 2008;
/// A column with no more bytes is left as it is.
const SMALL: usize = 24;
/// A column with more bytes, once compressed, goes to keys of its own.
pub const INLINE: usize = 64 << 10;

/// How a column is stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    /// Its bytes in the row.
    pub kind: Kind,
    /// How `Datum` holds it.
    pub storage: Storage,
    /// `attstorage`: `p` never moved, `e` never compressed, `m` compressed after the others, `x` both.
    pub strategy: u8,
    /// How it is compressed.
    pub method: Method,
    /// Whether it was dropped: it is written as a null.
    pub dropped: bool,
    /// What the rows written before the column came have.
    pub missing: Option<Datum>,
}

/// How the rows of a table are stored.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowFormat {
    /// The columns, in the order of `attnum`.
    pub columns: Vec<Column>,
    /// Whether every value stays in the row, as in the entry of an index.
    pub whole: bool,
    kinds: Vec<Kind>,
}

/// A value kept apart from its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct External {
    /// Its number in the table.
    pub number: u64,
    /// The bytes kept.
    pub size: usize,
    /// Whether they are compressed.
    pub compressed: bool,
}

impl External {
    fn write(self) -> Vec<u8> {
        let mut out = vec![u8::from(self.compressed)];
        put_varint(self.number, &mut out);
        put_varint(self.size as u64, &mut out);
        out
    }

    fn read(bytes: &[u8]) -> SqlResult<External> {
        let bad = || corrupted("a reference to a large value");
        let (first, mut rest) = bytes.split_first().ok_or_else(bad)?;
        let number = take_varint(&mut rest).ok_or_else(bad)?;
        let size = take_varint(&mut rest).ok_or_else(bad)? as usize;
        Ok(External { number, size, compressed: *first == 1 })
    }
}

/// The bytes of a row and the values that go apart from it.
#[derive(Clone, Debug, Default)]
pub struct Encoded {
    /// The row.
    pub bytes: Vec<u8>,
    /// The number and the bytes of each value apart.
    pub external: Vec<(u64, Vec<u8>)>,
}

/// Where the values apart come from.
pub type Fetch<'a> = &'a mut dyn FnMut(&mut Session, External) -> SqlResult<Vec<u8>>;
/// Where the number of a value apart comes from.
pub type Number<'a> = &'a mut dyn FnMut(&mut Session) -> SqlResult<u64>;

/// A column on its way to the row.
enum Piece {
    Null,
    Absent,
    Fixed(Vec<u8>),
    Var(u8, Vec<u8>),
}

fn kind_of(storage: Storage, length: i16) -> Kind {
    match storage {
        Storage::Bool => Kind::Bool,
        Storage::Char => Kind::Char,
        Storage::Int2 => Kind::Int2,
        Storage::Int4 => Kind::Int4,
        Storage::Oid => Kind::Uint4,
        Storage::Int8 => Kind::Int8,
        Storage::Float4 => Kind::Float4,
        Storage::Float8 => Kind::Float8,
        // A name is held without the zeros that fill it.
        Storage::Name => Kind::Var,
        Storage::Bytes => u16::try_from(length).map_or(Kind::Var, Kind::Fixed),
    }
}

/// A value of fixed length from its bytes, which are as many as its kind says.
fn fixed(storage: Storage, bytes: &[u8]) -> SqlResult<Datum> {
    let bad = || corrupted("a row");
    macro_rules! number {
        ($type:ty) => {
            <$type>::from_le_bytes(bytes.try_into().map_err(|_| bad())?)
        };
    }
    Ok(match storage {
        Storage::Bool => Datum::Bool(number!(u8) != 0),
        Storage::Char => Datum::Char(number!(u8)),
        Storage::Int2 => Datum::Int2(number!(i16)),
        Storage::Int4 => Datum::Int4(number!(i32)),
        Storage::Int8 => Datum::Int8(number!(i64)),
        Storage::Oid => Datum::Oid(Oid(number!(u32))),
        Storage::Float4 => Datum::Float4(number!(f32)),
        Storage::Float8 => Datum::Float8(number!(f64)),
        Storage::Name | Storage::Bytes => Datum::bytes(bytes),
    })
}

impl Column {
    /// A column of a type without anything of its own.
    pub fn of(layout: ElementLayout) -> Column {
        Column {
            kind: kind_of(layout.storage, layout.length),
            storage: layout.storage,
            strategy: if layout.length == -1 {
                pg_type::TYPSTORAGE_EXTENDED
            } else {
                pg_type::TYPSTORAGE_PLAIN
            },
            method: Method::Lz4,
            dropped: false,
            missing: None,
        }
    }

    /// A value from the bytes it has in a row when it is whole there.
    pub fn plain(&self, bytes: &[u8]) -> SqlResult<Datum> {
        if self.kind == Kind::Var { Ok(Datum::bytes(bytes)) } else { fixed(self.storage, bytes) }
    }

    /// The value of a cell. One that is absent is of a row written before the column came.
    pub fn value(
        &self,
        s: &mut Session,
        cell: Cell<'_>,
        fetch: Fetch<'_>,
    ) -> SqlResult<Option<Datum>> {
        Ok(match cell {
            Cell::Null => None,
            Cell::Absent => self.missing.clone(),
            Cell::Fixed(bytes) => Some(fixed(self.storage, bytes)?),
            Cell::Var(PLAIN, bytes) => Some(Datum::bytes(bytes)),
            Cell::Var(COMPRESSED, bytes) => Some(compress::decompress(bytes)?.into()),
            Cell::Var(EXTERNAL, bytes) => {
                let external = External::read(bytes)?;
                let stored = fetch(s, external)?;
                if stored.len() != external.size {
                    return Err(corrupted("a large value"));
                }
                Some(if external.compressed {
                    compress::decompress(&stored)?.into()
                } else {
                    stored.into()
                })
            }
            Cell::Var(..) => return Err(corrupted("a row")),
        })
    }
}

impl RowFormat {
    /// The format of some columns.
    pub fn new(columns: Vec<Column>) -> RowFormat {
        let kinds = columns.iter().map(|c| c.kind).collect();
        RowFormat { columns, whole: false, kinds }
    }

    /// The format of the rows of a relation. `in_key` are the columns whose value the key of the row gives back.
    pub fn of(s: &mut Session, rel: &Relation, in_key: &[i16]) -> SqlResult<RowFormat> {
        let default = s.guc.get("default_toast_compression").map(str::to_owned);
        let mut columns = Vec::with_capacity(rel.desc.len());
        for (attribute, number) in rel.desc.attributes.iter().zip(1i16..) {
            let row = s.lookup(CacheId::Attnum, &[rel.oid.into(), number.into()])?;
            let (mut strategy, mut compression) = (None, 0);
            if let Some(row) = &row {
                strategy = row.get(pg_attribute::ATTSTORAGE).map(Datum::as_char).transpose()?;
                let method = row.get(pg_attribute::ATTCOMPRESSION);
                compression = method.map(Datum::as_char).transpose()?.unwrap_or(0);
            }
            let layout = if attribute.type_oid.is_valid() {
                s.type_info(attribute.type_oid)?.layout
            } else {
                // Its type may be gone: what is left of it is in the row of the column.
                let row = row.ok_or_else(|| {
                    SqlError::internal(format!("column {number} of {} has no row", rel.name))
                })?;
                ElementLayout::of(
                    Oid::INVALID,
                    row.need(pg_attribute::ATTLEN)?.as_i16()?,
                    row.bool(pg_attribute::ATTBYVAL)?,
                    row.char(pg_attribute::ATTALIGN)?,
                )
            };
            let plain = Column::of(layout);
            columns.push(Column {
                kind: if in_key.contains(&number) { Kind::InKey } else { plain.kind },
                strategy: strategy.unwrap_or(plain.strategy),
                method: Method::of(compression, default.as_deref()),
                dropped: attribute.dropped,
                missing: attribute.missing.clone(),
                ..plain
            });
        }
        Ok(RowFormat::new(columns))
    }

    /// The kinds of the columns.
    pub fn kinds(&self) -> &[Kind] {
        &self.kinds
    }

    /// The bytes of a row.
    pub fn encode(
        &self,
        s: &mut Session,
        head: Head,
        row: &Row,
        number: Number<'_>,
    ) -> SqlResult<Encoded> {
        let mut pieces = Vec::with_capacity(self.columns.len());
        for (i, column) in self.columns.iter().enumerate() {
            let value = row.0.get(i).and_then(Option::as_ref).filter(|_| !column.dropped);
            pieces.push(match (value, column.kind) {
                (_, Kind::InKey) => Piece::Absent,
                (None, _) => Piece::Null,
                (Some(value), Kind::Var) => Piece::Var(PLAIN, value.as_bytes()?.to_vec()),
                (Some(value), _) => Piece::Fixed(image(value)),
            });
        }
        self.shrink(&mut pieces);
        let mut out = Encoded::default();
        for (piece, column) in pieces.iter_mut().zip(&self.columns) {
            let Piece::Var(form, bytes) = piece else { continue };
            if self.whole || bytes.len() <= INLINE || column.strategy == pg_type::TYPSTORAGE_PLAIN {
                continue;
            }
            let number = number(s)?;
            let external = External { number, size: bytes.len(), compressed: *form == COMPRESSED };
            out.external.push((number, std::mem::replace(bytes, external.write())));
            *form = EXTERNAL;
        }
        let cells: Vec<Cell<'_>> = pieces
            .iter()
            .map(|p| match p {
                Piece::Null => Cell::Null,
                Piece::Absent => Cell::Absent,
                Piece::Fixed(bytes) => Cell::Fixed(bytes),
                Piece::Var(form, bytes) => Cell::Var(*form, bytes),
            })
            .collect();
        out.bytes = row::write(head, &self.kinds, &cells).ok_or_else(|| {
            SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "row is too big to be stored")
        })?;
        Ok(out)
    }

    /// Compresses the largest columns, one at a time, until the row is of the size it aims at.
    fn shrink(&self, pieces: &mut [Piece]) {
        use pg_type::{TYPSTORAGE_EXTENDED, TYPSTORAGE_MAIN};
        let mut size: usize = pieces
            .iter()
            .map(|p| match p {
                Piece::Fixed(bytes) | Piece::Var(_, bytes) => bytes.len(),
                _ => 0,
            })
            .sum();
        for strategy in [TYPSTORAGE_EXTENDED, TYPSTORAGE_MAIN] {
            let mut tried = vec![false; pieces.len()];
            while size > TARGET {
                let candidates = pieces.iter().enumerate().filter_map(|(i, p)| match p {
                    Piece::Var(PLAIN, b) if b.len() > SMALL && !tried[i] => Some((b.len(), i)),
                    _ => None,
                });
                let largest = candidates.filter(|(_, i)| self.columns[*i].strategy == strategy);
                let Some((_, i)) = largest.max_by_key(|(size, i)| (*size, usize::MAX - i)) else {
                    break;
                };
                tried[i] = true;
                let Piece::Var(form, bytes) = &mut pieces[i] else { break };
                if let Some(smaller) = compress::compress(self.columns[i].method, bytes) {
                    size -= bytes.len() - smaller.len();
                    (*form, *bytes) = (COMPRESSED, smaller);
                }
            }
        }
    }

    /// The values of a row that is not in its key, and who wrote it. `wanted` says which columns are read; the others
    /// come as nulls, and so do those of the key, which are of the caller.
    pub fn decode(
        &self,
        s: &mut Session,
        bytes: &[u8],
        wanted: &dyn Fn(usize) -> bool,
        fetch: Fetch<'_>,
    ) -> SqlResult<(Head, Row)> {
        let bad = || corrupted("a row");
        let view = RowView::open(bytes).ok_or_else(bad)?;
        let mut cells = Vec::with_capacity(self.kinds.len());
        view.cells(&self.kinds, &mut cells).ok_or_else(bad)?;
        let mut values = Vec::with_capacity(cells.len());
        for (i, (cell, column)) in cells.iter().zip(&self.columns).enumerate() {
            if column.dropped || !wanted(i) {
                values.push(None);
                continue;
            }
            values.push(match cell {
                Cell::Absent if i < view.columns => None,
                cell => column.value(s, *cell, fetch)?,
            });
        }
        Ok((view.head, Row(values)))
    }

    /// The values a row keeps apart, to remove them with it.
    pub fn externals(&self, bytes: &[u8]) -> SqlResult<Vec<External>> {
        let mut out = Vec::new();
        self.each_stored(bytes, |_, form, bytes| {
            if form == EXTERNAL {
                out.push(External::read(bytes)?);
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// The method a column of a row is compressed with, for the columns kept in the row.
    pub fn method(&self, bytes: &[u8], column: usize) -> SqlResult<Option<Method>> {
        let mut out = None;
        self.each_stored(bytes, |i, form, bytes| {
            if i == column && form == COMPRESSED {
                out = Some(compress::open(bytes)?.0);
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// The columns of a row that are kept apart.
    pub fn apart(&self, bytes: &[u8]) -> SqlResult<Vec<usize>> {
        let mut out = Vec::new();
        self.each_stored(bytes, |i, form, _| {
            if form == EXTERNAL {
                out.push(i);
            }
            Ok(())
        })?;
        Ok(out)
    }

    fn each_stored(
        &self,
        bytes: &[u8],
        mut each: impl FnMut(usize, u8, &[u8]) -> SqlResult<()>,
    ) -> SqlResult<()> {
        let view = RowView::open(bytes).ok_or_else(|| corrupted("a row"))?;
        let mut cells = Vec::with_capacity(self.kinds.len());
        view.cells(&self.kinds, &mut cells).ok_or_else(|| corrupted("a row"))?;
        for (i, cell) in cells.iter().enumerate() {
            if let Cell::Var(form, bytes) = cell {
                each(i, *form, bytes)?;
            }
        }
        Ok(())
    }
}
