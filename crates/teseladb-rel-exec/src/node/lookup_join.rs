//! A nested loop whose inner side is found by its whole primary key (034 FR-006): many rows of the outer side look for their pairs
//! in one trip to the ranges, instead of one trip for each. The loop is that of `nest_loop`, so the order of the rows is the
//! same; here is what it reads before it is asked for it.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_core::relation::Storage;
use teseladb_rel_core::services::{ScanKey, StoredRow};
use teseladb_rel_core::{Datum, Relation, Session, SqlResult};

use crate::remote::turned;
use crate::state::Slot;

/// How many times more rows are read each time, so that who wants a few does not read many.
const GROWTH: usize = 8;
/// The strategy of the equality in a B-tree.
const EQUAL: u16 = 3;

/// The rows of the outer side that were read and have not looked at their pairs.
pub(super) struct Outers {
    pub ready: VecDeque<Slot>,
    /// How many to read at a time: none when the inner side does not find them together.
    size: usize,
    most: usize,
    /// Whether the outer side has no more rows.
    pub ended: bool,
}

impl Outers {
    pub fn new(most: i32) -> Outers {
        let most = usize::try_from(most).unwrap_or(0);
        let mut outers = Outers { ready: VecDeque::new(), size: 0, most, ended: false };
        outers.restart();
        outers
    }

    pub fn restart(&mut self) {
        self.ready.clear();
        self.ended = false;
        self.size = usize::from(self.most > 1);
    }

    /// How many to read now.
    pub fn next_size(&mut self) -> usize {
        let size = self.size;
        self.size = (size * GROWTH).min(self.most);
        size
    }

    /// The inner side finds them one by one.
    pub fn stop(&mut self) {
        self.most = 0;
        self.size = 0;
    }
}

/// A key and what was found with it.
type Found = (Vec<Datum>, Option<StoredRow>);

/// The rows of a table that a scan of its primary key looks for in one trip.
#[derive(Default)]
pub(super) struct Together {
    /// Whether the scan is of the primary key and the store finds many at once, as far as it is known.
    pub can: bool,
    /// How the values of each column of the key are held.
    storages: Vec<Storage>,
    asked: Vec<Vec<Datum>>,
    found: VecDeque<Found>,
}

impl Together {
    pub fn new(s: &mut Session, rel: &Relation, index: &Relation) -> SqlResult<Together> {
        let is_primary = index.index.as_ref().is_some_and(|index| index.primary);
        if !is_primary || rel.primary_key.is_empty() {
            return Ok(Together::default());
        }
        let mut storages = Vec::with_capacity(rel.primary_key.len());
        for column in &rel.primary_key {
            let Some(column) = rel.desc.attribute(*column) else { return Ok(Together::default()) };
            storages.push(s.type_info(column.type_oid)?.layout.storage);
        }
        Ok(Together { can: true, storages, ..Together::default() })
    }

    /// The key that some conditions ask for, when they are the equality of each of its columns.
    fn key(&self, keys: &[ScanKey]) -> Option<Vec<Datum>> {
        let mut values = vec![None; self.storages.len()];
        for key in keys.iter().filter(|key| key.strategy == EQUAL && !key.any_of) {
            let at = usize::try_from(key.column).ok()?.checked_sub(1)?;
            let value = turned(key.argument.clone()?, *self.storages.get(at)?)?;
            values[at] = Some(value);
        }
        if keys.len() != values.len() { None } else { values.into_iter().collect() }
    }

    /// Notes a key to find with others.
    pub fn ask(&mut self, keys: &[ScanKey]) -> bool {
        let key = self.key(keys);
        let is_key = key.is_some();
        self.asked.extend(key);
        is_key
    }

    /// The row with a key that was asked for. `None` when it was not.
    pub fn take(
        &mut self,
        s: &mut Session,
        rel: &Rc<Relation>,
        keys: &[ScanKey],
        columns: Option<&[i16]>,
    ) -> SqlResult<Option<Option<StoredRow>>> {
        if !self.asked.is_empty() {
            let asked = std::mem::take(&mut self.asked);
            let rows = s.store().fetch_keys(s, rel, &asked, columns)?;
            self.can = rows.is_some();
            self.found = asked.into_iter().zip(rows.unwrap_or_default()).collect();
        }
        if self.found.is_empty() {
            return Ok(None);
        }
        let Some(key) = self.key(keys) else { return Ok(None) };
        while let Some((of, row)) = self.found.pop_front() {
            if of == key {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
}
