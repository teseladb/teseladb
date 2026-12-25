//! Sessions of the tests whose store is the one of this crate, over ranges in memory that several of them share.

use std::cell::Cell;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::collate::{SortKey, SortKeys};
use teseladb_rel_core::ids::pg_type::OIDOID;
use teseladb_rel_core::ids::{pg_attribute, pg_class, pg_constraint, pg_database, pg_index};
use teseladb_rel_core::relation::{ElementLayout, TypeInfo};
use teseladb_rel_core::services::{
    Change, Direction, EndHook, Isolation, RowId, ScanKey, ScanSpec, Snapshot, StoredRow,
    WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{
    CacheId, Catalog, Datum, FnTable, Oid, Relation, Row, Services, Session, SqlError, SqlResult,
    Txn,
};
use teseladb_rel_testkit::Kit;

use crate::RelStore;
use crate::key::default_class;
use crate::kv::memory::MemoryKv;
use crate::kv::{KvHandle, KvSource, ReadAt};

/// What other sessions do while one waits.
pub type Meanwhile = fn(&mut Session) -> SqlResult<()>;

/// The transaction of a session: a snapshot for each command.
pub struct Ranges {
    pub kv: MemoryKv,
    pub txn: Cell<u64>,
    order: Cell<u32>,
    /// The first command of each transaction inside another.
    levels: Cell<Vec<u32>>,
    /// The hooks with the number of transactions open when they were left.
    hooks: Cell<Vec<(usize, EndHook)>>,
    /// The mark a transaction reads at when it keeps one.
    pub held: Cell<Option<teseladb_keys::Hlc>>,
    /// How many snapshots there are, once a command asks for one instead of taking the moment of its transaction.
    pub snapshots: Cell<Option<usize>>,
    /// What happens while the nodes are waited for to use the last schema.
    pub meanwhile: Cell<Option<Meanwhile>>,
    /// What happens while those who read at an older snapshot are waited for.
    pub older: Cell<Option<Meanwhile>>,
    /// The tables whose users were waited for, with the lock theirs conflicted with.
    pub lockers: Cell<Vec<(Oid, i32)>>,
    /// Whether the catalogs are only read in a transaction, as those of a node.
    pub strict: Cell<bool>,
}

/// The catalogs of the tests, which can refuse to be read outside a transaction.
struct Catalogs(Rc<dyn Catalog>, Rc<Ranges>);

impl Catalogs {
    fn open(&self) -> SqlResult<&dyn Catalog> {
        match self.1.strict.get() && self.1.txn.get() == 0 {
            true => Err(SqlError::internal("there is no transaction in progress")),
            false => Ok(&*self.0),
        }
    }
}

impl Catalog for Catalogs {
    fn lookup(&self, s: &mut Session, c: CacheId, keys: &[Datum]) -> SqlResult<Option<Rc<Row>>> {
        self.open()?.lookup(s, c, keys)
    }
    fn list(&self, s: &mut Session, c: CacheId, keys: &[Datum]) -> SqlResult<Vec<Rc<Row>>> {
        self.open()?.list(s, c, keys)
    }
    fn scan(&self, s: &mut Session, of: Oid, filter: &[(i16, Datum)]) -> SqlResult<Vec<Rc<Row>>> {
        self.open()?.scan(s, of, filter)
    }
    fn insert(&self, s: &mut Session, catalog: Oid, row: Row) -> SqlResult<()> {
        self.open()?.insert(s, catalog, row)
    }
    fn update(&self, s: &mut Session, catalog: Oid, row: Row) -> SqlResult<()> {
        self.open()?.update(s, catalog, row)
    }
    fn delete(&self, s: &mut Session, catalog: Oid, row: &Row) -> SqlResult<()> {
        self.open()?.delete(s, catalog, row)
    }
    fn relation(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<Relation>>> {
        self.open()?.relation(s, oid)
    }
    fn type_info(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<TypeInfo>>> {
        self.open()?.type_info(s, oid)
    }
    fn new_oid(&self, s: &mut Session, catalog: Oid) -> SqlResult<Oid> {
        self.open()?.new_oid(s, catalog)
    }
    fn version(&self, s: &mut Session) -> u64 {
        self.0.version(s)
    }
    fn touched(&self, s: &mut Session, catalog: Oid) -> SqlResult<()> {
        self.0.touched(s, catalog)
    }
}

impl KvSource for Ranges {
    fn kv(&self, _: &mut Session) -> SqlResult<KvHandle> {
        Ok(Rc::new(std::cell::RefCell::new(self.kv.clone())))
    }

    fn at(&self, _: &mut Session) -> SqlResult<ReadAt> {
        if self.snapshots.get() == Some(0) {
            return Err(SqlError::internal("cannot read without an active snapshot"));
        }
        let mark = self.held.get().unwrap_or_else(|| self.kv.now());
        Ok(ReadAt { txn: self.txn.get(), mark, order: self.order.get(), ..ReadAt::default() })
    }
}

struct TestTxn(Rc<Ranges>);

impl TestTxn {
    fn end(&self, s: &mut Session, level: usize, commit: bool) -> SqlResult<()> {
        let (ended, left) = self.0.hooks.take().into_iter().partition(|h| h.0 >= level);
        self.0.hooks.set(left);
        let ended: Vec<(usize, EndHook)> = ended;
        ended.into_iter().try_for_each(|(_, hook)| hook(s, commit))
    }

    fn leave(&self) -> SqlResult<(usize, u32)> {
        let mut levels = self.0.levels.take();
        let level = levels.len() + 1;
        let first = levels.pop().ok_or_else(|| SqlError::internal("no transaction inside"))?;
        self.0.levels.set(levels);
        Ok((level, first))
    }
}

fn absent<T>() -> SqlResult<T> {
    Err(SqlError::internal("the transactions of these tests do not have it"))
}

impl Txn for TestTxn {
    fn begin(&self, _: &mut Session, _: Isolation, _: bool, _: bool) -> SqlResult<()> {
        self.0.txn.set(self.0.kv.begin());
        self.0.snapshots.set(self.0.snapshots.get().map(|_| 0));
        self.0.order.set(1);
        Ok(())
    }
    fn commit(&self, s: &mut Session) -> SqlResult<()> {
        self.end(s, 1, true)?;
        self.0.kv.commit(self.0.txn.replace(0));
        Ok(())
    }
    fn rollback(&self, s: &mut Session) -> SqlResult<()> {
        self.0.kv.rollback(self.0.txn.replace(0), 0);
        self.0.levels.take();
        self.end(s, 1, false)
    }
    fn sub_begin(&self, s: &mut Session) -> SqlResult<()> {
        self.command_counter_increment(s)?;
        let mut levels = self.0.levels.take();
        levels.push(self.0.order.get());
        self.0.levels.set(levels);
        Ok(())
    }
    fn sub_commit(&self, s: &mut Session) -> SqlResult<()> {
        let (level, _) = self.leave()?;
        self.end(s, level, true)
    }
    fn sub_abort(&self, s: &mut Session) -> SqlResult<()> {
        let (level, first) = self.leave()?;
        self.0.kv.rollback(self.0.txn.get(), first);
        self.end(s, level, false)
    }
    fn depth(&self, _: &mut Session) -> usize {
        let levels = self.0.levels.take();
        let depth = levels.len();
        self.0.levels.set(levels);
        if self.0.txn.get() == 0 { 0 } else { depth + 1 }
    }
    fn isolation(&self, _: &mut Session) -> Isolation {
        Isolation::ReadCommitted
    }
    fn read_only(&self, _: &mut Session) -> bool {
        false
    }
    fn statement_snapshot(&self, _: &mut Session) -> SqlResult<Snapshot> {
        Ok(Snapshot(Rc::new(())))
    }
    fn push_snapshot(&self, _: &mut Session, _: Snapshot) {
        self.0.snapshots.set(self.0.snapshots.get().map(|n| n + 1));
    }
    fn pop_snapshot(&self, _: &mut Session) {
        self.0.snapshots.set(self.0.snapshots.get().map(|n| n - 1));
    }
    fn command_counter_increment(&self, _: &mut Session) -> SqlResult<()> {
        self.0.order.set(self.0.order.get() + 1);
        Ok(())
    }
    fn xid(&self, _: &mut Session) -> SqlResult<u64> {
        match self.0.txn.get() {
            0 => absent(),
            txn => Ok(txn),
        }
    }
    fn lock_table(&self, _: &mut Session, _: Oid, _: i32, _: WaitPolicy) -> SqlResult<bool> {
        Ok(true)
    }
    fn wait_for_schema(&self, s: &mut Session) -> SqlResult<()> {
        match self.0.meanwhile.get() {
            Some(meanwhile) if self.0.txn.get() == 0 => meanwhile(s),
            _ => Ok(()),
        }
    }
    fn wait_for_lockers(&self, _: &mut Session, table: Oid, mode: i32) -> SqlResult<()> {
        if self.0.txn.get() == 0 {
            return absent();
        }
        let mut all = self.0.lockers.take();
        all.push((table, mode));
        self.0.lockers.set(all);
        Ok(())
    }
    fn wait_for_older_snapshots(&self, s: &mut Session) -> SqlResult<()> {
        self.0.older.get().map_or(Ok(()), |older| older(s))
    }
    fn unlock_table(&self, _: &mut Session, _: Oid, _: i32) {}
    fn sequence_next(&self, _: &mut Session, _: Oid) -> SqlResult<i64> {
        absent()
    }
    fn sequence_set(&self, _: &mut Session, _: Oid, _: i64, _: bool) -> SqlResult<()> {
        absent()
    }
    fn sequence_last(&self, _: &mut Session, _: Oid) -> SqlResult<(i64, bool)> {
        absent()
    }
    fn at_end(&self, _: &mut Session, hook: EndHook) {
        let mut hooks = self.0.hooks.take();
        hooks.push((1, hook));
        self.0.hooks.set(hooks);
    }
    fn at_sub_end(&self, s: &mut Session, hook: EndHook) -> SqlResult<()> {
        let level = self.depth(s);
        let mut hooks = self.0.hooks.take();
        hooks.push((level, hook));
        self.0.hooks.set(hooks);
        Ok(())
    }
}

/// A session.
pub struct Db {
    pub kit: Kit,
    pub ranges: Rc<Ranges>,
}

impl Db {
    pub fn new(kv: &MemoryKv) -> Db {
        Db::with(kv, FnTable::default())
    }

    pub fn with(kv: &MemoryKv, mut functions: FnTable) -> Db {
        // The errors of an index write the values of its key.
        functions.add(&[
            ("int4out", |_, c| Ok(Some(Datum::text(c.arg(0)?.as_i32()?.to_string())))),
            ("textout", |_, c| Ok(Some(c.arg(0)?.clone()))),
            ("box_out", |_, _| Ok(Some(Datum::text("a box")))),
        ]);
        let ranges = Rc::new(Ranges {
            kv: kv.clone(),
            txn: Cell::new(0),
            order: Cell::new(0),
            levels: Cell::default(),
            hooks: Cell::default(),
            held: Cell::new(None),
            snapshots: Cell::new(None),
            meanwhile: Cell::new(None),
            older: Cell::new(None),
            lockers: Cell::default(),
            strict: Cell::new(false),
        });
        let shared = ranges.clone();
        let store = RelStore::new(shared.clone());
        let installed = store.clone();
        let mut kit = Kit::with_table_and(functions, move |services| Services {
            catalog: Rc::new(Catalogs(services.catalog, shared.clone())),
            store: Rc::new(store),
            txn: Rc::new(TestTxn(shared)),
            ..services
        });
        installed.install(&mut kit.session);
        *kit.session.slot::<SortKeys>() = SortKeys(|_, _, _| Ok(SortKey::Bytes));
        Db { kit, ranges }
    }

    /// Makes a table ordered by its primary key, if it has one, in a transaction of its own.
    pub fn table(&mut self, columns: &[(&str, Oid)], key: &[&str]) -> Oid {
        let table = self.kit.table("t", columns, key);
        let indexes = self.rel(table).indexes.clone();
        self.begin();
        indexes.into_iter().for_each(|i| self.build(table, i).unwrap());
        self.commit();
        table
    }

    /// Makes an index and fills it in a transaction of its own.
    pub fn index(&mut self, table: Oid, name: &str, columns: &[i16], unique: bool) -> Oid {
        let index = self.kit.index(table, name, columns, unique);
        self.begin();
        self.build(table, index).unwrap();
        self.commit();
        index
    }

    /// Writes the row of the database of the session, which the catalogs of the tests do not have: who is not the owner of a
    /// thing may be that of its database.
    pub fn name_database(&mut self) {
        let s = &mut self.kit.session;
        let mut own = Row(vec![None; pg_database::NATTS_PG_DATABASE as usize]);
        for (column, value) in [
            (pg_database::OID, s.database.into()),
            (pg_database::DATNAME, "db".into()),
            (pg_database::DATDBA, Oid(10).into()),
        ] {
            own = own.with(column, Some(value));
        }
        s.catalog().insert(s, pg_database::DATABASE_RELATION_ID, own).unwrap();
    }

    /// Changes columns of the row of an index in a catalog, before it is filled.
    pub fn change(&mut self, catalog: Oid, index: Oid, columns: &[(i16, Datum)]) {
        let s = &mut self.kit.session;
        let key = if catalog == pg_index::INDEX_RELATION_ID { pg_index::INDEXRELID } else { 1 };
        let rows = s.catalog().scan(s, catalog, &[(key, index.into())]).unwrap();
        let change =
            |row: Row, (column, value): &(i16, Datum)| row.with(*column, Some(value.clone()));
        let row = columns.iter().fold((*rows[0]).clone(), change);
        s.catalog().update(s, catalog, row).unwrap();
    }

    /// Makes an index with some columns of its row changed, and fills it in a transaction of its own.
    pub fn index_with(
        &mut self,
        table: Oid,
        columns: &[i16],
        unique: bool,
        changes: &[(i16, Datum)],
    ) -> SqlResult<Oid> {
        let name = format!("t_{}", self.rel(table).indexes.len());
        let index = self.kit.index(table, &name, columns, unique);
        self.change(pg_index::INDEX_RELATION_ID, index, changes);
        self.begin();
        let built = self.build(table, index);
        if built.is_ok() {
            self.commit()
        } else {
            self.rollback()
        }
        built.map(|()| index)
    }

    /// Makes an index of another method with the default classes of its columns, which store the types given.
    pub fn index_of(
        &mut self,
        (table, method): (Oid, Oid),
        columns: &[i16],
        stored: &[Oid],
    ) -> SqlResult<Oid> {
        let name = format!("t_{}", self.rel(table).indexes.len());
        let index = self.kit.index(table, &name, columns, false);
        self.change(pg_class::RELATION_RELATION_ID, index, &[(pg_class::RELAM, method.into())]);
        let types = self.rel(table).desc.clone();
        let s = &mut self.kit.session;
        let mut classes = Vec::new();
        for (i, (column, stored)) in columns.iter().zip(stored).enumerate() {
            let of_table = types.attribute(*column).unwrap();
            let (type_oid, type_mod) = (of_table.type_oid, of_table.type_mod);
            classes.push(Some(default_class(s, method, type_oid)?.unwrap().into()));
            let number = (i as i16 + 1).into();
            let key = [(pg_attribute::ATTRELID, index.into()), (pg_attribute::ATTNUM, number)];
            let rows = s.catalog().scan(s, pg_attribute::ATTRIBUTE_RELATION_ID, &key)?;
            let row = rows[0].with(pg_attribute::ATTTYPID, Some((*stored).into()));
            let row = row.with(pg_attribute::ATTTYPMOD, Some(type_mod.into()));
            s.catalog().update(s, pg_attribute::ATTRIBUTE_RELATION_ID, row)?;
        }
        let layout = ElementLayout::builtin(OIDOID).unwrap();
        let classes = Array::vector(OIDOID, classes).to_datum(layout)?;
        self.change(pg_index::INDEX_RELATION_ID, index, &[(pg_index::INDCLASS, classes)]);
        self.begin();
        self.build(table, index)?;
        self.commit();
        Ok(index)
    }

    /// Makes an index of one column, before it is filled, that of an exclusion constraint: its class and the operator.
    pub fn exclude(
        &mut self,
        table: Oid,
        index: Oid,
        (class, operator): (Oid, Oid),
        immediate: bool,
    ) {
        let layout = ElementLayout::builtin(OIDOID).unwrap();
        let one = |oid: Oid| Array::vector(OIDOID, vec![Some(oid.into())]).to_datum(layout);
        let changes = [
            (pg_index::INDISEXCLUSION, true.into()),
            (pg_index::INDIMMEDIATE, immediate.into()),
            (pg_index::INDCLASS, one(class).unwrap()),
        ];
        self.change(pg_index::INDEX_RELATION_ID, index, &changes);
        let mut row = Row(vec![None; pg_constraint::NATTS_PG_CONSTRAINT as usize]);
        for (column, value) in [
            (pg_constraint::OID, Oid(30_000).into()),
            (pg_constraint::CONRELID, table.into()),
            (pg_constraint::CONINDID, index.into()),
            (pg_constraint::CONEXCLOP, one(operator).unwrap()),
        ] {
            row = row.with(column, Some(value));
        }
        let s = &mut self.kit.session;
        s.catalog().insert(s, pg_constraint::CONSTRAINT_RELATION_ID, row).unwrap();
    }

    pub fn build(&mut self, table: Oid, index: Oid) -> SqlResult<()> {
        let (table, index) = (self.rel(table), self.rel(index));
        self.kit.session.store().build_index(&mut self.kit.session, &table, &index).map(|_| ())
    }

    pub fn rel(&mut self, oid: Oid) -> Rc<Relation> {
        self.kit.session.relation(oid).unwrap()
    }

    pub fn begin(&mut self) {
        let txn = self.kit.session.txn();
        txn.begin(&mut self.kit.session, Isolation::ReadCommitted, false, false).unwrap();
    }

    /// Goes to the next command.
    pub fn next(&mut self) {
        let txn = self.kit.session.txn();
        txn.command_counter_increment(&mut self.kit.session).unwrap();
    }

    pub fn commit(&mut self) {
        let txn = self.kit.session.txn();
        txn.commit(&mut self.kit.session).unwrap();
    }

    pub fn rollback(&mut self) {
        let txn = self.kit.session.txn();
        txn.rollback(&mut self.kit.session).unwrap();
    }

    /// Adds a row in the command in course.
    pub fn insert(&mut self, table: Oid, row: Vec<Option<Datum>>) -> WriteOutcome {
        let rel = self.rel(table);
        self.kit.session.store().insert(&mut self.kit.session, &rel, &Row(row), None).unwrap()
    }

    /// Adds rows together in the command in course.
    pub fn insert_all(
        &mut self,
        table: Oid,
        rows: &[Row],
    ) -> Result<Vec<RowId>, (usize, WriteOutcome)> {
        let rel = self.rel(table);
        self.kit.session.store().insert_all(&mut self.kit.session, &rel, rows).unwrap()
    }

    /// Adds rows in a transaction of their own.
    pub fn rows(&mut self, table: Oid, rows: Vec<Vec<Option<Datum>>>) {
        self.begin();
        for row in rows {
            let outcome = self.insert(table, row);
            assert!(matches!(outcome, WriteOutcome::Done(_)), "{outcome:?}");
        }
        self.commit();
    }

    /// The rows that have the keys of new ones.
    pub fn holders(
        &mut self,
        table: Oid,
        rows: &[Row],
        indexes: &[Oid],
    ) -> Option<Vec<Option<RowId>>> {
        let rel = self.rel(table);
        self.kit.session.store().holders(&mut self.kit.session, &rel, rows, indexes).unwrap()
    }

    /// Makes changes together in the command in course.
    pub fn change_all(&mut self, table: Oid, changes: &[Change]) -> Option<Vec<RowId>> {
        let rel = self.rel(table);
        self.kit.session.store().change_all(&mut self.kit.session, &rel, changes).unwrap()
    }

    pub fn update(&mut self, table: Oid, id: &RowId, row: Vec<Option<Datum>>) -> WriteOutcome {
        let rel = self.rel(table);
        let store = self.kit.session.store();
        store.update(&mut self.kit.session, &rel, id, &Row(row), WaitPolicy::Block).unwrap()
    }

    pub fn delete(&mut self, table: Oid, id: &RowId) -> WriteOutcome {
        let rel = self.rel(table);
        let store = self.kit.session.store();
        store.delete(&mut self.kit.session, &rel, id, WaitPolicy::Block).unwrap()
    }

    pub fn try_scan(&mut self, table: Oid, spec: ScanSpec) -> SqlResult<Vec<StoredRow>> {
        let rel = self.rel(table);
        let direction = spec.direction;
        let s = &mut self.kit.session;
        let mut scan = s.store().scan(s, &rel, spec)?;
        let mut out = Vec::new();
        while let Some(row) = scan.next(s, direction)? {
            out.push(row);
        }
        Ok(out)
    }

    pub fn scan(&mut self, table: Oid, spec: ScanSpec) -> Vec<StoredRow> {
        self.try_scan(table, spec).unwrap()
    }

    pub fn all(&mut self, table: Oid) -> Vec<StoredRow> {
        self.scan(table, ScanSpec::default())
    }

    /// The first column of the rows a scan gives.
    pub fn firsts(&mut self, table: Oid, spec: ScanSpec) -> Vec<i32> {
        let rows = self.scan(table, spec);
        rows.iter().map(|r| r.row.need(1).unwrap().as_i32().unwrap()).collect()
    }
}

/// A condition of a B-tree on a column, whose right side is of its type.
pub fn condition(column: i16, strategy: u16, subtype: Oid, argument: Option<Datum>) -> ScanKey {
    ScanKey {
        column,
        strategy,
        subtype,
        collation: Oid::INVALID,
        function: Oid::INVALID,
        argument,
        any_of: false,
    }
}

/// A scan by an index with some conditions.
pub fn by(index: Oid, keys: Vec<ScanKey>) -> ScanSpec {
    ScanSpec { index: Some(index), keys, ..ScanSpec::default() }
}

/// The same, from the end.
pub fn backward(spec: ScanSpec) -> ScanSpec {
    ScanSpec { direction: Direction::Backward, ..spec }
}

/// A list with an identifier, as the catalogs keep them.
pub fn vector(oid: Oid) -> Datum {
    let layout = ElementLayout::builtin(OIDOID).unwrap();
    Array::vector(OIDOID, vec![Some(oid.into())]).to_datum(layout).unwrap()
}
