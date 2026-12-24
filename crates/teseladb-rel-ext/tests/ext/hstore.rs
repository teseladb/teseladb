//! `hstore` against what the reference answers (`vectors/hstore.sql` and `vectors/hstore_text.sql`), and its classes of
//! operators against its own operators.

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::{
    BOOLOID, INT4OID, INT8OID, JSONBOID, JSONOID, RECORDOID, TEXTARRAYOID, TEXTOID,
};
use teseladb_rel_core::index_support::{
    GinConsistent, GinQuery, GinSearchMode, GinValue, PLACEHOLDER, Ternary,
};
use teseladb_rel_core::record::{bless, deform, form};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::subscript::{Subscript, SubscriptCall};
use teseladb_rel_core::{Datum, Oid, Row, SqlError, SqlResult, states};
use teseladb_rel_ext::hstore::EXTENSION;

use crate::common::{Library, asks, text};
use crate::gist::{Class, check, check_split, gives, options, penalty, same, stored, union};

const VECTORS: &str = include_str!("vectors/hstore.tsv");
const TEXTS: &str = include_str!("vectors/hstore_text.tsv");

fn array(values: &[Option<&str>]) -> Datum {
    let values = values.iter().map(|v| v.map(Datum::text)).collect();
    Array::vector(TEXTOID, values).to_datum(ElementLayout::builtin(TEXTOID).unwrap()).unwrap()
}

fn read(l: &mut Library, value: &str) -> Datum {
    l.call("hstore_in", &[text(value)], &[]).unwrap().unwrap()
}

fn shown(l: &mut Library, value: SqlResult<Option<Datum>>) -> String {
    let Some(value) = value.unwrap() else { return "-".to_owned() };
    let text = l.call("hstore_out", &[Some(value)], &[]).unwrap().unwrap();
    text.as_str().unwrap().to_owned()
}

fn fails(l: &mut Library, function: &str, args: &[Option<Datum>]) -> SqlError {
    l.call(function, args, &[]).unwrap_err()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn every_set_gives_what_the_reference_answers() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    assert_eq!(VECTORS.lines().count(), 600);
    for line in VECTORS.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let [a, b] = [f[0], f[1]].map(|v| Some(read(l, v)));
        assert_eq!(shown(l, Ok(a.clone())), f[0]);
        let (key, keys) = (text(f[2]), Some(array(&[Some(f[2]), None, Some(f[3])])));
        let seed: i64 = f[4].parse().unwrap();
        let of = |other: &Option<Datum>| [a.clone(), other.clone()];
        let one = [a.clone()];
        for (function, args, result, expected) in [
            ("hstore_fetchval", &of(&key)[..], TEXTOID, f[5]),
            ("hstore_exists", &of(&key), BOOLOID, f[6]),
            ("hstore_defined", &of(&key), BOOLOID, f[7]),
            ("hstore_exists_any", &of(&keys), BOOLOID, f[8]),
            ("hstore_exists_all", &of(&keys), BOOLOID, f[9]),
            ("hstore_slice_to_array", &of(&keys), TEXTARRAYOID, f[10]),
            ("hstore_contains", &of(&b), BOOLOID, f[16]),
            ("hstore_contained", &of(&b), BOOLOID, f[17]),
            ("hstore_to_array", &one, TEXTARRAYOID, f[19]),
            ("hstore_to_matrix", &one, TEXTARRAYOID, f[20]),
            ("hstore_akeys", &one, TEXTARRAYOID, f[21]),
            ("hstore_avals", &one, TEXTARRAYOID, f[22]),
            ("hstore_cmp", &of(&b), INT4OID, f[23]),
            ("hstore_hash", &one, INT4OID, f[24]),
            ("hstore_hash_extended", &of(&Some(seed.into())), INT8OID, f[25]),
            ("hstore_to_json", &one, JSONOID, f[26]),
            ("hstore_to_json_loose", &one, JSONOID, f[27]),
            ("hstore_to_jsonb", &one, JSONBOID, f[28]),
            ("hstore_to_jsonb_loose", &one, JSONBOID, f[29]),
        ] {
            assert_eq!(l.written(function, args, result), expected, "{function}: {line}");
        }
        for (function, other, expected) in [
            ("hstore_slice_to_hstore", &keys, f[11]),
            ("hstore_delete", &key, f[12]),
            ("hstore_delete_array", &keys, f[13]),
            ("hstore_delete_hstore", &b, f[14]),
            ("hstore_concat", &b, f[15]),
        ] {
            let made = l.call(function, &of(other), &[]);
            assert_eq!(shown(l, made), expected, "{function}: {line}");
        }
        for (function, is) in [
            ("hstore_lt", f[23] == "-1"),
            ("hstore_le", f[23] != "1"),
            ("hstore_eq", f[23] == "0"),
            ("hstore_ne", f[23] != "0"),
            ("hstore_ge", f[23] != "-1"),
            ("hstore_gt", f[23] == "1"),
        ] {
            let [a, b] = [&a, &b].map(|v| v.as_ref().unwrap());
            assert_eq!(asks(l, function, [a, b]), is, "{function}: {line}");
        }
        let sent = l.call("hstore_send", &one, &[]).unwrap();
        assert_eq!(hex(sent.as_ref().unwrap().as_bytes().unwrap()), f[30]);
        assert_eq!(l.call("hstore_recv", &[sent], &[]).unwrap(), a);
        for (function, from) in [("hstore_from_array", f[19]), ("hstore_from_array", f[20])] {
            let from = l.read(TEXTARRAYOID, from);
            assert_eq!(l.call(function, &[Some(from)], &[]).unwrap(), a, "{line}");
        }
        let parts = [f[21], f[22]].map(|v| Some(l.read(TEXTARRAYOID, v)));
        assert_eq!(l.call("hstore_from_arrays", &parts, &[]).unwrap(), a);
        assert_eq!(l.written("hstore_version_diag", &one, INT4OID), "2");
    }
}

#[test]
fn every_text_is_read_as_the_reference_reads_it() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    assert_eq!(TEXTS.lines().count(), 53);
    for line in TEXTS.lines() {
        let (value, expected) = line.split_once('\t').unwrap();
        let read = match l.call("hstore_in", &[text(value)], &[]) {
            Ok(made) => shown(l, Ok(made)),
            Err(error) => {
                assert_eq!(error.code, states::SYNTAX_ERROR);
                format!("42601 {}", error.message)
            }
        };
        assert_eq!(read, expected, "{value}");
    }
}

#[test]
fn the_parts_make_a_set_or_the_error_of_the_reference() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let of = |values: &[Option<&str>]| Some(array(values));
    let wide = |l: &mut Library, text: &str| Some(l.read(TEXTARRAYOID, text));
    for (function, args, expected) in [
        ("hstore_from_text", [text("k"), text("v")], "\"k\"=>\"v\""),
        ("hstore_from_text", [text("k"), None], "\"k\"=>NULL"),
        ("hstore_from_text", [None, text("v")], "-"),
        ("hstore_from_arrays", [of(&[Some("b"), Some("a")]), None], "\"a\"=>NULL, \"b\"=>NULL"),
        ("hstore_from_arrays", [None, of(&[])], "-"),
        ("hstore_from_arrays", [of(&[]), of(&[])], ""),
        ("hstore_from_arrays", [of(&[Some("a")]), of(&[None])], "\"a\"=>NULL"),
    ] {
        let made = l.call(function, &args, &[]);
        assert_eq!(shown(l, made), expected, "{function} {args:?}");
    }
    let null = "null value not allowed for hstore key";
    let subscripts = "wrong number of array subscripts";
    let (two, three) = (wide(l, "{{a,b}}"), wide(l, "{{{a,b}}}"));
    let (columns, moved) = (wide(l, "{{a,b,c}}"), wide(l, "[2:2]={a}"));
    for (function, args, code, message) in [
        ("hstore_from_arrays", vec![of(&[None]), None], states::NULL_VALUE_NOT_ALLOWED, null),
        ("hstore_from_array", vec![of(&[None, None])], states::NULL_VALUE_NOT_ALLOWED, null),
        ("hstore_from_arrays", vec![two.clone(), None], states::ARRAY_SUBSCRIPT_ERROR, subscripts),
        (
            "hstore_from_arrays",
            vec![of(&[Some("a")]), two],
            states::ARRAY_SUBSCRIPT_ERROR,
            subscripts,
        ),
        (
            "hstore_from_arrays",
            vec![of(&[Some("a")]), of(&[])],
            states::ARRAY_SUBSCRIPT_ERROR,
            "arrays must have same bounds",
        ),
        (
            "hstore_from_arrays",
            vec![of(&[Some("a")]), moved],
            states::ARRAY_SUBSCRIPT_ERROR,
            "arrays must have same bounds",
        ),
        (
            "hstore_from_array",
            vec![of(&[Some("a")])],
            states::ARRAY_SUBSCRIPT_ERROR,
            "array must have even number of elements",
        ),
        (
            "hstore_from_array",
            vec![columns],
            states::ARRAY_SUBSCRIPT_ERROR,
            "array must have two columns",
        ),
        ("hstore_from_array", vec![three], states::ARRAY_SUBSCRIPT_ERROR, subscripts),
    ] {
        let error = fails(l, function, &args);
        assert_eq!((error.code, &*error.message), (code, message), "{function}");
    }
    for function in ["ghstore_in", "ghstore_out"] {
        assert!(fails(l, function, &[text("")]).message.ends_with("a value of type ghstore"));
    }
}

#[test]
fn what_a_client_sends_wrong_is_an_error() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let message =
        |numbers: &[i32]| numbers.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<_>>();
    for (bytes, expected) in [
        (message(&[-1]), "number of pairs (-1) exceeds the maximum allowed (26843545)"),
        (
            message(&[26_843_546]),
            "number of pairs (26843546) exceeds the maximum allowed (26843545)",
        ),
        (message(&[1, -1]), "null value not allowed for hstore key"),
        (message(&[1, 5, 0]), "insufficient data left in message"),
        (message(&[0, 0]), "incorrect binary data format"),
        (message(&[2, 0, -1]), "insufficient data left in message"),
    ] {
        assert_eq!(fails(l, "hstore_recv", &[Some(Datum::bytes(bytes))]).message, expected);
    }
    for wrong in [&b"\0\0\0\x01\0\0\0\x01\xff\0\0\0\0"[..], b"\0\0\0\x01\0\0\0\0\0\0\0\x01\xff"] {
        assert!(l.call("hstore_recv", &[Some(Datum::bytes(wrong))], &[]).is_err());
    }
    let error = fails(l, "hstore_out", &[Some(Datum::bytes(b"\x01"))]);
    assert_eq!(error.message, "invalid hstore value found");
}

#[test]
fn the_pairs_come_out_as_rows() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let value = read(l, "b=>1, a=>NULL, cc=>3");
    let rows = |l: &mut Library, function: &str| l.rows(function, &[Some(value.clone())]).unwrap();
    assert_eq!(rows(l, "hstore_skeys"), [text("a"), text("b"), text("cc")]);
    assert_eq!(rows(l, "hstore_svals"), [None, text("1"), text("3")]);
    let made = rows(l, "hstore_each");
    let made: Vec<Row> = made
        .iter()
        .map(|row| {
            let (desc, row) = deform(&mut l.kit.session, row.as_ref().unwrap()).unwrap();
            assert!(desc.attributes.iter().map(|a| &*a.name).eq(["key", "value"]));
            row
        })
        .collect();
    let expected = [("a", None), ("b", text("1")), ("cc", text("3"))];
    assert_eq!(made, expected.map(|(key, value)| Row(vec![text(key), value])));
}

#[test]
fn a_subscript_reads_a_value_or_changes_it() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let ask = |l: &mut Library, assign, key: Option<&str>, args: &[Option<Datum>]| {
        let upper = Some(key.map(Datum::text));
        let request = SubscriptCall {
            assign,
            slice: false,
            subscripts: vec![Subscript { lower: None, upper }],
            container: Oid(100_000),
            element: Oid::INVALID,
            types: vec![TEXTOID],
        };
        l.call_with("hstore_subscript_handler", args, Rc::new(request))
    };
    let value = Some(read(l, "a=>1, b=>NULL"));
    for (key, found) in [(Some("a"), text("1")), (Some("b"), None), (Some("c"), None), (None, None)]
    {
        assert_eq!(ask(l, false, key, std::slice::from_ref(&value)).unwrap(), found);
    }
    for (from, key, new, expected) in [
        (&value, "a", text("2"), "\"a\"=>\"2\", \"b\"=>NULL"),
        (&value, "", None, "\"\"=>NULL, \"a\"=>\"1\", \"b\"=>NULL"),
        (&None, "k", text("v"), "\"k\"=>\"v\""),
    ] {
        let made = ask(l, true, Some(key), &[from.clone(), new]);
        assert_eq!(shown(l, made), expected);
    }
    let error = ask(l, true, None, &[value.clone(), text("x")]).unwrap_err();
    assert_eq!(error.message, "hstore subscript in assignment must not be null");
    assert_eq!(error.code, states::NULL_VALUE_NOT_ALLOWED);
    let error = fails(l, "hstore_subscript_handler", &[value]);
    assert!(error.message.ends_with("called without its subscripts"));
}

/// A row without a named type of an integer, a text and a dropped column.
fn record(l: &mut Library, values: [Option<Datum>; 2]) -> Datum {
    let mut desc = TupleDesc::new(vec![
        Attribute::new("n", INT4OID, -1, Oid::INVALID),
        Attribute::new("gone", TEXTOID, -1, Oid::INVALID),
        Attribute::new("name", TEXTOID, -1, Oid::INVALID),
    ]);
    desc.attributes[1].dropped = true;
    let desc = bless(&mut l.kit.session, &desc);
    let [n, name] = values;
    form(&mut l.kit.session, &desc, Row(vec![n, None, name])).unwrap()
}

#[test]
fn a_row_is_a_set_and_takes_its_values_from_one() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let row = record(l, [Some(7.into()), None]);
    let made = l.call("hstore_from_record", &[Some(row.clone())], &[RECORDOID]);
    assert_eq!(shown(l, made), "\"n\"=>\"7\", \"name\"=>NULL");
    let mut fill = |row: Option<&Datum>, value: Option<&str>, of: Oid| {
        let value = value.map(|v| read(l, v));
        let made = l.call("hstore_populate_record", &[row.cloned(), value], &[of]);
        made.map(|row| row.map(|row| deform(&mut l.kit.session, &row).unwrap().1.0))
    };
    let row = Some(&row);
    for (value, expected) in [
        (None, [Some(7.into()), None]),
        (Some(""), [Some(7.into()), None]),
        (Some("other=>1"), [Some(7.into()), None]),
        (Some("n=>8, name=>x, gone=>y"), [Some(8.into()), text("x")]),
        (Some("n=>NULL"), [None, None]),
    ] {
        let [n, name] = expected;
        assert_eq!(fill(row, value, RECORDOID).unwrap(), Some(vec![n, None, name]), "{value:?}");
    }
    assert_eq!(fill(None, None, RECORDOID).unwrap(), None);
    for (row, value, of, message) in [
        (None, "a=>1", INT4OID, "first argument must be a rowtype"),
        (None, "a=>1", RECORDOID, "record type has not been registered"),
        (row, "n=>x", RECORDOID, "invalid input syntax for type integer: \"x\""),
    ] {
        assert_eq!(fill(row, Some(value), of).unwrap_err().message, message);
    }
    let error = l.call("hstore_from_record", &[None], &[RECORDOID]).unwrap_err();
    assert_eq!(error.message, "record type has not been registered");
}

#[test]
fn a_null_row_has_the_columns_of_its_type() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let point = l.composite("point_of", &[("x", INT4OID), ("y", INT4OID)]);
    let made = l.call("hstore_from_record", &[None], &[point]);
    assert_eq!(shown(l, made), "\"x\"=>NULL, \"y\"=>NULL");
    for (value, x) in [("x=>3", Some(3.into())), ("", None)] {
        let value = Some(read(l, value));
        let row = l.call("hstore_populate_record", &[None, value], &[point]).unwrap().unwrap();
        let (desc, row) = deform(&mut l.kit.session, &row).unwrap();
        assert_eq!((desc.type_oid, row.0), (point, vec![x, None]));
    }
    // A domain over the type has the same columns, and its constraints are looked at in the end.
    let domain = l.domain("point_that", point);
    let made = l.call("hstore_from_record", &[None], &[domain]);
    assert_eq!(shown(l, made), "\"x\"=>NULL, \"y\"=>NULL");
}

/// The sets of the tests of the indexes.
fn rows(l: &mut Library) -> Vec<Datum> {
    let mut rows: Vec<&str> =
        VECTORS.lines().take(240).map(|line| line.split('\t').next().unwrap()).collect();
    rows.sort_unstable();
    rows.into_iter().map(|v| read(l, v)).collect()
}

/// What is asked of a set: the number of the operator in the classes, its function and the query.
fn questions(l: &mut Library) -> Vec<(i16, &'static str, Datum)> {
    let mut all = Vec::new();
    for value in ["", "a=>1", "b=>NULL", "a=>\"\"", "c=>f, aa=>t", "zz=>1", "a=>zz"] {
        all.push((7, "hstore_contains", read(l, value)));
    }
    let keys = ["a", "b", "aa", "", "ñ", "zz", "NULL", "long key"];
    for (i, key) in keys.into_iter().enumerate() {
        all.push((9, "hstore_exists", Datum::text(key)));
        for other in &keys[i..] {
            let keys = array(&[Some(key), None, Some(other)]);
            all.push((10, "hstore_exists_any", keys.clone()));
            all.push((11, "hstore_exists_all", keys));
        }
    }
    for none in [array(&[]), array(&[None])] {
        all.push((10, "hstore_exists_any", none.clone()));
        all.push((11, "hstore_exists_all", none));
    }
    all
}

const CLASS: Class<'_> =
    Class { prefix: "ghstore", decompress: "ghstore_decompress", options: &None };

#[test]
fn gist_gives_the_rows_that_meet_the_condition() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let (rows, asked) = (rows(l), questions(l));
    let long = options(l, "ghstore_options", "64").unwrap();
    let short = options(l, "ghstore_options", "1").unwrap();
    let plain = check(l, CLASS, &rows, &asked);
    assert!(plain > 5_000, "{plain}");
    assert!(check(l, Class { options: &long, ..CLASS }, &rows, &asked) >= plain);
    assert!(check(l, Class { options: &short, ..CLASS }, &rows, &asked) <= plain);
    check_split(l, CLASS, &rows);
    // The old number of the operator that contains.
    let key = stored(l, CLASS, &rows[100], true);
    assert_eq!(gives(l, CLASS, (13, &rows[100]), &key, true).unwrap(), (true, true));
    let error = gives(l, CLASS, (8, &rows[100]), &key, true).unwrap_err();
    assert_eq!(error.message, "Unsupported strategy number: 8");
}

#[test]
fn gist_prefers_the_page_that_has_the_parts() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let [a, b, c] = ["a=>1", "b=>1", "c=>2"].map(|v| {
        let value = read(l, v);
        stored(l, CLASS, &value, true)
    });
    let page = union(l, CLASS, &[a.clone(), b.clone()]);
    assert_eq!([&a, &b, &c].map(|new| penalty(l, CLASS, &page, new)), [1.0, 1.0, 5.0]);
    assert!(same(l, CLASS, &page, &page) && !same(l, CLASS, &page, &a));
}

fn gin<T: 'static>(
    l: &mut Library,
    name: &str,
    args: &[Option<Datum>],
    data: T,
) -> SqlResult<(Option<Datum>, T)> {
    l.support(name, args, Oid::INVALID, &None, data)
}

#[test]
fn gin_gives_the_rows_that_meet_the_condition() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let (rows, asked) = (rows(l), questions(l));
    let keys: Vec<Vec<Option<Datum>>> = rows
        .iter()
        .map(|row| {
            let args = [Some(row.clone()), Some(PLACEHOLDER)];
            gin(l, "gin_extract_hstore", &args, GinValue::default()).unwrap().1.keys
        })
        .collect();
    let mut left_out = 0;
    for (number, function, query) in &asked {
        let args = [Some(query.clone()), Some(PLACEHOLDER), Some((*number).into())];
        let asked = gin(l, "gin_extract_hstore_query", &args, GinQuery::default()).unwrap().1;
        for (row, keys) in rows.iter().zip(&keys) {
            let meets = asks(l, function, [row, query]);
            let check: Vec<Ternary> = asked
                .keys
                .iter()
                .map(|k| if keys.contains(k) { Ternary::True } else { Ternary::False })
                .collect();
            let found = check.contains(&Ternary::True) || asked.search_mode == GinSearchMode::All;
            if !found {
                assert!(!meets, "{number} {query:?} {row:?}");
                left_out += 1;
                continue;
            }
            let args = [
                Some(PLACEHOLDER),
                Some((*number).into()),
                Some(query.clone()),
                Some((check.len() as i32).into()),
            ];
            let data = GinConsistent { check, ..GinConsistent::default() };
            let (gives, data) = gin(l, "gin_consistent_hstore", &args, data).unwrap();
            let gives = gives.unwrap().as_bool().unwrap();
            assert!(
                if data.recheck { gives || !meets } else { gives == meets },
                "{number} {query:?} {row:?}"
            );
            assert_eq!(data.recheck, *number == 7);
        }
    }
    assert!(left_out > 1_000, "{left_out}");
    let args = [Some(rows[0].clone()), Some(PLACEHOLDER), Some(13i16.into())];
    let error = gin(l, "gin_extract_hstore_query", &args, GinQuery::default()).err().unwrap();
    assert_eq!(error.message, "unrecognized strategy number: 13");
}
