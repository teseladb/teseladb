//! The functions of the search in texts that run queries and those of triggers. The answers are of the reference.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::services::{Spi, SpiPlan, SpiResult};
use teseladb_rel_core::trigger::{Trigger, TriggerData, TriggerOp, TriggerWhen};
use teseladb_rel_core::{Datum, FnCall, FnState, Oid, Row, Session, SqlError, SqlResult};

use crate::testing::{Test, describe};

/// The only query, whatever the text is: its columns and its rows.
struct OneQuery {
    desc: Rc<TupleDesc>,
    rows: RefCell<Vec<Row>>,
}

impl Spi for OneQuery {
    fn prepare(&self, _: &mut Session, text: &str, types: &[Oid]) -> SqlResult<SpiPlan> {
        assert_eq!((text, types), ("the query", &[][..]));
        Ok(Rc::new(()))
    }

    fn execute(
        &self,
        _: &mut Session,
        _: &SpiPlan,
        _: &[Option<Datum>],
        _: bool,
        _: u64,
    ) -> SqlResult<SpiResult> {
        Err(SqlError::internal("a cursor was expected"))
    }

    fn open(
        &self,
        _: &mut Session,
        _: Option<&str>,
        _: &SpiPlan,
        _: &[Option<Datum>],
        read_only: bool,
    ) -> SqlResult<String> {
        assert!(read_only);
        Ok("cursor".into())
    }

    fn fetch(&self, _: &mut Session, _: &str, count: i64) -> SqlResult<SpiResult> {
        let mut left = self.rows.borrow_mut();
        // Fewer than it may give, so that there is more than one time.
        let some = left.len().min(count as usize).min(2);
        let rows: Vec<Row> = left.drain(..some).collect();
        let processed = rows.len() as u64;
        Ok(SpiResult { desc: self.desc.clone(), rows, processed, tag: "SELECT".into() })
    }

    fn close(&self, _: &mut Session, _: &str) -> SqlResult<()> {
        Ok(())
    }

    fn call(&self, _: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        Err(SqlError::internal("a query was expected"))
    }
}

/// A session whose only query has rows of these columns.
fn over(types: &[Oid], rows: &[&[Option<&str>]]) -> Test {
    let mut test = Test::new();
    let column = |n: &Oid| Attribute::new("x", *n, -1, Oid::INVALID);
    let desc = Rc::new(TupleDesc::new(types.iter().map(column).collect()));
    let mut read = Vec::new();
    for row in rows {
        let values = types.iter().zip(*row);
        read.push(Row(values.map(|(of, text)| text.and_then(|x| test.val(*of, x))).collect()));
    }
    test.with_spi(Rc::new(OneQuery { desc, rows: RefCell::new(read) }))
}

const VECTORS: &[&[Option<&str>]] = &[&[Some("a:1,2 b:3A c")], &[Some("b:1A,2B d:4")], &[None]];

fn stat(mut test: Test, weights: Option<&str>) -> Vec<String> {
    let sql = match weights {
        Some(w) => format!("select ts_stat('the query', '{w}')"),
        None => "select ts_stat('the query')".to_owned(),
    };
    match test.run(&sql) {
        Ok(rows) => rows,
        Err(crate::testing::eval::Stop::Failed(e)) => vec![describe(e)],
        Err(e) => panic!("{e:?}"),
    }
}

#[test]
fn the_lexemes_of_a_query_are_counted() {
    let one = &[t::TSVECTOROID][..];
    assert_eq!(stat(over(one, VECTORS), None), ["(d,1,1)", "(c,1,1)", "(b,2,3)", "(a,1,2)"]);
    assert_eq!(stat(over(one, VECTORS), Some("ab")), ["(b,2,3)"]);
    assert!(stat(over(one, &[]), None).is_empty());
    let wrong = ["ts_stat query must return one tsvector column"];
    assert_eq!(stat(over(&[t::INT4OID], &[]), None), wrong);
    assert_eq!(stat(over(&[t::TSVECTOROID, t::INT4OID], &[]), None), wrong);
}

#[test]
fn the_queries_of_a_query_are_put_in_another() {
    let two = &[t::TSQUERYOID; 2][..];
    let rewrite = |mut test: Test, query: &str| {
        let args = [(t::TSQUERYOID, query), (t::TEXTOID, "the query")];
        test.f(f::F_TS_REWRITE_TSQUERY_TEXT, &args, t::TSQUERYOID)
    };
    let rows: &[&[Option<&str>]] = &[
        &[Some("new & york"), Some("big & apple | nyc")],
        &[Some("moscow"), Some("moskva | moscow")],
        &[Some("hotel"), None],
        &[None, Some("x")],
        &[Some(""), Some("y")],
    ];
    assert_eq!(
        rewrite(over(two, rows), "moscow & hotel | new & york"),
        "'nyc' | 'big' & 'apple' | 'hotel' & ( 'moskva' | 'moscow' )"
    );
    let none: &[&[Option<&str>]] = &[&[Some("a"), Some("")]];
    assert_eq!(rewrite(over(two, none), "a & b"), "'b'");
    assert_eq!(rewrite(over(two, none), "a"), "");
    let wrong = "ts_rewrite query must return two tsquery columns";
    assert_eq!(rewrite(over(&[t::TSQUERYOID], &[]), "a"), wrong);
    assert_eq!(rewrite(over(&[t::TSQUERYOID, t::INT4OID], &[]), "a"), wrong);
    // An empty query is given back before the other one runs.
    assert_eq!(rewrite(over(&[t::TSQUERYOID], &[]), ""), "");
}

const COLUMNS: [(&str, Oid); 6] = [
    ("id", t::INT4OID),
    ("t", t::TEXTOID),
    ("v", t::VARCHAROID),
    ("n", t::INT4OID),
    ("c", t::REGCONFIGOID),
    ("a", t::TSVECTOROID),
];

struct Table {
    test: Test,
    oid: Oid,
    when: TriggerWhen,
    each_row: bool,
}

impl Table {
    fn new() -> Table {
        let mut test = Test::with_search("");
        let oid = test.kit.table("tt", &COLUMNS, &[]);
        Table { test, oid, when: TriggerWhen::Before, each_row: true }
    }

    fn row(&mut self, text: Option<&str>, config: Option<&str>, vector: Option<&str>) -> Row {
        let config = config.and_then(|c| self.test.val(t::REGCONFIGOID, c));
        let vector = vector.and_then(|v| self.test.val(t::TSVECTOROID, v));
        let of = text.map(|_| Datum::text("of dogs"));
        Row(vec![Some(1.into()), text.map(Datum::text), of, Some(3.into()), config, vector])
    }

    /// The vector that a trigger leaves in the row. The first of the arguments says which of the functions it is.
    fn fire(&mut self, args: &[&str], op: TriggerOp, old: Option<Row>, new: Option<Row>) -> String {
        let function = match args[0] {
            "column" => f::F_TSVECTOR_UPDATE_TRIGGER_COLUMN,
            _ => f::F_TSVECTOR_UPDATE_TRIGGER,
        };
        let (when, for_each_row) = (self.when, self.each_row);
        let s = self.test.s();
        let (row, new_row) = if op == TriggerOp::Update { (old, new) } else { (new, None) };
        let arguments = args[1..].iter().map(|a| (*a).into()).collect();
        let data = Rc::new(TriggerData {
            op,
            when,
            for_each_row,
            relation: s.relation(self.oid).unwrap(),
            row,
            new_row,
            trigger: Rc::new(Trigger { name: "x".into(), arguments, ..Trigger::default() }),
            old_rows: None,
            new_rows: None,
            result: RefCell::default(),
        });
        let info = s.function(function).unwrap();
        let state = &mut FnState { context: Some(data.clone()), ..FnState::default() };
        let call = &mut FnCall { args: &[], collation: Oid::INVALID, info: &info, state };
        if let Err(e) = s.invoke(call) {
            return describe(e);
        }
        let row = data.result.take().expect("a row");
        self.test.show(t::TSVECTOROID, &row.0[5])
    }
}

const ENGLISH: &[&str] = &["name", "a", "pg_catalog.english", "t", "v"];

#[test]
fn a_trigger_keeps_the_lexemes_of_other_columns() {
    let table = &mut Table::new();
    let nulls = table.row(None, Some("simple"), None);
    assert_eq!(table.fire(ENGLISH, TriggerOp::Insert, None, Some(nulls)), "");
    let first = table.row(Some("the cats"), Some("simple"), None);
    let given = table.fire(ENGLISH, TriggerOp::Insert, None, Some(first.clone()));
    assert_eq!(given, "'cat':2 'dog':4");
    // No text changes, so the vector that the statement gives stays.
    let same = table.row(Some("the cats"), Some("simple"), Some("x"));
    assert_eq!(table.fire(ENGLISH, TriggerOp::Update, Some(first.clone()), Some(same)), "'x'");
    let other = table.row(Some("x y"), Some("simple"), None);
    let given = table.fire(ENGLISH, TriggerOp::Update, Some(first), Some(other.clone()));
    assert_eq!(given, "'dog':4 'x':1 'y':2");
    let column = &["column", "a", "c", "t", "v"][..];
    let back = table.row(Some("the cats"), Some("simple"), None);
    let given = table.fire(column, TriggerOp::Update, Some(other), Some(back));
    assert_eq!(given, "'cats':2 'dogs':4 'of':3 'the':1");
}

#[test]
fn a_trigger_that_is_not_well_made_says_why() {
    let table = &mut Table::new();
    let row = table.row(Some("the cats"), None, None);
    let mut check = |args: &[&str], wanted: &str| {
        assert_eq!(table.fire(args, TriggerOp::Insert, None, Some(row.clone())), wanted);
    };
    check(&["column", "a", "c", "t"], "configuration column \"c\" must not be null");
    let named = "text search configuration name \"english\" must be schema-qualified";
    check(&["name", "a", "english", "t"], named);
    let config = "pg_catalog.english";
    check(&["name", "zz", config, "t"], "tsvector column \"zz\" does not exist");
    check(&["name", "t", config, "t"], "column \"t\" is not of tsvector type");
    check(&["name", "ctid", config, "t"], "column \"ctid\" is not of tsvector type");
    check(&["name", "a", config, "zz"], "column \"zz\" does not exist");
    check(&["name", "a", config, "n"], "column \"n\" is not of a character type");
    check(&["column", "a", "zz", "t"], "configuration column \"zz\" does not exist");
    check(&["column", "a", "t", "t"], "column \"t\" is not of regconfig type");
    let few =
        "tsvector_update_trigger: arguments must be tsvector_field, ts_config, text_field1, ...)";
    check(&["name", "a", config], few);
    let given = table.fire(ENGLISH, TriggerOp::Delete, None, Some(row.clone()));
    assert_eq!(given, "tsvector_update_trigger: must be fired for INSERT or UPDATE");
    table.when = TriggerWhen::After;
    let given = table.fire(ENGLISH, TriggerOp::Insert, None, Some(row.clone()));
    assert_eq!(given, "tsvector_update_trigger: must be fired BEFORE event");
    table.each_row = false;
    let given = table.fire(ENGLISH, TriggerOp::Insert, None, Some(row));
    assert_eq!(given, "tsvector_update_trigger: must be fired for row");
}
