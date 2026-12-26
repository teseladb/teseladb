//! The store of the shell: that of the tests, whose indexes are read with the functions of the conditions, and where another
//! transaction can have changed a row.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::{
    Built, Direction, Placement, RowId, RowLock, RowScan, ScanKey, ScanSpec, Store, StoredRow,
    WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};

/// What the next locks of a row find.
#[derive(Default)]
pub struct Others(pub RefCell<VecDeque<WriteOutcome>>);

pub struct Shared {
    pub inner: Rc<dyn Store>,
    pub others: Rc<Others>,
}

/// The rows an index gave.
struct Rows(std::vec::IntoIter<StoredRow>);

impl RowScan for Rows {
    fn next(&mut self, _: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        assert_eq!(direction, Direction::Forward);
        Ok(self.0.next())
    }

    fn rescan(&mut self, _: &mut Session, _: Option<Vec<ScanKey>>) -> SqlResult<()> {
        Err(SqlError::internal("the index is read once"))
    }
}

impl Store for Shared {
    fn scan(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: ScanSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        // The catalogs are read to know what an index is.
        let own = rel.oid.0 >= Oid::FIRST_NORMAL.0 && !spec.keys.is_empty();
        let Some(index) = spec.index.filter(|_| own) else {
            return self.inner.scan(s, rel, spec);
        };
        let index = s.relation(index)?;
        let columns = index.index.as_ref().expect("an index").columns.clone();
        assert!(spec.keys.is_sorted_by_key(|k| k.column));
        let mut all = self.inner.scan(s, rel, ScanSpec::default())?;
        let mut found = Vec::new();
        while let Some(row) = all.next(s, Direction::Forward)? {
            let mut wanted = true;
            for key in &spec.keys {
                let own = row.row.get(columns[key.column as usize - 1]).cloned();
                let args = [own, key.argument.clone()];
                let met = s.call(key.function, key.collation, &args)?;
                wanted = wanted && met == Some(Datum::Bool(true));
            }
            if wanted {
                found.push(row);
            }
        }
        Ok(Box::new(Rows(found.into_iter())))
    }

    fn lock(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        lock: RowLock,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        let next = self.others.0.borrow_mut().pop_front();
        next.map_or_else(|| self.inner.lock(s, rel, id, lock, wait), Ok)
    }

    fn fetch(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>> {
        self.inner.fetch(s, rel, id)
    }

    fn fetch_latest(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
    ) -> SqlResult<Option<StoredRow>> {
        self.inner.fetch_latest(s, rel, id)
    }

    fn insert(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        row: &Row,
        arbiters: Option<&[Oid]>,
    ) -> SqlResult<WriteOutcome> {
        self.inner.insert(s, rel, row, arbiters)
    }

    fn update(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        row: &Row,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.inner.update(s, rel, id, row, wait)
    }

    fn delete(
        &self,
        s: &mut Session,
        rel: &Rc<Relation>,
        id: &RowId,
        wait: WaitPolicy,
    ) -> SqlResult<WriteOutcome> {
        self.inner.delete(s, rel, id, wait)
    }

    fn create(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        self.inner.create(s, rel)
    }

    fn drop(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        Store::drop(&*self.inner, s, rel)
    }

    fn truncate(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<()> {
        self.inner.truncate(s, rel)
    }

    fn build_index(
        &self,
        s: &mut Session,
        table: &Rc<Relation>,
        index: &Rc<Relation>,
    ) -> SqlResult<Option<Built>> {
        self.inner.build_index(s, table, index)
    }

    fn index_serves(&self, s: &mut Session, index: &Rc<Relation>) -> SqlResult<bool> {
        self.inner.index_serves(s, index)
    }

    fn placement(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement> {
        self.inner.placement(s, rel)
    }

    fn about(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Placement> {
        self.inner.about(s, rel)
    }

    fn leaders(&self, s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Vec<u64>> {
        self.inner.leaders(s, rel)
    }
}
