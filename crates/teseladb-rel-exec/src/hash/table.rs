//! The groups of a set of rows by some of their columns. Translated from executor/execGrouping.c of the reference (see
//! NOTICE).

use std::rc::Rc;

use teseladb_rel_core::{Oid, Row, Session, SqlError, SqlResult};

use super::buckets::{Buckets, Walk};
use crate::lookup::{Site, hash_functions, operator_function};
use crate::rows::{hash_mem, row_bytes};

/// The hash of some columns of a row; a null adds nothing.
pub(crate) fn hash_columns(
    s: &mut Session,
    row: &Row,
    columns: &[i16],
    functions: &mut [Site],
) -> SqlResult<u32> {
    let mut key = 0u32;
    for (column, function) in columns.iter().zip(functions) {
        key = key.rotate_left(1);
        if let Some(value) = row.get(*column) {
            let hash = function.call(s, &[Some(value.clone())])?;
            key ^= hash.map_or(Ok(0), |h| h.as_i32())? as u32;
        }
    }
    Ok(murmur(key))
}

/// Mixes the bits of a hash made of others.
pub(super) fn murmur(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

/// Whether some columns of two rows are not distinct: two nulls are the same.
pub(crate) fn same_columns(
    s: &mut Session,
    (a, a_columns): (&Row, &[i16]),
    (b, b_columns): (&Row, &[i16]),
    equal: &mut [Site],
) -> SqlResult<bool> {
    // The last columns differ first in rows that come in order.
    for i in (0..a_columns.len()).rev() {
        match (a.get(a_columns[i]), b.get(b_columns[i])) {
            (None, None) => {}
            (Some(a), Some(b)) => {
                if !equal[i].test(s, &[Some(a.clone()), Some(b.clone())])? {
                    return Ok(false);
                }
            }
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// Rows that are distinct in some columns, by their place, in the order they came.
pub(crate) struct TupleTable {
    columns: Rc<[i16]>,
    hash: Vec<Site>,
    equal: Vec<Site>,
    buckets: Buckets,
    rows: Vec<Row>,
    /// The bytes of the rows.
    bytes: usize,
}

/// The bytes of an entry of the table of the reference, without its row.
pub(crate) const ENTRY_BYTES: usize = 16;

impl TupleTable {
    /// A table by some columns, for about `count` rows of which something of `extra` bytes is kept, with the operators of
    /// equality of the columns.
    pub fn new(
        s: &mut Session,
        columns: &[i16],
        operators: &[Oid],
        collations: &[Oid],
        count: f64,
        extra: usize,
    ) -> SqlResult<TupleTable> {
        let (mut hash, mut equal) = (Vec::new(), Vec::new());
        for (operator, collation) in operators.iter().zip(collations) {
            let function = hash_functions(s, *operator)?.0;
            hash.push(Site::new(s, function, *collation)?);
            let function = operator_function(s, *operator)?;
            equal.push(Site::new(s, function, *collation)?);
        }
        Ok(TupleTable::with(s, columns.to_vec(), hash, equal, count, extra))
    }

    /// The same with the functions that hash the columns and those that compare two rows of the table.
    pub fn with(
        s: &Session,
        columns: Vec<i16>,
        hash: Vec<Site>,
        equal: Vec<Site>,
        count: f64,
        extra: usize,
    ) -> TupleTable {
        let limit = hash_mem(s) / (ENTRY_BYTES + extra);
        let count = if count.is_nan() || count <= 0.0 { 1 } else { (count as usize).min(limit) };
        TupleTable {
            columns: columns.into(),
            hash,
            equal,
            buckets: Buckets::new(count.min(u32::MAX as usize) as u32),
            rows: Vec::new(),
            bytes: 0,
        }
    }

    pub fn clear(&mut self) {
        self.buckets.clear();
        self.rows.clear();
        self.bytes = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The rows, in the order they came.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The bytes it takes, with `extra` more for each entry.
    pub fn bytes(&self, extra: usize) -> usize {
        self.buckets.size() * ENTRY_BYTES + self.bytes + self.rows.len() * extra
    }

    /// The start of a walk over the rows in the order the reference gives them.
    pub fn walk(&self) -> Walk {
        self.buckets.walk()
    }

    /// The place of the next row of a walk.
    pub fn next(&self, walk: &mut Walk) -> Option<usize> {
        self.buckets.next(walk).map(|place| place as usize)
    }

    /// The hash of a row whose key is in `columns`.
    pub fn hash_of(&mut self, s: &mut Session, row: &Row, columns: &[i16]) -> SqlResult<u32> {
        hash_columns(s, row, columns, &mut self.hash)
    }

    /// The place of the row with the same key as this one, which has it in `columns`, and whether it is new: `add` makes
    /// the row to keep when there was none. Without it nothing is added.
    pub fn enter(
        &mut self,
        s: &mut Session,
        hash: u32,
        (row, columns): (&Row, &[i16]),
        add: Option<impl FnOnce() -> Row>,
    ) -> SqlResult<Option<(usize, bool)>> {
        let (rows, own, equal) = (&self.rows, &self.columns, &mut self.equal);
        let same =
            |at: u32| same_columns(s, (&rows[at as usize], own), (row, columns), &mut *equal);
        let Some(add) = add else {
            return Ok(self.buckets.find(hash, same)?.map(|at| (at as usize, false)));
        };
        let place = rows.len();
        if let Some(at) = self.buckets.insert(hash, place as u32, same)? {
            return Ok(Some((at as usize, false)));
        }
        let row = add();
        self.bytes += row_bytes(&row);
        self.rows.push(row);
        Ok(Some((place, true)))
    }

    /// The place of the row with the same columns, which is this one when there was none, and whether it is new.
    pub fn insert(&mut self, s: &mut Session, row: &Row) -> SqlResult<(usize, bool)> {
        let columns = self.columns.clone();
        let hash = hash_columns(s, row, &columns, &mut self.hash)?;
        let place = self.enter(s, hash, (row, &columns), Some(|| row.clone()))?;
        place.ok_or_else(|| SqlError::internal("a row was not added to its table"))
    }

    /// The place of the row equal to one with the same columns, in their order, but maybe of other types.
    pub fn find(
        &self,
        s: &mut Session,
        row: &Row,
        hash: &mut [Site],
        equal: &mut [Site],
    ) -> SqlResult<Option<usize>> {
        let hash = hash_columns(s, row, &self.columns, hash)?;
        let found = self.buckets.find(hash, |at| {
            same_columns(s, (row, &self.columns), (&self.rows[at as usize], &self.columns), equal)
        })?;
        Ok(found.map(|at| at as usize))
    }
}

/// Whether two rows are of the same group.
pub(crate) struct SameGroup {
    columns: Vec<i16>,
    equal: Vec<Site>,
}

impl SameGroup {
    /// By some columns, with their operators of equality.
    pub fn new(
        s: &mut Session,
        columns: &[i16],
        operators: &[Oid],
        collations: &[Oid],
    ) -> SqlResult<SameGroup> {
        let mut equal = Vec::with_capacity(columns.len());
        for (operator, collation) in operators.iter().zip(collations) {
            let function = operator_function(s, *operator)?;
            equal.push(Site::new(s, function, *collation)?);
        }
        Ok(SameGroup { columns: columns.to_vec(), equal })
    }

    pub fn test(&mut self, s: &mut Session, a: &Row, b: &Row) -> SqlResult<bool> {
        self.test_first(s, self.columns.len(), a, b)
    }

    /// By the first columns only.
    pub fn test_first(
        &mut self,
        s: &mut Session,
        count: usize,
        a: &Row,
        b: &Row,
    ) -> SqlResult<bool> {
        let columns = &self.columns[..count];
        same_columns(s, (a, columns), (b, columns), &mut self.equal)
    }
}
