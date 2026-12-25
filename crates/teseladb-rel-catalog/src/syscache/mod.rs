//! Translated from utils/cache/syscache.c, utils/cache/catcache.c, utils/cache/inval.c and catalog/indexing.c of the
//! reference (see NOTICE).
//!
//! The service of the catalogs over the tables that hold them. Each core has a cache with the rows of a version of the
//! schema; a session that changed the schema in its transaction has its own until the transaction ends.

mod cache;

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::ids::{
    pg_attribute as att, pg_class, pg_index, pg_language, pg_proc, pg_statistic,
    pg_statistic_ext_data, pg_type,
};
use teseladb_rel_core::relation::{Relation, TypeInfo};
use teseladb_rel_core::services::{
    Direction, RowChange, RowId, RowLock, ScanKey, ScanSpec, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{
    CacheId, Catalog, Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, states,
};

use crate::bootstrap::{FIRST_UNPINNED, Initial};
use crate::forms::PgClass;
use crate::lease::Versions;
use crate::system_views::SystemOids;
use crate::{known, oid_alloc, relcache};

use cache::{Cache, Found, Listed, Local, Stamp, key_bytes};

/// The strategy of equality in a B-tree.
const EQUAL: u16 = 3;

/// The catalogs of a core.
pub struct RelCatalog {
    /// The catalogs themselves, which never change their columns.
    nailed: HashMap<Oid, Rc<Relation>>,
    /// The rows read by the sessions without changes of their own, by database.
    shared: RefCell<HashMap<Oid, Cache>>,
    versions: Rc<dyn Versions>,
}

/// A row of a catalog, with where it is and the number of its write.
struct Read {
    id: RowId,
    write: u64,
    row: Rc<Row>,
}

/// Which writes gave some rows.
fn stamp(rows: &[Read]) -> Stamp {
    rows.iter().fold(Stamp::default(), |stamp, r| stamp.and(r.write))
}

/// Whether a catalog only has what was measured of the tables, which says nothing of any other.
fn has_statistics(catalog: Oid) -> bool {
    catalog == pg_statistic::STATISTIC_RELATION_ID
        || catalog == pg_statistic_ext_data::STATISTIC_EXT_DATA_RELATION_ID
}

/// Whether a relation is a catalog, one of its indexes or a table of large values.
pub fn is_system_class(class: &PgClass) -> bool {
    class.oid < FIRST_UNPINNED || class.relnamespace == known::PG_TOAST_NAMESPACE
}

/// Lets the next command see what this one wrote in the catalogs, and what is read from now on be kept.
pub fn increment(s: &mut Session) -> SqlResult<()> {
    let txn = s.txn();
    txn.command_counter_increment(s)?;
    let local = s.slot::<Local>();
    (local.written, local.written_statistics) = (false, false);
    local.cache = Cache::default();
    local.counter += 1;
    Ok(())
}

/// The row of an object of any catalog with a column `oid`.
pub fn object_row(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<Option<Rc<Row>>> {
    let service = s.catalog();
    match crate::object::property(catalog).and_then(|p| p.cache) {
        Some(cache) => service.lookup(s, cache, &[object.into()]),
        // The identifier is the first column of all of them.
        None => Ok(service.scan(s, catalog, &[(1, object.into())])?.into_iter().next()),
    }
}

fn missing(catalog: Oid) -> SqlError {
    SqlError::internal(format!("there is no such row in the catalog {catalog}"))
}

impl RelCatalog {
    /// The service of a core, with the catalogs as the cluster starts with them.
    pub fn new(initial: &Initial, versions: Rc<dyn Versions>) -> SqlResult<RelCatalog> {
        Ok(RelCatalog { nailed: relcache::nailed(initial)?, shared: RefCell::default(), versions })
    }

    fn nailed(&self, oid: Oid) -> SqlResult<&Rc<Relation>> {
        self.nailed
            .get(&oid)
            .ok_or_else(|| SqlError::internal(format!("the relation {oid} is not a catalog")))
    }

    /// The rows of a catalog whose columns have these values. It reads by the index whose first
    /// columns have a value most of the times.
    fn read(&self, s: &mut Session, catalog: Oid, filter: &[(i16, Datum)]) -> SqlResult<Vec<Read>> {
        let rel = self.nailed(catalog)?.clone();
        let value = |column: i16| filter.iter().find(|(c, _)| *c == column).map(|(_, v)| v);
        let mut best: Option<(Oid, usize)> = None;
        for index in &rel.indexes {
            let info = self.nailed(*index)?.index.as_ref();
            let columns = info.map_or(&[][..], |i| &i.columns);
            let count = columns.iter().take_while(|c| value(**c).is_some()).count();
            if count > best.map_or(0, |(_, n)| n) {
                best = Some((*index, count));
            }
        }
        let mut keys = Vec::new();
        if let Some((index, count)) = best {
            let info = self.nailed(index)?.index.clone();
            let info = info.ok_or_else(|| SqlError::internal("an index without its row"))?;
            for (i, column) in info.columns[..count].iter().enumerate() {
                let type_oid = rel.desc.attribute(*column).map_or(Oid::INVALID, |a| a.type_oid);
                keys.push(ScanKey {
                    column: i as i16 + 1,
                    strategy: EQUAL,
                    subtype: type_oid,
                    collation: info.collations.get(i).copied().unwrap_or_default(),
                    function: relcache::equality(type_oid),
                    argument: value(*column).cloned(),
                    any_of: false,
                });
            }
        }
        let spec = ScanSpec { index: best.map(|(i, _)| i), keys, ..ScanSpec::default() };
        s.slot::<Local>().reading += 1;
        let rows = Self::collect(s, &rel, spec, filter);
        s.slot::<Local>().reading -= 1;
        rows
    }

    fn collect(
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: ScanSpec,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Vec<Read>> {
        let (store, txn) = (s.store(), s.txn());
        let snapshot = txn.catalog_snapshot(s)?;
        txn.push_snapshot(s, snapshot);
        let run = || {
            let mut out = Vec::new();
            let mut scan = store.scan(s, rel, spec)?;
            while let Some(found) = scan.next(s, Direction::Forward)? {
                if filter.iter().all(|(c, v)| found.row.get(*c) == Some(v)) {
                    let write = u64::from(found.ctid.0) << 16 | u64::from(found.ctid.1);
                    out.push(Read { id: found.id, write, row: Rc::new(found.row) });
                }
            }
            Ok(out)
        };
        let out = run();
        txn.pop_snapshot(s);
        out
    }

    /// The version of the catalogs of a database and that of the shared ones, each under its lease: a change of a role or
    /// of a database only moves the second.
    fn acquire(&self, s: &mut Session, database: Oid) -> SqlResult<(u64, u64)> {
        Ok((self.versions.acquire(s, database)?, self.versions.acquire(s, Oid::INVALID)?))
    }

    /// Works with the cache the session reads by: its own if it changed the schema, or that of the core.
    fn with_cache<T>(&self, s: &mut Session, f: impl FnOnce(&mut Cache) -> T) -> SqlResult<T> {
        let deep = s.txn().depth(s) > 1;
        let database = s.database;
        let local = s.slot::<Local>();
        if local.changed {
            // What a transaction inside another reads may be undone without notice, and what was written and is not
            // visible yet would be kept as it was.
            if deep || local.written {
                local.cache = Cache::default();
                return Ok(f(&mut local.cache));
            }
            // Others go on changing the schema while the transaction lasts.
            let versions = self.acquire(s, database)?;
            let local = s.slot::<Local>();
            if local.cache.versions != versions {
                local.cache = Cache { versions, ..Cache::default() };
            }
            return Ok(f(&mut local.cache));
        }
        let versions = self.acquire(s, database)?;
        let mut shared = self.shared.borrow_mut();
        let cache = shared.entry(database).or_default();
        if cache.versions != versions {
            *cache = Cache { versions, ..Cache::default() };
        }
        Ok(f(cache))
    }

    /// Notes that the session changed a catalog.
    fn wrote(&self, s: &mut Session, catalog: Oid) -> SqlResult<()> {
        let shared = self.nailed(catalog)?.row.bool(pg_class::RELISSHARED)?;
        let measured = has_statistics(catalog);
        if measured && !s.slot::<Local>().changed && s.txn().depth(s) < 2 {
            // The first change of all: what the core has is what this session would read.
            let known = self.with_cache(s, |cache| cache.clone())?;
            s.slot::<Local>().cache = known;
        }
        let local = s.slot::<Local>();
        local.changed = true;
        local.counter += 1;
        if measured {
            local.written_statistics = true;
            local.cache.forget(catalog);
        } else {
            local.written = true;
            local.cache = Cache::default();
        }
        local.changed_shared |= shared;
        local.changed_own |= !shared;
        if std::mem::replace(&mut local.hooked, true) {
            return Ok(());
        }
        let versions = self.versions.clone();
        let hook = move |s: &mut Session, commits: bool| {
            let database = s.database;
            let local = s.slot::<Local>();
            // The counter goes on, so that what was worked out in this transaction is not taken for good.
            let counter = local.counter + 1;
            let ended = std::mem::replace(local, Local { counter, ..Local::default() });
            if commits {
                let changed = [
                    ended.changed_own.then_some(database),
                    ended.changed_shared.then_some(Oid::INVALID),
                ];
                let txn = s.txn();
                if txn.preparing(s) {
                    let left = left_for_the_end(changed);
                    return txn.keep_prepared(s, PREPARED_CHANGE, left);
                }
                for database in changed.into_iter().flatten() {
                    versions.change(s, database)?;
                }
            }
            Ok(())
        };
        let txn = s.txn();
        // Whoever changes the schema from here on waits for this transaction, also one that another hook has to commit.
        txn.at_last(s, Box::new(hook));
        Ok(())
    }

    /// The error of a row with the key of another.
    fn duplicate(&self, index: Oid, row: &Row) -> SqlError {
        let Some(index) = self.nailed.get(&index) else {
            return SqlError::internal(format!("a duplicate in {index}, which is no index"));
        };
        let table = self.nailed.get(&index.table);
        let columns = index.index.as_ref().map_or(&[][..], |i| &i.columns);
        let names: Vec<&str> = columns
            .iter()
            .filter_map(|c| table.and_then(|t| t.desc.attribute(*c)).map(|a| &*a.name))
            .collect();
        let values: Vec<String> = columns.iter().map(|c| cache::text(row.get(*c))).collect();
        let error = SqlError::new(
            states::UNIQUE_VIOLATION,
            format!("duplicate key value violates unique constraint \"{}\"", index.name),
        )
        .detail(format!("Key ({})=({}) already exists.", names.join(", "), values.join(", ")))
        .schema("pg_catalog")
        .constraint(&index.name);
        match table {
            Some(table) => error.table(&table.name),
            None => error,
        }
    }

    /// Where a row is, by the primary key of its catalog. The dependencies have none: all the rows equal to it are found.
    fn find(&self, s: &mut Session, catalog: Oid, row: &Row) -> SqlResult<Vec<RowId>> {
        let key = self.nailed(catalog)?.primary_key.clone();
        let key = if key.is_empty() { (1..=row.0.len() as i16).collect() } else { key };
        let filter = key
            .iter()
            .map(|c| row.need(*c).map(|v| (*c, v.clone())))
            .collect::<SqlResult<Vec<_>>>()?;
        let found: Vec<_> = self.read(s, catalog, &filter)?.into_iter().map(|r| r.id).collect();
        if found.is_empty() {
            return Err(missing(catalog));
        }
        Ok(found)
    }

    fn written(&self, outcome: WriteOutcome, row: &Row) -> SqlResult<()> {
        match outcome {
            WriteOutcome::Done(_) => Ok(()),
            WriteOutcome::Duplicate { index, .. } => Err(self.duplicate(index, row)),
            WriteOutcome::SelfModified => Err(SqlError::internal("tuple already updated by self")),
            WriteOutcome::Updated(_) | WriteOutcome::WouldBlock => {
                Err(SqlError::internal("tuple concurrently updated"))
            }
            WriteOutcome::Deleted | WriteOutcome::MovedAway => {
                Err(SqlError::internal("tuple concurrently deleted"))
            }
        }
    }

    fn open(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<Relation>>> {
        let Some((class, of_class)) = self.found(s, CacheId::Reloid, &[oid.into()])? else {
            return Ok(None);
        };
        let mut attributes = Vec::new();
        let (columns, of_columns) = self.listed(s, CacheId::Attnum, &[oid.into()])?;
        let mut stamp = of_class.and(of_columns.0);
        for row in columns.iter() {
            if row.need(att::ATTNUM)?.as_i16()? > 0 {
                attributes.push(relcache::attribute(row, |type_oid, value| {
                    let info = s.type_info(type_oid)?;
                    relcache::single_element(value, info.layout)
                })?);
            }
        }
        let kind = class.char(pg_class::RELKIND)?;
        let is_index =
            matches!(kind, pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX);
        let (mut own, mut indexes) = (None, Vec::new());
        if is_index {
            own = self.lookup(s, CacheId::Indexrelid, &[oid.into()])?;
        } else if class.bool(pg_class::RELHASINDEX)? {
            let filter = [(pg_index::INDRELID, oid.into())];
            let found = self.read(s, pg_index::INDEX_RELATION_ID, &filter)?;
            stamp = stamp.and(self::stamp(&found).0);
            indexes = found.into_iter().map(|r| r.row).collect();
        }
        let version = self.version(s);
        let rel = relcache::relation(class, attributes, own, &indexes, version, stamp.0)?;
        Ok(Some(Rc::new(rel)))
    }

    /// Whether the session wrote statistics that its next command sees and this one does not.
    fn is_in_doubt(s: &mut Session, catalog: Oid) -> bool {
        has_statistics(catalog) && s.slot::<Local>().written_statistics
    }

    /// The row of an object by a cache, and its write.
    fn found(&self, s: &mut Session, cache: CacheId, keys: &[Datum]) -> SqlResult<Option<Found>> {
        let key = (cache, key_bytes(keys));
        if let Some(row) = self.with_cache(s, |c| c.rows.get(&key).cloned())? {
            return Ok(row);
        }
        let (catalog, _, columns) = cache.info();
        let filter: Vec<_> = columns.iter().copied().zip(keys.iter().cloned()).collect();
        let row = self.read(s, catalog, &filter)?.into_iter().next();
        let row = row.map(|r| (r.row, Stamp::default().and(r.write)));
        if !Self::is_in_doubt(s, catalog) {
            self.with_cache(s, |c| c.rows.insert(key, row.clone()))?;
        }
        Ok(row)
    }

    /// The rows of a list of a cache, and their writes.
    fn listed(&self, s: &mut Session, cache: CacheId, keys: &[Datum]) -> SqlResult<Listed> {
        let key = (cache, key_bytes(keys));
        if let Some(found) = self.with_cache(s, |c| c.lists.get(&key).cloned())? {
            return Ok(found);
        }
        let (catalog, _, columns) = cache.info();
        let filter: Vec<_> = columns.iter().copied().zip(keys.iter().cloned()).collect();
        let mut rows = self.read(s, catalog, &filter)?;
        sort(&mut rows, columns);
        let stamp = stamp(&rows);
        let found: Listed = (rows.into_iter().map(|r| r.row).collect(), stamp);
        if !Self::is_in_doubt(s, catalog) {
            self.with_cache(s, |c| c.lists.insert(key, found.clone()))?;
        }
        Ok(found)
    }
}

/// The order of two values of a column of a catalog, the nulls at the end.
fn order(a: Option<&Datum>, b: Option<&Datum>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => cache::compare(a, b),
        (a, b) => a.is_none().cmp(&b.is_none()),
    }
}

fn sort(rows: &mut [Read], columns: &[i16]) {
    rows.sort_by(|a, b| {
        let order = |c: &i16| order(a.row.get(*c), b.row.get(*c));
        columns.iter().map(order).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
    });
}

impl Catalog for RelCatalog {
    fn lookup(
        &self,
        s: &mut Session,
        cache: CacheId,
        keys: &[Datum],
    ) -> SqlResult<Option<Rc<Row>>> {
        Ok(self.found(s, cache, keys)?.map(|(row, _)| row))
    }

    fn list(&self, s: &mut Session, cache: CacheId, keys: &[Datum]) -> SqlResult<Vec<Rc<Row>>> {
        Ok(self.listed(s, cache, keys)?.0.to_vec())
    }

    fn scan(
        &self,
        s: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Vec<Rc<Row>>> {
        let mut rows = self.read(s, catalog, filter)?;
        sort(&mut rows, &self.nailed(catalog)?.primary_key);
        Ok(rows.into_iter().map(|r| r.row).collect())
    }

    fn known(
        &self,
        s: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Rc<[Rc<Row>]>> {
        let (columns, values): (Vec<_>, Vec<_>) = filter.iter().cloned().unzip();
        let key = (catalog, columns, key_bytes(&values));
        if let Some(rows) = self.with_cache(s, |c| c.scans.get(&key).cloned())? {
            return Ok(rows);
        }
        let rows: Rc<[Rc<Row>]> = self.scan(s, catalog, filter)?.into();
        if !Self::is_in_doubt(s, catalog) {
            self.with_cache(s, |c| c.scans.insert(key, rows.clone()))?;
        }
        Ok(rows)
    }

    fn touched(&self, s: &mut Session, catalog: Oid) -> SqlResult<()> {
        // What this catalog writes is already noted.
        if s.slot::<Local>().reading > 0 { Ok(()) } else { self.wrote(s, catalog) }
    }

    fn insert(&self, s: &mut Session, catalog: Oid, row: Row) -> SqlResult<()> {
        let rel = self.nailed(catalog)?.clone();
        self.wrote(s, catalog)?;
        s.slot::<Local>().reading += 1;
        let store = s.store();
        let outcome = store.insert(s, &rel, &row, None);
        s.slot::<Local>().reading -= 1;
        self.written(outcome?, &row)
    }

    fn update(&self, s: &mut Session, catalog: Oid, row: Row) -> SqlResult<()> {
        let rel = self.nailed(catalog)?.clone();
        if rel.primary_key.is_empty() {
            return Err(SqlError::internal(format!("the catalog {catalog} has no primary key")));
        }
        let id = self.find(s, catalog, &row)?.swap_remove(0);
        self.wrote(s, catalog)?;
        s.slot::<Local>().reading += 1;
        let store = s.store();
        let outcome = store.update(s, &rel, &id, &row, WaitPolicy::Block);
        s.slot::<Local>().reading -= 1;
        self.written(outcome?, &row)
    }

    fn update_in_place(
        &self,
        s: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
        change: RowChange<'_>,
    ) -> SqlResult<()> {
        let rel = self.nailed(catalog)?.clone();
        loop {
            s.check()?;
            let found = self.read(s, catalog, filter)?.into_iter().next();
            let found = found.ok_or_else(|| missing(catalog))?;
            let Some(row) = change(&found.row)? else { return Ok(()) };
            self.wrote(s, catalog)?;
            s.slot::<Local>().reading += 1;
            let store = s.store();
            let outcome = store.update_in_place(s, &rel, &found.id, &row);
            s.slot::<Local>().reading -= 1;
            match outcome? {
                // Another one came first: the change is made again over what it left.
                WriteOutcome::Updated(_) => {}
                outcome => return self.written(outcome, &row),
            }
        }
    }

    fn locked(
        &self,
        s: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Option<Rc<Row>>> {
        let rel = self.nailed(catalog)?.clone();
        loop {
            s.check()?;
            let Some(found) = self.read(s, catalog, filter)?.into_iter().next() else {
                return Ok(None);
            };
            s.slot::<Local>().reading += 1;
            let store = s.store();
            let outcome = store.lock(s, &rel, &found.id, RowLock::NoKeyUpdate, WaitPolicy::Block);
            s.slot::<Local>().reading -= 1;
            match outcome? {
                // It is read again: what the other one did stays, and nothing is there if it was removed.
                WriteOutcome::Updated(_) | WriteOutcome::Deleted => {}
                outcome => return self.written(outcome, &found.row).map(|()| Some(found.row)),
            }
        }
    }

    fn delete(&self, s: &mut Session, catalog: Oid, row: &Row) -> SqlResult<()> {
        let rel = self.nailed(catalog)?.clone();
        let store = s.store();
        for id in self.find(s, catalog, row)? {
            self.wrote(s, catalog)?;
            s.slot::<Local>().reading += 1;
            let outcome = store.delete(s, &rel, &id, WaitPolicy::Block);
            s.slot::<Local>().reading -= 1;
            self.written(outcome?, row)?;
        }
        Ok(())
    }

    fn relation(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<Relation>>> {
        // The store asks for the index of a catalog while the catalog is read.
        if s.slot::<Local>().reading > 0
            && let Some(rel) = self.nailed.get(&oid)
        {
            return Ok(Some(rel.clone()));
        }
        if let Some(rel) = self.with_cache(s, |c| c.relations.get(&oid).cloned())? {
            return Ok(rel);
        }
        let rel = self.open(s, oid)?;
        self.with_cache(s, |c| c.relations.insert(oid, rel.clone()))?;
        Ok(rel)
    }

    fn type_info(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<TypeInfo>>> {
        if let Some(info) = self.with_cache(s, |c| c.types.get(&oid).cloned())? {
            return Ok(info);
        }
        let row = self.lookup(s, CacheId::Typeoid, &[oid.into()])?;
        let mut info = row.map(relcache::type_info).transpose()?;
        // A domain is kept as the type under it, whose identifier says which value it is.
        if let Some(domain) = info.as_mut().filter(|i| i.kind == pg_type::TYPTYPE_DOMAIN) {
            domain.layout = s.type_info(domain.base)?.layout;
        }
        // One of a user holds what its input function gives, which is one of the system.
        if let Some(own) = info.as_mut().filter(|i| {
            i.kind == pg_type::TYPTYPE_BASE
                && i.oid >= Oid::FIRST_NORMAL
                && i.row.bool(pg_type::TYPBYVAL) == Ok(true)
        }) && let Some(input) = self.lookup(s, CacheId::Procoid, &[own.io[0].into()])?
            && input.oid(pg_proc::PROLANG)? == pg_language::INTERNALLANGUAGE_ID
        {
            own.layout = own.layout.read_by(input.str(pg_proc::PROSRC)?);
        }
        let info = info.map(Rc::new);
        self.with_cache(s, |c| c.types.insert(oid, info.clone()))?;
        Ok(info)
    }

    fn new_oid(&self, s: &mut Session, catalog: Oid) -> SqlResult<Oid> {
        loop {
            s.check()?;
            let system = &mut s.slot::<SystemOids>().0;
            let oid = match *system {
                Some(oid) if oid >= Oid::FIRST_NORMAL => {
                    let text = "no identifier is left for the objects of the system";
                    return Err(SqlError::internal(text));
                }
                Some(oid) => {
                    *system = Some(Oid(oid.0 + 1));
                    oid
                }
                None => self.versions.next_oid(s)?,
            };
            if oid_alloc::is_free(self, s, catalog, oid)? {
                return Ok(oid);
            }
        }
    }

    fn version(&self, s: &mut Session) -> u64 {
        let deep = s.txn().depth(s) > 1;
        let database = s.database;
        let held = (self.versions.held(s, database), self.versions.held(s, Oid::INVALID));
        // What was worked out of the catalogs is asked for its version before anything is read, so the leases are asked
        // for here. A session that changed the schema has its own cache, and may have the database closed to new leases.
        let (base, known) = match s.slot::<Local>().changed {
            true => (held, true),
            false => self.acquire(s, database).map_or((held, false), |versions| (versions, true)),
        };
        let base = base.0 + base.1;
        let local = s.slot::<Local>();
        // Without a lease nothing kept is good: what reads the catalogs next has the error.
        local.counter += u64::from(!known);
        // Inside another transaction every answer is new: it can be undone without notice.
        if local.changed && (deep || std::mem::replace(&mut local.was_deep, deep)) {
            local.was_deep = deep;
            local.counter += 1;
        }
        (base << 24) + local.counter
    }
}

/// The kind of what a prepared transaction that changed the schema leaves for its end: a version that it had already
/// written would hold back every other change until then.
pub const PREPARED_CHANGE: &str = "schema";

fn left_for_the_end(changed: [Option<Oid>; 2]) -> Vec<u8> {
    changed.into_iter().flatten().flat_map(|d| d.0.to_be_bytes()).collect()
}

/// What a prepared transaction left of [`PREPARED_CHANGE`]: the databases whose schema it changed.
///
/// # Errors
///
/// The bytes are not of one.
pub fn prepared_change(left: &[u8]) -> SqlResult<Vec<Oid>> {
    let (databases, rest) = left.as_chunks::<4>();
    if !rest.is_empty() {
        return Err(SqlError::internal("a prepared change of the schema that cannot be read"));
    }
    Ok(databases.iter().map(|d| Oid(u32::from_be_bytes(*d))).collect())
}

#[cfg(test)]
mod tests;
