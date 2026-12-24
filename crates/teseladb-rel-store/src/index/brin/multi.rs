//! Translated from access/brin/brin_minmax_multi.c of the reference (see NOTICE): several ranges of values and some
//! values apart.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions::F_ARRAY_OUT;
use teseladb_rel_core::ids::pg_type::{PG_BRIN_MINMAX_MULTI_SUMMARYOID, TEXTOID};
use teseladb_rel_core::index_support::{
    BrinAdd, BrinClass, BrinConsistent, BrinOpcInfo, Extra, OpclassOptions, PLACEHOLDER, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlResult};

use super::bloom::{no_input, send};
use super::minmax::{by, holds};
use super::{MOST_ROWS_PER_PAGE, lacks, put_row, take_row, unknown};
use crate::index::options::{self, Number};
use crate::index::order::sort;
use crate::key::corrupted;
use crate::row::{Column, RowFormat};
use crate::scan::condition::element_layout;

type Result = SqlResult<Option<Datum>>;

/// The function the class adds, which says how far two values are.
const DISTANCE: usize = 11;

/// `MINMAX_BUFFER_FACTOR`, `MINMAX_BUFFER_MIN` and `MINMAX_BUFFER_MAX`: the values kept while some are being added.
const BUFFER_FACTOR: usize = 10;
const BUFFER: (usize, usize) = (256, 8192);
/// The bytes before the values: the type, how many ranges and values there are and the most there can be.
const HEADER: usize = 16;

const VALUES_PER_RANGE: Number =
    Number { name: "values_per_range", default: 32.0, least: 8.0, most: 256.0, whole: true };

/// The order of the values of a column.
#[derive(Clone, Copy)]
struct Order {
    less: Oid,
    collation: Oid,
}

impl Order {
    fn less(self, s: &mut Session, a: &Datum, b: &Datum) -> SqlResult<bool> {
        holds(s, self.less, self.collation, a, b)
    }

    fn compare(self, s: &mut Session, a: &Datum, b: &Datum) -> SqlResult<Ordering> {
        if self.less(s, a, b)? {
            return Ok(Ordering::Less);
        }
        Ok(if self.less(s, b, a)? { Ordering::Greater } else { Ordering::Equal })
    }
}

/// A range, or a value when `alone`.
#[derive(Clone)]
struct Piece {
    least: Datum,
    most: Datum,
    alone: bool,
}

/// What a summary knows.
#[derive(Clone)]
struct Ranges {
    type_oid: Oid,
    /// In order; none touches another.
    ranges: Vec<(Datum, Datum)>,
    /// Those that no range has, the first `sorted` of them in order.
    values: Vec<Datum>,
    sorted: usize,
    /// The most values while some are being added, and once they are.
    room: usize,
    target: usize,
}

impl Ranges {
    fn new(type_oid: Oid, target: usize, pages: u32) -> Ranges {
        let rows = MOST_ROWS_PER_PAGE as usize * pages as usize;
        let room = (target * BUFFER_FACTOR).min(rows).max(target).clamp(BUFFER.0, BUFFER.1);
        Ranges { type_oid, ranges: Vec::new(), values: Vec::new(), sorted: 0, room, target }
    }

    /// The values it takes to keep it.
    fn len(&self) -> usize {
        2 * self.ranges.len() + self.values.len()
    }

    /// `brin_range_serialize`. The values have to be in order.
    fn write(&self, s: &mut Session) -> SqlResult<Datum> {
        let mut out = self.type_oid.0.to_le_bytes().to_vec();
        for count in [self.ranges.len(), self.values.len(), self.target] {
            out.extend((count as u32).to_le_bytes());
        }
        let ends = self.ranges.iter().flat_map(|(a, b)| [a, b]);
        let all: Vec<_> = ends.chain(&self.values).cloned().map(Some).collect();
        let format = format(s, self.type_oid, all.len())?;
        put_row(s, &format, all, &mut out)?;
        Ok(Datum::bytes(out))
    }

    /// `brin_range_deserialize`.
    fn read(s: &mut Session, value: Option<&Datum>, pages: u32) -> SqlResult<Ranges> {
        let bad = || corrupted("a summary of an index");
        let bytes = value.ok_or_else(bad)?.as_bytes()?;
        let (header, mut rest) = bytes.split_first_chunk::<HEADER>().ok_or_else(bad)?;
        let word =
            |i: usize| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]);
        let (type_oid, ranges, values) = (Oid(word(0)), word(4) as usize, word(8) as usize);
        if ranges.max(values) > BUFFER.1 {
            return Err(bad());
        }
        let format = format(s, type_oid, 2 * ranges + values)?;
        let all: Option<Vec<Datum>> = take_row(s, &format, &mut rest)?.into_iter().collect();
        let all = all.ok_or_else(bad)?;
        let (pairs, _) = all[..2 * ranges].as_chunks::<2>();
        let pairs = pairs.iter().map(|[a, b]| (a.clone(), b.clone())).collect();
        Ok(Ranges {
            ranges: pairs,
            values: all[2 * ranges..].to_vec(),
            sorted: values,
            ..Ranges::new(type_oid, word(12) as usize, pages)
        })
    }

    /// `range_deduplicate_values`.
    fn sort_values(&mut self, s: &mut Session, order: Order) -> SqlResult<()> {
        if self.sorted == self.values.len() {
            return Ok(());
        }
        let all = std::mem::take(&mut self.values);
        for value in sort(all, &mut |a, b| order.compare(s, a, b))? {
            let same = match self.values.last() {
                Some(last) => order.compare(s, last, &value)?.is_eq(),
                None => false,
            };
            if !same {
                self.values.push(value);
            }
        }
        self.sorted = self.values.len();
        Ok(())
    }

    /// `range_contains_value`, without looking at those that are not in order yet.
    fn contains(&self, s: &mut Session, order: Order, value: &Datum) -> SqlResult<bool> {
        let (mut start, mut end) = (0, self.ranges.len());
        while start < end {
            let middle = (start + end) / 2;
            let (least, most) = &self.ranges[middle];
            if order.less(s, value, least)? {
                end = middle;
            } else if order.less(s, most, value)? {
                start = middle + 1;
            } else {
                return Ok(true);
            }
        }
        let (mut start, mut end) = (0, self.sorted);
        while start < end {
            let middle = (start + end) / 2;
            match order.compare(s, value, &self.values[middle])? {
                Ordering::Less => end = middle,
                Ordering::Greater => start = middle + 1,
                Ordering::Equal => return Ok(true),
            }
        }
        Ok(false)
    }

    /// `fill_expanded_ranges`.
    fn pieces(&self) -> Vec<Piece> {
        let ranges = self.ranges.iter();
        let ranges = ranges.map(|(a, b)| Piece { least: a.clone(), most: b.clone(), alone: false });
        let values = self.values.iter();
        let values = values.map(|v| Piece { least: v.clone(), most: v.clone(), alone: true });
        ranges.chain(values).collect()
    }

    /// `store_expanded_ranges`.
    fn set(&mut self, pieces: Vec<Piece>) {
        let (alone, ranges): (Vec<_>, Vec<_>) = pieces.into_iter().partition(|p| p.alone);
        self.ranges = ranges.into_iter().map(|p| (p.least, p.most)).collect();
        self.values = alone.into_iter().map(|p| p.least).collect();
        self.sorted = self.values.len();
    }

    /// Puts together the pieces that are nearest until no more than `most` values are kept.
    fn shrink(&mut self, s: &mut Session, sides: &Sides, most: usize) -> SqlResult<()> {
        let pieces = in_order(s, sides.order, self.pieces())?;
        let pieces = reduce(s, sides, pieces, most)?;
        self.set(pieces);
        Ok(())
    }

    /// `range_add_value`, with `ensure_free_space_in_buffer`.
    fn add(&mut self, s: &mut Session, sides: &Sides, value: Datum) -> SqlResult<bool> {
        let mut changed = false;
        if self.len() >= self.room {
            changed = true;
            self.sort_values(s, sides.order)?;
            if self.len() > self.room / 2 {
                self.shrink(s, sides, self.room / 2)?;
            }
        }
        if self.contains(s, sides.order, &value)? {
            return Ok(changed);
        }
        self.values.push(value);
        if self.values.len() == 1 {
            self.sorted = 1;
        }
        Ok(true)
    }

    /// `compactify_ranges`.
    fn finish(&mut self, s: &mut Session, sides: &Sides) -> SqlResult<()> {
        if self.len() <= self.target && self.sorted == self.values.len() {
            return Ok(());
        }
        self.shrink(s, sides, self.target)
    }
}

/// The functions that work with the values of a column.
struct Sides {
    order: Order,
    distance: Oid,
}

impl Sides {
    fn of(
        s: &mut Session,
        class: &BrinClass,
        of: Oid,
        (collation, attribute): (Oid, i16),
    ) -> SqlResult<Sides> {
        let less = class.operator(s, (of, of), by::LESS)?;
        let distance = class.function(DISTANCE).ok_or_else(|| lacks(DISTANCE, attribute))?;
        Ok(Sides { order: Order { less, collation }, distance })
    }
}

fn format(s: &mut Session, type_oid: Oid, count: usize) -> SqlResult<RowFormat> {
    let mut format = RowFormat::new(vec![Column::of(element_layout(s, type_oid)?); count]);
    format.whole = true;
    Ok(format)
}

/// `sort_expanded_ranges`.
fn in_order(s: &mut Session, order: Order, pieces: Vec<Piece>) -> SqlResult<Vec<Piece>> {
    let mut compare = |a: &Piece, b: &Piece| {
        let least = order.compare(s, &a.least, &b.least)?;
        if least.is_ne() { Ok(least) } else { order.compare(s, &a.most, &b.most) }
    };
    let sorted = sort(pieces, &mut compare)?;
    let mut out: Vec<Piece> = Vec::with_capacity(sorted.len());
    for piece in sorted {
        let same = match out.last() {
            Some(last) => compare(last, &piece)?.is_eq(),
            None => false,
        };
        if !same {
            out.push(piece);
        }
    }
    Ok(out)
}

/// `merge_overlapping_ranges`.
fn join(s: &mut Session, order: Order, pieces: Vec<Piece>) -> SqlResult<Vec<Piece>> {
    let mut out: Vec<Piece> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        let Some(last) = out.last_mut() else {
            out.push(piece);
            continue;
        };
        if order.less(s, &last.most, &piece.least)? {
            out.push(piece);
            continue;
        }
        if order.less(s, &last.most, &piece.most)? {
            last.most = piece.most;
        }
        last.alone = false;
    }
    Ok(out)
}

/// `reduce_expanded_ranges`, with `build_distances`: the ends of all and those of the longest gaps are kept.
fn reduce(
    s: &mut Session,
    Sides { order, distance }: &Sides,
    pieces: Vec<Piece>,
    most: usize,
) -> SqlResult<Vec<Piece>> {
    let keep = (most / 2).saturating_sub(1);
    if keep + 1 >= pieces.len() {
        return Ok(pieces);
    }
    let mut gaps = Vec::with_capacity(pieces.len() - 1);
    for (i, pair) in pieces.windows(2).enumerate() {
        let ends = [Some(pair[0].most.clone()), Some(pair[1].least.clone())];
        let far = s.call(*distance, order.collation, &ends)?;
        gaps.push((far.map_or(Ok(0.0), |f| f.as_f64())?, i));
    }
    gaps.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    let mut kept: Vec<usize> = gaps[..keep].iter().map(|(_, i)| *i).collect();
    kept.sort_unstable();
    let mut out = Vec::with_capacity(keep + 1);
    let mut start = 0;
    for end in kept.into_iter().chain([pieces.len() - 1]) {
        let (least, most) = (pieces[start].least.clone(), pieces[end].most.clone());
        let alone = order.compare(s, &least, &most)?.is_eq();
        out.push(Piece { least, most, alone });
        start = end + 1;
    }
    Ok(out)
}

fn info(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinOpcInfo>(c)?;
    *call.set() =
        BrinOpcInfo { stored: vec![PG_BRIN_MINMAX_MULTI_SUMMARYOID], regular_nulls: true };
    Ok(None)
}

fn target(options: &Extra) -> usize {
    let given = options.as_ref().and_then(|o| o.downcast_ref::<[f64; 1]>());
    given.map_or(VALUES_PER_RANGE.default, |[v]| *v) as usize
}

fn add_value(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinAdd>(c)?;
    let (class, of) = (call.get().class.clone(), call.get().type_oid);
    let place = (c.collation, call.get().column.attribute);
    let sides = Sides::of(s, &class, of, place)?;
    let memory = call.get().memory.clone();
    let memory = memory.and_then(|m| m.downcast::<RefCell<Ranges>>().ok());
    if call.get().finish {
        if let Some(memory) = memory {
            let mut ranges = memory.borrow().clone();
            ranges.finish(s, &sides)?;
            call.set().column.values = vec![Some(ranges.write(s)?)];
        }
        return Ok(Some(true.into()));
    }
    let (first, pages) = (call.get().column.all_nulls, class.pages_per_range);
    let memory = match memory {
        Some(memory) => memory,
        None if first => Rc::new(RefCell::new(Ranges::new(of, target(&call.options), pages))),
        None => {
            let written = call.get().column.values.first().cloned().flatten();
            Rc::new(RefCell::new(Ranges::read(s, written.as_ref(), pages)?))
        }
    };
    let changed = memory.borrow_mut().add(s, &sides, c.arg(2)?.clone())?;
    let mut call = call.set();
    call.memory = Some(memory);
    call.column.all_nulls = false;
    Ok(Some((changed || first).into()))
}

fn union(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinAdd>(c)?;
    let (class, of) = (call.get().class.clone(), call.get().type_oid);
    let place = (c.collation, call.get().column.attribute);
    let sides = Sides::of(s, &class, of, place)?;
    let [a, b] =
        [&call.get().column, &call.get().other].map(|v| v.values.first().cloned().flatten());
    let mut a = Ranges::read(s, a.as_ref(), class.pages_per_range)?;
    let b = Ranges::read(s, b.as_ref(), class.pages_per_range)?;
    let pieces = a.pieces().into_iter().chain(b.pieces()).collect();
    let pieces = in_order(s, sides.order, pieces)?;
    let pieces = join(s, sides.order, pieces)?;
    a.set(reduce(s, &sides, pieces, a.target)?);
    let written = a.write(s)?;
    call.set().column.values = vec![Some(written)];
    Ok(None)
}

fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinConsistent>(c)?;
    let (class, of, keys) =
        (call.get().class.clone(), call.get().type_oid, call.get().keys.clone());
    let written = call.get().column.values.first().cloned().flatten();
    let ranges = Ranges::read(s, written.as_ref(), class.pages_per_range)?;
    'pieces: for piece in ranges.pieces() {
        for key in keys.iter() {
            let Some(value) = &key.argument else { continue };
            let mut test = |strategy: u16, end: &Datum| {
                let function = class.operator(s, (of, key.subtype), strategy)?;
                holds(s, function, key.collation, end, value)
            };
            let met = match key.strategy {
                by::LESS | by::LESS_EQUAL => test(key.strategy, &piece.least)?,
                by::EQUAL if piece.alone => test(key.strategy, &piece.least)?,
                by::EQUAL => !test(by::GREATER, &piece.least)? && !test(by::LESS, &piece.most)?,
                by::GREATER_EQUAL | by::GREATER => test(key.strategy, &piece.most)?,
                other => return Err(unknown(other)),
            };
            if !met {
                continue 'pieces;
            }
        }
        return Ok(Some(true.into()));
    }
    Ok(Some(false.into()))
}

fn read_options(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<OpclassOptions>(c)?;
    let made = options::read(&call.get().given, [VALUES_PER_RANGE])?;
    call.set().made = Some(Rc::new(made));
    Ok(Some(PLACEHOLDER))
}

fn input(_: &mut Session, _: &mut FnCall<'_>) -> Result {
    Err(no_input("brin_minmax_multi_summary"))
}

/// Some texts as the text of an array of them.
fn list(s: &mut Session, texts: Vec<String>) -> SqlResult<String> {
    let layout = element_layout(s, TEXTOID)?;
    let values = texts.into_iter().map(|t| Some(Datum::text(t))).collect();
    let array = Array::vector(TEXTOID, values).to_datum(layout)?;
    let text = s.call(F_ARRAY_OUT, Oid::INVALID, &[Some(array)])?;
    text.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))
}

fn output(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let ranges = Ranges::read(s, Some(c.arg(0)?), 1)?;
    let function = s.type_info(ranges.type_oid)?.io[1];
    let mut text = |value: &Datum| -> SqlResult<String> {
        let text = s.call(function, Oid::INVALID, &[Some(value.clone())])?;
        text.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))
    };
    let mut pairs = Vec::with_capacity(ranges.ranges.len());
    for (a, b) in &ranges.ranges {
        pairs.push(format!("{} ... {}", text(a)?, text(b)?));
    }
    let values = ranges.values.iter().map(text).collect::<SqlResult<Vec<_>>>()?;
    let mut out = format!(
        "{{nranges: {}  nvalues: {}  maxvalues: {}",
        pairs.len(),
        values.len(),
        ranges.target
    );
    for (name, texts) in [("ranges", pairs), ("values", values)] {
        if !texts.is_empty() {
            out += &format!(" {name}: {}", list(s, texts)?);
        }
    }
    Ok(Some(Datum::text(out + "}")))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("brin_minmax_multi_opcinfo", info),
        ("brin_minmax_multi_add_value", add_value),
        ("brin_minmax_multi_consistent", consistent),
        ("brin_minmax_multi_union", union),
        ("brin_minmax_multi_options", read_options),
        ("brin_minmax_multi_summary_in", input),
        ("brin_minmax_multi_summary_out", output),
        ("brin_minmax_multi_summary_recv", input),
        ("brin_minmax_multi_summary_send", send),
    ]);
}
