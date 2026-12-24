//! `cube` against what the reference answers (`vectors/cube.sql` and `vectors/cube_text.sql`), and its class of operators
//! against its own operators.

use teseladb_rel_core::ids::pg_type::{BOOLOID, FLOAT8ARRAYOID, FLOAT8OID, INT4ARRAYOID, INT4OID};
use teseladb_rel_core::index_support::{Extra, GistConsistent, PLACEHOLDER};
use teseladb_rel_core::{Datum, Oid, SqlError, SqlResult, states};
use teseladb_rel_ext::cube::EXTENSION;

use crate::common::{Library, asks, int, text};
use crate::gist::{Class, check, check_split, gives, penalty, same, union};

const VECTORS: &str = include_str!("vectors/cube.tsv");
const TEXTS: &str = include_str!("vectors/cube_text.tsv");

const CLASS: Class<'_> =
    Class { prefix: "g_cube", decompress: "g_cube_decompress", options: &None };

fn read(l: &mut Library, value: &str) -> Datum {
    l.call("cube_in", &[text(value)], &[]).unwrap().unwrap()
}

fn shown(l: &mut Library, value: SqlResult<Option<Datum>>) -> String {
    let text = l.call("cube_out", &[value.unwrap()], &[]).unwrap().unwrap();
    text.as_str().unwrap().to_owned()
}

fn fails(l: &mut Library, function: &str, args: &[Option<Datum>]) -> SqlError {
    l.call(function, args, &[]).unwrap_err()
}

#[test]
fn every_box_gives_what_the_reference_answers() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    assert_eq!(VECTORS.lines().count(), 700);
    for line in VECTORS.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let [a, b] = [f[0], f[1]].map(|v| Some(read(l, v)));
        assert_eq!(shown(l, Ok(a.clone())), f[0]);
        let [x, d] = [f[2], f[3]].map(|v| int(v.parse().unwrap()));
        let r = Some(l.read(FLOAT8OID, f[4]));
        let (one, pair) = ([a.clone()], [a.clone(), b.clone()]);
        let coordinate = [a.clone(), x.clone()];
        for (function, args, result, expected) in [
            ("cube_dim", &one[..], INT4OID, f[5]),
            ("cube_ll_coord", &coordinate, FLOAT8OID, f[6]),
            ("cube_ur_coord", &coordinate, FLOAT8OID, f[7]),
            ("cube_coord_llur", &coordinate, FLOAT8OID, f[8]),
            ("cube_coord", &coordinate, FLOAT8OID, f[9]),
            ("cube_cmp", &pair, INT4OID, f[10]),
            ("cube_contains", &pair, BOOLOID, f[11]),
            ("cube_contained", &pair, BOOLOID, f[12]),
            ("cube_overlap", &pair, BOOLOID, f[13]),
            ("cube_size", &one, FLOAT8OID, f[16]),
            ("cube_distance", &pair, FLOAT8OID, f[17]),
            ("distance_taxicab", &pair, FLOAT8OID, f[18]),
            ("distance_chebyshev", &pair, FLOAT8OID, f[19]),
            ("cube_is_point", &one, BOOLOID, f[20]),
        ] {
            if expected != "-" {
                assert_eq!(l.written(function, args, result), expected, "{function}: {line}");
            }
        }
        let count: i32 = f[5].parse().unwrap();
        let subset = Some(l.read(INT4ARRAYOID, &format!("{{{count},1,1}}")));
        for (function, args, expected) in [
            ("cube_union", &pair[..], f[14]),
            ("cube_inter", &pair, f[15]),
            ("cube_enlarge", &[a.clone(), r.clone(), d], f[21]),
            ("cube_c_f8", &[a.clone(), r.clone()], f[22]),
            ("cube_c_f8_f8", &[a.clone(), r.clone(), Some(l.read(FLOAT8OID, f[2]))], f[23]),
            ("cube_subset", &[a.clone(), subset], f[24]),
        ] {
            if expected != "-" {
                let made = l.call(function, args, &[]);
                assert_eq!(shown(l, made), expected, "{function}: {line}");
            }
        }
        let order: i32 = f[10].parse().unwrap();
        for (function, is) in [
            ("cube_lt", order < 0),
            ("cube_le", order <= 0),
            ("cube_eq", order == 0),
            ("cube_ne", order != 0),
            ("cube_ge", order >= 0),
            ("cube_gt", order > 0),
        ] {
            let [a, b] = [&a, &b].map(|v| v.as_ref().unwrap());
            assert_eq!(asks(l, function, [a, b]), is, "{function}: {line}");
        }
        let sent = l.call("cube_send", &one, &[]).unwrap().unwrap();
        let hex: String = sent.as_bytes().unwrap().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, f[25]);
        assert_eq!(l.call("cube_recv", &[Some(sent)], &[]).unwrap(), a);
    }
}

#[test]
fn every_text_is_read_as_the_reference_reads_it() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    assert_eq!(TEXTS.lines().count(), 65);
    for line in TEXTS.lines() {
        let (value, expected) = line.split_once('\t').unwrap();
        let read = match l.call("cube_in", &[text(value)], &[]) {
            Ok(made) => shown(l, Ok(made)),
            Err(error) => {
                let code = if error.code == states::INVALID_TEXT_REPRESENTATION {
                    "22P02"
                } else {
                    assert_eq!(error.code, states::NUMERIC_VALUE_OUT_OF_RANGE);
                    "22003"
                };
                let parts = [Some(code), Some(&*error.message), error.fields.detail.as_deref()];
                parts.into_iter().flatten().collect::<Vec<_>>().join(" | ")
            }
        };
        assert_eq!(read, expected, "{value}");
    }
    // What is not of ASCII ends the text, as in the reference.
    let made = l.call("cube_in", &[text("1ñ")], &[]);
    assert_eq!(shown(l, made), "(1)");
    let error = fails(l, "cube_in", &[text("1,ñ")]);
    assert_eq!(error.fields.detail.as_deref(), Some("syntax error at or near \"ñ\""));
}

#[test]
fn a_box_is_made_of_numbers_or_it_is_an_error() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let array = |l: &mut Library, value: &str| Some(l.read(FLOAT8ARRAYOID, value));
    let one_two = array(l, "{1,2}");
    let [one, two] = [1.0, 2.0].map(|n: f64| Some(Datum::from(n)));
    let (three, square) = (array(l, "{1,2,3}"), array(l, "{{1,2},{3,4}}"));
    for (function, args, expected) in [
        ("cube_f8", vec![one.clone()], "(1)"),
        ("cube_f8_f8", vec![one.clone(), one.clone()], "(1)"),
        ("cube_f8_f8", vec![two.clone(), one.clone()], "(2),(1)"),
        ("cube_a_f8", vec![array(l, "{}")], "()"),
        ("cube_a_f8", vec![square], "(1, 2, 3, 4)"),
        ("cube_a_f8_f8", vec![one_two.clone(), one_two.clone()], "(1, 2)"),
        ("cube_a_f8_f8", vec![one_two.clone(), array(l, "{1,0}")], "(1, 2),(1, 0)"),
    ] {
        let made = l.call(function, &args, &[]);
        assert_eq!(shown(l, made), expected, "{function}");
    }
    let nulls = "cannot work with arrays containing NULLs";
    let many = |n: usize| format!("{{{}}}", vec!["0"; n].join(","));
    let (most, more) = (array(l, &many(100)), array(l, &many(101)));
    let full = l.call("cube_a_f8", &[most], &[]).unwrap();
    let small = Some(read(l, "1,2"));
    let index = |l: &mut Library, value: &str| Some(l.read(INT4ARRAYOID, value));
    let mut header = 101u32.to_be_bytes().to_vec();
    let too_large = Some(Datum::bytes(&*header));
    header[3] = 1;
    let half = Some(Datum::bytes([&header[..], &[0; 8]].concat()));
    let left = Some(Datum::bytes([&header[..], &[0; 17]].concat()));
    for (function, args, code, message) in [
        ("cube_a_f8", vec![array(l, "{1,NULL}")], states::ARRAY_SUBSCRIPT_ERROR, nulls),
        ("cube_a_f8", vec![more.clone()], states::PROGRAM_LIMIT_EXCEEDED, "array is too long"),
        (
            "cube_a_f8_f8",
            vec![more.clone(), more],
            states::PROGRAM_LIMIT_EXCEEDED,
            "can't extend cube",
        ),
        (
            "cube_a_f8_f8",
            vec![one_two, three],
            states::ARRAY_SUBSCRIPT_ERROR,
            "UR and LL arrays must be of same length",
        ),
        (
            "cube_c_f8",
            vec![full.clone(), one.clone()],
            states::PROGRAM_LIMIT_EXCEEDED,
            "can't extend cube",
        ),
        ("cube_c_f8_f8", vec![full, one, two], states::PROGRAM_LIMIT_EXCEEDED, "can't extend cube"),
        (
            "cube_subset",
            vec![small.clone(), index(l, "{1,3}")],
            states::ARRAY_SUBSCRIPT_ERROR,
            "Index out of bounds",
        ),
        (
            "cube_subset",
            vec![small.clone(), index(l, "{0}")],
            states::ARRAY_SUBSCRIPT_ERROR,
            "Index out of bounds",
        ),
        (
            "cube_subset",
            vec![small.clone(), index(l, "{NULL}")],
            states::ARRAY_SUBSCRIPT_ERROR,
            nulls,
        ),
        (
            "cube_subset",
            vec![small.clone(), index(l, &many(101))],
            states::PROGRAM_LIMIT_EXCEEDED,
            "array is too long",
        ),
        (
            "cube_coord",
            vec![small.clone(), int(5)],
            states::ARRAY_SUBSCRIPT_ERROR,
            "cube index 5 is out of bounds",
        ),
        (
            "cube_coord",
            vec![small.clone(), int(-1)],
            states::ARRAY_SUBSCRIPT_ERROR,
            "cube index -1 is out of bounds",
        ),
        (
            "cube_coord_llur",
            vec![small.clone(), int(0)],
            states::ARRAY_SUBSCRIPT_ERROR,
            "zero cube index is not defined",
        ),
        (
            "cube_recv",
            vec![too_large],
            states::PROGRAM_LIMIT_EXCEEDED,
            "cube dimension is too large",
        ),
        ("cube_recv", vec![half], states::PROTOCOL_VIOLATION, "insufficient data left in message"),
        (
            "cube_recv",
            vec![left],
            states::INVALID_BINARY_REPRESENTATION,
            "incorrect binary data format",
        ),
    ] {
        let error = fails(l, function, &args);
        assert_eq!((error.code, &*error.message), (code, message), "{function}");
    }
    let least = l.written("cube_coord_llur", &[small, int(i32::MIN)], FLOAT8OID);
    assert_eq!(least, "-0");
    for broken in [&b"\x01"[..], b"\x01\0\0\0\0\0\0\0\0\0\0\0", b"\0\0\0\0\0"] {
        let error = fails(l, "cube_out", &[Some(Datum::bytes(broken))]);
        assert_eq!(error.message, "a value of type cube is broken");
    }
}

/// The boxes of the tests of the index: those without a `NaN`, for which nothing is in order.
fn rows(l: &mut Library) -> Vec<Datum> {
    let rows = VECTORS.lines().map(|line| line.split('\t').next().unwrap());
    let mut rows: Vec<&str> = rows.filter(|r| !r.contains("NaN")).take(240).collect();
    rows.sort_unstable();
    rows.into_iter().map(|v| read(l, v)).collect()
}

fn queries(l: &mut Library) -> Vec<Datum> {
    ["()", "(1)", "(0),(3)", "(1,1),(2,2)", "(2,-1),(-1,4)", "(0,0,0),(3,3,3)", "(9,9)"]
        .map(|v| read(l, v))
        .to_vec()
}

#[test]
fn gist_gives_the_rows_that_meet_the_condition() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let rows = rows(l);
    let (mut asked, mut within) = (Vec::new(), Vec::new());
    for query in queries(l).into_iter().chain([rows[17].clone()]) {
        for (number, function) in
            [(3, "cube_overlap"), (6, "cube_eq"), (7, "cube_contains"), (13, "cube_contains")]
        {
            asked.push((number, function, query.clone()));
        }
        within.extend([8, 14].map(|number| (number, "cube_contained", query.clone())));
    }
    let left_out = check(l, CLASS, &rows, &asked);
    // The reference leaves out rows with fewer dimensions than the query, which without the index it gives.
    let solid =
        |l: &mut Library, row: &Datum| l.written("cube_dim", &[Some(row.clone())], INT4OID) == "3";
    let solid: Vec<Datum> = rows.iter().filter(|r| solid(l, r)).cloned().collect();
    assert!(solid.len() > 30 && check(l, CLASS, &solid, &within) > 100);
    assert!(left_out > 1_000, "{left_out}");
    assert_eq!(gives(l, CLASS, (1, &rows[0]), &rows[0], true).unwrap(), (false, false));
}

fn distance(
    l: &mut Library,
    (strategy, query): (i16, Option<Datum>),
    key: &Datum,
    leaf: bool,
) -> SqlResult<(f64, bool)> {
    let args = [
        Some(PLACEHOLDER),
        query,
        Some(strategy.into()),
        Some(Oid::INVALID.into()),
        Some(PLACEHOLDER),
    ];
    let data = GistConsistent { key: key.clone(), leaf, recheck: true };
    let none: Extra = None;
    let (value, data) = l.support("g_cube_distance", &args, Oid::INVALID, &none, data)?;
    Ok((value.unwrap().as_f64()?, data.recheck))
}

#[test]
fn a_page_is_never_farther_than_its_rows() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let rows = rows(l);
    let pages: Vec<Datum> = rows.chunks(6).map(|k| union(l, CLASS, k)).collect();
    let mut orders: Vec<(i16, &str, Option<Datum>)> =
        [1, 2, 3, 4, -1, -2, -5, 7].map(|n| (15, "cube_coord_llur", int(n))).to_vec();
    for query in queries(l) {
        for (strategy, function) in
            [(16, "distance_taxicab"), (17, "cube_distance"), (18, "distance_chebyshev")]
        {
            orders.push((strategy, function, Some(query.clone())));
        }
    }
    for (strategy, function, query) in orders {
        for (i, row) in rows.iter().enumerate() {
            let exact = l.call(function, &[Some(row.clone()), query.clone()], &[]).unwrap();
            let exact = exact.unwrap().as_f64().unwrap();
            let order = (strategy, query.clone());
            assert_eq!(distance(l, order.clone(), row, true).unwrap(), (exact, false));
            let (of_page, recheck) = distance(l, order, &pages[i / 6], false).unwrap();
            assert!(of_page <= exact && !recheck, "{function} {query:?} {of_page} {exact}");
        }
    }
    let error = distance(l, (19, Some(rows[0].clone())), &rows[0], true).unwrap_err();
    assert_eq!(error.message, "unrecognized cube strategy number: 19");
    let error = distance(l, (15, int(0)), &rows[0], true).unwrap_err();
    assert_eq!(error.message, "zero cube index is not defined");
}

#[test]
fn gist_splits_and_joins_pages_by_their_size() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    // Those of whole numbers: joining infinite ones gives a size that is not a number.
    let rows: Vec<Datum> =
        ["(0,0),(1,1)", "(5,5),(6,6)", "(0,1),(1,2)", "(4,4),(6,5)", "(3)", "()"]
            .iter()
            .cycle()
            .take(20)
            .map(|v| read(l, v))
            .collect();
    check_split(l, CLASS, &rows);
    let [a, b, far] = ["(0,0),(2,2)", "(1,1),(2,3)", "(9,9)"].map(|v| read(l, v));
    assert_eq!([&a, &b, &far].map(|new| penalty(l, CLASS, &a, new)), [0.0, 2.0, 77.0]);
    let turned = read(l, "(2,0),(0,2)");
    assert!(same(l, CLASS, &a, &turned) && !same(l, CLASS, &a, &b));
}
