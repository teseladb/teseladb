//! What a transaction that is prepared did to the tables, which counts when somebody ends it, in any session:
//! `AtPrepare_PgStat_Relations`, `pgstat_twophase_postcommit` and `pgstat_twophase_postabort`, with the objects it made or
//! dropped.

use teseladb_rel_core::Oid;
use teseladb_types::{Decoder, Encoder};

use super::super::table::{get_key, put_key};
use super::{Fate, Level, Pending, Rows};
use crate::node::message::{Decoded, get_all};

/// The outermost level, where a transaction is prepared.
const TOP: usize = 1;
/// The fewest bytes of a table: its numbers, its rows, and whether it was emptied.
const TABLE_LEN: usize = 2 * 4 + 3 * 8 + 1;
/// Those of an object: its key and what happened to it.
const OBJECT_LEN: usize = 6 + 1;

fn put_rows(e: &mut Encoder, rows: Rows) {
    e.i64(rows.inserted).i64(rows.updated).i64(rows.deleted);
}

fn get_rows(d: &mut Decoder<'_>) -> Decoded<Rows> {
    Ok(Rows { inserted: d.i64()?, updated: d.i64()?, deleted: d.i64()? })
}

fn get_level(d: &mut Decoder<'_>) -> Decoded<((Oid, Oid), Level)> {
    let of = (Oid(d.u32()?), Oid(d.u32()?));
    let rows = get_rows(d)?;
    let before = if d.bool()? { Some(get_rows(d)?) } else { None };
    Ok((of, Level { depth: TOP, rows, before }))
}

impl Pending {
    /// What the transaction in course did, as bytes; none if it did nothing that is counted at its end.
    #[must_use]
    pub fn of_transaction(&self) -> Option<Vec<u8>> {
        let levels = self.tables.iter().flat_map(|(of, t)| t.levels.iter().map(move |l| (of, l)));
        let levels: Vec<_> = levels.collect();
        if levels.is_empty() && self.fate.is_empty() {
            return None;
        }
        let mut e = Encoder::new();
        e.var(levels.len() as u64);
        for ((database, table), level) in levels {
            e.u32(database.0).u32(table.0);
            put_rows(&mut e, level.rows);
            e.bool(level.before.is_some());
            level.before.iter().for_each(|rows| put_rows(&mut e, *rows));
        }
        e.var(self.fate.len() as u64);
        for (_, key, fate) in &self.fate {
            put_key(&mut e, key);
            e.bool(*fate == Fate::Made);
        }
        Some(e.finish())
    }

    /// The transaction is prepared: what it did is not of the session any more.
    pub fn left(&mut self) {
        self.tables.values_mut().for_each(|table| table.levels.clear());
        self.fate.clear();
    }

    /// Takes what [`Pending::of_transaction`] gave as that of a transaction that is about to end here.
    pub(crate) fn taken(&mut self, bytes: &[u8]) -> Decoded<()> {
        let mut d = Decoder::new(bytes);
        let levels = get_all(&mut d, TABLE_LEN, get_level)?;
        let fates = get_all(&mut d, OBJECT_LEN, |d| {
            Ok((TOP, get_key(d)?, if d.bool()? { Fate::Made } else { Fate::Dropped }))
        })?;
        for (of, level) in levels {
            self.tables.entry(of).or_default().levels.push(level);
        }
        self.fate.extend(fates);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::table::{Key, Kind, relation};
    use super::super::Change;
    use super::*;

    const DB: Oid = Oid(5);
    const T: Oid = Oid(100);

    #[test]
    fn what_a_prepared_transaction_did_counts_where_it_ends() {
        for (commit, counts) in [(true, [1, 1, 0]), (false, [2, 0, 2])] {
            let mut one = Pending::default();
            assert_eq!(one.of_transaction(), None);
            one.changed((DB, T), 1, Change::Insert, 1);
            one.changed((DB, T), 1, Change::Insert, 1);
            one.emptied(DB, T, 1);
            one.changed((DB, T), 1, Change::Insert, 1);
            let made = Key { kind: Kind::Relation, database: DB, object: 200 };
            one.fated(made, 1, Fate::Made);
            let bytes = one.of_transaction().expect("what it did");
            one.left();
            assert_eq!(one.of_transaction(), None);

            let mut other = Pending::default();
            other.taken(&bytes).expect("what it did");
            assert_eq!(other.of_transaction().as_ref(), Some(&bytes));
            let gone = other.ended(commit);
            assert_eq!(gone, if commit { Vec::new() } else { vec![made] });
            let counted = other.table(DB, T);
            let places = [relation::INSERTED, relation::LIVE, relation::DEAD];
            assert_eq!(places.map(|place| counted.get(place)), counts);
            for cut in 0..bytes.len() {
                assert!(Pending::default().taken(&bytes[..cut]).is_err(), "{cut}");
            }
        }
    }
}
