//! A session in memory for the tests of the relational layer (027 FR-016): the initial catalogs, tables with their
//! indexes, transactions that undo and a clock that stands still. It has one session and no concurrency; what depends on
//! several is tested on the simulator.
//!
//! ```
//! use teseladb_rel_core::ids::pg_type;
//! let mut kit = teseladb_rel_testkit::Kit::new(&[]);
//! let table = kit.table("t", &[("id", pg_type::INT4OID), ("name", pg_type::TEXTOID)], &["id"]);
//! assert_eq!(kit.session.relation(table).unwrap().primary_key, [1]);
//! ```
#![forbid(unsafe_code)]

mod catalog;
mod foreign;
pub mod fuzz;
pub mod isolation;
mod partition;
mod pushed;
pub mod regress;
mod store;
mod txn;
mod variables;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_names::rel as names;
use teseladb_rel_core::catalog_data::load::{Names, Seed, seed};
use teseladb_rel_core::ids::{pg_am, pg_attribute as att, pg_class, pg_index, pg_opclass, pg_type};
use teseladb_rel_core::services::{Spi, SpiPlan, SpiResult};
use teseladb_rel_core::{
    Datum, Env, FnCall, FnTable, GucStore, HashSet, Oid, PgFn, Row, Services, Session, SqlError,
    SqlResult,
};
use teseladb_rel_nodes::hooks::Settings;

pub use pushed::Remote;
pub use store::{WrittenTogether, compare};
pub use txn::{ActiveSnapshots, TableLocks};

/// What the variables are before anybody changes them, by name in lower case and in their base units. The tests of the
/// crate of the sessions check that they are those of its table.
#[must_use]
pub fn starting() -> String {
    let text = include_str!("starting.txt").replace("{product}", names::PRODUCT);
    text.replace("{product_lower}", names::PRODUCT_LOWER)
}

/// The variables before anybody changes them.
#[must_use]
pub fn variables() -> GucStore {
    let starting = starting();
    let boot = starting.lines().filter_map(|line| line.split_once('='));
    let mut variables = GucStore::default();
    variables.set_boot(Rc::new(boot.map(|(n, v)| (Rc::from(n), Rc::from(v))).collect()));
    variables
}

/// A session whose variables have the values they start with. Every bank makes its own with it.
pub fn session(services: Services, functions: Rc<FnTable>, user: Oid, database: Oid) -> Session {
    let mut session = Session::new(services, functions, user, database);
    session.guc = variables();
    *session.slot::<Settings>() = variables::settings();
    session
}

/// The indexes that the store says lack rows for the active snapshot.
#[derive(Default)]
pub struct Unserving(pub HashSet<Oid>);

/// Whether the store gives the tables by columns too, in a slot. Without it a scan by columns has nothing.
#[derive(Default)]
pub struct ByColumns(pub bool);

/// The rows of a table by their place.
type Heap = BTreeMap<u64, Row>;

/// Everything the session keeps, which a transaction copies to be able to undo. The rows are shared until they change.
#[derive(Clone, Default)]
pub(crate) struct Data {
    pub tables: BTreeMap<Oid, Rc<Heap>>,
    pub sequences: BTreeMap<Oid, (i64, bool)>,
    pub next_row: u64,
    /// Where the rows that have changed are now, as a `ctid` says it.
    pub moved: BTreeMap<(Oid, u64), u64>,
    pub next_oid: u32,
    pub version: u64,
    /// The bytes of the relations whose size was set.
    pub sizes: BTreeMap<Oid, u64>,
    /// The nodes that lead the ranges of the relations where that was said.
    pub leaders: BTreeMap<Oid, Vec<u64>>,
}

/// The services share this.
pub(crate) struct Memory {
    pub data: RefCell<Data>,
    /// How many times the rows of each relation in the catalogs have been written; it never goes back.
    pub writes: RefCell<BTreeMap<Oid, u64>>,
    pub temp_bytes: Cell<u64>,
}

/// A session in memory.
pub struct Kit {
    /// The session.
    pub session: Session,
    /// The notices it sent, the last one at the end.
    pub notices: Rc<RefCell<Vec<SqlError>>>,
    /// The microseconds of its clock.
    pub clock: Rc<Cell<i64>>,
    memory: Rc<Memory>,
}

struct TestEnv {
    notices: Rc<RefCell<Vec<SqlError>>>,
    clock: Rc<Cell<i64>>,
    random: Cell<u64>,
    /// Where the stack was when the session was made.
    stack: usize,
}

/// What a statement can use of the stack: half of what the thread of a test has.
const STACK: usize = 1 << 20;

/// Where the stack is.
#[inline(never)]
fn stack_place() -> usize {
    let here = 0_u8;
    std::ptr::from_ref(std::hint::black_box(&here)).addr()
}

impl Env for TestEnv {
    fn now(&self) -> i64 {
        self.clock.get()
    }

    fn transaction_start(&self) -> i64 {
        self.clock.get()
    }

    fn statement_start(&self) -> i64 {
        self.clock.get()
    }

    fn random(&self) -> u64 {
        let next = self.random.get().wrapping_add(0x9e37_79b9_7f4a_7c15);
        self.random.set(next);
        let mixed = (next ^ (next >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb)
    }

    fn sleep(&self, micros: u64) -> SqlResult<()> {
        self.clock.set(self.clock.get() + micros as i64);
        Ok(())
    }

    fn check(&self) -> SqlResult<()> {
        Ok(())
    }

    fn stack_left(&self) -> usize {
        STACK.saturating_sub(self.stack.abs_diff(stack_place()))
    }

    fn notice(&self, notice: SqlError) {
        self.notices.borrow_mut().push(notice);
    }
}

/// There is no executor here: a test that needs one sets its own service.
struct NoSpi;

fn no_spi<T>() -> SqlResult<T> {
    Err(SqlError::internal("the session in memory has no executor"))
}

impl Spi for NoSpi {
    fn prepare(&self, _: &mut Session, _: &str, _: &[Oid]) -> SqlResult<SpiPlan> {
        no_spi()
    }
    fn execute(
        &self,
        _: &mut Session,
        _: &SpiPlan,
        _: &[Option<Datum>],
        _: bool,
        _: u64,
    ) -> SqlResult<SpiResult> {
        no_spi()
    }
    fn open(
        &self,
        _: &mut Session,
        _: Option<&str>,
        _: &SpiPlan,
        _: &[Option<Datum>],
        _: bool,
    ) -> SqlResult<String> {
        no_spi()
    }
    fn fetch(&self, _: &mut Session, _: &str, _: i64) -> SqlResult<SpiResult> {
        no_spi()
    }
    fn close(&self, _: &mut Session, _: &str) -> SqlResult<()> {
        no_spi()
    }
    fn call(&self, _: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        no_spi()
    }
}

impl Kit {
    /// A session with the initial catalogs and these functions.
    pub fn new(functions: &[(&'static str, PgFn)]) -> Kit {
        Kit::with(functions, |services| services)
    }

    /// A session with the initial catalogs and a table of functions, as the crates register them.
    pub fn with_table(table: FnTable) -> Kit {
        Kit::with_table_and(table, |services| services)
    }

    /// The same, with some of its services changed for those under test.
    pub fn with(
        functions: &[(&'static str, PgFn)],
        change: impl FnOnce(Services) -> Services,
    ) -> Kit {
        let mut table = FnTable::default();
        table.add(functions);
        Kit::with_table_and(table, change)
    }

    /// A session with a table of functions and some of its services changed.
    pub fn with_table_and(table: FnTable, change: impl FnOnce(Services) -> Services) -> Kit {
        let product = [names::PRODUCT, names::PRODUCT_LOWER, names::PRODUCT_SHORT];
        let seed = seed(Names { superuser: names::PRODUCT_LOWER, product }).expect("the seed");
        Kit::over(table, Memory::new(&seed), change)
    }

    /// The same with the rows of the catalogs as they are given and not as the seed has them.
    pub fn with_catalogs(
        functions: &[(&'static str, PgFn)],
        tables: Vec<(Oid, Vec<Row>)>,
        change: impl FnOnce(Services) -> Services,
    ) -> Kit {
        let data = Data { next_oid: Oid::FIRST_NORMAL.0, version: 1, ..Data::default() };
        let memory = Memory {
            data: RefCell::new(data),
            temp_bytes: Cell::new(0),
            writes: RefCell::default(),
        };
        for (table, rows) in tables {
            for row in rows {
                memory.push(table, row);
            }
        }
        let mut table = FnTable::default();
        table.add(functions);
        Kit::over(table, memory, change)
    }

    fn over(table: FnTable, memory: Memory, change: impl FnOnce(Services) -> Services) -> Kit {
        let memory = Rc::new(memory);
        let (notices, clock) =
            (Rc::<RefCell<Vec<_>>>::default(), Rc::new(Cell::new(820_454_400_000_000)));
        let env = TestEnv {
            notices: notices.clone(),
            clock: clock.clone(),
            random: Cell::new(1),
            stack: stack_place(),
        };
        let services = change(Services {
            catalog: Rc::new(catalog::MemoryCatalog::new(memory.clone())),
            store: Rc::new(store::MemoryStore(memory.clone())),
            txn: Rc::new(txn::MemoryTxn(memory.clone())),
            env: Rc::new(env),
            spi: Rc::new(NoSpi),
        });
        Kit { session: session(services, Rc::new(table), Oid(10), Oid(5)), notices, clock, memory }
    }

    /// Makes a table in `public` with a unique index of its primary key, if it has one, and gives its identifier.
    pub fn table(&mut self, name: &str, columns: &[(&str, Oid)], key: &[&str]) -> Oid {
        let table = self.memory.new_oid();
        self.relation(table, name, b'r', columns, key);
        if !key.is_empty() {
            let at =
                |k: &str| columns.iter().position(|(c, _)| *c == k).expect("a column of the table");
            let attnums: Vec<i16> = key.iter().map(|k| at(k) as i16 + 1).collect();
            let columns: Vec<_> = key.iter().map(|k| columns[at(k)]).collect();
            let index = self.memory.new_oid();
            self.relation(index, &format!("{name}_pkey"), b'i', &columns, &[]);
            self.memory.add_index(index, table, &attnums, true, true);
        }
        table
    }

    /// Makes an index of a table and gives its identifier.
    pub fn index(&mut self, table: Oid, name: &str, columns: &[i16], unique: bool) -> Oid {
        let rel = self.session.relation(table).expect("the table");
        let named: Vec<(&str, Oid)> = columns
            .iter()
            .map(|c| rel.desc.attribute(*c).map(|a| (&*a.name, a.type_oid)).expect("a column"))
            .collect();
        let index = self.memory.new_oid();
        self.relation(index, name, b'i', &named, &[]);
        self.memory.add_index(index, table, columns, unique, false);
        index
    }

    fn relation(
        &mut self,
        oid: Oid,
        name: &str,
        kind: u8,
        columns: &[(&str, Oid)],
        not_null: &[&str],
    ) {
        // The schema `public`.
        self.memory.add_class(oid, name, Oid(2200), kind, columns.len(), false);
        for (i, (column, type_oid)) in columns.iter().enumerate() {
            self.memory.add_attribute(
                oid,
                i as i16 + 1,
                column,
                *type_oid,
                not_null.contains(column),
            );
        }
    }

    /// How many bytes went to temporary files.
    pub fn temp_bytes(&self) -> u64 {
        self.memory.temp_bytes.get()
    }

    /// Leaves a table or an index with the size an `ANALYZE` would have found, all of it seen by all, whatever its rows are.
    pub fn sized(&mut self, relation: Oid, pages: i32, tuples: f32) {
        self.memory.change(pg_class::RELATION_RELATION_ID, |row| {
            (row.oid(pg_class::OID).ok()? == relation).then(|| {
                row.with(pg_class::RELPAGES, Some(pages.into()))
                    .with(pg_class::RELTUPLES, Some(tuples.into()))
                    .with(pg_class::RELALLVISIBLE, Some(pages.into()))
            })
        });
        self.memory.data.borrow_mut().sizes.insert(relation, pages as u64 * 8192);
    }

    /// Says which node leads each range of a table. Without it there is one range in the first node.
    pub fn placed(&mut self, relation: Oid, leaders: &[u64]) {
        self.memory.data.borrow_mut().leaders.insert(relation, leaders.to_vec());
    }

    /// Adds rows to a table.
    pub fn rows(&mut self, table: Oid, rows: Vec<Vec<Option<Datum>>>) {
        let rel = self.session.relation(table).expect("the table");
        for row in rows {
            let store = self.session.store();
            store.insert(&mut self.session, &rel, &Row(row), None).expect("the row");
        }
    }
}

impl Memory {
    fn new(seed: &Seed) -> Memory {
        let data = Data { next_oid: Oid::FIRST_NORMAL.0, version: 1, ..Data::default() };
        let memory = Memory {
            data: RefCell::new(data),
            temp_bytes: Cell::new(0),
            writes: RefCell::default(),
        };
        for def in &seed.catalogs {
            for row in &def.rows {
                memory.push(def.oid, row.clone());
            }
        }
        // The seed has the rows of the first four catalogs only; the others are made when a cluster starts.
        let classes = memory.rows(pg_class::RELATION_RELATION_ID);
        let known: Vec<Oid> = classes.iter().filter_map(|r| r.oid(pg_class::OID).ok()).collect();
        for def in seed.catalogs.iter().filter(|d| !known.contains(&d.oid)) {
            memory.add_class(def.oid, def.name, Oid(11), b'r', def.columns.len(), def.shared);
            for (i, (name, type_oid, not_null)) in def.columns.iter().enumerate() {
                memory.add_attribute(
                    def.oid,
                    i as i16 + 1,
                    name,
                    *type_oid,
                    not_null.unwrap_or(i == 0),
                );
            }
        }
        for index in &seed.indexes {
            let Some(table) = seed.catalogs.iter().find(|d| d.name == index.table) else {
                continue;
            };
            let place = |c: &str| table.columns.iter().position(|(n, ..)| *n == c);
            let places: Vec<usize> = index.columns.iter().filter_map(|(c, _)| place(c)).collect();
            memory.add_class(index.oid, index.name, Oid(11), b'i', places.len(), table.shared);
            for (i, place) in places.iter().enumerate() {
                memory.add_attribute(
                    index.oid,
                    i as i16 + 1,
                    table.columns[*place].0,
                    table.columns[*place].1,
                    false,
                );
            }
            let columns: Vec<i16> = places.iter().map(|p| *p as i16 + 1).collect();
            memory.add_index(index.oid, table.oid, &columns, index.unique, false);
        }
        memory
    }

    pub(crate) fn new_oid(&self) -> Oid {
        let mut data = self.data.borrow_mut();
        data.next_oid += 1;
        Oid(data.next_oid - 1)
    }

    /// Counts a write of the row of a relation in `pg_class`, or of one of its columns.
    fn count(&self, table: Oid, row: &Row) {
        let of = match table {
            pg_class::RELATION_RELATION_ID => row.oid(pg_class::OID),
            att::ATTRIBUTE_RELATION_ID => row.oid(att::ATTRELID),
            _ => return,
        };
        if let Ok(of) = of {
            *self.writes.borrow_mut().entry(of).or_default() += 1;
        }
    }

    pub(crate) fn push(&self, table: Oid, row: Row) -> u64 {
        self.count(table, &row);
        let mut data = self.data.borrow_mut();
        data.next_row += 1;
        data.version += 1;
        let id = data.next_row;
        Rc::make_mut(data.tables.entry(table).or_default()).insert(id, row);
        id
    }

    pub(crate) fn rows(&self, table: Oid) -> Vec<Row> {
        self.data
            .borrow()
            .tables
            .get(&table)
            .map(|t| t.values().cloned().collect())
            .unwrap_or_default()
    }

    /// A row with these columns; the others are null.
    fn blank(columns: i32, set: &[(i16, Datum)]) -> Row {
        set.iter().fold(Row(vec![None; columns as usize]), |row, (at, value)| {
            row.with(*at, Some(value.clone()))
        })
    }

    fn add_class(
        &self,
        oid: Oid,
        name: &str,
        namespace: Oid,
        kind: u8,
        columns: usize,
        shared: bool,
    ) {
        let am = if kind == b'i' { Oid(403) } else { Oid(2) };
        let set = [
            (pg_class::OID, oid.into()),
            (pg_class::RELNAME, name.into()),
            (pg_class::RELNAMESPACE, namespace.into()),
            (pg_class::RELOWNER, Oid(10).into()),
            (pg_class::RELAM, am.into()),
            (pg_class::RELKIND, kind.into()),
            (pg_class::RELPERSISTENCE, b'p'.into()),
            (pg_class::RELNATTS, (columns as i16).into()),
            (pg_class::RELISSHARED, shared.into()),
            (pg_class::RELHASINDEX, false.into()),
            (pg_class::RELHASRULES, false.into()),
            (pg_class::RELHASTRIGGERS, false.into()),
            (pg_class::RELHASSUBCLASS, false.into()),
            (pg_class::RELROWSECURITY, false.into()),
            (pg_class::RELFORCEROWSECURITY, false.into()),
            (pg_class::RELISPOPULATED, true.into()),
            (pg_class::RELISPARTITION, false.into()),
            (pg_class::RELCHECKS, 0i16.into()),
            (pg_class::RELREPLIDENT, b'd'.into()),
            (pg_class::RELTYPE, Oid::INVALID.into()),
            (pg_class::RELOFTYPE, Oid::INVALID.into()),
            (pg_class::RELPAGES, 0.into()),
            (pg_class::RELTUPLES, (-1f32).into()),
            (pg_class::RELALLVISIBLE, 0.into()),
            (pg_class::RELALLFROZEN, 0.into()),
            (pg_class::RELFILENODE, oid.into()),
            (pg_class::RELTABLESPACE, Oid::INVALID.into()),
            (pg_class::RELTOASTRELID, Oid::INVALID.into()),
            (pg_class::RELREWRITE, Oid::INVALID.into()),
            (pg_class::RELFROZENXID, Oid(3).into()),
            (pg_class::RELMINMXID, Oid(1).into()),
        ];
        self.push(pg_class::RELATION_RELATION_ID, Self::blank(pg_class::NATTS_PG_CLASS, &set));
    }

    fn add_attribute(&self, relation: Oid, attnum: i16, name: &str, type_oid: Oid, not_null: bool) {
        let types =
            self.data.borrow().tables.get(&pg_type::TYPE_RELATION_ID).cloned().unwrap_or_default();
        let info = types.values().find(|r| r.oid(pg_type::OID).is_ok_and(|o| o == type_oid));
        let collation = info.and_then(|r| r.oid(pg_type::TYPCOLLATION).ok()).unwrap_or_default();
        let length = info.and_then(|r| r.need(pg_type::TYPLEN).ok()?.as_i16().ok()).unwrap_or(-1);
        let set = [
            (att::ATTRELID, relation.into()),
            (att::ATTNAME, name.into()),
            (att::ATTTYPID, type_oid.into()),
            (att::ATTLEN, length.into()),
            (att::ATTNUM, attnum.into()),
            (att::ATTTYPMOD, (-1).into()),
            (att::ATTNDIMS, 0i16.into()),
            (att::ATTNOTNULL, not_null.into()),
            (att::ATTHASDEF, false.into()),
            (att::ATTHASMISSING, false.into()),
            (att::ATTIDENTITY, 0u8.into()),
            (att::ATTGENERATED, 0u8.into()),
            (att::ATTISDROPPED, false.into()),
            (att::ATTISLOCAL, true.into()),
            (att::ATTINHCOUNT, 0i16.into()),
            (att::ATTCOLLATION, collation.into()),
        ];
        self.push(att::ATTRIBUTE_RELATION_ID, Self::blank(att::NATTS_PG_ATTRIBUTE, &set));
    }

    fn add_index(&self, index: Oid, table: Oid, columns: &[i16], unique: bool, primary: bool) {
        let count = columns.len() as i16;
        let (classes, collations): (Vec<Oid>, Vec<Oid>) =
            columns.iter().map(|c| self.order_of(table, *c)).unzip();
        let set = [
            (pg_index::INDEXRELID, index.into()),
            (pg_index::INDRELID, table.into()),
            (pg_index::INDNATTS, count.into()),
            (pg_index::INDNKEYATTS, count.into()),
            (pg_index::INDISUNIQUE, unique.into()),
            (pg_index::INDNULLSNOTDISTINCT, false.into()),
            (pg_index::INDISPRIMARY, primary.into()),
            (pg_index::INDISEXCLUSION, false.into()),
            (pg_index::INDIMMEDIATE, true.into()),
            (pg_index::INDISCLUSTERED, false.into()),
            (pg_index::INDISREPLIDENT, false.into()),
            (pg_index::INDISVALID, true.into()),
            (pg_index::INDCHECKXMIN, false.into()),
            (pg_index::INDISREADY, true.into()),
            (pg_index::INDISLIVE, true.into()),
            (pg_index::INDKEY, vector(pg_type::INT2OID, columns)),
            (pg_index::INDCOLLATION, vector(pg_type::OIDOID, &collations)),
            (pg_index::INDCLASS, vector(pg_type::OIDOID, &classes)),
            (pg_index::INDOPTION, vector(pg_type::INT2OID, &vec![0i16; columns.len()])),
        ];
        self.push(pg_index::INDEX_RELATION_ID, Self::blank(pg_index::NATTS_PG_INDEX, &set));
        self.change(pg_class::RELATION_RELATION_ID, |row| {
            (row.oid(pg_class::OID) == Ok(table))
                .then(|| row.with(pg_class::RELHASINDEX, Some(true.into())))
        });
    }

    /// The class of operators and the collation a B-tree orders a column by when nobody says others; 0 without them.
    fn order_of(&self, table: Oid, column: i16) -> (Oid, Oid) {
        let attributes = self.rows(att::ATTRIBUTE_RELATION_ID);
        let attribute = attributes.iter().find(|a| {
            a.oid(att::ATTRELID) == Ok(table)
                && a.need(att::ATTNUM).is_ok_and(|n| *n == Datum::from(column))
        });
        let Some(attribute) = attribute else { return Default::default() };
        let of = attribute.oid(att::ATTTYPID).unwrap_or_default();
        // The strings of variable length are compared as `text`.
        let of = if of == pg_type::VARCHAROID { pg_type::TEXTOID } else { of };
        let classes = self.rows(pg_opclass::OPERATOR_CLASS_RELATION_ID);
        let class = classes.iter().find(|c| {
            c.oid(pg_opclass::OPCMETHOD) == Ok(pg_am::BTREE_AM_OID)
                && c.oid(pg_opclass::OPCINTYPE) == Ok(of)
                && c.bool(pg_opclass::OPCDEFAULT) == Ok(true)
        });
        let class = class.and_then(|c| c.oid(pg_opclass::OID).ok()).unwrap_or_default();
        (class, attribute.oid(att::ATTCOLLATION).unwrap_or_default())
    }

    /// Changes the rows for which `f` gives another, and says how many.
    pub(crate) fn change(&self, table: Oid, f: impl Fn(&Row) -> Option<Row>) -> usize {
        let mut data = self.data.borrow_mut();
        data.version += 1;
        let Some(rows) = data.tables.get_mut(&table) else { return 0 };
        Rc::make_mut(rows)
            .values_mut()
            .filter_map(|row| {
                f(row).map(|new| {
                    self.count(table, &new);
                    *row = new;
                })
            })
            .count()
    }
}

/// An `int2vector` or an `oidvector`.
pub fn vector<T: Copy + Into<Datum>>(element: Oid, values: &[T]) -> Datum {
    let layout = teseladb_rel_core::relation::ElementLayout::builtin(element).expect("the layout");
    let mut array = teseladb_rel_core::array::Array::vector(
        element,
        values.iter().map(|v| Some((*v).into())).collect(),
    );
    (array.lengths, array.lower) = (vec![values.len() as i32], vec![0]);
    array.to_datum(layout).expect("a vector")
}

#[cfg(test)]
mod tests;
