use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{Datum, FnTable, Oid, SqlError, SqlResult};

use super::*;
use crate::kv::memory::MemoryKv;
use crate::testing::Db;

const TEXT: Oid = Oid(25);
const INT: Oid = Oid(23);

/// What a function gives as the reference writes it.
fn numbers(given: &str) -> [String; 2] {
    let value: i128 = given.parse().unwrap();
    [value, -value].map(|v| pretty(v as i64))
}

fn numerics(given: &str) -> String {
    pretty_numeric(numeric::parse(given, -1).unwrap()).unwrap()
}

#[test]
fn a_size_is_written_as_the_reference_does() {
    // The first ones of the rows of `dbsize.out`, with `bigint` and with `numeric`.
    for (size, positive) in [
        ("10", "10 bytes"),
        ("1000", "1000 bytes"),
        ("1000000", "977 kB"),
        ("1000000000", "954 MB"),
        ("1000000000000", "931 GB"),
        ("1000000000000000", "909 TB"),
        ("10239", "10239 bytes"),
        ("10240", "10 kB"),
        ("10485247", "10239 kB"),
        ("10485248", "10 MB"),
        ("10736893951", "10239 MB"),
        ("10736893952", "10 GB"),
        ("10994579406847", "10239 GB"),
        ("10994579406848", "10 TB"),
        ("11258449312612351", "10239 TB"),
        ("11258449312612352", "10 PB"),
    ] {
        assert_eq!(numbers(size), [positive.to_owned(), format!("-{positive}")]);
        assert_eq!(numerics(size), positive);
        assert_eq!(numerics(&format!("-{size}")), format!("-{positive}"));
    }
    assert_eq!((&*pretty(i64::MIN), &*pretty(i64::MAX)), ("-8192 PB", "8192 PB"));
    for (size, written) in [
        ("10.5", "10.5 bytes"),
        ("-1000.5", "-1000.5 bytes"),
        ("1000000.5", "977 kB"),
        ("1000000000000000.5", "909 TB"),
        ("11528652096115048447", "10239 PB"),
        ("11528652096115048448", "10240 PB"),
        ("NaN", "NaN PB"),
        ("infinity", "Infinity PB"),
        ("-infinity", "-Infinity PB"),
    ] {
        assert_eq!(numerics(size), written);
    }
}

fn told(error: &SqlError) -> String {
    let fields = [&error.fields.detail, &error.fields.hint];
    let more = fields.into_iter().flatten().map(|f| format!("|{f}"));
    more.fold(error.message.to_string(), |all, more| all + &more)
}

#[test]
fn a_size_is_read_as_the_reference_does() {
    for (text, bytes) in [
        ("1", 1),
        ("123bytes", 123),
        ("256 B", 256),
        (" 1 GB", 1_073_741_824),
        ("1.5 GB ", 1_610_612_736),
        ("3000 TB", 3_298_534_883_328_000),
        ("1e6 MB", 1_048_576_000_000),
        ("99 PB", 111_464_090_777_419_776),
        ("123bYteS", 123),
        ("1.5 gB ", 1_610_612_736),
        ("-10e-1 MB", -1_048_576),
        ("-99 PB", -111_464_090_777_419_776),
        ("-1.", -1),
        ("-1.kb", -1024),
        ("-0. gb", 0),
        ("-.1", 0),
        ("-.1 kb", -102),
        ("-.0 gb", 0),
    ] {
        assert_eq!(from_text(text).unwrap(), bytes, "{text}");
    }
    let unit = |unit: &str| {
        format!(
            "|Invalid size unit: \"{unit}\".|Valid units are \"bytes\", \"B\", \"kB\", \"MB\", \"GB\", \"TB\", and \"PB\"."
        )
    };
    for (text, wrong) in [
        ("1 AB A    ", Some("AB A")),
        ("1 byte", Some("byte")),
        ("+912+ kB", Some("+ kB")),
        ("1e", Some("e")),
        ("1 e", Some("e")),
        ("", None),
        ("kb", None),
        ("..", None),
        ("-.", None),
        ("-. kb", None),
        (".+912", None),
        ("++123 kB", None),
    ] {
        let expected = format!("invalid size: \"{text}\"{}", wrong.map_or(String::new(), unit));
        assert_eq!(told(&from_text(text).unwrap_err()), expected);
    }
    for (text, error) in [
        ("9223372036854775807.9", "bigint out of range"),
        ("1e100", "bigint out of range"),
        ("1e1000000000000000000", "value overflows numeric format"),
        ("1e 5", "invalid input syntax for type numeric: \"1e 5\""),
    ] {
        assert_eq!(told(&from_text(text).unwrap_err()), error);
    }
}

/// A call of a function by its identifier.
fn ask(db: &mut Db, function: u32, args: &[Datum]) -> SqlResult<Option<Datum>> {
    let args: Vec<_> = args.iter().cloned().map(Some).collect();
    db.kit.session.call(Oid(function), Oid::INVALID, &args)
}

fn long(db: &mut Db, function: u32, args: &[Datum]) -> i64 {
    ask(db, function, args).unwrap().unwrap().as_i64().unwrap()
}

const RELATION_SIZE: u32 = 2332;
const TABLE_SIZE: u32 = 2997;
const INDEXES_SIZE: u32 = 2998;
const TOTAL_SIZE: u32 = 2286;
const FILENODE: u32 = 2999;
const OF_FILENODE: u32 = 3454;

#[test]
fn a_table_takes_what_its_ranges_have() {
    let mut functions = FnTable::default();
    crate::register(&mut functions);
    let mut db = Db::with(&MemoryKv::new(), functions);
    let t = db.table(&[("id", INT), ("note", TEXT), ("rest", TEXT)], &["id"]);
    let index = db.index(t, "t_note", &[2], false);
    let pk = db.rel(t).indexes[0];
    let main = |oid: Oid| [oid.into(), Datum::text("main")];
    db.begin();
    let empty = long(&mut db, INDEXES_SIZE, &[t.into()]);
    db.commit();
    let big = "z".repeat(200_000);
    db.rows(
        t,
        (0..100).map(|i| vec![Some(i.into()), Some(Datum::text("some words")), None]).collect(),
    );
    db.begin();
    let rows = long(&mut db, RELATION_SIZE, &main(t));
    assert!(rows > 1_000);
    // The rows are the primary key: it does not count twice.
    assert_eq!(long(&mut db, RELATION_SIZE, &main(pk)), rows);
    let of_index = long(&mut db, RELATION_SIZE, &main(index));
    assert!(of_index > 1_000 && of_index > empty);
    assert_eq!(long(&mut db, INDEXES_SIZE, &[t.into()]), of_index);
    let table = long(&mut db, TABLE_SIZE, &[t.into()]);
    assert!(table >= rows);
    assert_eq!(long(&mut db, TOTAL_SIZE, &[t.into()]), table + of_index);
    assert_eq!(long(&mut db, RELATION_SIZE, &[t.into(), Datum::text("vm")]), 0);
    let error = ask(&mut db, RELATION_SIZE, &[t.into(), Datum::text("x")]).unwrap_err();
    let hint = "invalid fork name|Valid fork names are \"main\", \"fsm\", \"vm\", and \"init\".";
    assert_eq!(told(&error), hint);
    assert!(ask(&mut db, TABLE_SIZE, &[Oid(1).into()]).unwrap().is_none());
    db.commit();
    // A value that is not in its row counts for the table and not for its rows.
    db.rows(t, vec![vec![Some(500.into()), None, Some(Datum::text(&*scrambled(&big)))]]);
    db.begin();
    assert!(long(&mut db, TABLE_SIZE, &[t.into()]) > table + 150_000);
    assert!(long(&mut db, RELATION_SIZE, &main(t)) < rows + 1_000);
    db.commit();
}

/// A text of the same length that does not get smaller.
fn scrambled(text: &str) -> String {
    let mut state = 1u64;
    let next = |_| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        char::from(b'!' + (state >> 40) as u8 % 90)
    };
    text.chars().map(next).collect()
}

#[test]
fn the_storage_of_a_relation_has_a_number() {
    let mut functions = FnTable::default();
    crate::register(&mut functions);
    let mut db = Db::with(&MemoryKv::new(), functions);
    let t = db.table(&[("id", INT)], &[]);
    db.change(pg_class::RELATION_RELATION_ID, t, &[(pg_class::RELFILENODE, Oid(70_000).into())]);
    let node = ask(&mut db, FILENODE, &[t.into()]).unwrap().unwrap();
    assert_eq!(node.as_oid().unwrap(), Oid(70_000));
    assert!(ask(&mut db, OF_FILENODE, &[Oid(1).into(), Oid::INVALID.into()]).unwrap().is_none());
    let catalog = pg_class::RELATION_RELATION_ID;
    let own = ask(&mut db, FILENODE, &[catalog.into()]).unwrap().unwrap();
    assert_eq!(own.as_oid().unwrap(), catalog);
}
