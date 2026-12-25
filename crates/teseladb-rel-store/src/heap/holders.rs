//! Which rows already have the keys of new ones.

use teseladb_rel_core::services::RowId;
use teseladb_rel_core::{Oid, Row, Session, SqlResult};

use super::write::stops;
use super::{Reader, forwarded, row_id};
use crate::index::unique;
use crate::table::entry_row;

impl Reader {
    /// The row that has a key of each new row in some unique indexes, or `None` when only adding each row can tell: one of the
    /// indexes compares the rows themselves, or a row that had the key moved.
    pub fn holders(
        &self,
        s: &mut Session,
        rows: &[Row],
        indexes: &[Oid],
    ) -> SqlResult<Option<Vec<Option<RowId>>>> {
        let layout = &self.table.layout;
        let is_whole = |oid: &Oid| *oid == layout.owner && layout.exact;
        let find = |oid: &Oid| {
            let mut known = self.table.indexes.iter();
            known.find(|i| i.oid == *oid && i.unique && i.public && !unique::looks_now(i))
        };
        if !indexes.iter().all(|oid| is_whole(oid) || find(oid).is_some()) {
            return Ok(None);
        }
        // Each key, with the row it is of and whether it is that of a row and not of an entry.
        let (mut keys, mut of) = (Vec::with_capacity(rows.len()), Vec::with_capacity(rows.len()));
        for (at, row) in rows.iter().enumerate() {
            s.check()?;
            let suffix = match layout.encode(s, row, 0) {
                Err(error) if !stops(&error) => return Ok(None),
                suffix => suffix?,
            };
            for oid in indexes {
                let Some(index) = find(oid) else {
                    keys.push(self.table.row_key(&suffix));
                    of.push((at, true));
                    continue;
                };
                let entries = match index.entries(s, self.table.space, (&suffix, 0), row) {
                    // The row says it when it is added.
                    Err(error) if !stops(&error) => return Ok(None),
                    entries => entries?,
                };
                for entry in entries.into_iter().filter(|entry| entry.unique) {
                    keys.push(entry.key);
                    of.push((at, false));
                }
            }
        }
        let start = self.table.row_key(&[]).len();
        let mut holders = vec![None; rows.len()];
        let (mut places, mut named) = (Vec::new(), Vec::new());
        let found = self.kv.borrow_mut().get_many(&keys, self.at)?;
        for ((key, (at, is_row)), value) in keys.iter().zip(of).zip(found) {
            let Some(value) = value else { continue };
            if forwarded(&value).is_some() {
                return Ok(None);
            }
            if is_row {
                holders[at] = Some(row_id(value.version, &key[start..]));
            } else {
                let (suffix, _) = entry_row(key, &value.bytes)?;
                places.push(self.table.row_key(suffix));
                named.push(at);
            }
        }
        let found = self.kv.borrow_mut().get_many(&places, self.at)?;
        for ((key, at), value) in places.iter().zip(named).zip(found) {
            let Some(value) = value.filter(|value| forwarded(value).is_none()) else {
                return Ok(None);
            };
            holders[at].get_or_insert_with(|| row_id(value.version, &key[start..]));
        }
        Ok(Some(holders))
    }
}
