//! Several changes of a table in one batch.

use teseladb_rel_core::services::{Change, RowId, StoredRow};
use teseladb_rel_core::{Session, SqlError, SqlResult};

use super::write::{Plan, Ran, Writer, stops};
use super::{Counter, Reader, decode, next_number, row_id, split_id};
use crate::index::unique;
use crate::kv::KvValue;

impl Writer {
    /// Makes several changes in one batch: where each row is, or `None` when one of them cannot be and nothing is written.
    pub fn change_all(&self, s: &mut Session, changes: &[Change]) -> SqlResult<Option<Vec<RowId>>> {
        let table = self.table().clone();
        table.check_order()?;
        if table.indexes.iter().any(|i| unique::looks_now(i) || (i.unique && !i.public)) {
            return Ok(None);
        }
        let Some(held) = self.hold_all(s, changes)? else { return Ok(None) };
        let mut plan = Plan::at(&self.reader);
        let mut held = held.iter();
        let mut keys = Vec::with_capacity(changes.len());
        for change in changes {
            s.check()?;
            match self.plan_one(s, change, &mut held, &mut plan) {
                Ok(key) => keys.push(key),
                Err(error) if stops(&error) => return Err(error),
                // It is told once those before it are written.
                Err(_) => return Ok(None),
            }
        }
        if !plan.has_each_key_once() {
            return Ok(None);
        }
        let Ran::Done(version) = self.run(s, plan)? else { return Ok(None) };
        self.count(s, changes.len())?;
        Ok(Some(keys.iter().map(|key| row_id(version, key)).collect()))
    }

    /// The rows that some changes are of, or `None` when the statement does not see one as its identifier says. They are read as
    /// the statement does, all at once: that nobody has changed them since is for the write to say.
    fn hold_all(
        &self,
        s: &mut Session,
        changes: &[Change],
    ) -> SqlResult<Option<Vec<(StoredRow, KvValue)>>> {
        let mut ids = Vec::new();
        for change in changes {
            if let Change::Update(id, _) | Change::Delete(id) = change {
                ids.push(split_id(id)?);
            }
        }
        if ids.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let reader = Reader { columns: None, ..self.reader.clone() };
        let keys: Vec<_> = ids.iter().map(|(_, suffix)| self.table().row_key(suffix)).collect();
        // What a write left does not change: a row that the statement read is not read again.
        let mut values: Vec<_> =
            keys.iter().zip(&ids).map(|(key, (version, _))| self.kept(s, key, *version)).collect();
        let is_new = |(_, value): &(&Vec<u8>, &Option<KvValue>)| value.is_none();
        let missing: Vec<_> =
            keys.iter().zip(&values).filter(is_new).map(|(key, _)| key.clone()).collect();
        if !missing.is_empty() {
            let read = self.kv().borrow_mut().get_many(&missing, reader.at)?;
            values.iter_mut().filter(|v| v.is_none()).zip(read).for_each(|(to, v)| *to = v);
        }
        let mut held = Vec::with_capacity(ids.len());
        for ((version, suffix), value) in ids.into_iter().zip(values) {
            let Some(value) = value.filter(|v| v.version == version) else { return Ok(None) };
            let Some(row) = decode(s, &reader, suffix, &value)? else { return Ok(None) };
            held.push((row, value));
        }
        Ok(Some(held))
    }

    /// Adds to a plan the writes of a change, whose row as it was is the next one of `held`, and gives its key.
    fn plan_one<'a>(
        &self,
        s: &mut Session,
        change: &Change,
        held: &mut impl Iterator<Item = &'a (StoredRow, KvValue)>,
        plan: &mut Plan,
    ) -> SqlResult<Vec<u8>> {
        let missing = || SqlError::internal("a row that changes was not read");
        match change {
            Change::Insert(row) => self.plan_row(s, row, &[], plan),
            Change::Update(id, row) => {
                let number = next_number(s, self.kv(), self.table().space, Counter::Rows)?;
                let held = held.next().ok_or_else(missing)?;
                self.plan_change(s, split_id(id)?, held, (row, number), plan)
            }
            Change::Delete(id) => {
                let (version, suffix) = split_id(id)?;
                let held = held.next().ok_or_else(missing)?;
                self.plan_removal(s, (version, suffix), held, None, plan)?;
                Ok(suffix.to_vec())
            }
        }
    }
}
