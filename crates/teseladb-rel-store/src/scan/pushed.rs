//! What the ranges of a table do with its rows so that they send less (FR-008): they leave out those a filter does not take,
//! or add them up by groups. What a range cannot decide of a row, because a value is kept apart or compressed or the column
//! came after it, is decided here, so whoever asks gets the whole answer.

use std::collections::{BTreeSet, VecDeque};
use std::rc::Rc;

use teseladb_keys::rel::PART_LEN;
use teseladb_keys::rel::row::Kind;
use teseladb_range::pushdown::{self, GroupKey, Order, Output, Page, Program};
use teseladb_rel_core::ids::pg_type::{
    BOOLOID, BYTEAOID, CHAROID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, OIDOID,
    TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use teseladb_rel_core::pushed::{Call, Filter, Group, GroupScan, Side, State, Test};
use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::services::{RowScan, ScanSpec, StoredRow};
use teseladb_rel_core::{Datum, HashMap, Oid, Row, Session, SqlError, SqlResult};

use super::walk::{Place, Walk};
use super::{OrderedScan, part};
use crate::heap::{Reader, decode};
use crate::key::{corrupted, image, resolve};
use crate::kv::{KvPages, KvValue, Span, Version, account};
use crate::table::{Table, is_system};

/// How deep a filter can be.
const MAX_DEPTH: usize = 64;

/// How the values of a column compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    /// The type, without its domains; those that are held and compared the same way are one.
    base: Oid,
    order: Order,
    /// Whether the order of the bytes is that of the type, and not only their equality.
    is_ranked: bool,
}

/// The place of a column in the rows, from 0; `None` when it is not of these.
fn place(table: &Table, column: i16) -> Option<usize> {
    let at = usize::try_from(column).ok()?.checked_sub(1)?;
    table.format.columns.get(at).filter(|c| !c.dropped).map(|_| at)
}

/// How a column compares; `None` when the bytes of its type do not say it.
fn shape(s: &mut Session, table: &Table, column: i16) -> SqlResult<Option<Shape>> {
    let Some(at) = place(table, column) else { return Ok(None) };
    let attribute = &table.rel.desc.attributes[at];
    let base = resolve::base_type(s, attribute.type_oid)?;
    let (base, order, is_ranked) = match base {
        BOOLOID | CHAROID | OIDOID => (base, Order::Unsigned, true),
        INT2OID | INT4OID | INT8OID | DATEOID | TIMEOID | TIMESTAMPOID | TIMESTAMPTZOID => {
            (base, Order::Signed, true)
        }
        FLOAT4OID | FLOAT8OID => (base, Order::Float, true),
        UUIDOID | BYTEAOID => (base, Order::Bytes, true),
        TEXTOID | VARCHAROID if resolve::deterministic(s, attribute.collation)? => {
            (TEXTOID, Order::Bytes, resolve::orders_by_bytes(attribute.collation))
        }
        _ => return Ok(None),
    };
    Ok(Some(Shape { base, order, is_ranked }))
}

/// Whether a value is held as those of a column.
fn fits(storage: Storage, base: Oid, value: &Datum) -> bool {
    match (storage, value) {
        (Storage::Bool, Datum::Bool(_))
        | (Storage::Char, Datum::Char(_))
        | (Storage::Int2, Datum::Int2(_))
        | (Storage::Int4, Datum::Int4(_))
        | (Storage::Int8, Datum::Int8(_))
        | (Storage::Oid, Datum::Oid(_))
        | (Storage::Float4, Datum::Float4(_))
        | (Storage::Float8, Datum::Float8(_)) => true,
        (Storage::Bytes, Datum::Bytes(bytes)) => base != UUIDOID || bytes.len() == 16,
        _ => false,
    }
}

fn test_of(test: Test) -> pushdown::Test {
    match test {
        Test::Less => pushdown::Test::Less,
        Test::LessOrEqual => pushdown::Test::LessOrEqual,
        Test::Equal => pushdown::Test::Equal,
        Test::NotEqual => pushdown::Test::NotEqual,
        Test::GreaterOrEqual => pushdown::Test::GreaterOrEqual,
        Test::Greater => pushdown::Test::Greater,
    }
}

/// The columns that are compared, by their number.
type Shapes = HashMap<i16, Shape>;

/// Whether a filter can be worked out from the bytes of its columns, which are added to those compared.
fn check(
    s: &mut Session,
    table: &Table,
    filter: &Filter,
    shapes: &mut Shapes,
    depth: usize,
) -> SqlResult<bool> {
    if depth >= MAX_DEPTH {
        return Ok(false);
    }
    match filter {
        Filter::All(all) | Filter::Any(all) => {
            for one in all {
                if !check(s, table, one, shapes, depth + 1)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        Filter::Not(one) => check(s, table, one, shapes, depth + 1),
        Filter::IsNull(column) => Ok(place(table, *column).is_some()),
        Filter::Compare(column, test, side) => {
            let (Some(at), Some(of)) = (place(table, *column), shape(s, table, *column)?) else {
                return Ok(false);
            };
            shapes.insert(*column, of);
            let is_held = match side {
                Side::Value(value) => fits(table.format.columns[at].storage, of.base, value),
                Side::Column(other) => shape(s, table, *other)? == Some(of),
            };
            Ok(is_held && (of.is_ranked || matches!(test, Test::Equal | Test::NotEqual)))
        }
    }
}

/// The columns a filter looks at.
fn columns_of(filter: &Filter, out: &mut BTreeSet<i16>) {
    match filter {
        Filter::All(all) | Filter::Any(all) => all.iter().for_each(|f| columns_of(f, out)),
        Filter::Not(one) => columns_of(one, out),
        Filter::IsNull(column) => {
            out.insert(*column);
        }
        Filter::Compare(column, _, side) => {
            out.insert(*column);
            if let Side::Column(other) = side {
                out.insert(*other);
            }
        }
    }
}

/// The number of a column for the ranges.
fn numbered(column: i16) -> u16 {
    (column - 1).cast_unsigned()
}

/// A filter that was checked, as the ranges take it.
fn asked(filter: &Filter, shapes: &Shapes) -> pushdown::Filter {
    let all = |all: &[Filter]| all.iter().map(|f| asked(f, shapes)).collect();
    match filter {
        Filter::All(some) => pushdown::Filter::All(all(some)),
        Filter::Any(some) => pushdown::Filter::Any(all(some)),
        Filter::Not(one) => pushdown::Filter::Not(Box::new(asked(one, shapes))),
        Filter::IsNull(column) => pushdown::Filter::IsNull(numbered(*column)),
        Filter::Compare(column, test, side) => {
            let side = match side {
                Side::Column(other) => pushdown::Side::Column(numbered(*other)),
                Side::Value(value) => pushdown::Side::Value(image(value)),
            };
            let order = shapes[column].order;
            pushdown::Filter::Compare(numbered(*column), order, test_of(*test), side)
        }
    }
}

/// What comes of a filter on the values of a row; `None` is null.
fn truth(filter: &Filter, shapes: &Shapes, row: &Row) -> Option<bool> {
    let some = |all: &[Filter], decides: bool| {
        let mut found = Some(!decides);
        for one in all {
            match truth(one, shapes, row) {
                Some(is) if is == decides => return Some(decides),
                None => found = None,
                Some(_) => {}
            }
        }
        found
    };
    match filter {
        Filter::All(all) => some(all, false),
        Filter::Any(all) => some(all, true),
        Filter::Not(one) => truth(one, shapes, row).map(|is| !is),
        Filter::IsNull(column) => Some(row.get(*column).is_none()),
        Filter::Compare(column, test, side) => {
            let left = row.get(*column)?;
            let right = match side {
                Side::Column(other) => row.get(*other)?,
                Side::Value(value) => value,
            };
            let found = shapes[column].order.compare(&image(left), &image(right));
            Some(test_of(*test).holds(found))
        }
    }
}

/// The value of a row as the range gave it: the name of the write and what it wrote.
fn stored(value: &[u8]) -> SqlResult<KvValue> {
    let (name, bytes) = value.split_first_chunk().ok_or_else(|| corrupted("a row"))?;
    Ok(KvValue { bytes: Rc::from(bytes), version: Version(*name), pending: None })
}

/// Which columns of a table are among some.
fn mask(table: &Table, columns: &BTreeSet<i16>) -> Rc<[bool]> {
    (1i16..).take(table.format.columns.len()).map(|n| columns.contains(&n)).collect()
}

/// The pages of some spans, one after another.
struct Pages {
    program: Rc<Program>,
    left: VecDeque<(usize, Span)>,
    at: Option<(usize, Box<dyn KvPages>)>,
}

/// What comes of asking for a page.
enum Next {
    /// The page and the number of its span.
    Page(usize, Page),
    End,
    /// The ranges do not do it.
    Never,
}

impl Pages {
    fn next(&mut self, reader: &Reader) -> SqlResult<Next> {
        loop {
            if let Some((span, pages)) = &mut self.at
                && let Some(page) = pages.next()?
            {
                return Ok(Next::Page(*span, page));
            }
            let Some((number, span)) = self.left.pop_front() else {
                self.at = None;
                return Ok(Next::End);
            };
            let pages = reader.kv.borrow_mut().work(span, reader.at, &self.program)?;
            let Some(pages) = pages else { return Ok(Next::Never) };
            self.at = Some((number, pages));
        }
    }
}

/// What a scan of rows asks of the ranges.
pub struct Pushed {
    program: Rc<Program>,
    shapes: Shapes,
    /// The whole filter, for the rows the ranges did not decide.
    filter: Filter,
    /// What they are not asked, for the rows they took.
    rest: Vec<Filter>,
    /// The columns read; `None` is all of them.
    needed: Option<Rc<[bool]>>,
    pages: Option<Pages>,
    /// They do not do it: the rows are read and looked at here.
    is_here: bool,
}

impl Pushed {
    /// The scan goes on from another place.
    pub(super) fn restart(&mut self) {
        self.pages = None;
    }

    /// The columns that have to be read.
    pub(super) fn needed(&self) -> Option<Rc<[bool]>> {
        self.needed.clone()
    }

    /// Whether the filter takes a row.
    pub(super) fn takes(&self, row: &Row) -> bool {
        truth(&self.filter, &self.shapes, row) == Some(true)
    }

    /// Reads the next rows, each with its place; `Some(false)` when there are no more, and `None` when the ranges have to be
    /// read without asking anything.
    pub(super) fn fill(
        &mut self,
        s: &mut Session,
        reader: &Reader,
        walk: &mut Walk,
        ahead: &mut VecDeque<(Place, StoredRow)>,
    ) -> SqlResult<Option<bool>> {
        if self.is_here {
            return Ok(None);
        }
        let program = &self.program;
        let pages = self.pages.get_or_insert_with(|| Pages {
            program: program.clone(),
            left: walk.left(),
            at: None,
        });
        let (span, page) = match pages.next(reader)? {
            Next::Page(span, page) => (span, page),
            Next::End => {
                walk.go_to(Place::End);
                return Ok(Some(false));
            }
            Next::Never => {
                self.is_here = true;
                return Ok(None);
            }
        };
        let reader = Reader { columns: self.needed(), ..reader.clone() };
        for (key, value, is_in) in page.rows {
            let Some(row) = decode(s, &reader, &key[PART_LEN..], &stored(&value)?)? else {
                continue;
            };
            let holds = |f: &Filter| truth(f, &self.shapes, &row.row) == Some(true);
            if if is_in { self.rest.iter().all(holds) } else { holds(&self.filter) } {
                ahead.push_back((Place::At(span, key), row));
            }
        }
        Ok(Some(true))
    }
}

/// Starts a scan of the part of a table at this place of so many, without the rows a filter does not take. `None` when it
/// cannot be told from the bytes of its columns.
pub fn filtered(
    s: &mut Session,
    reader: Reader,
    spec: &ScanSpec,
    filter: &Filter,
    part: (u32, u32),
) -> SqlResult<Option<Box<dyn RowScan>>> {
    let table = reader.table.clone();
    let is_of_rows = spec.index.is_none_or(|i| i == table.layout.owner);
    let mut shapes = Shapes::default();
    if !is_of_rows
        || !spec.order_by.is_empty()
        || part.0 >= part.1
        || is_system(&table.rel)
        || !check(s, &table, filter, &mut shapes, 0)?
    {
        return Ok(None);
    }
    let in_key = |f: &Filter| {
        let mut columns = BTreeSet::new();
        columns_of(f, &mut columns);
        columns.iter().any(|c| table.format.columns[*c as usize - 1].kind == Kind::InKey)
    };
    // The value of a column of the key is not in the row, where the range looks.
    let all = match filter {
        Filter::All(all) => all.clone(),
        one => vec![one.clone()],
    };
    let (rest, ranges): (Vec<Filter>, Vec<Filter>) = all.into_iter().partition(in_key);
    if ranges.is_empty() {
        return Ok(None);
    }
    let output = spec.columns.as_ref().map(|wanted| {
        let mut columns: BTreeSet<i16> = wanted.iter().copied().filter(|c| *c > 0).collect();
        // The conditions on the key are looked at here.
        columns.extend(table.layout.key.iter().map(|k| k.attnum));
        rest.iter().for_each(|f| columns_of(f, &mut columns));
        columns
    });
    let needed = output.clone().map(|mut columns| {
        columns_of(filter, &mut columns);
        mask(&table, &columns)
    });
    let program = Program {
        kinds: table.format.kinds().to_vec(),
        filter: Some(asked(&Filter::All(ranges), &shapes)),
        output: Output::Rows(output.map(|c| c.into_iter().map(numbered).collect())),
    };
    if !program.check() {
        return Ok(None);
    }
    let part = Some(part).filter(|p| p.1 > 1);
    let mut scan = OrderedScan::new(s, reader, spec.clone(), part)?;
    scan.pushed = Some(Pushed {
        program: Rc::new(program),
        shapes,
        filter: filter.clone(),
        rest,
        needed,
        pages: None,
        is_here: false,
    });
    Ok(Some(Box::new(scan)))
}

/// A scan that adds rows up.
struct Groups {
    reader: Reader,
    shapes: Shapes,
    filter: Option<Filter>,
    by: Vec<i16>,
    calls: Vec<Call>,
    pages: Pages,
    ready: VecDeque<Group>,
}

/// Starts to add up the rows of the part of a table at this place of so many. `None` when the ranges do not do it.
pub fn groups(
    s: &mut Session,
    reader: Reader,
    filter: Option<&Filter>,
    (by, calls): (&[i16], &[Call]),
    part: (u32, u32),
) -> SqlResult<Option<Box<dyn GroupScan>>> {
    let table = reader.table.clone();
    let mut shapes = Shapes::default();
    if part.0 >= part.1 || is_system(&table.rel) {
        return Ok(None);
    }
    if let Some(filter) = filter
        && !check(s, &table, filter, &mut shapes, 0)?
    {
        return Ok(None);
    }
    let mut columns = BTreeSet::new();
    filter.iter().for_each(|f| columns_of(f, &mut columns));
    for column in by {
        if shape(s, &table, *column)?.is_none() {
            return Ok(None);
        }
        columns.insert(*column);
    }
    let mut asked_calls = Vec::with_capacity(calls.len());
    for call in calls {
        let best = match call {
            Call::Min(column) | Call::Max(column) => {
                let Some(of) = shape(s, &table, *column)?.filter(|of| of.is_ranked) else {
                    return Ok(None);
                };
                shapes.insert(*column, of);
                of.order
            }
            Call::Sum(column) => {
                let integers = [INT2OID, INT4OID, INT8OID];
                if !shape(s, &table, *column)?.is_some_and(|of| integers.contains(&of.base)) {
                    return Ok(None);
                }
                Order::Signed
            }
            Call::Rows | Call::Count(_) => Order::Signed,
        };
        if let Call::Count(c) | Call::Sum(c) | Call::Min(c) | Call::Max(c) = call {
            if place(&table, *c).is_none() {
                return Ok(None);
            }
            columns.insert(*c);
        }
        asked_calls.push(match call {
            Call::Rows => pushdown::Call::Rows,
            Call::Count(c) => pushdown::Call::Count(numbered(*c)),
            Call::Sum(c) => pushdown::Call::Sum(numbered(*c)),
            Call::Min(c) => pushdown::Call::Min(numbered(*c), best),
            Call::Max(c) => pushdown::Call::Max(numbered(*c), best),
        });
    }
    let program = Program {
        kinds: table.format.kinds().to_vec(),
        filter: filter.map(|f| asked(f, &shapes)),
        output: Output::Groups {
            by: by.iter().copied().map(numbered).collect(),
            calls: asked_calls,
        },
    };
    // Neither is it done when a column is of the key, which is not in the row.
    if !program.check() {
        return Ok(None);
    }
    let whole = vec![Span::prefix(table.row_key(&[]))];
    let spans = if part.1 == 1 { whole } else { part::of(&reader.kv, reader.at, whole, part)? };
    let left = spans.into_iter().enumerate().collect();
    let mut scan = Groups {
        reader: Reader { columns: Some(mask(&table, &columns)), ..reader },
        shapes,
        filter: filter.cloned(),
        by: by.to_vec(),
        calls: calls.to_vec(),
        pages: Pages { program: Rc::new(program), left, at: None },
        ready: VecDeque::new(),
    };
    if by.is_empty() {
        // It is there also without rows.
        scan.ready.push_back((Vec::new(), calls.iter().map(|c| start(*c)).collect()));
    }
    Ok(if scan.fill(s)?.is_some() { Some(Box::new(scan)) } else { None })
}

fn start(call: Call) -> State {
    match call {
        Call::Rows | Call::Count(_) => State::Count(0),
        Call::Sum(_) => State::Sum(0, 0),
        Call::Min(_) | Call::Max(_) => State::Best(None),
    }
}

/// What a call adds up of one row.
fn alone(call: Call, row: &Row) -> SqlResult<State> {
    Ok(match call {
        Call::Rows => State::Count(1),
        Call::Count(column) => State::Count(i64::from(row.get(column).is_some())),
        Call::Sum(column) => match row.get(column) {
            None => State::Sum(0, 0),
            Some(Datum::Int2(n)) => State::Sum(i128::from(*n), 1),
            Some(Datum::Int4(n)) => State::Sum(i128::from(*n), 1),
            Some(Datum::Int8(n)) => State::Sum(i128::from(*n), 1),
            Some(_) => return Err(SqlError::internal("a sum of what is not a whole number")),
        },
        Call::Min(column) | Call::Max(column) => State::Best(row.get(column).cloned()),
    })
}

impl Groups {
    /// The value of a column from the bytes the range gave.
    fn value(&self, column: i16, bytes: &[u8]) -> SqlResult<Datum> {
        self.reader.table.format.columns[column as usize - 1].plain(bytes)
    }

    fn group(&self, by: &GroupKey, states: Vec<pushdown::State>) -> SqlResult<Group> {
        let values = self.by.iter().zip(by).map(|(column, bytes)| {
            bytes.as_ref().map(|bytes| self.value(*column, bytes)).transpose()
        });
        let count = |n| i64::try_from(n).map_err(|_| SqlError::internal("too many rows"));
        let states = self.calls.iter().zip(states).map(|(call, state)| {
            Ok(match (state, call) {
                (pushdown::State::Count(n), _) => State::Count(count(n)?),
                (pushdown::State::Sum(sum, n), _) => State::Sum(sum, count(n)?),
                (pushdown::State::Best(Some(bytes)), Call::Min(c) | Call::Max(c)) => {
                    State::Best(Some(self.value(*c, &bytes)?))
                }
                (pushdown::State::Best(_), _) => State::Best(None),
            })
        });
        Ok((values.collect::<SqlResult<_>>()?, states.collect::<SqlResult<_>>()?))
    }

    /// Reads the next page; `Some(false)` when there are no more, and `None` when the ranges do not do it.
    fn fill(&mut self, s: &mut Session) -> SqlResult<Option<bool>> {
        let page = match self.pages.next(&self.reader)? {
            Next::Page(_, page) => page,
            Next::End => return Ok(Some(false)),
            Next::Never => return Ok(None),
        };
        for (by, states) in page.groups {
            let group = self.group(&by, states)?;
            self.ready.push_back(group);
        }
        for (key, value, is_in) in page.rows {
            let Some(row) = decode(s, &self.reader, &key[PART_LEN..], &stored(&value)?)? else {
                continue;
            };
            let holds = |f: &Filter| truth(f, &self.shapes, &row.row) == Some(true);
            if is_in || self.filter.as_ref().is_none_or(holds) {
                let by = self.by.iter().map(|c| row.row.get(*c).cloned()).collect();
                let states = self.calls.iter().map(|c| alone(*c, &row.row));
                self.ready.push_back((by, states.collect::<SqlResult<_>>()?));
            }
        }
        Ok(Some(true))
    }
}

impl GroupScan for Groups {
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Group>> {
        loop {
            if let Some(group) = self.ready.pop_front() {
                return Ok(Some(group));
            }
            s.check()?;
            let more = self.fill(s);
            account(s, &self.reader.kv);
            match more? {
                Some(true) => {}
                Some(false) => return Ok(None),
                None => return Err(SqlError::internal("the ranges stopped adding rows up")),
            }
        }
    }
}
