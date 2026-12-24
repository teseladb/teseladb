//! The scan of a table that gives its rows in batches of columns (032 FR-013): what the ranges have by columns goes from
//! their blocks to the batch without being a row on the way, and the rows that are not in one go in between.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_keys::rel::PART_LEN;
use teseladb_keys::rel::row::Kind;
use teseladb_lsm::Columns;
use teseladb_lsm::columns::typed::{RowsView, TypedColumn, Values};
use teseladb_rel_core::columns::{BATCH_ROWS, ColumnBuilder, ColumnScan, RecordBatch, batch};
use teseladb_rel_core::{Datum, Row, Session, SqlError, SqlResult};

use super::part;
use crate::heap::{Reader, decode};
use crate::key::corrupted;
use crate::kv::{KvPiece, KvPieces, Span, account};
use crate::large;

/// A batch takes no more rows once its values have these bytes.
const BATCH_BYTES: usize = 16 << 20;

/// The scan.
struct ColumnsScan {
    reader: Reader,
    /// The places of the columns it gives, from 0.
    columns: Vec<usize>,
    /// The spans not begun, in order.
    spans: VecDeque<Span>,
    pieces: Option<Box<dyn KvPieces>>,
    /// The block being given and how many of its rows were.
    block: Option<(Columns, usize)>,
}

/// Starts the scan of the part of a table at this place of so many; `None` when the ranges do not have it by columns.
pub fn open(
    reader: Reader,
    columns: &[i16],
    part: (u32, u32),
) -> SqlResult<Option<Box<dyn ColumnScan>>> {
    let width = reader.table.format.columns.len();
    let place = |c: &i16| usize::try_from(*c).ok()?.checked_sub(1).filter(|c| *c < width);
    let columns: Option<Vec<usize>> = columns.iter().map(place).collect();
    let Some(columns) = columns.filter(|_| part.0 < part.1) else { return Ok(None) };
    let whole = vec![Span::prefix(reader.table.row_key(&[]))];
    let spans = if part.1 == 1 { whole } else { part::of(&reader.kv, reader.at, whole, part)? };
    let mut spans = VecDeque::from(spans);
    let mut pieces = None;
    if let Some(first) = spans.pop_front() {
        pieces = reader.kv.borrow_mut().scan_columns(first, reader.at)?;
        if pieces.is_none() {
            return Ok(None);
        }
    }
    Ok(Some(Box::new(ColumnsScan { reader, columns, spans, pieces, block: None })))
}

/// The columns of a batch while it is made.
struct Filling {
    builders: Vec<ColumnBuilder>,
    rows: usize,
    bytes: usize,
}

impl Filling {
    fn push(&mut self, column: usize, value: Option<&Datum>) -> SqlResult<()> {
        if let Some(Datum::Bytes(bytes)) = value {
            self.bytes += bytes.len();
        }
        self.builders[column].push(value)
    }

    fn is_full(&self) -> bool {
        self.rows >= BATCH_ROWS || self.bytes >= BATCH_BYTES
    }
}

/// Adds to a column the numbers of some rows that are together in a block; `false`, and nothing is added, when its values
/// are not of a fixed width or some row has none.
fn numbers(builder: &mut ColumnBuilder, column: &TypedColumn<'_>, rows: (usize, usize)) -> bool {
    let (Values::Fixed(bytes), None, None) = (column.values, column.nulls, column.absents) else {
        return false;
    };
    let (first, count) = (column.rows.start + rows.0, rows.1);
    macro_rules! add {
        ($builder:expr, $type:ty) => {{
            const WIDTH: usize = size_of::<$type>();
            let Some(bytes) = bytes.get(first * WIDTH..(first + count) * WIDTH) else {
                return false;
            };
            let (values, _) = bytes.as_chunks::<WIDTH>();
            let values: Vec<$type> = values.iter().map(|v| <$type>::from_le_bytes(*v)).collect();
            $builder.append_slice(&values);
            true
        }};
    }
    match (builder, column.kind) {
        (ColumnBuilder::Char(b), Kind::Char) => add!(b, u8),
        (ColumnBuilder::Int2(b), Kind::Int2) => add!(b, i16),
        (ColumnBuilder::Int4(b), Kind::Int4) => add!(b, i32),
        (ColumnBuilder::Int8(b), Kind::Int8) => add!(b, i64),
        (ColumnBuilder::Oid(b), Kind::Uint4) => add!(b, u32),
        (ColumnBuilder::Float4(b), Kind::Float4) => add!(b, f32),
        (ColumnBuilder::Float8(b), Kind::Float8) => add!(b, f64),
        _ => false,
    }
}

impl ColumnsScan {
    /// The next piece that is not a block already begun.
    fn piece(&mut self) -> SqlResult<Option<KvPiece>> {
        loop {
            if let Some(pieces) = &mut self.pieces
                && let Some(piece) = pieces.next()?
            {
                return Ok(Some(piece));
            }
            let Some(span) = self.spans.pop_front() else {
                self.pieces = None;
                return Ok(None);
            };
            self.pieces = self.reader.kv.borrow_mut().scan_columns(span, self.reader.at)?;
            if self.pieces.is_none() {
                return Err(SqlError::internal("the ranges stopped giving a table by columns"));
            }
        }
    }

    /// Adds a row by itself.
    fn row(&self, s: &mut Session, out: &mut Filling, row: &Row) -> SqlResult<()> {
        for (i, column) in self.columns.iter().enumerate() {
            out.push(i, row.0.get(*column).and_then(Option::as_ref))?;
        }
        out.rows += 1;
        s.check()
    }

    /// Adds the rows of a block from one on, as many as there is room for, and gives how many.
    fn rows(
        &self,
        s: &mut Session,
        out: &mut Filling,
        view: &RowsView<'_>,
        from: usize,
    ) -> SqlResult<usize> {
        let table = &self.reader.table;
        let format = &table.format;
        let mut typed = Vec::with_capacity(self.columns.len());
        for at in &self.columns {
            let column = (*at < view.columns()).then(|| view.column(*at));
            let kind = format.columns[*at].kind;
            typed.push(match column {
                None => None,
                Some(Some(column)) if column.kind == kind => Some(column),
                Some(_) => return Err(corrupted("a block of rows")),
            });
        }
        let has_forms = |c: &TypedColumn<'_>| matches!(c.values, Values::Var(_, Some(_)));
        // How long a value that is not in its place is, is known once it is there.
        let most = if typed.iter().flatten().any(has_forms) { 1 } else { BATCH_ROWS };
        let count = most.min(view.rows() - from).min(BATCH_ROWS - out.rows);
        let in_key = self.columns.iter().any(|c| format.columns[*c].kind == Kind::InKey);
        let mut keys = Vec::new();
        for row in (from..from + count).filter(|_| in_key) {
            let mut values = Row(vec![None; format.columns.len()]);
            table.layout.decode(view.suffix(row), &mut values, &|c| self.columns.contains(&c))?;
            keys.push(values);
        }
        for (i, (at, typed)) in self.columns.iter().zip(&typed).enumerate() {
            let column = &format.columns[*at];
            if column.kind == Kind::InKey {
                keys.iter().try_for_each(|row| out.push(i, row.0[*at].as_ref()))?;
                continue;
            }
            let Some(typed) = typed.as_ref().filter(|_| !column.dropped) else {
                let missing = column.missing.as_ref().filter(|_| !column.dropped);
                (0..count).try_for_each(|_| out.push(i, missing))?;
                continue;
            };
            if numbers(&mut out.builders[i], typed, (from, count)) {
                continue;
            }
            let (kv, at) = (&self.reader.kv, self.reader.at);
            let mut fetch = |_: &mut Session, value| large::read(kv, at, table.space, value);
            for row in from..from + count {
                let value = column.value(s, typed.cell(row), &mut fetch)?;
                out.push(i, value.as_ref())?;
            }
        }
        out.rows += count;
        Ok(count)
    }

    fn fill(&mut self, s: &mut Session, out: &mut Filling) -> SqlResult<()> {
        while !out.is_full() {
            if let Some((block, given)) = self.block.take() {
                let view = block.rows().ok_or_else(|| corrupted("a block of rows"))?;
                s.check()?;
                let given = given + self.rows(s, out, &view, given)?;
                if given < view.rows() {
                    self.block = Some((block, given));
                }
                continue;
            }
            match self.piece()? {
                None => break,
                Some(KvPiece::Columns(block)) => self.block = Some((block, 0)),
                Some(KvPiece::Row(key, value)) => {
                    if let Some(row) = decode(s, &self.reader, &key[PART_LEN..], &value)? {
                        self.row(s, out, &row.row)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl ColumnScan for ColumnsScan {
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<RecordBatch>> {
        let format = Rc::clone(&self.reader.table);
        let builder = |c: &usize| ColumnBuilder::new(format.format.columns[*c].storage, false);
        let builders = self.columns.iter().map(builder).collect();
        let mut out = Filling { builders, rows: 0, bytes: 0 };
        let filled = self.fill(s, &mut out);
        account(s, &self.reader.kv);
        filled?;
        if out.rows == 0 {
            return Ok(None);
        }
        batch(out.builders.iter_mut().map(ColumnBuilder::finish).collect(), out.rows).map(Some)
    }
}
