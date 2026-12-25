//! The comparison of rows by some of their columns. Translated from utils/sort/sortsupport.c and from
//! ApplySortComparator of utils/sortsupport.h of the reference (see NOTICE).

use std::cmp::Ordering;

use teseladb_rel_core::{Datum, Oid, Row, Session, SqlResult, functions as f};

use crate::lookup::{Site, sort_function};
use crate::state::Slot;

/// A column to compare by.
struct SortKey {
    column: i16,
    site: Site,
    /// Whether two values of the same kind compare as numbers, without a call.
    plain: bool,
    /// Whether many of them are sorted by the bytes of the number.
    by_bytes: bool,
    descending: bool,
    nulls_first: bool,
}

/// A row to sort, with what its first column needs to be compared.
#[derive(Debug, Default)]
pub(crate) struct Entry {
    pub null: bool,
    /// The byte the entries are being parted by.
    pub byte: u8,
    /// A number whose order is that of the first column.
    pub number: u64,
    pub slot: Slot,
}

/// The number of a value whose order is that of numbers. Those of a type are in the order of their values.
fn number(value: &Datum) -> SqlResult<u64> {
    Ok(match value {
        Datum::Int4(v) => u64::from(*v as u32 ^ 1 << 31),
        Datum::Oid(v) => u64::from(v.0),
        Datum::Int2(v) => u64::from(*v as u16 ^ 1 << 15),
        other => other.as_i64()? as u64 ^ 1 << 63,
    })
}

/// The columns to compare by, the first ones first.
#[derive(Default)]
pub(crate) struct SortKeys(Vec<SortKey>);

/// Compares two values whose order is that of their numbers.
fn plain(a: &Datum, b: &Datum) -> Option<Ordering> {
    match (a, b) {
        (Datum::Int4(a), Datum::Int4(b)) => Some(a.cmp(b)),
        (Datum::Int8(a), Datum::Int8(b)) => Some(a.cmp(b)),
        (Datum::Int2(a), Datum::Int2(b)) => Some(a.cmp(b)),
        (Datum::Oid(a), Datum::Oid(b)) => Some(a.cmp(b)),
        _ => None,
    }
}

impl SortKey {
    fn new(
        s: &mut Session,
        column: i16,
        function: Oid,
        collation: Oid,
        descending: bool,
        nulls_first: bool,
    ) -> SqlResult<SortKey> {
        // The types the reference sorts so.
        let by_bytes = matches!(
            function,
            f::F_BTINT4CMP
                | f::F_BTINT8CMP
                | f::F_DATE_CMP
                | f::F_TIMESTAMP_CMP
                | f::F_TIMESTAMPTZ_CMP
        );
        Ok(SortKey {
            by_bytes,
            column,
            site: Site::new(s, function, collation)?,
            plain: by_bytes || matches!(function, f::F_BTINT2CMP | f::F_BTOIDCMP),
            descending,
            nulls_first,
        })
    }

    fn compare(
        &mut self,
        s: &mut Session,
        a: Option<&Datum>,
        b: Option<&Datum>,
    ) -> SqlResult<Ordering> {
        let (a, b) = match (a, b) {
            (Some(a), Some(b)) => (a, b),
            (None, None) => return Ok(Ordering::Equal),
            (None, _) if self.nulls_first => return Ok(Ordering::Less),
            (None, _) => return Ok(Ordering::Greater),
            (_, None) if self.nulls_first => return Ok(Ordering::Greater),
            (_, None) => return Ok(Ordering::Less),
        };
        let order = match plain(a, b).filter(|_| self.plain) {
            Some(order) => order,
            None => {
                let order = self.site.call(s, &[Some(a.clone()), Some(b.clone())])?;
                order.map_or(Ok(0), |o| o.as_i32())?.cmp(&0)
            }
        };
        Ok(if self.descending { order.reverse() } else { order })
    }
}

/// The columns of a plan to compare by, whose functions are not looked for until there are rows to compare.
pub(crate) struct Order {
    pub columns: Vec<i16>,
    pub operators: Vec<Oid>,
    pub collations: Vec<Oid>,
    pub nulls_first: Vec<bool>,
}

impl Order {
    pub fn keys(&self, s: &mut Session) -> SqlResult<SortKeys> {
        SortKeys::new(s, &self.columns, &self.operators, &self.collations, &self.nulls_first)
    }
}

impl SortKeys {
    pub fn new(
        s: &mut Session,
        columns: &[i16],
        operators: &[Oid],
        collations: &[Oid],
        nulls_first: &[bool],
    ) -> SqlResult<SortKeys> {
        let mut keys = Vec::with_capacity(columns.len());
        for (i, column) in columns.iter().enumerate() {
            let operator = operators.get(i).copied().unwrap_or_default();
            let (function, descending) = sort_function(s, operator)?;
            let collation = collations.get(i).copied().unwrap_or_default();
            let nulls_first = nulls_first.get(i).copied().unwrap_or(false);
            keys.push(SortKey::new(s, *column, function, collation, descending, nulls_first)?);
        }
        Ok(SortKeys(keys))
    }

    /// The comparison of values that are in no row, each one with its function, its collation, whether the order is from
    /// the greatest and whether nulls are first.
    pub fn of_functions(
        s: &mut Session,
        functions: &[(Oid, Oid, bool, bool)],
    ) -> SqlResult<SortKeys> {
        functions
            .iter()
            .map(|(function, collation, descending, nulls_first)| {
                SortKey::new(s, 0, *function, *collation, *descending, *nulls_first)
            })
            .collect::<SqlResult<Vec<_>>>()
            .map(SortKeys)
    }

    /// The order of two values as the key number `n`, from 0, has them.
    pub fn compare_values(
        &mut self,
        s: &mut Session,
        n: usize,
        a: Option<&Datum>,
        b: Option<&Datum>,
    ) -> SqlResult<Ordering> {
        self.0[n].compare(s, a, b)
    }

    /// Whether they are of one column.
    pub fn is_single(&self) -> bool {
        self.0.len() == 1
    }

    /// Whether the first column has its nulls first.
    pub fn nulls_first(&self) -> bool {
        self.0.first().is_some_and(|k| k.nulls_first)
    }

    /// Whether the rows can be sorted by the bytes of the first column.
    pub fn by_bytes(&self) -> bool {
        self.0.first().is_some_and(|k| k.by_bytes)
    }

    /// A row ready to be sorted.
    pub fn entry(&self, slot: Slot) -> SqlResult<Entry> {
        let Some(key) = self.0.first() else { return Ok(Entry { slot, ..Entry::default() }) };
        let value = slot.get(key.column);
        let (null, mut order) = (value.is_none(), 0);
        if let Some(value) = value.filter(|_| key.plain) {
            order = number(value)?;
            if key.descending {
                order = !order;
            }
        }
        Ok(Entry { null, byte: 0, number: order, slot })
    }

    /// The order of two rows ready to be sorted.
    pub fn entries(&mut self, s: &mut Session, a: &Entry, b: &Entry) -> SqlResult<Ordering> {
        let Some(key) = self.0.first().filter(|k| k.plain) else {
            return self.compare(s, &a.slot.row, &b.slot.row);
        };
        let order = match (a.null, b.null) {
            (false, false) => a.number.cmp(&b.number),
            (true, true) => Ordering::Equal,
            (first, _) if first == key.nulls_first => Ordering::Less,
            _ => Ordering::Greater,
        };
        if order.is_ne() { Ok(order) } else { self.rest(s, a, b) }
    }

    /// The order of two rows whose first column is the same.
    pub fn rest(&mut self, s: &mut Session, a: &Entry, b: &Entry) -> SqlResult<Ordering> {
        Self::by(self.0.get_mut(1..).unwrap_or_default(), s, &a.slot.row, &b.slot.row)
    }

    /// The order of two rows.
    pub fn compare(&mut self, s: &mut Session, a: &Row, b: &Row) -> SqlResult<Ordering> {
        Self::by(&mut self.0, s, a, b)
    }

    fn by(keys: &mut [SortKey], s: &mut Session, a: &Row, b: &Row) -> SqlResult<Ordering> {
        for key in keys {
            let order = key.compare(s, a.get(key.column), b.get(key.column))?;
            if order.is_ne() {
                return Ok(order);
            }
        }
        Ok(Ordering::Equal)
    }
}
