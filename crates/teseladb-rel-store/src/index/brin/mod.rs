//! BRIN: what is known of the values of each run of rows (FR-005).
//!
//! The pages of the reference are here runs of rows that follow each other in the table. A run has the summary of its
//! rows, and its first key and the one after its last. A change of a row leaves a loose entry, at the key of the row,
//! with its new values: whoever scans looks at that row too, and [`build::merge`] adds it to the summary of its run, or
//! makes new runs with the rows of none. Every row is in the summary of its run or loose.

pub mod bloom;
pub mod build;
pub mod distance;
pub mod functions;
pub mod inclusion;
pub mod minmax;
pub mod multi;
pub mod scan;
#[cfg(test)]
mod tests;

use std::rc::Rc;

use teseladb_keys::rel::row::Head;
use teseladb_keys::rel::{TableSpace, put_varint, tag, take_varint};
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::index_support::{BrinAdd, BrinClass, BrinOpcInfo, BrinValues, PLACEHOLDER};
use teseladb_rel_core::{Datum, FnTable, Row, Session, SqlError, SqlResult};

use super::class::{ClassColumn, format, written};
use crate::key::corrupted;
use crate::row::{Column, RowFormat};
use crate::table::{Entry, Index, ROW_IN_KEY};

/// The support functions.
mod function {
    pub const INFO: usize = 1;
    pub const ADD_VALUE: usize = 2;
    pub const CONSISTENT: usize = 3;
}

/// The kinds of key in the part of the index.
const HEAD: u8 = 0;
const LOOSE: u8 = 1;
const RUN: u8 = 2;

/// `BRIN_DEFAULT_PAGES_PER_RANGE`.
const PAGES_PER_RANGE: u32 = 128;
/// The rows that count as a page.
const ROWS_PER_PAGE: u64 = 64;
/// `MaxHeapTuplesPerPage`: the most rows a page of the reference has, which sizes what some classes keep.
pub const MOST_ROWS_PER_PAGE: u32 = 291;

const HAS_NULLS: u8 = 1;
const ALL_NULLS: u8 = 2;

/// The summary of each column of some rows.
type Summary = Vec<BrinAdd>;

struct ShapeColumn {
    class: BrinClass,
    stored: RowFormat,
    /// Whether the method deals with the nulls.
    regular_nulls: bool,
}

/// What an index needs to work with its summaries.
pub struct Shape {
    index: Rc<Index>,
    columns: Vec<ShapeColumn>,
    /// The rows of a run.
    rows: u64,
}

impl Shape {
    /// That of an index.
    pub fn new(s: &mut Session, index: &Rc<Index>) -> SqlResult<Shape> {
        let given = written(index.rel.row.get(pg_class::RELOPTIONS))?;
        let option = given.iter().find(|(name, _)| name == "pages_per_range");
        let pages = option.and_then(|(_, value)| value.parse().ok()).unwrap_or(PAGES_PER_RANGE);
        let mut columns = Vec::with_capacity(index.classes.len());
        for column in &index.classes {
            let asked = [Some(column.stored.into())];
            let info = column.call(s, function::INFO, &asked, BrinOpcInfo::default())?.1;
            let mut stored = Vec::with_capacity(info.stored.len());
            for oid in info.stored {
                stored.push(Column::of(s.type_info(oid)?.layout));
            }
            let mut stored = RowFormat::new(stored);
            stored.whole = true;
            let class = BrinClass {
                family: column.family,
                functions: column.functions().into(),
                pages_per_range: pages,
                ..BrinClass::default()
            };
            columns.push(ShapeColumn { class, stored, regular_nulls: info.regular_nulls });
        }
        Ok(Shape { index: index.clone(), columns, rows: u64::from(pages.max(1)) * ROWS_PER_PAGE })
    }

    fn classes(&self) -> &[ClassColumn] {
        &self.index.classes
    }

    /// The summary of no row.
    fn nothing(&self) -> Summary {
        let columns = self.columns.iter().zip(self.classes()).enumerate();
        columns
            .map(|(i, (shape, column))| BrinAdd {
                type_oid: column.stored,
                class: shape.class.clone(),
                column: BrinValues {
                    attribute: i as i16 + 1,
                    all_nulls: true,
                    ..BrinValues::default()
                },
                ..BrinAdd::default()
            })
            .collect()
    }

    /// `add_values_to_range`.
    fn add(
        &self,
        s: &mut Session,
        summary: &mut Summary,
        values: &[Option<Datum>],
    ) -> SqlResult<()> {
        for ((column, value), (shape, class)) in
            summary.iter_mut().zip(values).zip(self.columns.iter().zip(self.classes()))
        {
            if value.is_none() && shape.regular_nulls {
                column.column.has_nulls = true;
                continue;
            }
            let internal = Some(PLACEHOLDER);
            let args = [internal.clone(), internal, value.clone(), Some(value.is_none().into())];
            let asked = std::mem::take(column);
            *column = class.call(s, function::ADD_VALUE, &args, asked)?.1;
        }
        Ok(())
    }

    /// Leaves in a summary what the classes keep besides.
    fn finish(&self, s: &mut Session, summary: &mut Summary) -> SqlResult<()> {
        for (column, class) in summary.iter_mut().zip(self.classes()) {
            if column.memory.is_some() {
                column.finish = true;
                let asked = std::mem::take(column);
                let args = [const { Some(PLACEHOLDER) }; 4];
                *column = class.call(s, function::ADD_VALUE, &args, asked)?.1;
                (column.finish, column.memory) = (false, None);
            }
        }
        Ok(())
    }

    /// The bytes of a run.
    fn write(&self, s: &mut Session, run: &Run) -> SqlResult<Vec<u8>> {
        let mut out = vec![tag::RECORD];
        put_varint(run.end.len() as u64, &mut out);
        out.extend_from_slice(&run.end);
        put_varint(run.rows, &mut out);
        for (column, shape) in run.summary.iter().zip(&self.columns) {
            let column = &column.column;
            let nulls = if column.has_nulls { HAS_NULLS } else { 0 };
            out.push(nulls | if column.all_nulls { ALL_NULLS } else { 0 });
            if !column.all_nulls {
                put_row(s, &shape.stored, column.values.clone(), &mut out)?;
            }
        }
        Ok(out)
    }

    /// A run from its first key and its bytes.
    fn read(&self, s: &mut Session, start: Vec<u8>, bytes: &[u8]) -> SqlResult<Run> {
        let bad = || corrupted("a summary of an index");
        let (end, mut rest) = run_end(bytes)?;
        let rows = take_varint(&mut rest).ok_or_else(bad)?;
        let mut summary = self.nothing();
        for (column, shape) in summary.iter_mut().zip(&self.columns) {
            let (flags, after) = rest.split_first().ok_or_else(bad)?;
            rest = after;
            column.column.has_nulls = flags & HAS_NULLS != 0;
            column.column.all_nulls = flags & ALL_NULLS != 0;
            if !column.column.all_nulls {
                column.column.values = take_row(s, &shape.stored, &mut rest)?;
            }
        }
        Ok(Run { start, end: end.to_vec(), rows, summary, changed: false })
    }
}

/// Some rows that follow each other.
struct Run {
    /// The key of the first one.
    start: Vec<u8>,
    /// What is after the key of the last one.
    end: Vec<u8>,
    /// How many there are, or more.
    rows: u64,
    summary: Summary,
    changed: bool,
}

/// The end of a run and the rest of its bytes.
fn run_end(bytes: &[u8]) -> SqlResult<(&[u8], &[u8])> {
    let bad = || corrupted("a summary of an index");
    let mut rest = bytes.strip_prefix(&[tag::RECORD]).ok_or_else(bad)?;
    let length = take_varint(&mut rest).ok_or_else(bad)? as usize;
    rest.split_at_checked(length).ok_or_else(bad)
}

fn put_row(
    s: &mut Session,
    format: &RowFormat,
    values: Vec<Option<Datum>>,
    out: &mut Vec<u8>,
) -> SqlResult<()> {
    let mut number = |_: &mut Session| Err(corrupted("a summary of an index"));
    let bytes = format.encode(s, Head::default(), &Row(values), &mut number)?.bytes;
    put_varint(bytes.len() as u64, out);
    out.extend(bytes);
    Ok(())
}

fn take_row(
    s: &mut Session,
    format: &RowFormat,
    bytes: &mut &[u8],
) -> SqlResult<Vec<Option<Datum>>> {
    let bad = || corrupted("a summary of an index");
    let length = take_varint(bytes).ok_or_else(bad)? as usize;
    let (row, rest) = bytes.split_at_checked(length).ok_or_else(bad)?;
    *bytes = rest;
    Ok(format.decode(s, row, &|_| true, &mut |_, _| Err(bad()))?.1.0)
}

fn prefix(space: TableSpace, index: &Index, kind: u8) -> Vec<u8> {
    let mut key = space.part(index.part);
    key.push(kind);
    key
}

/// The loose entry of a row. It has the values, so that a change of others does not write it.
pub fn entry(
    s: &mut Session,
    index: &Index,
    space: TableSpace,
    row_key: &[u8],
    row: &Row,
) -> SqlResult<Entry> {
    let values = index.values(s, row, index.info.key_columns)?;
    let mut key = prefix(space, index, LOOSE);
    key.extend_from_slice(row_key);
    let mut value = vec![tag::ENTRY, ROW_IN_KEY];
    put_varint(row_key.len() as u64, &mut value);
    put_row(s, &format(&index.classes), values, &mut value)?;
    Ok(Entry { key, value, unique: false, ordered: false })
}

/// The error of a class that lacks one of its functions.
fn lacks(number: usize, attribute: i16) -> SqlError {
    let code = teseladb_rel_core::states::INVALID_OBJECT_DEFINITION;
    SqlError::new(code, "invalid opclass definition").detail(format!(
        "The operator class is missing support function {number} for column {attribute}."
    ))
}

fn unknown(strategy: u16) -> SqlError {
    SqlError::internal(format!("invalid strategy number {strategy}"))
}

/// Registers the functions of the classes.
pub fn register(table: &mut FnTable) {
    minmax::register(table);
    inclusion::register(table);
    bloom::register(table);
    multi::register(table);
    distance::register(table);
    functions::register(table);
}
