//! `tablefunc`, with the data and the results of the tests of the reference. The statements are answered by a double.

use std::any::Any;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::ids::pg_type::{FLOAT8OID, INT4OID, RECORDOID, TEXTOID, VARCHAROID};
use teseladb_rel_core::services::{SpiPlan, SpiResult};
use teseladb_rel_core::{
    Attribute, Datum, FnCall, Oid, Row, Session, Spi, SqlError, SqlResult, TupleDesc,
};
use teseladb_rel_ext::tablefunc::EXTENSION;

use crate::common::{Library, int, text};

/// Answers each statement with rows set before.
#[derive(Default)]
struct Answers(RefCell<BTreeMap<String, SpiResult>>);

fn other<T>() -> SqlResult<T> {
    Err(SqlError::internal("the extension does not ask for this"))
}

impl Spi for Answers {
    fn prepare(&self, _: &mut Session, text: &str, types: &[Oid]) -> SqlResult<SpiPlan> {
        assert!(types.is_empty());
        let answers = self.0.borrow();
        let answer = answers.get(text).unwrap_or_else(|| panic!("no answer for {text}"));
        Ok(Rc::new(answer.clone()))
    }
    fn execute(
        &self,
        _: &mut Session,
        plan: &SpiPlan,
        args: &[Option<Datum>],
        read_only: bool,
        limit: u64,
    ) -> SqlResult<SpiResult> {
        assert!(args.is_empty() && read_only && limit == 0);
        let plan: Rc<dyn Any> = plan.clone();
        Ok((*plan.downcast::<SpiResult>().expect("a plan of the double")).clone())
    }
    fn open(
        &self,
        _: &mut Session,
        _: Option<&str>,
        _: &SpiPlan,
        _: &[Option<Datum>],
        _: bool,
    ) -> SqlResult<String> {
        other()
    }
    fn fetch(&self, _: &mut Session, _: &str, _: i64) -> SqlResult<SpiResult> {
        other()
    }
    fn close(&self, _: &mut Session, _: &str) -> SqlResult<()> {
        other()
    }
    fn call(&self, _: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
        other()
    }
}

struct Tables {
    library: Library,
    answers: Rc<Answers>,
}

fn columns(types: &[(Oid, i32)]) -> TupleDesc {
    let column = |(oid, type_mod): &(Oid, i32)| Attribute::new("c", *oid, *type_mod, Oid::INVALID);
    TupleDesc::new(types.iter().map(column).collect())
}

fn plain(types: &[Oid]) -> Vec<(Oid, i32)> {
    types.iter().map(|t| (*t, -1)).collect()
}

impl Tables {
    fn new() -> Tables {
        let answers = Rc::new(Answers::default());
        let spi = answers.clone();
        let library =
            Library::with(&EXTENSION, |services| teseladb_rel_core::Services { spi, ..services });
        Tables { library, answers }
    }

    /// Sets the rows of a statement: a line for each one, with its values between spaces and `-` for a null.
    fn answer(&mut self, statement: &str, types: &[(Oid, i32)], rows: &str) {
        let mut found = Vec::new();
        for line in rows.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let values = line.split(' ').zip(types);
            let values = values.map(|(v, (oid, _))| (v != "-").then(|| self.library.read(*oid, v)));
            found.push(Row(values.collect()));
        }
        let result = SpiResult {
            desc: Rc::new(columns(types)),
            processed: found.len() as u64,
            rows: found,
            tag: "SELECT".to_owned(),
        };
        self.answers.0.borrow_mut().insert(statement.to_owned(), result);
    }

    /// The rows a function gives, written as `answer` reads them, or the message and the detail of its error.
    fn ask(
        &mut self,
        function: &str,
        args: &[Option<Datum>],
        oid: Oid,
        expected: Option<&[(Oid, i32)]>,
    ) -> Result<String, String> {
        let result = self.library.table(function, args, oid, expected.map(columns));
        let (desc, rows) = result.map_err(|e| {
            format!("{}|{}", e.message, e.fields.detail.as_deref().unwrap_or_default())
        })?;
        let mut lines = Vec::new();
        for row in rows {
            let desc = desc.as_ref().expect("the columns of the rows");
            assert_eq!(row.0.len(), desc.len());
            let values = row.0.iter().zip(&desc.attributes);
            let values = values.map(|(value, column)| match value {
                Some(value) => self.library.write(column.type_oid, value),
                None => "-".to_owned(),
            });
            lines.push(values.collect::<Vec<_>>().join(" "));
        }
        Ok(lines.join("\n"))
    }

    /// Adds a function of the library that is declared to return this type.
    fn function(&mut self, returns: Oid) -> Oid {
        let s = &mut self.library.kit.session;
        let relation = pg_proc::PROCEDURE_RELATION_ID;
        let named = [(pg_proc::OID, teseladb_rel_core::functions::F_UPPER_TEXT.into())];
        let row = s.catalog().scan(s, relation, &named).unwrap().remove(0);
        let oid = s.catalog().new_oid(s, relation).unwrap();
        let row = (*row)
            .clone()
            .with(pg_proc::OID, Some(oid.into()))
            .with(pg_proc::PRONAME, Some("crosstab_of_test".into()))
            .with(pg_proc::PRORETTYPE, Some(returns.into()));
        s.catalog().insert(s, relation, row).unwrap();
        oid
    }
}

const GROUP: &str = "
    test1 att1 val1
    test1 att2 val2
    test1 att3 val3
    test1 att4 val4
    test3 att1 val1
    test3 att2 val2
    - att1 val9
    - att2 val10
    - - val11";

#[test]
fn a_crosstab_puts_the_values_of_each_name_in_a_row() {
    let mut t = Tables::new();
    let three = plain(&[TEXTOID; 3]);
    t.answer("q", &three, GROUP);
    let record = t.function(RECORDOID);
    let mut of = |columns: usize| {
        let expected = plain(&vec![TEXTOID; columns]);
        t.ask("crosstab", &[text("q")], record, Some(&expected)).unwrap()
    };
    assert_eq!(of(2), "test1 val1\ntest3 val1\n- val9");
    assert_eq!(of(3), "test1 val1 val2\ntest3 val1 val2\n- val9 val10");
    assert_eq!(of(5), "test1 val1 val2 val3 val4\ntest3 val1 val2 - -\n- val9 val10 val11 -");
    // A function declared with a composite type does not need the columns of the statement.
    let two = [("row_name", TEXTOID), ("category_1", TEXTOID), ("category_2", TEXTOID)];
    let composite = t.library.composite("tablefunc_crosstab_2", &two);
    let named = t.function(composite);
    let args = [text("q"), int(2)];
    let rows = t.ask("crosstab", &args, named, None).unwrap();
    assert_eq!(rows, "test1 val1 val2\ntest3 val1 val2\n- val9 val10");
    // A name that comes back after another starts another row.
    t.answer("again", &three, "a x 1\nb x 2\na x 3");
    let rows = t.ask("crosstab", &[text("again")], named, None).unwrap();
    assert_eq!(rows, "a 1 -\nb 2 -\na 3 -");
    t.answer("none", &three, "");
    assert_eq!(t.ask("crosstab", &[text("none")], named, None).unwrap(), "");
}

#[test]
fn a_crosstab_needs_the_columns_of_its_query() {
    let mut t = Tables::new();
    t.answer("q", &plain(&[TEXTOID, TEXTOID, INT4OID]), "a x 1");
    t.answer("two", &plain(&[TEXTOID; 2]), "a x");
    t.answer("short", &[(VARCHAROID, 9), (TEXTOID, -1), (VARCHAROID, 9)], "a x 1");
    let (record, scalar) = (t.function(RECORDOID), t.function(TEXTOID));
    let mut error = |query: &str, function: Oid, expected: Option<&[(Oid, i32)]>| {
        t.ask("crosstab", &[text(query)], function, expected).unwrap_err()
    };
    let invalid = "invalid crosstab return type|";
    assert_eq!(
        error("two", record, None),
        "invalid crosstab source data query|The query must return 3 columns: row_name, category, and value."
    );
    assert_eq!(
        error("q", record, None),
        "function returning record called in context that cannot accept type record|"
    );
    assert_eq!(error("q", scalar, None), "return type must be a row type|");
    assert_eq!(
        error("q", record, Some(&plain(&[TEXTOID]))),
        format!("{invalid}Return row must have at least two columns.")
    );
    assert_eq!(
        error("q", record, Some(&plain(&[INT4OID, INT4OID]))),
        format!(
            "{invalid}Source row_name datatype text does not match return row_name datatype integer."
        )
    );
    assert_eq!(
        error("q", record, Some(&plain(&[TEXTOID, INT4OID, TEXTOID]))),
        format!(
            "{invalid}Source value datatype integer does not match return value datatype text in column 3."
        )
    );
    assert_eq!(
        error("short", record, Some(&[(VARCHAROID, 9), (VARCHAROID, 14)])),
        format!(
            "{invalid}Source value datatype character varying(5) does not match return value datatype character varying(10) in column 2."
        )
    );
    // Without a modifier, a column takes any.
    let any = plain(&[VARCHAROID; 2]);
    assert_eq!(t.ask("crosstab", &[text("short")], record, Some(&any)).unwrap(), "a 1");
}

const CTH: &str = "
    test1 1 temperature 42
    test1 1 test_result PASS
    test1 1 volts 2.6987
    test2 2 temperature 53
    test2 9 test_result FAIL
    test2 2 test_startdate 7
    test2 2 volts 3.1234
    test2 2 unknown 5
    test2 2 - 6
    - 3 temperature 57
    - 3 temperature 58";

#[test]
fn a_crosstab_with_categories_puts_each_value_in_its_column() {
    let mut t = Tables::new();
    t.answer("q", &plain(&[TEXTOID, INT4OID, TEXTOID, TEXTOID]), CTH);
    t.answer("c", &plain(&[TEXTOID]), "temperature\ntest_result\ntest_startdate\nvolts");
    let mut ask = |q: &str, c: &str, types: &[Oid]| {
        let args = [text(q), text(c)];
        t.ask("crosstab_hash", &args, Oid::INVALID, Some(&plain(types)))
    };
    let six = [TEXTOID, INT4OID, INT4OID, TEXTOID, TEXTOID, FLOAT8OID];
    assert_eq!(
        ask("q", "c", &six).unwrap(),
        "test1 1 42 PASS - 2.6987\ntest2 2 53 FAIL 7 3.1234\n- 3 58 - - -"
    );
    assert_eq!(
        ask("q", "c", &six[..5]).unwrap_err(),
        "invalid crosstab return type|Return row must have 6 columns, not 5."
    );
    assert_eq!(
        ask("q", "c", &six[..1]).unwrap_err(),
        "invalid crosstab return type|Return row must have at least two columns."
    );
    // The types of the result read the texts.
    let numbers = [TEXTOID, INT4OID, INT4OID, INT4OID, TEXTOID, FLOAT8OID];
    assert_eq!(
        ask("q", "c", &numbers).unwrap_err(),
        "invalid input syntax for type integer: \"PASS\"|"
    );
}

#[test]
fn a_crosstab_needs_categories_that_are_told_apart() {
    let mut t = Tables::new();
    let long = "x".repeat(62);
    t.answer("q", &plain(&[TEXTOID; 3]), &format!("a {long}2 1"));
    t.answer("two", &plain(&[TEXTOID; 2]), "a b");
    t.answer("empty", &plain(&[TEXTOID; 3]), "");
    t.answer("none", &plain(&[TEXTOID]), "");
    t.answer("null", &plain(&[TEXTOID]), "a\n-");
    t.answer("long", &plain(&[TEXTOID]), &format!("{long}1"));
    t.answer("same", &plain(&[TEXTOID]), &format!("{long}1\n{long}2"));
    let mut ask = |q: &str, c: &str| {
        let args = [text(q), text(c)];
        t.ask("crosstab_hash", &args, Oid::INVALID, Some(&plain(&[TEXTOID; 2])))
    };
    // Only the first bytes of a name count.
    assert_eq!(ask("q", "long").unwrap(), "a 1");
    assert_eq!(ask("q", "same").unwrap_err(), "duplicate category name|");
    assert_eq!(ask("q", "null").unwrap_err(), "crosstab category value must not be null|");
    assert_eq!(
        ask("q", "two").unwrap_err(),
        "invalid crosstab categories query|The query must return one column."
    );
    assert_eq!(
        ask("q", "none").unwrap_err(),
        "crosstab categories query must return at least one row|"
    );
    assert_eq!(ask("empty", "none").unwrap(), "");
    assert_eq!(
        ask("two", "long").unwrap_err(),
        "invalid crosstab source data query|The query must return at least 3 columns: row_name, category, and value."
    );
    let error = t.ask("crosstab_hash", &[text("q"), text("c")], Oid::INVALID, None).unwrap_err();
    assert_eq!(error, "materialize mode required, but it is not allowed in this context|");
}

/// Answers what `connectby` asks of a table with these rows, already in their order.
fn tree(t: &mut Tables, of: Oid, rows: &[(&str, &str)], order: &str) {
    let mut keys: Vec<&str> = rows.iter().flat_map(|(k, p)| [*k, *p]).collect();
    keys.sort_unstable();
    keys.dedup();
    for key in keys {
        let under = rows.iter().filter(|(_, parent)| *parent == key);
        let under: Vec<String> = under.map(|(k, p)| format!("{k} {p}")).collect();
        let statement =
            format!("SELECT k, p FROM t WHERE p = '{key}' AND k IS NOT NULL AND k <> p{order}");
        t.answer(&statement, &plain(&[of, of]), &under.join("\n"));
    }
}

fn args(values: &[&str], depth: i32, delimiter: Option<&str>) -> Vec<Option<Datum>> {
    let values = values.iter().map(|v| text(v)).chain([int(depth)]);
    values.chain(delimiter.map(text)).collect()
}

const TREE: [(&str, &str); 7] =
    [("2", "1"), ("3", "1"), ("4", "2"), ("5", "2"), ("6", "4"), ("8", "6"), ("9", "5")];

#[test]
fn a_tree_is_walked_from_a_key_down() {
    let mut t = Tables::new();
    tree(&mut t, INT4OID, &TREE, "");
    tree(&mut t, INT4OID, &TREE, " ORDER BY pos");
    let types = plain(&[INT4OID, INT4OID, INT4OID, TEXTOID, INT4OID]);
    let mut ask = |function: &str, args: &[Option<Datum>], types: &[(Oid, i32)]| {
        t.ask(function, args, Oid::INVALID, Some(types)).unwrap()
    };
    let plain_call = args(&["t", "k", "p", "2"], 0, Some("~"));
    assert_eq!(
        ask("connectby_text", &plain_call, &types[..4]),
        "2 - 0 2\n4 2 1 2~4\n6 4 2 2~4~6\n8 6 3 2~4~6~8\n5 2 1 2~5\n9 5 2 2~5~9"
    );
    let shallow = args(&["t", "k", "p", "2"], 1, None);
    assert_eq!(ask("connectby_text", &shallow, &types[..3]), "2 - 0\n4 2 1\n5 2 1");
    let serial = args(&["t", "k", "p", "pos", "2"], 2, Some("/"));
    assert_eq!(
        ask("connectby_text_serial", &serial, &types),
        "2 - 0 2 1\n4 2 1 2/4 2\n6 4 2 2/4/6 3\n5 2 1 2/5 4\n9 5 2 2/5/9 5"
    );
    let number = args(&["t", "k", "p", "pos", "5"], 0, None);
    let four = plain(&[INT4OID; 4]);
    assert_eq!(ask("connectby_text_serial", &number, &four), "5 - 0 1\n9 5 1 2");
}

#[test]
fn a_tree_that_goes_round_is_an_error() {
    let mut t = Tables::new();
    tree(&mut t, INT4OID, &[("5", "2"), ("9", "5"), ("10", "9"), ("9", "10")], "");
    let types = plain(&[INT4OID, INT4OID, INT4OID]);
    let mut ask = |depth: i32| {
        let args = args(&["t", "k", "p", "2"], depth, None);
        t.ask("connectby_text", &args, Oid::INVALID, Some(&types))
    };
    assert_eq!(ask(0).unwrap_err(), "infinite recursion detected|");
    assert_eq!(ask(3).unwrap(), "2 - 0\n5 2 1\n9 5 2\n10 9 3");
    // A key that is in the text of another is not the same.
    tree(&mut t, INT4OID, &[("10", "11"), ("111", "11"), ("1", "111")], "");
    let types = plain(&[INT4OID, INT4OID, INT4OID, TEXTOID]);
    let branches = args(&["t", "k", "p", "11"], 0, Some("-"));
    assert_eq!(
        t.ask("connectby_text", &branches, Oid::INVALID, Some(&types)).unwrap(),
        "11 - 0 11\n10 11 1 11-10\n111 11 1 11-111\n1 111 2 11-111-1"
    );
}

#[test]
fn a_tree_needs_the_columns_of_its_table() {
    let mut t = Tables::new();
    tree(&mut t, INT4OID, &TREE, "");
    let of =
        |k: &str| format!("SELECT {k}, p FROM t WHERE p = '2' AND {k} IS NOT NULL AND {k} <> p");
    t.answer(&of("1; --"), &plain(&[INT4OID]), "1");
    t.answer(&of("NULL::int, 1::int; --"), &plain(&[INT4OID; 2]), "- 1");
    let mut ask = |function: &str, call: &[Option<Datum>], types: &[Oid]| {
        let types = plain(types);
        t.ask(function, call, Oid::INVALID, Some(&types))
    };
    let simple = |k: &str| args(&["t", k, "p", "2"], 0, None);
    let branch = args(&["t", "k", "p", "2"], 0, Some("~"));
    let serial = args(&["t", "k", "p", "o", "2"], 0, None);
    let both = args(&["t", "k", "p", "o", "2"], 0, Some("~"));
    let int3 = [INT4OID; 3];
    assert_eq!(
        ask("connectby_text", &simple("1; --"), &int3).unwrap_err(),
        "invalid connectby source data query|The query must return at least two columns."
    );
    let nulls = ask("connectby_text", &simple("NULL::int, 1::int; --"), &int3).unwrap();
    assert_eq!(nulls, "2 - 0\n- 1 1");
    let (i, x, f) = (INT4OID, TEXTOID, FLOAT8OID);
    for (function, call, types, detail) in [
        ("connectby_text", &simple("k"), &[i, i][..], "Return row must have 3 columns, not 2."),
        ("connectby_text", &branch, &[i, i, i], "Return row must have 4 columns, not 3."),
        ("connectby_text_serial", &both, &[i, i, i], "Return row must have 5 columns, not 3."),
        (
            "connectby_text",
            &simple("k"),
            &[i, i, x],
            "Third return column (depth) must be type integer.",
        ),
        (
            "connectby_text",
            &branch,
            &[i, i, i, f],
            "Fourth return column (branch) must be type text.",
        ),
        (
            "connectby_text_serial",
            &serial,
            &[i, i, i, x],
            "Fourth return column (serial) must be type integer.",
        ),
        (
            "connectby_text_serial",
            &both,
            &[i, i, i, x, x],
            "Fifth return column (serial) must be type integer.",
        ),
        (
            "connectby_text",
            &simple("k"),
            &[f, i, i],
            "Source key type integer does not match return key type double precision.",
        ),
        (
            "connectby_text",
            &simple("k"),
            &[i, x, i],
            "Source parent key type integer does not match return parent key type text.",
        ),
    ] {
        let expected = format!("invalid connectby return type|{detail}");
        assert_eq!(ask(function, call, types).unwrap_err(), expected);
    }
}

#[test]
fn random_numbers_are_around_their_mean() {
    let mut l = Library::new(&EXTENSION);
    let mut ask = |count: i32, mean: f64, deviation: f64| {
        l.rows("normal_rand", &[int(count), Some(mean.into()), Some(deviation.into())])
    };
    let values = ask(2001, 250.0, 2.0).unwrap();
    let values: Vec<f64> = values.iter().map(|v| v.as_ref().unwrap().as_f64().unwrap()).collect();
    assert_eq!(values.len(), 2001);
    let mean = values.iter().sum::<f64>() / 2001.0;
    let variance = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / 2001.0;
    assert!((mean - 250.0).abs() < 0.3 && (variance - 4.0).abs() < 0.6, "{mean} {variance}");
    assert!(ask(0, 1.0, 1.0).unwrap().is_empty());
    let error = ask(-1, 1.0, 1.0).unwrap_err();
    assert_eq!(error.message, "number of rows cannot be negative");
}
