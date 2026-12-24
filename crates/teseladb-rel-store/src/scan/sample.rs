//! Translated from access/tablesample/{bernoulli,system}.c of the reference (see NOTICE): the rows `TABLESAMPLE` chooses.
//!
//! The methods choose by the page a row is in and its place there. The rows have no pages here, so each one is in the page
//! that `heap_insert` of the reference would have put it in, had the rows been written one after another in the order they
//! are read: the same seed gives the same rows as there.

use std::rc::Rc;

use teseladb_keys::rel::PART_LEN;
use teseladb_rel_catalog::lsyscache::get_function;
use teseladb_rel_core::ids::{pg_class, pg_type as t};
use teseladb_rel_core::relation::{Storage, TypeInfo};
use teseladb_rel_core::services::{Direction, RowScan, SampleSpec, ScanKey, StoredRow};
use teseladb_rel_core::{Datum, Oid, Relation, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_types::hash::hash_bytes;

use super::walk::Walk;
use crate::analyze::column::{APART, SHORT, apart, is_the_same, stored_width};
use crate::heap::{Reader, decode, forwarded};
use crate::index::class::written;
use crate::kv::{Span, account};
use crate::row::External;

/// `BLCKSZ`.
const PAGE: usize = 8192;
/// `SizeOfPageHeaderData`.
const PAGE_HEADER: usize = 24;
/// `sizeof(ItemIdData)`.
const ITEM: usize = 4;
/// `SizeofHeapTupleHeader`.
const ROW_HEADER: usize = 23;
/// `MAXIMUM_ALIGNOF`.
const ALIGNED: usize = 8;
/// `MaxHeapTuplesPerPage`.
const MOST_ROWS: u16 = 291;
/// `TOAST_TUPLE_THRESHOLD`: a wider row leaves its widest values elsewhere.
const WIDEST_ROW: usize = 2032;
/// `nearlyEmptyFreeSpace` of `RelationGetBufferForTuple`.
const NEARLY_EMPTY: usize = PAGE - PAGE_HEADER - ITEM - ITEM - MOST_ROWS as usize / 8 * ITEM;
/// `HEAP_DEFAULT_FILLFACTOR`.
const FILLFACTOR: usize = 100;
/// How many entries are read between two looks at whether the statement was cancelled.
const CHECK_EVERY: usize = 256;

/// How the rows are chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    /// Each row on its own.
    Bernoulli,
    /// Whole pages.
    System,
}

/// The page the last row is in, its place there and the bytes left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Page {
    block: u32,
    offset: u16,
    free: usize,
}

impl Page {
    /// The place of the next row, of some bytes, when `spare` of each page are left for the rows that change.
    fn next(self, length: usize, spare: usize) -> Page {
        let length = length.next_multiple_of(ALIGNED);
        let mut needed = length + spare;
        if needed > NEARLY_EMPTY {
            needed = length.max(NEARLY_EMPTY);
        }
        let fits = self.offset < MOST_ROWS && needed + ITEM <= self.free;
        if self.offset > 0 && fits {
            return Page { offset: self.offset + 1, free: self.free - length - ITEM, ..self };
        }
        let block = if self.offset == 0 { 0 } else { self.block.wrapping_add(1) };
        Page { block, offset: 1, free: (PAGE - PAGE_HEADER).saturating_sub(length + ITEM) }
    }
}

/// A column, for what its values take in a row: its type and whether they can have a short header.
type Width = Option<(Rc<TypeInfo>, bool)>;

/// The bytes of a row in the reference (`heap_compute_data_size`).
fn length(widths: &[Width], row: &Row, large: &Datum) -> usize {
    let mut start = ROW_HEADER;
    if row.0.iter().any(Option::is_none) {
        start += row.0.len().div_ceil(8);
    }
    let start = start.next_multiple_of(ALIGNED);
    // Those of variable length can go elsewhere, the widest first.
    let mut variable = Vec::new();
    let mut at = start;
    for (width, value) in widths.iter().zip(&row.0) {
        let (Some((info, packed)), Some(value)) = (width, value) else { continue };
        let layout = info.layout;
        if layout.length >= 0 || layout.storage != Storage::Bytes {
            at = at.next_multiple_of(usize::from(layout.align).max(1));
            at += usize::try_from(layout.length).unwrap_or(0);
            continue;
        }
        let bytes =
            if is_the_same(value, large) { APART } else { stored_width(info, *packed, value) };
        if bytes > SHORT {
            at = at.next_multiple_of(usize::from(layout.align).max(1));
        }
        at += bytes;
        variable.push(bytes);
    }
    variable.sort_unstable();
    while at > WIDEST_ROW
        && let Some(widest) = variable.pop().filter(|w| *w > APART)
    {
        at -= widest - APART;
    }
    at
}

/// The values kept elsewhere are not read to know how wide a row is.
fn unread(_: &mut Session, _: External) -> SqlResult<Vec<u8>> {
    Err(SqlError::internal("a value kept elsewhere was asked for"))
}

/// A scan of the rows chosen.
pub struct SampleScan {
    reader: Reader,
    widths: Vec<Width>,
    method: Method,
    /// The rows whose hash is under it are chosen.
    cutoff: u64,
    seed: u32,
    /// The bytes of each page that the rows leave free.
    spare: usize,
    walk: Walk,
    page: Page,
    /// How many rows were given, or one more than there are after the end.
    given: u64,
    /// How many rows there are, once known.
    total: Option<u64>,
}

fn method_of(s: &mut Session, handler: Oid) -> SqlResult<Method> {
    match get_function(s, handler)?.prosrc.as_str() {
        "tsm_bernoulli_handler" => Ok(Method::Bernoulli),
        "tsm_system_handler" => Ok(Method::System),
        name => Err(SqlError::unsupported(format!("the store has no sampling method {name}"))),
    }
}

/// `dcutoff`: the hashes under it are the percentage asked for.
fn cutoff(spec: &SampleSpec) -> SqlResult<u64> {
    let percent = match spec.args.first() {
        Some(Some(value)) => f64::from(value.as_f32()?),
        _ => return Err(SqlError::internal("a sample without its percentage")),
    };
    if !(0.0..=100.0).contains(&percent) {
        let message = "sample percentage must be between 0 and 100";
        return Err(SqlError::new(states::INVALID_TABLESAMPLE_ARGUMENT, message));
    }
    Ok(((f64::from(u32::MAX) + 1.0) * percent / 100.0).round_ties_even() as u64)
}

fn widths(s: &mut Session, rel: &Relation) -> SqlResult<Vec<Width>> {
    let of = |column: &teseladb_rel_core::Attribute| {
        if column.dropped {
            return Ok(None);
        }
        let info = s.type_info(column.type_oid)?;
        let packed = info.row.need(t::TYPSTORAGE)?.as_char()? != t::TYPSTORAGE_PLAIN;
        Ok(Some((info, packed)))
    };
    rel.desc.attributes.iter().map(of).collect()
}

impl SampleScan {
    /// Starts a scan of the rows a method chooses.
    pub fn new(
        s: &mut Session,
        reader: Reader,
        method: Oid,
        spec: &SampleSpec,
    ) -> SqlResult<SampleScan> {
        let method = method_of(s, method)?;
        let cutoff = cutoff(spec)?;
        let rel = reader.table.rel.clone();
        let given = written(rel.row.get(pg_class::RELOPTIONS))?;
        let fillfactor = given.iter().find(|(name, _)| name == "fillfactor");
        let fillfactor = fillfactor.and_then(|(_, f)| f.parse().ok()).unwrap_or(FILLFACTOR);
        let span = Span::prefix(reader.table.row_key(&[]));
        let walk = Walk::new(reader.kv.clone(), reader.at, vec![span], Direction::Forward, 0);
        Ok(SampleScan {
            widths: widths(s, &rel)?,
            method,
            cutoff,
            seed: spec.seed,
            spare: PAGE * (FILLFACTOR - fillfactor.min(FILLFACTOR)) / 100,
            walk,
            page: Page::default(),
            given: 0,
            total: None,
            reader,
        })
    }

    fn is_chosen(&self) -> bool {
        let mut input = self.page.block.to_le_bytes().to_vec();
        if self.method == Method::Bernoulli {
            input.extend_from_slice(&u32::from(self.page.offset).to_le_bytes());
        }
        input.extend_from_slice(&self.seed.to_le_bytes());
        u64::from(hash_bytes(&input)) < self.cutoff
    }

    fn restart(&mut self) {
        self.walk.go_to(super::walk::Place::Start);
        self.page = Page::default();
        self.given = 0;
    }

    /// The next row chosen.
    fn advance(&mut self, s: &mut Session) -> SqlResult<Option<StoredRow>> {
        let large = apart();
        for read in 0.. {
            if read % CHECK_EVERY == 0 {
                s.check()?;
            }
            let Some((key, value)) = self.walk.next(Direction::Forward)? else { break };
            if forwarded(&value).is_some() {
                continue;
            }
            let suffix = &key[PART_LEN..];
            let table = &self.reader.table;
            let elsewhere = table.format.apart(&value.bytes)?;
            let here = |i: usize| !elsewhere.contains(&i);
            let mut row = table.format.decode(s, &value.bytes, &here, &mut unread)?.1;
            table.layout.decode(suffix, &mut row, &here)?;
            for column in elsewhere {
                row.0[column] = Some(large.clone());
            }
            self.page = self.page.next(length(&self.widths, &row, &large), self.spare);
            if self.is_chosen() {
                self.given += 1;
                return decode(s, &self.reader, suffix, &value);
            }
        }
        self.total = Some(self.given);
        Ok(None)
    }

    /// Goes to a row by its place, from 1. Only the way forward says in which page a row is, so it starts again; nobody but
    /// a cursor that turns back pays for it, and those keep the rows of a sample.
    fn go_to(&mut self, s: &mut Session, place: u64) -> SqlResult<Option<StoredRow>> {
        self.restart();
        let mut row = None;
        while self.given < place {
            row = self.advance(s)?;
        }
        Ok(row)
    }
}

impl RowScan for SampleScan {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        let after = |total: u64| total + 1;
        let row = match direction {
            Direction::Forward if self.total.is_some_and(|t| self.given >= t) => {
                self.given = self.total.map_or(self.given, after);
                Ok(None)
            }
            Direction::Forward => {
                let row = self.advance(s);
                if matches!(row, Ok(None)) {
                    self.given = after(self.given);
                }
                row
            }
            Direction::Backward if self.given <= 1 => {
                self.restart();
                Ok(None)
            }
            Direction::Backward => self.go_to(s, self.given - 1),
        };
        account(s, &self.reader.kv);
        row
    }

    fn rescan(&mut self, _: &mut Session, _: Option<Vec<ScanKey>>) -> SqlResult<()> {
        self.restart();
        Ok(())
    }
}
