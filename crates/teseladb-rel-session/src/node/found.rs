//! The start of a cluster: whoever comes first writes the rows of the initial catalogs of each database, in one transaction
//! that also gives the schema its first version. A cluster is made once its shared catalogs have a version.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::bootstrap::Initial;
use teseladb_rel_catalog::forms::{Form, PgClass, PgDatabase};
use teseladb_rel_catalog::lease::{Host, Leases, MemoryHost};
use teseladb_rel_catalog::system_views::{install, run};
use teseladb_rel_catalog::{RelCatalog, relcache};
use teseladb_rel_core::ids::{pg_class, pg_statistic};
use teseladb_rel_core::relation::{Relation, TypeInfo};
use teseladb_rel_core::services::{
    Direction, Isolation, RowLock, ScanSpec, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{
    CacheId, Catalog, Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_data::fts::dict::snowball::setup_script;
use teseladb_rel_store::analyze;
use teseladb_rel_store::kv::{Expect, KvSource, KvWrite, Op, ReadAt, See, WriteBatch};
use teseladb_rel_store::online::alone;

use super::alone::{Alone, Pairs};
use crate::channel;
use crate::txn::keep_alive;

/// The keys of a new cluster with their values, and how many numbers its counters gave.
type Whole = (Pairs, Vec<(Vec<u8>, u64)>);

/// The rows that go at a time.
const BATCH: usize = 512;
/// The first identifier of what a user makes: `FirstNormalObjectId`.
const FIRST_NORMAL: Oid = Oid(16384);
/// `ShareUpdateExclusiveLock`.
const ANALYZE_LOCK: i32 = 4;

/// The catalogs as the ones that write them see them: only the rows they begin with.
pub struct Founding {
    rows: HashMap<Oid, Vec<Rc<Row>>>,
    relations: HashMap<Oid, Rc<Relation>>,
    types: RefCell<HashMap<Oid, Rc<TypeInfo>>>,
}

impl Founding {
    /// The catalogs of a new cluster.
    ///
    /// # Errors
    ///
    /// They do not fit together.
    pub fn new(initial: &Initial) -> SqlResult<Founding> {
        let share = |rows: &[Row]| rows.iter().cloned().map(Rc::new).collect();
        let rows = initial.tables.iter().map(|(oid, rows)| (*oid, share(rows))).collect();
        Ok(Founding { rows, relations: relcache::nailed(initial)?, types: RefCell::default() })
    }

    /// The same, with the rows of a whole database.
    fn with(mut self, seed: &Seed) -> Founding {
        for (rel, rows) in seed {
            self.rows.insert(rel.oid, rows.iter().cloned().map(Rc::new).collect());
            self.relations.entry(rel.oid).or_insert_with(|| rel.clone());
        }
        self
    }
}

fn fixed<T>() -> SqlResult<T> {
    Err(SqlError::internal("the catalogs of a new cluster do not change"))
}

impl Catalog for Founding {
    fn lookup(
        &self,
        s: &mut Session,
        cache: CacheId,
        keys: &[Datum],
    ) -> SqlResult<Option<Rc<Row>>> {
        Ok(self.list(s, cache, keys)?.into_iter().next())
    }

    fn list(&self, s: &mut Session, cache: CacheId, keys: &[Datum]) -> SqlResult<Vec<Rc<Row>>> {
        let (catalog, _, columns) = cache.info();
        let filter: Vec<_> = columns.iter().copied().zip(keys.iter().cloned()).collect();
        self.scan(s, catalog, &filter)
    }

    fn scan(
        &self,
        _: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Vec<Rc<Row>>> {
        let rows = self.rows.get(&catalog).map_or(&[][..], |rows| rows);
        let meets = |row: &&Rc<Row>| filter.iter().all(|(c, v)| row.get(*c) == Some(v));
        Ok(rows.iter().filter(meets).cloned().collect())
    }

    fn insert(&self, _: &mut Session, _: Oid, _: Row) -> SqlResult<()> {
        fixed()
    }

    fn update(&self, _: &mut Session, _: Oid, _: Row) -> SqlResult<()> {
        fixed()
    }

    fn delete(&self, _: &mut Session, _: Oid, _: &Row) -> SqlResult<()> {
        fixed()
    }

    fn relation(&self, _: &mut Session, oid: Oid) -> SqlResult<Option<Rc<Relation>>> {
        Ok(self.relations.get(&oid).cloned())
    }

    fn type_info(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<TypeInfo>>> {
        if let Some(info) = self.types.borrow().get(&oid) {
            return Ok(Some(info.clone()));
        }
        let row = self.lookup(s, CacheId::Typeoid, &[oid.into()])?;
        let info = row.map(|row| relcache::type_info(row).map(Rc::new)).transpose()?;
        if let Some(info) = &info {
            self.types.borrow_mut().insert(oid, info.clone());
        }
        Ok(info)
    }

    fn new_oid(&self, _: &mut Session, _: Oid) -> SqlResult<Oid> {
        fixed()
    }

    fn version(&self, _: &mut Session) -> u64 {
        0
    }
}

/// Makes a session of a database over some rows in memory, with the catalogs it reads.
pub type OpenSession<'a> = &'a dyn Fn(Oid, &Rc<Alone>, Rc<dyn Catalog>) -> SqlResult<Session>;

/// The rows a database of a new cluster begins with: the tables that have some, with them.
pub type Seed = Vec<(Rc<Relation>, Vec<Row>)>;

/// Runs, in the memory of this process, what a new database has that is not in the first rows (the functions and the views
/// of the system, `information_schema` and the extension of its language), and gives all its rows. They are always the
/// same, with the same identifiers.
///
/// # Errors
///
/// A statement of the system fails.
pub fn seed(initial: &Initial, session: OpenSession<'_>) -> SqlResult<Seed> {
    let alone = Rc::new(Alone::default());
    let database = PgDatabase::of(
        initial.rows(PgDatabase::CATALOG).first().ok_or_else(|| absent("database"))?,
    )?;
    let database = database.oid;
    let founding = Founding::new(initial)?;
    let mut first: Seed = Vec::new();
    for (catalog, rows) in &initial.tables {
        let rel = founding.relations.get(catalog).ok_or_else(|| absent("catalog"))?;
        first.push((rel.clone(), rows.clone()));
    }
    let s = &mut session(database, &alone, Rc::new(founding))?;
    write(s, &first, true)?;

    let leases = Rc::new(Leases::new(Rc::new(MemoryHost::new())));
    let s = &mut session(database, &alone, Rc::new(RelCatalog::new(initial, leases)?))?;
    let txn = s.txn();
    txn.begin(s, Isolation::ReadCommitted, false, false)?;
    install(
        s,
        |s| {
            run(s, COLLATIONS)?;
            run(s, &setup_script())
        },
        |s| run(s, EXTENSIONS),
    )?;
    let all = tables(s)?;
    // They go from here to each database.
    txn.rollback(s)?;
    Ok(all)
}

/// The collations of every new database, besides those of the initial catalogs.
const COLLATIONS: &str = "\
UPDATE pg_collation SET collversion = pg_collation_actual_version(oid) WHERE collname = 'unicode';
SELECT pg_import_system_collations('pg_catalog');";
/// The extensions of every new database.
const EXTENSIONS: &str = "CREATE EXTENSION plpgsql;";

fn absent(what: &str) -> SqlError {
    SqlError::internal(format!("the first rows have no {what}"))
}

/// Every table with its rows, by their identifiers.
fn tables(s: &mut Session) -> SqlResult<Seed> {
    let classes = s.catalog().scan(s, PgClass::CATALOG, &[])?;
    let mut oids = Vec::new();
    for class in classes {
        let class = PgClass::of(&class)?;
        if class.relkind == pg_class::RELKIND_RELATION {
            oids.push(class.oid);
        }
    }
    oids.sort_unstable();
    let mut out = Vec::with_capacity(oids.len());
    for oid in oids {
        let rel = s.relation(oid)?;
        let mut rows = Vec::new();
        let mut scan = s.store().scan(s, &rel, ScanSpec::default())?;
        while let Some(stored) = scan.next(s, Direction::Forward)? {
            rows.push(stored.row);
        }
        out.push((rel, rows));
    }
    Ok(out)
}

/// Writes the rows of a database in memory, in one transaction.
fn write(s: &mut Session, seed: &Seed, shared: bool) -> SqlResult<()> {
    let txn = s.txn();
    txn.begin(s, Isolation::ReadCommitted, false, false)?;
    for (rel, rows) in seed {
        if shared || !rel.row.bool(pg_class::RELISSHARED)? {
            insert(s, rel, rows)?;
        }
    }
    txn.commit(s)
}

/// Where the cluster is made.
pub struct Founder<'a> {
    /// The rows it begins with.
    pub initial: &'a Initial,
    /// Makes a session of a database whose store writes there.
    pub session: OpenSession<'a>,
    /// The ranges, in the transaction of the session.
    pub source: Rc<dyn KvSource>,
    /// The versions of the schema.
    pub host: Rc<dyn Host>,
}

/// Whether another node wrote them at the same time, so that it is enough to look again.
fn was_second(e: &SqlError) -> bool {
    e.code == states::T_R_SERIALIZATION_FAILURE || e.code == states::T_R_DEADLOCK_DETECTED
}

impl Founder<'_> {
    /// Makes the cluster of a session over the catalogs of [`Founding`], unless it is made. Gives whether it made it.
    ///
    /// # Errors
    ///
    /// The statement was cancelled, or a range does not answer.
    pub fn found(&self, s: &mut Session) -> SqlResult<bool> {
        let mut rows = None;
        while self.host.committed(s, Oid::INVALID)? == 0 {
            let rows = match &rows {
                Some(rows) => rows,
                None => rows.insert(self.gather()?),
            };
            match self.attempt(s, rows) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(e) if was_second(&e) => {}
                Err(e) => {
                    // Whatever got in its way, another node may have made it meanwhile.
                    let made =
                        self.host.committed(s, Oid::INVALID).is_ok_and(|version| version > 0);
                    return if made { Ok(false) } else { Err(e) };
                }
            }
            s.check()?;
        }
        Ok(false)
    }

    /// Makes it in one transaction, which says that it goes on while it lasts and is undone wherever it fails, its commit
    /// too. `false` when another node did it first.
    fn attempt(&self, s: &mut Session, rows: &Whole) -> SqlResult<bool> {
        let txn = s.txn();
        txn.begin(s, Isolation::ReadCommitted, false, false)?;
        let written = keep_alive(s).and_then(|()| self.write(s, rows));
        let done = match written {
            Ok(true) => txn.commit(s).map(|()| true),
            other => other,
        };
        channel::of(s)?.transaction_ended();
        if matches!(done, Ok(true)) {
            return done;
        }
        match txn.rollback(s) {
            // The answer to its commit was lost, and it was made: the next look finds it.
            Err(e) if e.code == states::TRANSACTION_RESOLUTION_UNKNOWN => Ok(false),
            // The first error is the one that counts.
            undone => done.and_then(|made| undone.map(|()| made)),
        }
    }

    fn databases(&self) -> SqlResult<Vec<Oid>> {
        let rows = self.initial.rows(PgDatabase::CATALOG).iter();
        rows.map(|row| Ok(PgDatabase::of(row)?.oid)).collect()
    }

    /// The keys of the rows of every database, with their indexes. A store keeps the tables of its session open, so each
    /// database has a session of its own.
    fn gather(&self) -> SqlResult<Whole> {
        let seed = seed(self.initial, self.session)?;
        let alone = Rc::new(Alone::default());
        let founding: Rc<dyn Catalog> = Rc::new(Founding::new(self.initial)?.with(&seed));
        for (i, database) in self.databases()?.into_iter().enumerate() {
            write(&mut (self.session)(database, &alone, founding.clone())?, &seed, i == 0)?;
        }
        Ok(alone.all())
    }

    /// Writes them; `false` when another node did it first.
    fn write(&self, s: &mut Session, (rows, counters): &Whole) -> SqlResult<bool> {
        // The first of all, so that two nodes do not do the work twice.
        if !self.host.advance(s, Oid::INVALID, 0)? {
            return Ok(false);
        }
        for database in self.databases()? {
            if !self.host.advance(s, database, 0)? {
                return Err(SqlError::internal("a database of a new cluster has a version"));
            }
        }
        // Outside the transaction: if it is undone, the numbers are lost and nothing else.
        for (key, count) in counters {
            self.source.kv(s)?.borrow_mut().reserve(key, *count)?;
        }
        for part in rows.chunks(BATCH) {
            s.check()?;
            let at = ReadAt { see: See::Latest, ..ReadAt::default() };
            let op = |(key, value): &(Vec<u8>, Rc<[u8]>)| Op {
                key: key.clone(),
                value: Some(value.clone()),
                expect: Expect::Absent,
                lock: RowLock::Update,
            };
            let batch = WriteBatch { at, ops: part.iter().map(op).collect(), ..Default::default() };
            let written = self.source.kv(s)?.borrow_mut().write(batch)?;
            if !matches!(written, KvWrite::Done(_)) {
                return Err(SqlError::internal("a new cluster has rows in its catalogs"));
            }
        }
        Ok(true)
    }
}

fn insert(s: &mut Session, rel: &Rc<Relation>, rows: &[Row]) -> SqlResult<()> {
    let store = s.store();
    for row in rows {
        match store.insert(s, rel, row, None)? {
            WriteOutcome::Done(_) => {}
            other => {
                let message = format!("a row of {} was not written: {other:?}", rel.name);
                return Err(SqlError::internal(message));
            }
        }
    }
    Ok(())
}

/// The catalogs of the database of a session that were never analyzed. A new cluster has them all so, and the row of each
/// one in `pg_class` says when it no longer is: whoever goes on with the work of a node that fell needs nothing else.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn unmeasured(s: &mut Session) -> SqlResult<Vec<Oid>> {
    let mut out = Vec::new();
    for row in s.catalog().scan(s, PgClass::CATALOG, &[])? {
        let class = PgClass::of(&row)?;
        // The statistics have no statistics.
        let kept = class.relkind == pg_class::RELKIND_RELATION
            && class.oid != pg_statistic::STATISTIC_RELATION_ID;
        if kept && class.oid < FIRST_NORMAL && class.reltuples < 0.0 {
            out.push(class.oid);
        }
    }
    out.sort_unstable();
    Ok(out)
}

/// Works out the statistics of the catalogs of the database of a session, as the reference does when it makes a cluster.
/// A node calls it outside any transaction, for each database, once it takes clients. Each catalog goes in a transaction
/// of its own, and one that is analyzed is not again, so it can stop anywhere and be called by any node until
/// [`unmeasured`] gives none. One that somebody has locked is left for the next call. Gives the errors of those that could
/// not be.
///
/// # Errors
///
/// The catalogs cannot be read, or the session was told to stop.
pub fn measure(s: &mut Session) -> SqlResult<Vec<SqlError>> {
    let mut errors = Vec::new();
    for catalog in alone(s, unmeasured)? {
        s.check()?;
        let done = alone(s, |s| {
            let txn = s.txn();
            if !txn.lock_table(s, catalog, ANALYZE_LOCK, WaitPolicy::Skip)? {
                return Ok(());
            }
            // Another node may have done it.
            let class = s.need(CacheId::Reloid, &[catalog.into()])?;
            if PgClass::of(&class)?.reltuples >= 0.0 {
                return Ok(());
            }
            let options = analyze::Options { auto: true, ..analyze::Options::default() };
            analyze::relation(s, catalog, &options)
        });
        errors.extend(done.err());
    }
    Ok(errors)
}
