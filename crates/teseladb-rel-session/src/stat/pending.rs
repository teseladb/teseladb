//! Translated from utils/activity/pgstat_relation.c and pgstat_xact.c of the reference (see NOTICE): what a session has
//! counted and its node does not know yet. The rows a transaction changes are counted by level, as those of one that is
//! undone leave dead rows instead of live ones.

mod prepared;

use std::collections::BTreeMap;

use teseladb_rel_core::Oid;

use super::table::{Counted, Counters, Key, Kind, database, relation};

/// The rows that a level of the transaction inserted, updated and deleted in a table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rows {
    inserted: i64,
    updated: i64,
    deleted: i64,
}

/// A table in a level of the transaction.
#[derive(Clone, Copy, Debug, Default)]
struct Level {
    depth: usize,
    rows: Rows,
    /// The rows before it was emptied, if it was.
    before: Option<Rows>,
}

impl Level {
    fn emptied(&mut self) {
        self.before.get_or_insert(self.rows);
    }
}

/// What is known of a table and not told yet.
#[derive(Clone, Debug, Default)]
struct Table {
    counters: Counters,
    /// Whether a transaction that emptied it was committed.
    is_emptied: bool,
    /// From the outermost level to the innermost.
    levels: Vec<Level>,
}

impl Table {
    /// What is counted whether the transaction ends well or not.
    fn attempted(&mut self, rows: Rows) {
        *self.counters.at(relation::INSERTED) += rows.inserted;
        *self.counters.at(relation::UPDATED) += rows.updated;
        *self.counters.at(relation::DELETED) += rows.deleted;
    }

    /// The transaction, or a part of it, is undone.
    fn undone(&mut self, level: Level) {
        let rows = level.before.unwrap_or(level.rows);
        self.attempted(rows);
        *self.counters.at(relation::DEAD) += rows.inserted + rows.updated;
    }

    fn committed(&mut self, Level { rows, before, .. }: Level) {
        self.attempted(rows);
        // As in the reference, what was seen before in the session is forgotten also here.
        self.is_emptied = before.is_some();
        if self.is_emptied {
            *self.counters.at(relation::LIVE) = 0;
            *self.counters.at(relation::DEAD) = 0;
        }
        *self.counters.at(relation::LIVE) += rows.inserted - rows.deleted;
        *self.counters.at(relation::DEAD) += rows.updated + rows.deleted;
        *self.counters.at(relation::CHANGED) += rows.inserted + rows.updated + rows.deleted;
    }
}

/// How a row changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// It is new.
    Insert,
    /// It has other values.
    Update,
    /// It is not there any more.
    Delete,
}

/// What a session has to tell its node.
#[derive(Clone, Debug, Default)]
pub struct Pending {
    tables: BTreeMap<(Oid, Oid), Table>,
    others: BTreeMap<Key, Counters>,
    /// The objects the transaction made or dropped, with the depth it did it at.
    fate: Vec<(usize, Key, Fate)>,
}

/// What a transaction does to an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// It makes it.
    Made,
    /// It drops it.
    Dropped,
}

impl Pending {
    /// Counts something of a table or an index that has nothing to do with the transaction. The database is not valid for
    /// a shared one.
    pub fn table(&mut self, database: Oid, table: Oid) -> &mut Counters {
        &mut self.tables.entry((database, table)).or_default().counters
    }

    /// Counts something of another object.
    pub fn other(&mut self, key: Key) -> &mut Counters {
        self.others.entry(key).or_default()
    }

    /// What is pending of another object.
    #[must_use]
    pub fn of(&self, key: &Key) -> Option<&Counters> {
        self.others.get(key)
    }

    fn level(&mut self, of: (Oid, Oid), depth: usize) -> &mut Level {
        let levels = &mut self.tables.entry(of).or_default().levels;
        let is_there = levels.last().is_some_and(|l| l.depth >= depth);
        if !is_there {
            levels.push(Level { depth, ..Level::default() });
        }
        let last = levels.len() - 1;
        &mut levels[last]
    }

    /// Counts rows that change at a depth of the transaction.
    pub fn changed(&mut self, table: (Oid, Oid), depth: usize, change: Change, count: usize) {
        let rows = &mut self.level(table, depth).rows;
        let counter = match change {
            Change::Insert => &mut rows.inserted,
            Change::Update => &mut rows.updated,
            Change::Delete => &mut rows.deleted,
        };
        *counter += count as i64;
    }

    /// Counts that a table is left empty at a depth of the transaction.
    pub fn emptied(&mut self, database: Oid, table: Oid, depth: usize) {
        let level = self.level((database, table), depth);
        level.emptied();
        level.rows = Rows::default();
    }

    /// Notes that an object is made or dropped at a depth of the transaction.
    pub fn fated(&mut self, key: Key, depth: usize, fate: Fate) {
        if fate == Fate::Dropped && key.kind == Kind::Relation {
            self.dropped((key.database, Oid(key.object as u32)), depth);
        }
        self.fate.push((depth, key, fate));
    }

    /// The rows that the level which drops a table changed in it are not there any more, unless the level is undone.
    fn dropped(&mut self, table: (Oid, Oid), depth: usize) {
        let level = self.tables.get_mut(&table).and_then(|t| t.levels.last_mut());
        if let Some(level) = level.filter(|l| l.depth == depth) {
            level.before = Some(level.rows);
            level.rows = Rows::default();
        }
    }

    /// Whether something is counted of an object that was not told yet.
    #[must_use]
    pub fn has(&self, key: &Key) -> bool {
        match key.kind {
            Kind::Relation => self.tables.contains_key(&(key.database, Oid(key.object as u32))),
            _ => self.others.contains_key(key),
        }
    }

    /// A part of the transaction ends. Gives the objects that are not there any more.
    pub fn sub_ended(&mut self, commit: bool, depth: usize) -> Vec<Key> {
        let mut gone = Vec::new();
        self.fate.retain_mut(|(of, key, fate)| {
            if *of < depth {
                return true;
            }
            if !commit && *fate == Fate::Made {
                gone.push(*key);
            }
            *of = depth - 1;
            commit
        });
        for table in self.tables.values_mut() {
            let Some(level) = table.levels.pop_if(|l| l.depth >= depth) else { continue };
            if !commit {
                table.undone(level);
                continue;
            }
            match table.levels.last_mut().filter(|l| l.depth + 1 == depth) {
                None => table.levels.push(Level { depth: depth - 1, ..level }),
                Some(upper) if level.before.is_some() => {
                    upper.emptied();
                    upper.rows = level.rows;
                }
                Some(upper) => {
                    upper.rows.inserted += level.rows.inserted;
                    upper.rows.updated += level.rows.updated;
                    upper.rows.deleted += level.rows.deleted;
                }
            }
        }
        gone
    }

    /// The transaction ends. Gives the objects that are not there any more.
    pub fn ended(&mut self, commit: bool) -> Vec<Key> {
        for table in self.tables.values_mut() {
            while let Some(level) = table.levels.pop() {
                if commit { table.committed(level) } else { table.undone(level) }
            }
        }
        let gone = if commit { Fate::Dropped } else { Fate::Made };
        let fated = std::mem::take(&mut self.fate).into_iter();
        let gone: Vec<Key> = fated.filter(|(_, _, f)| *f == gone).map(|(_, key, _)| key).collect();
        for key in &gone {
            self.others.remove(key);
            self.tables.remove(&(key.database, Oid(key.object as u32)));
        }
        gone
    }

    /// What is counted of a table since the last time it was told, with what its transaction did until now.
    #[must_use]
    pub fn so_far(&self, database: Oid, table: Oid) -> Option<Counters> {
        let table = self.tables.get(&(database, table))?;
        let mut counters = table.counters.clone();
        for rows in table.levels.iter().map(|l| l.rows) {
            *counters.at(relation::INSERTED) += rows.inserted;
            *counters.at(relation::UPDATED) += rows.updated;
            *counters.at(relation::DELETED) += rows.deleted;
        }
        Some(counters)
    }

    /// Whether there is nothing to tell.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tables.is_empty() && self.others.is_empty()
    }

    /// What the transaction in course did to a table, with what was counted before and not told: the live rows and the dead
    /// ones to take away from what `ANALYZE` counted.
    #[must_use]
    pub fn uncounted(&self, database: Oid, table: Oid) -> (i64, i64) {
        let Some(table) = self.tables.get(&(database, table)) else { return (0, 0) };
        let sum = |of: fn(&Rows) -> i64| table.levels.iter().map(|l| of(&l.rows)).sum::<i64>();
        (
            sum(|r| r.inserted - r.deleted),
            sum(|r| r.updated + r.deleted) + table.counters.get(relation::DEAD),
        )
    }

    /// Takes what there is to tell when no transaction is in course: the counters and the tables that were emptied, whose
    /// live and dead rows every node has to forget first.
    pub fn take(&mut self, now: i64) -> (Vec<Key>, Counted) {
        let mut emptied = Vec::new();
        let mut counted = Counted::new();
        for ((of, oid), mut table) in std::mem::take(&mut self.tables) {
            let key = Key { kind: Kind::Relation, database: of, object: u64::from(oid.0) };
            if table.is_emptied {
                emptied.push(key);
            }
            let c = &mut table.counters;
            if c.0.iter().all(|n| *n == 0) {
                continue;
            }
            if c.get(relation::SCANS) > 0 {
                *c.at(relation::LAST_SCAN) = now;
            }
            *c.at(relation::SINCE_VACUUM) = c.get(relation::INSERTED);
            let whole = self.other(Key { kind: Kind::Database, database: of, object: 0 });
            for (place, from) in [
                (database::RETURNED, relation::RETURNED),
                (database::FOUND, relation::FOUND),
                (database::INSERTED, relation::INSERTED),
                (database::UPDATED, relation::UPDATED),
                (database::DELETED, relation::DELETED),
                (database::FETCHED, relation::FETCHED),
                (database::HIT, relation::HIT),
            ] {
                *whole.at(place) += c.get(from);
            }
            counted.push((key, table.counters));
        }
        counted.extend(std::mem::take(&mut self.others));
        (emptied, counted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: Oid = Oid(5);
    const T: Oid = Oid(100);

    fn times(p: &mut Pending, depth: usize, change: Change, n: usize) {
        p.changed((DB, T), depth, change, n);
    }

    /// Inserted, updated, deleted, live, dead and changed, and whether it was emptied.
    fn told(p: &mut Pending) -> ([i64; 6], bool) {
        let (emptied, counted) = p.take(1);
        let c = &counted.iter().find(|(k, _)| k.kind == Kind::Relation).expect("the table").1;
        let places = [
            relation::INSERTED,
            relation::UPDATED,
            relation::DELETED,
            relation::LIVE,
            relation::DEAD,
            relation::CHANGED,
        ];
        (places.map(|place| c.get(place)), !emptied.is_empty())
    }

    // The five tables of `trunc_stats_test` in the expected output of stats.sql of the reference: `n_tup_ins`, `n_tup_upd`,
    // `n_tup_del`, `n_live_tup` and `n_dead_tup`.
    #[test]
    fn a_table_that_is_emptied_forgets_what_it_had() {
        let five = |p: &mut Pending| told(p).0[..5].to_vec();
        let mut p = Pending::default();
        times(&mut p, 1, Change::Insert, 3);
        p.ended(true);
        p.emptied(DB, T, 1);
        p.ended(true);
        assert_eq!(five(&mut p), [3, 0, 0, 0, 0]);

        times(&mut p, 1, Change::Insert, 3);
        p.ended(true);
        times(&mut p, 1, Change::Update, 2);
        p.ended(true);
        times(&mut p, 1, Change::Delete, 1);
        p.ended(true);
        times(&mut p, 1, Change::Update, 2);
        p.emptied(DB, T, 1);
        times(&mut p, 1, Change::Insert, 1);
        p.ended(true);
        assert_eq!(five(&mut p), [4, 2, 1, 1, 0]);

        times(&mut p, 1, Change::Insert, 2);
        times(&mut p, 2, Change::Insert, 1);
        p.emptied(DB, T, 2);
        times(&mut p, 2, Change::Insert, 1);
        p.sub_ended(true, 2);
        p.ended(true);
        assert_eq!(five(&mut p), [1, 0, 0, 1, 0]);

        times(&mut p, 1, Change::Insert, 2);
        times(&mut p, 2, Change::Insert, 2);
        p.emptied(DB, T, 2);
        times(&mut p, 2, Change::Insert, 1);
        p.sub_ended(false, 2);
        p.ended(true);
        assert_eq!(five(&mut p), [4, 0, 0, 2, 2]);

        times(&mut p, 1, Change::Insert, 2);
        p.emptied(DB, T, 1);
        times(&mut p, 1, Change::Insert, 1);
        p.ended(false);
        assert_eq!(told(&mut p), ([2, 0, 0, 0, 2, 0], false));
    }

    #[test]
    fn a_table_that_is_dropped_has_no_rows_until_the_drop_is_undone() {
        let key = Key { kind: Kind::Relation, database: DB, object: u64::from(T.0) };
        let inserted = |p: &Pending| p.so_far(DB, T).map(|c| c.get(relation::INSERTED));
        let mut p = Pending::default();
        times(&mut p, 1, Change::Insert, 2);
        p.fated(key, 1, Fate::Dropped);
        assert_eq!((inserted(&p), p.has(&key)), (Some(0), true));
        p.ended(false);
        assert_eq!(inserted(&p), Some(2));
        p.fated(key, 1, Fate::Dropped);
        assert_eq!(p.ended(true), [key]);
        assert!(!p.has(&key));
    }

    #[test]
    fn a_level_joins_the_one_that_holds_it() {
        let mut p = Pending::default();
        times(&mut p, 3, Change::Insert, 2);
        p.sub_ended(true, 3);
        assert_eq!(p.uncounted(DB, T), (2, 0));
        p.sub_ended(false, 2);
        times(&mut p, 1, Change::Delete, 1);
        p.ended(true);
        assert_eq!(told(&mut p), ([2, 0, 1, -1, 3, 1], false));
        assert!(p.is_empty());
    }

    #[test]
    fn the_database_has_the_sum_of_its_tables() {
        let mut p = Pending::default();
        *p.table(DB, T).at(relation::SCANS) += 1;
        *p.table(DB, T).at(relation::RETURNED) += 7;
        *p.table(DB, Oid(101)).at(relation::RETURNED) += 2;
        let (_, counted) = p.take(9);
        assert_eq!(counted[0].1.get(relation::LAST_SCAN), 9);
        assert_eq!(counted[2].0.kind, Kind::Database);
        assert_eq!(counted[2].1.get(database::RETURNED), 9);
    }
}
