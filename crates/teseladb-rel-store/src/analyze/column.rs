//! What is known of a column while its statistics are worked out: `VacAttrStats` of the reference.

use std::rc::Rc;

use teseladb_rel_catalog::lsyscache::STATISTIC_NUM_SLOTS;
use teseladb_rel_catalog::typcache;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::{pg_statistic as st, pg_type as t};
use teseladb_rel_core::relation::{ElementLayout, Storage, TypeInfo};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};

use super::{arrays, lexemes, ranges, standard};

/// The values of more bytes are taken as if each were different from the others.
pub const WIDEST: usize = 1024;
/// The bytes of a value kept apart in its row.
pub const APART: usize = 18;
/// The bytes a value of variable length takes besides its own when it is short.
const SHORT_HEADER: usize = 1;
/// The same when it is not.
pub const HEADER: usize = 4;
/// The most bytes of a short value, with its header.
pub const SHORT: usize = 127;

/// A kind of statistics of a column.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slot {
    /// `stakind`.
    pub kind: i16,
    /// `staop`.
    pub operator: Oid,
    /// `stacoll`.
    pub collation: Oid,
    /// `stanumbers`.
    pub numbers: Option<Vec<f32>>,
    /// `stavalues`, with the type of the values and its layout.
    pub values: Option<(Oid, ElementLayout, Vec<Datum>)>,
}

/// The statistics of a column.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    /// `stanullfrac`.
    pub null_fraction: f32,
    /// `stawidth`.
    pub width: i32,
    /// `stadistinct`.
    pub distinct: f32,
    /// The kinds of statistics.
    pub slots: Vec<Slot>,
}

impl Stats {
    /// `build_statistic_tuple`: its row in `pg_statistic`.
    pub fn row(&self, relation: Oid, number: i16, inherited: bool) -> SqlResult<Row> {
        if self.slots.len() > STATISTIC_NUM_SLOTS as usize {
            return Err(SqlError::internal("too many statistics for a column"));
        }
        let mut row = vec![None; st::NATTS_PG_STATISTIC as usize];
        let mut put = |column: i16, value: Datum| row[column as usize - 1] = Some(value);
        put(st::STARELID, relation.into());
        put(st::STAATTNUM, number.into());
        put(st::STAINHERIT, inherited.into());
        put(st::STANULLFRAC, self.null_fraction.into());
        put(st::STAWIDTH, self.width.into());
        put(st::STADISTINCT, self.distinct.into());
        for i in 0..STATISTIC_NUM_SLOTS {
            let empty = Slot::default();
            let slot = self.slots.get(i as usize).unwrap_or(&empty);
            put(st::STAKIND1 + i, slot.kind.into());
            put(st::STAOP1 + i, slot.operator.into());
            put(st::STACOLL1 + i, slot.collation.into());
            if let Some(numbers) = &slot.numbers {
                put(st::STANUMBERS1 + i, floats(numbers)?);
            }
            if let Some((type_oid, layout, values)) = &slot.values {
                let values = values.iter().cloned().map(Some).collect();
                put(st::STAVALUES1 + i, Array::vector(*type_oid, values).to_datum(*layout)?);
            }
        }
        Ok(Row(row))
    }
}

/// An array of `real`.
pub fn floats(numbers: &[f32]) -> SqlResult<Datum> {
    let layout = ElementLayout::builtin(t::FLOAT4OID)
        .ok_or_else(|| SqlError::internal("real has no layout"))?;
    let values = numbers.iter().map(|n| Some((*n).into())).collect();
    Array::vector(t::FLOAT4OID, values).to_datum(layout)
}

/// The values of a column in the rows of a sample.
pub struct Values<'a> {
    /// The value in each row.
    pub values: &'a [Option<Datum>],
    /// What is in the place of a value kept apart, which was not read.
    pub apart: &'a Datum,
    /// How many rows there are in all.
    pub total: f64,
}

/// What stands for the values kept apart. It is told by where it is, not by its bytes.
pub fn apart() -> Datum {
    Datum::Bytes(Rc::from(&b"apart"[..]))
}

/// Whether a value is the one that stands for those kept apart.
pub fn is_the_same(value: &Datum, apart: &Datum) -> bool {
    match (value, apart) {
        (Datum::Bytes(a), Datum::Bytes(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

impl Values<'_> {
    fn is_apart(&self, value: &Datum) -> bool {
        is_the_same(value, self.apart)
    }

    /// Whether a value is too wide to look at.
    pub fn is_wide(&self, value: &Datum) -> bool {
        self.is_apart(value) || matches!(value, Datum::Bytes(b) if b.len() + HEADER > WIDEST)
    }

    /// The bytes a value of a type of variable length takes in a row.
    pub fn width(&self, column: &Column, value: &Datum) -> f64 {
        if self.is_apart(value) {
            return APART as f64;
        }
        stored_width(&column.info, column.packed, value) as f64
    }
}

/// The bytes a value of a type of variable length takes in a row of the reference, with its header.
pub fn stored_width(info: &TypeInfo, packed: bool, value: &Datum) -> usize {
    let Datum::Bytes(bytes) = value else { return 0 };
    let length = match info.layout.length {
        -1 if info.element.is_valid() => array_length(bytes),
        _ => bytes.len(),
    };
    let header = match info.layout.length {
        // A text that ends in a zero.
        -2 => 1,
        _ if !packed || length + SHORT_HEADER > SHORT => HEADER,
        _ => SHORT_HEADER,
    };
    length + header
}

/// The bytes of an array of the reference after its header, which counts where the elements are aligned: here it does not.
fn array_length(bytes: &[u8]) -> usize {
    let number = |at: usize| {
        let four = bytes.get(at..at + 4).and_then(|b| b.try_into().ok());
        four.map_or(0, i32::from_le_bytes).max(0) as usize
    };
    let dimensions = number(0).min(6);
    let mut before = 12 + 8 * dimensions;
    if number(4) > 0 {
        let elements: usize = (0..dimensions).map(|i| number(12 + 4 * i)).product();
        before += elements.div_ceil(8);
    }
    let (here, there) = (before.next_multiple_of(8), (HEADER + before).next_multiple_of(8));
    bytes.len().saturating_sub(here) + there - HEADER
}

/// How the statistics of a column are worked out.
#[derive(Clone, Debug, PartialEq)]
pub enum Method {
    /// Only its nulls and its width: its values have no equality.
    Trivial,
    /// The most common values: its values have no order.
    Distinct,
    /// The most common values, the histogram and the correlation.
    Scalar,
    /// Those of its arrays and of their elements.
    Array(Box<Method>, arrays::Element),
    /// The bounds and the lengths of its ranges.
    Range,
    /// The most common words.
    Lexemes,
}

/// A column to work out the statistics of.
#[derive(Clone, Debug)]
pub struct Column {
    /// Its number in the table or in the index.
    pub number: i16,
    /// Its type.
    pub info: Rc<TypeInfo>,
    /// Its collation.
    pub collation: Oid,
    /// How many values and bins are kept.
    pub target: i32,
    /// The operator of equality of its type.
    pub equal: Oid,
    /// The one of less than.
    pub less: Oid,
    /// How its statistics are worked out.
    pub method: Method,
    /// Whether its short values have a short header, as those read from a table do.
    pub packed: bool,
}

impl Column {
    /// Gets ready to work out the statistics of some values. `None` when they have none.
    pub fn new(
        s: &mut Session,
        number: i16,
        (type_oid, collation): (Oid, Oid),
        target: i32,
    ) -> SqlResult<Option<Column>> {
        let info = s.type_info(type_oid)?;
        let target =
            if target < 0 { s.guc.int("default_statistics_target", 100) as i32 } else { target };
        let mut column = Column {
            number,
            info: info.clone(),
            collation,
            target,
            equal: Oid::INVALID,
            less: Oid::INVALID,
            method: Method::Trivial,
            packed: info.row.need(t::TYPSTORAGE)?.as_char()? != t::TYPSTORAGE_PLAIN,
        };
        let function = info.row.oid(t::TYPANALYZE)?;
        match function {
            f::F_RANGE_TYPANALYZE | f::F_MULTIRANGE_TYPANALYZE => column.method = Method::Range,
            f::F_TS_TYPANALYZE => column.method = Method::Lexemes,
            Oid::INVALID | f::F_ARRAY_TYPANALYZE => {
                let can = typcache::lookup(s, type_oid)?;
                (column.equal, column.less) = (can.eq_opr, can.lt_opr);
                if column.equal.is_valid() {
                    let ordered = column.less.is_valid();
                    column.method = if ordered { Method::Scalar } else { Method::Distinct };
                }
                if function == f::F_ARRAY_TYPANALYZE
                    && let Some(element) = arrays::Element::of(s, type_oid, collation)?
                {
                    column.method = Method::Array(Box::new(column.method), element);
                }
            }
            // Only a function in C takes what this one would be given.
            other => {
                let text = format!("function {other} cannot work out the statistics of a type");
                return Err(SqlError::unsupported(text));
            }
        }
        Ok((column.least_rows() > 0).then_some(column))
    }

    /// How many rows are enough.
    pub fn least_rows(&self) -> i32 {
        self.target.saturating_mul(300)
    }

    /// Whether its values take a variable number of bytes.
    pub fn varies(&self) -> bool {
        self.info.layout.length < 0 && self.info.layout.storage == Storage::Bytes
    }

    /// `typlen`, or the mean of the widths.
    pub fn mean_width(&self, total: f64, present: usize) -> i32 {
        if self.varies() { (total / present as f64) as i32 } else { self.info.layout.length.into() }
    }

    /// Works out its statistics; `None` without rows.
    pub fn compute(&self, s: &mut Session, values: &Values<'_>) -> SqlResult<Option<Stats>> {
        if values.values.is_empty() {
            return Ok(None);
        }
        if values.values.iter().all(Option::is_none) {
            let width = if self.varies() { 0 } else { self.info.layout.length.into() };
            return Ok(Some(Stats { null_fraction: 1.0, width, ..Stats::default() }));
        }
        self.compute_by(s, &self.method, values).map(Some)
    }

    /// Works them out in a way, when there is some value.
    fn compute_by(
        &self,
        s: &mut Session,
        method: &Method,
        values: &Values<'_>,
    ) -> SqlResult<Stats> {
        match method {
            Method::Trivial => Ok(standard::trivial(self, values)),
            Method::Distinct => standard::distinct(s, self, values),
            Method::Scalar => standard::scalar(s, self, values),
            Method::Array(whole, element) => {
                let stats = self.compute_by(s, whole, values)?;
                arrays::compute(s, self, element, values, stats)
            }
            Method::Range => ranges::compute(s, self, values),
            Method::Lexemes => lexemes::compute(s, self, values),
        }
    }
}
