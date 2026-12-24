//! Tables, queries and schemas as documents. The answers are of the reference, with the same tables.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_database, pg_type as t};
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::services::{Spi, SpiPlan, SpiResult};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult};

use crate::testing::Test;
use crate::testing::xml::check_exact;

const FIRST: &[(&str, Oid)] = &[("a", t::INT4OID), ("b", t::TEXTOID)];
const FIRST_ROWS: &[&[&str]] = &[&["1", "one"], &["2", "two"], &["-1", ""]];
const SECOND: &[(&str, Oid)] = &[
    ("z", t::INT4OID),
    ("y", t::VARCHAROID),
    ("x", t::BPCHAROID),
    ("w", t::NUMERICOID),
    ("v", t::INT2OID),
    ("u", t::INT8OID),
    ("t", t::FLOAT4OID),
    ("d", t::FLOAT8OID),
    ("s", t::TIMEOID),
    ("stz", t::TIMETZOID),
    ("r", t::TIMESTAMPOID),
    ("rtz", t::TIMESTAMPTZOID),
    ("q", t::DATEOID),
    ("p", t::XMLOID),
    ("n", t::BOOLOID),
    ("m", t::BYTEAOID),
    ("j k", t::JSONBOID),
];
const SECOND_ROWS: &[&[&str]] = &[&[
    "55",
    "a<c",
    "def   ",
    "98.60",
    "2",
    "999",
    "0",
    "1.5",
    "21:07",
    "21:11 +05",
    "2009-06-08 21:07:30",
    "2009-06-08 21:07:30 -07",
    "2009-06-08",
    "",
    "true",
    "XYZ",
    "[1, \"&\"]",
]];

type Rows = (Rc<TupleDesc>, Vec<Row>);

/// The queries over the two tables and over the catalogs that find them.
struct Tables {
    all: Vec<(Oid, &'static str, Rows)>,
    cursor: RefCell<Option<Rows>>,
}

fn one_column(oids: Vec<Oid>) -> Rows {
    let desc = TupleDesc::new(vec![Attribute::new("oid", t::OIDOID, -1, Oid::INVALID)]);
    (Rc::new(desc), oids.into_iter().map(|oid| Row(vec![Some(oid.into())])).collect())
}

impl Tables {
    fn rows_of(&self, text: &str) -> SqlResult<Rows> {
        if text.contains("FROM pg_catalog.pg_class") {
            assert!(text.contains("relkind IN ('r','m','v')"));
            return Ok(one_column(self.all.iter().map(|table| table.0).collect()));
        }
        if text.contains("FROM pg_catalog.pg_namespace") {
            return Ok(one_column(vec![Oid(2200)]));
        }
        let table = self
            .all
            .iter()
            .find(|table| text.to_lowercase() == format!("select * from {}", table.1));
        Ok(table.unwrap_or_else(|| panic!("{text}")).2.clone())
    }
}

fn result((desc, rows): Rows, tag: &str) -> SpiResult {
    SpiResult { desc, processed: rows.len() as u64, rows, tag: tag.into() }
}

impl Spi for Tables {
    fn prepare(&self, _: &mut Session, text: &str, _: &[Oid]) -> SqlResult<SpiPlan> {
        Ok(Rc::new(text.to_owned()))
    }

    fn execute(
        &self,
        _: &mut Session,
        plan: &SpiPlan,
        _: &[Option<Datum>],
        read_only: bool,
        limit: u64,
    ) -> SqlResult<SpiResult> {
        assert!(read_only && limit == 0);
        let text = plan.downcast_ref::<String>().unwrap();
        Ok(result(self.rows_of(text)?, "SELECT"))
    }

    fn open(
        &self,
        _: &mut Session,
        _: Option<&str>,
        plan: &SpiPlan,
        _: &[Option<Datum>],
        _: bool,
    ) -> SqlResult<String> {
        *self.cursor.borrow_mut() = Some(self.rows_of(plan.downcast_ref::<String>().unwrap())?);
        Ok("c".into())
    }

    fn fetch(&self, _: &mut Session, _: &str, count: i64) -> SqlResult<SpiResult> {
        let mut cursor = self.cursor.borrow_mut();
        let (desc, rows) = cursor.as_mut().unwrap();
        let count = rows.len().min(count as usize);
        Ok(result((desc.clone(), rows.drain(..count).collect()), ""))
    }

    fn close(&self, _: &mut Session, _: &str) -> SqlResult<()> {
        *self.cursor.borrow_mut() = None;
        Ok(())
    }

    fn is_open(&self, _: &mut Session, cursor: &str) -> SqlResult<bool> {
        Ok(cursor == "c" && self.cursor.borrow().is_some())
    }

    fn call(&self, _: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        Err(SqlError::internal("there are no languages here"))
    }
}

/// What the catalogs of names and of privileges answer, which are of another crate.
fn register(table: &mut FnTable) {
    table.add(&[
        ("regclassin", |s, call| {
            let name = call.arg_str(0)?;
            let key = [name.into(), Oid(2200).into()];
            let row = s.lookup(teseladb_rel_core::CacheId::Relnamensp, &key)?;
            let row = row.ok_or_else(|| SqlError::internal(format!("there is no {name}")))?;
            Ok(Some(row.oid(teseladb_rel_core::ids::pg_class::OID)?.into()))
        }),
        ("regclassout", |s, call| {
            let name = super::export::relation_name(s, call.arg_oid(0)?)?;
            Ok(name.map(|name| name.as_str().into()))
        }),
        ("has_schema_privilege_id_name", |_, _| Ok(Some(true.into()))),
        ("has_schema_privilege_id", |_, call| Ok(Some((call.arg_oid(0)? == Oid(2200)).into()))),
    ]);
}

fn test() -> Test {
    let mut test = Test::new();
    let mut all = Vec::new();
    for (name, columns, rows) in [("test1", FIRST, FIRST_ROWS), ("test2", SECOND, SECOND_ROWS)] {
        let oid = test.kit.table(name, columns, &[]);
        let desc = test.s().catalog().relation(test.s(), oid);
        let desc = desc.unwrap().unwrap().desc.clone();
        let mut read = |row: &&[&str]| {
            let cells = row.iter().zip(columns);
            Row(cells
                .map(|(text, c)| (!text.is_empty()).then(|| test.read(c.1, text).unwrap()))
                .collect())
        };
        let rows = rows.iter().map(&mut read).collect();
        all.push((oid, name, (desc, rows)));
    }
    let mut test = test.with_spi_and(Rc::new(Tables { all, cursor: RefCell::default() }), register);
    // The database of the reference, whose name is in those of the types.
    let (catalog, oid) = (test.s().catalog(), Oid(5));
    let some = catalog.scan(test.s(), pg_database::DATABASE_RELATION_ID, &[]).unwrap();
    let row = some[0].with(pg_database::OID, Some(oid.into()));
    let row = row.with(pg_database::DATNAME, Some("cases".into()));
    catalog.insert(test.s(), pg_database::DATABASE_RELATION_ID, row).unwrap();
    test.s().database = oid;
    test
}

#[test]
fn tables_are_documents_with_their_schemas() {
    check_exact(&mut test(), include_str!("cases/export.txt"));
}
