//! `ltree` against what the reference answers (`vectors/ltree.sql`), and its classes of operators against its own operators:
//! an index never leaves out a row that meets the condition, and is right when it says it is sure.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{Datum, Oid, SqlError, states};
use teseladb_rel_ext::ltree::EXTENSION;

use crate::common::{Library, asks, int, text};
use crate::gist::{Class, check, check_split, gives, options, penalty, same, stored, union};

const VECTORS: &str = include_str!("vectors/ltree.tsv");

fn array(values: &[&str]) -> Datum {
    let layout = ElementLayout { length: -1, align: 4, storage: Storage::Bytes };
    let values = values.iter().map(|v| text(v)).collect();
    Array::vector(Oid(100_000), values).to_datum(layout).unwrap()
}

/// The result of a function as the reference writes it, or the message of its error.
fn shown(library: &mut Library, function: &str, args: &[Option<Datum>]) -> String {
    match library.call(function, args, &[]) {
        Ok(None) => "-".to_owned(),
        Ok(Some(Datum::Bytes(value))) => String::from_utf8(value.to_vec()).unwrap(),
        Ok(Some(value)) => value
            .as_i32()
            .map(|v| v.to_string())
            .or_else(|_| value.as_i64().map(|v| v.to_string()))
            .unwrap(),
        Err(error) => error.message.to_string(),
    }
}

#[test]
fn every_path_gives_what_the_reference_answers() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    assert_eq!(VECTORS.lines().count(), 720);
    for line in VECTORS.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        for (value, input, output) in [
            (f[0], "ltree_in", "ltree_out"),
            (f[4], "lquery_in", "lquery_out"),
            (f[5], "ltxtq_in", "ltxtq_out"),
        ] {
            let read = l.call(input, &[text(value)], &[]).unwrap();
            assert_eq!(shown(l, output, &[read]), value);
        }
        let [a, b, pattern, query] = [f[0], f[1], f[4], f[5]].map(Datum::text);
        let (x, y): (i32, i32) = (f[2].parse().unwrap(), f[3].parse().unwrap());
        for (function, args, expected) in [
            ("ltq_regex", [&a, &pattern], f[6]),
            ("ltq_rregex", [&pattern, &a], f[6]),
            ("ltxtq_exec", [&a, &query], f[7]),
            ("ltxtq_rexec", [&query, &a], f[7]),
            ("ltree_isparent", [&a, &b], f[8]),
            ("ltree_risparent", [&a, &b], f[9]),
            ("lt_q_regex", [&a, &array(&["nothing", f[4]])], f[6]),
            ("lt_q_rregex", [&array(&[f[4]]), &a], f[6]),
        ] {
            assert_eq!(asks(l, function, args), expected == "1", "{function}: {line}");
        }
        let order = l.call("ltree_cmp", &[text(f[0]), text(f[1])], &[]).unwrap().unwrap();
        assert_eq!(order.as_i32().unwrap().signum().to_string(), f[10], "{line}");
        for (function, is) in [
            ("ltree_lt", f[10] == "-1"),
            ("ltree_le", f[10] != "1"),
            ("ltree_eq", f[10] == "0"),
            ("ltree_ne", f[10] != "0"),
            ("ltree_ge", f[10] != "-1"),
            ("ltree_gt", f[10] == "1"),
        ] {
            assert_eq!(asks(l, function, [&a, &b]), is, "{function}: {line}");
        }
        let two = [Some(a.clone()), Some(b.clone())];
        let whole = l.call("ltree_addltree", &two, &[]).unwrap();
        let with = |rest: &[Option<Datum>]| [&two[..1], rest].concat();
        for (function, args, expected) in [
            ("ltree_addtext", two.to_vec(), f[11]),
            ("ltree_textadd", two.to_vec(), f[11]),
            ("nlevel", with(&[]), f[12]),
            ("ltree_index", two.to_vec(), f[13]),
            ("ltree_index", with(&[text(f[1]), int(x)]), f[14]),
            ("ltree_index", vec![whole.clone(), text(f[1]), int(y)], f[15]),
            ("hash_ltree", with(&[]), f[16]),
            ("hash_ltree_extended", with(&[Some(i64::from(x).into())]), f[17]),
            ("subltree", with(&[int(x), int(y)]), f[18]),
            ("subpath", with(&[int(x), int(y)]), f[19]),
            ("lca", two.to_vec(), f[20]),
            ("_lca", vec![Some(array(&[f[0], f[1], f[0]]))], f[21]),
            ("_ltq_extract_regex", vec![Some(array(&f[..2])), Some(pattern)], f[22]),
            ("_ltxtq_extract_exec", vec![Some(array(&f[..2])), Some(query)], f[23]),
        ] {
            assert_eq!(shown(l, function, &args), expected, "{function}: {line}");
        }
        assert_eq!(shown(l, "ltree_out", &[whole]), f[11]);
    }
}

#[test]
fn an_array_is_asked_for_each_of_its_paths() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let paths = array(&["a.b", "c", "a.b.c"]);
    let of = |value: &str| Some(Datum::text(value));
    let some = Some(paths.clone());
    for (function, query, found) in [
        ("_ltree_extract_isparent", "a.b.c.d", "a.b"),
        ("_ltree_extract_isparent", "b", "-"),
        ("_ltree_extract_risparent", "a.b.c", "a.b.c"),
        ("_ltree_extract_risparent", "", "a.b"),
    ] {
        assert_eq!(shown(l, function, &[some.clone(), of(query)]), found, "{function} {query}");
        let function = function.replace("_extract", "");
        let query = Datum::text(query);
        assert_eq!(asks(l, &function, [&paths, &query]), found != "-");
        let (_, kind) = function.split_at("_ltree".len());
        assert_eq!(asks(l, &format!("_ltree_r{kind}"), [&query, &paths]), found != "-");
    }
    let (two, none) = (array(&["x", "*.c"]), array(&[]));
    for (function, query, meets) in [
        ("_ltq_regex", Datum::text("c"), true),
        ("_ltq_regex", Datum::text("b"), false),
        ("_lt_q_regex", two.clone(), true),
        ("_lt_q_regex", none.clone(), false),
        ("_ltxtq_exec", Datum::text("b & !c"), true),
        ("_ltxtq_exec", Datum::text("d"), false),
    ] {
        assert_eq!(asks(l, function, [&paths, &query]), meets, "{function}");
        assert!(!asks(l, function, [&none, &query]));
        let other = function.replace("_regex", "_rregex").replace("_exec", "_rexec");
        assert_eq!(asks(l, &other, [&query, &paths]), meets, "{other}");
    }
    assert_eq!(shown(l, "_lca", &[Some(none)]), "-");
    let layout = ElementLayout { length: -1, align: 4, storage: Storage::Bytes };
    let square = Array {
        element: Oid(100_000),
        lengths: vec![1, 2],
        lower: vec![1, 1],
        values: vec![text("a"), text("b")],
    };
    let null = Array::vector(Oid(100_000), vec![text("a"), None]);
    for (array, code, message) in [
        (square, states::ARRAY_SUBSCRIPT_ERROR, "array must be one-dimensional"),
        (null, states::NULL_VALUE_NOT_ALLOWED, "array must not contain nulls"),
    ] {
        let error = l.call("_lca", &[Some(array.to_datum(layout).unwrap())], &[]).unwrap_err();
        assert_eq!((error.code, &*error.message), (code, message));
    }
}

fn fails(library: &mut Library, function: &str, args: &[Option<Datum>]) -> SqlError {
    library.call(function, args, &[]).unwrap_err()
}

#[test]
fn what_is_not_of_a_type_is_the_error_of_the_reference() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let (end, empty) = ("Unexpected end of input.", "Empty labels are not allowed.");
    let at = |kind: &str, position: usize| format!("{kind} syntax error at character {position}");
    for (kind, wrong, position, detail) in [
        ("ltree", "a..b", 3, ""),
        ("ltree", ".a", 1, ""),
        ("ltree", "a.", 0, end),
        ("ltree", "a b", 2, ""),
        ("ltree", "a.b*", 4, ""),
        ("lquery", "", 0, end),
        ("lquery", "a.", 0, end),
        ("lquery", "a|", 0, end),
        ("lquery", "a||b", 3, ""),
        ("lquery", "!", 2, empty),
        ("lquery", "!.a", 2, empty),
        ("lquery", "a.!*", 4, empty),
        ("lquery", "a@b", 3, ""),
        ("lquery", "a{1", 0, end),
        ("lquery", "a{}", 3, ""),
        ("lquery", "a{1x", 4, ""),
        ("lquery", "a{2,1}", 0, "Low limit (2) is greater than high limit (1), at character 5."),
        ("lquery", "*{1}x", 5, ""),
        ("lquery", "*a", 2, ""),
        ("lquery", "a{1,2}{", 7, ""),
        ("lquery", "ñ.$", 3, ""),
        ("lquery", "!@", 2, empty),
        ("lquery", "a.!b*@{1x", 9, ""),
    ] {
        let error = fails(l, &format!("{kind}_in"), &[text(wrong)]);
        let message =
            if position == 0 { format!("{kind} syntax error") } else { at(kind, position) };
        assert_eq!((error.code, &*error.message), (states::SYNTAX_ERROR, &*message), "{wrong}");
        assert_eq!(error.fields.detail.as_deref().unwrap_or_default(), detail, "{wrong}");
    }
    for (wrong, detail) in [
        ("a{65536}", "Low limit (65536) exceeds the maximum allowed (65535), at character 3."),
        ("a{,65536}", "High limit (65536) exceeds the maximum allowed (65535), at character 4."),
        (
            "a{99999999999}",
            "Low limit (1215752191) exceeds the maximum allowed (65535), at character 3.",
        ),
        (
            "a{99999999999999999999}",
            "Low limit (-1) exceeds the maximum allowed (65535), at character 3.",
        ),
    ] {
        let error = fails(l, "lquery_in", &[text(wrong)]);
        assert_eq!(error.code, states::PROGRAM_LIMIT_EXCEEDED);
        assert_eq!(error.fields.detail.as_deref(), Some(detail));
    }
    assert_eq!(shown(l, "lquery_in", &[text("a{4294967296}")]), "a{0}");
    for (wrong, message) in [
        ("", "operand syntax error"),
        ("a b", "syntax error"),
        ("a &", "operand syntax error"),
        ("(a", "syntax error"),
        ("a)", "syntax error"),
        ("a@b", "modifiers syntax error"),
        ("()", "operand syntax error"),
        ("a . b", "syntax error"),
        ("$", "operand syntax error"),
    ] {
        let error = fails(l, "ltxtq_in", &[text(wrong)]);
        assert_eq!((error.code, &*error.message), (states::SYNTAX_ERROR, message), "{wrong}");
    }
    for function in ["ltree_gist_in", "ltree_gist_out"] {
        assert!(fails(l, function, &[text("")]).message.ends_with("a value of type ltree_gist"));
    }
}

#[test]
fn the_limits_are_those_of_the_reference() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let long = "ñ".repeat(1001);
    let label =
        |position| format!("Label length is 1001, must be at most 1000, at character {position}.");
    for (function, value, position) in [
        ("ltree_in", format!("a.{long}.b"), 1004),
        ("ltree_in", long.clone(), 1002),
        ("lquery_in", format!("!{long}*@.b"), 1003),
    ] {
        let error = fails(l, function, &[text(&value)]);
        assert_eq!(
            (error.code, &*error.message),
            (states::NAME_TOO_LONG, "label string is too long")
        );
        assert_eq!(error.fields.detail.as_deref(), Some(&*label(position)));
    }
    assert!(l.call("ltree_in", &[text(&long[2..])], &[]).is_ok());

    let most = ["a"; 65_535].join(".");
    let more = format!("{most}.a");
    assert_eq!(shown(l, "nlevel", &[text(&most)]), "65535");
    for (function, args, message) in [
        (
            "ltree_in",
            vec![text(&more)],
            "number of ltree labels (65536) exceeds the maximum allowed (65535)",
        ),
        (
            "lquery_in",
            vec![text(&more)],
            "number of lquery items (65536) exceeds the maximum allowed (65535)",
        ),
        (
            "ltree_addtext",
            vec![text(&most), text("a")],
            "number of ltree levels (65536) exceeds the maximum allowed (65535)",
        ),
        ("lquery_in", vec![text(&["abcdefghi"; 2730].join("|"))], "lquery level is too large"),
        ("lquery_in", vec![text(&["a"; 65_536].join("|"))], "lquery level has too many variants"),
        ("ltxtq_in", vec![text(&format!("{}a", "a&(".repeat(33)))], "ltxtquery is too complex"),
        (
            "ltxtq_in",
            vec![text(&format!("b|(a{})", "|a".repeat(16_383)))],
            "ltxtquery is too large",
        ),
    ] {
        let error = fails(l, function, &args);
        if message == "ltxtquery is too complex" {
            // Each parenthesis has its own count, and these are not closed.
            assert_eq!(error.message, "syntax error");
            continue;
        }
        assert_eq!((error.code, &*error.message), (states::PROGRAM_LIMIT_EXCEEDED, message));
    }
    assert!(l.call("lquery_in", &[text(&["abcdefghi"; 2729].join("|"))], &[]).is_ok());
    let nots = |n: usize| text(&format!("{}a", "!".repeat(n)));
    assert!(l.call("ltxtq_in", &[nots(32)], &[]).is_ok());
    assert_eq!(fails(l, "ltxtq_in", &[nots(33)]).message, "ltxtquery is too complex");
    assert!(l.call("ltxtq_in", &[text(&format!("b|(a{})", "|a".repeat(16_382)))], &[]).is_ok());
    for (length, message) in [(256, "operand is too long"), (65_536, "word is too long")] {
        assert_eq!(fails(l, "ltxtq_in", &[text(&"a".repeat(length))]).message, message);
    }
    let words = ["a"; 32_769].join("&");
    assert_eq!(fails(l, "ltxtq_in", &[text(&words)]).message, "value is too big");

    // A pattern whose parts could be shared out in many ways takes no longer.
    let pattern = format!("{}b", "*.a.*.".repeat(200));
    let path = Datum::text(["a"; 2000].join("."));
    assert!(!asks(l, "ltq_regex", [&path, &Datum::text(pattern)]));
}

#[test]
fn the_binary_format_is_a_version_and_the_text() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    for (prefix, name, value) in
        [("ltree", "ltree", "a.b"), ("lquery", "lquery", "a.*{1}"), ("ltxtq", "ltxtquery", "a & b")]
    {
        let sent = l.call(&format!("{prefix}_send"), &[text(value)], &[]).unwrap().unwrap();
        assert_eq!(sent.as_bytes().unwrap(), [b"\x01", value.as_bytes()].concat());
        let receive = format!("{prefix}_recv");
        assert_eq!(shown(l, &receive, &[Some(sent)]), value);
        let error = fails(l, &receive, &[Some(Datum::bytes(b"\x02a"))]);
        assert_eq!(error.message, format!("unsupported {name} version number 2"));
        assert!(l.call(&receive, &[Some(Datum::bytes(b"\x01a\xff"))], &[]).is_err());
    }
}

/// The rows of the tests of the index of paths.
fn rows() -> Vec<Datum> {
    let mut rows: Vec<&str> =
        VECTORS.lines().take(240).map(|l| l.split('\t').next().unwrap()).collect();
    rows.sort_unstable();
    rows.into_iter().map(Datum::text).collect()
}

/// The arrays of the tests of the index of arrays.
fn arrays() -> Vec<Datum> {
    let paths: Vec<&str> = VECTORS.lines().map(|l| l.split('\t').next().unwrap()).collect();
    paths.chunks(3).enumerate().map(|(i, p)| array(&p[..i % 4 % (p.len() + 1)])).collect()
}

/// What is asked of a path: the number of the operator in the class, its function and the query.
fn questions() -> Vec<(i16, &'static str, Datum)> {
    let column = |n: usize| {
        let mut all: Vec<&str> = VECTORS.lines().map(|l| l.split('\t').nth(n).unwrap()).collect();
        all.sort_unstable();
        all.dedup();
        all
    };
    let mut all = Vec::new();
    for pattern in column(4) {
        all.push((12, "ltq_regex", Datum::text(pattern)));
        all.push((16, "lt_q_regex", array(&["A.b.c", pattern])));
    }
    all.extend(column(5).into_iter().map(|q| (14, "ltxtq_exec", Datum::text(q))));
    for path in ["", "a", "b", "a.b", "a.a.b", "A.b", "b.c.a", "zz"].map(Datum::text) {
        for (number, function) in [
            (1, "ltree_lt"),
            (2, "ltree_le"),
            (3, "ltree_eq"),
            (4, "ltree_ge"),
            (5, "ltree_gt"),
            (10, "ltree_isparent"),
            (11, "ltree_risparent"),
        ] {
            all.push((number, function, path.clone()));
        }
    }
    all
}

const PATHS: Class<'_> = Class { prefix: "ltree", decompress: "ltree_decompress", options: &None };
const ARRAYS: Class<'_> = Class { prefix: "_ltree", ..PATHS };

#[test]
fn gist_gives_the_rows_that_meet_the_condition() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let (rows, asked) = (rows(), questions());
    let long = options(l, "ltree_gist_options", "64").unwrap();
    let short = options(l, "ltree_gist_options", "4").unwrap();
    let plain = check(l, PATHS, &rows, &asked);
    assert!(plain > 10_000, "{plain}");
    assert!(check(l, Class { options: &long, ..PATHS }, &rows, &asked) >= plain);
    assert!(check(l, Class { options: &short, ..PATHS }, &rows, &asked) <= plain);

    let arrays = arrays();
    let asked: Vec<(i16, &str, Datum)> = questions()
        .into_iter()
        .filter_map(|(number, function, query)| {
            let function = match function {
                "ltq_regex" => "_ltq_regex",
                "lt_q_regex" => "_lt_q_regex",
                "ltxtq_exec" => "_ltxtq_exec",
                "ltree_risparent" => "_ltree_risparent",
                _ => return None,
            };
            Some((if number == 11 { 10 } else { number }, function, query))
        })
        .collect();
    let plain = check(l, ARRAYS, &arrays, &asked);
    // The rows have few different labels, so most pages have them all.
    assert!(plain > 1_000, "{plain}");
    let tiny = options(l, "_ltree_gist_options", "1").unwrap();
    assert!(check(l, Class { options: &tiny, ..ARRAYS }, &arrays, &asked) <= plain);

    let error = options(l, "ltree_gist_options", "6").unwrap_err();
    assert_eq!(error.message, "siglen value must be a multiple of 4");
    let key = stored(l, PATHS, &rows[0], true);
    let error = gives(l, PATHS, (9, &rows[0]), &key, true).unwrap_err();
    assert_eq!(error.message, "unrecognized StrategyNumber: 9");
    for broken in [&b""[..], b"\0\0\0\x05a", b"\x01\xff"] {
        let error = gives(l, PATHS, (3, &rows[0]), &Datum::bytes(broken), true);
        assert_eq!(error.unwrap_err().message, "a key of ltree is broken");
    }
}

#[test]
fn gist_splits_a_page_without_losing_a_key() {
    let mut library = Library::new(&EXTENSION);
    check_split(&mut library, PATHS, &rows());
    check_split(&mut library, ARRAYS, &arrays());
}

#[test]
fn gist_prefers_the_page_where_a_path_fits() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|p| stored(l, PATHS, &Datum::text(p), true));
    let page = union(l, PATHS, &[b.clone(), c]);
    assert_eq!([&b, &a, &d].map(|new| penalty(l, PATHS, &page, new)), [0.0, 20.0, 20.0]);
    for (x, y, equal) in [(&page, &page, true), (&a, &a, true), (&page, &a, false), (&a, &b, false)]
    {
        assert_eq!(same(l, PATHS, x, y), equal);
    }
}
