//! `intarray` against what the reference answers (`vectors/intarray.sql`), and its classes of operators against its own
//! operators: an index never leaves out a row that meets the condition, and is right when it says it is sure.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::{INT4ARRAYOID, INT4OID};
use teseladb_rel_core::index_support::{
    Extra, GinConsistent, GinQuery, GinSearchMode, GistConsistent, GistEntry, GistPenalty,
    GistSame, GistSplit, GistUnion, OpclassOptions, PLACEHOLDER, Ternary,
};
use teseladb_rel_core::{Datum, Oid, SqlResult, states};
use teseladb_rel_ext::intarray::EXTENSION;
use teseladb_rel_ext::intarray::estimate::{Commonest, DEFAULT, selectivity};
use teseladb_rel_ext::intarray::query::Query;

use crate::common::{Library, int, text};

const VECTORS: &str = include_str!("vectors/intarray.tsv");

fn array(library: &mut Library, text: &str) -> Datum {
    let ints: Vec<i32> = numbers(text);
    of(library, &ints)
}

fn numbers(text: &str) -> Vec<i32> {
    let inside = text.trim_matches(['{', '}']);
    inside.split(',').filter(|i| !i.is_empty()).map(|i| i.parse().unwrap()).collect()
}

fn of(library: &mut Library, ints: &[i32]) -> Datum {
    let layout = library.kit.session.type_info(INT4OID).unwrap().layout;
    let values = ints.iter().map(|i| Some((*i).into())).collect();
    Array::vector(INT4OID, values).to_datum(layout).unwrap()
}

fn apart(library: &mut Library, value: &Datum) -> Array {
    let layout = library.kit.session.type_info(INT4OID).unwrap().layout;
    Array::from_datum(value, layout).unwrap()
}

fn elements(library: &mut Library, value: &Datum) -> Vec<i32> {
    apart(library, value).values.iter().map(|v| v.as_ref().unwrap().as_i32().unwrap()).collect()
}

fn query(text: &str) -> Datum {
    Query::parse(text).unwrap().to_datum()
}

#[test]
fn every_array_gives_what_the_reference_answers() {
    let mut library = Library::new(&EXTENSION);
    assert_eq!(VECTORS.lines().count(), 900);
    for line in VECTORS.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let l = &mut library;
        let (a, b) = (Some(array(l, f[0])), Some(array(l, f[1])));
        let (x, y) = (int(f[2].parse().unwrap()), int(f[3].parse().unwrap()));
        let q = l.call("bqarr_in", &[text(f[4])], &[]).unwrap();
        let shown = l.call("bqarr_out", std::slice::from_ref(&q), &[]).unwrap().unwrap();
        assert_eq!(shown.as_str().unwrap(), f[4]);
        let two = [a.clone(), b];
        for (name, args, expected) in [
            ("boolop", &[a.clone(), q.clone()], f[5]),
            ("rboolop", &[q, a.clone()], f[6]),
            ("_int_contains", &two, f[7]),
            ("_int_contained", &two, f[8]),
            ("_int_overlap", &two, f[9]),
            ("_int_same", &two, f[10]),
            ("_int_different", &two, f[11]),
        ] {
            let value = l.call(name, args, &[]).unwrap().unwrap().as_bool().unwrap();
            assert_eq!(value, expected == "1", "{name}: {line}");
        }
        for (name, args, expected) in
            [("icount", vec![a.clone()], f[19]), ("idx", vec![a.clone(), x.clone()], f[25])]
        {
            assert_eq!(l.text(name, &args, &[]), expected, "{name}: {line}");
        }
        let one = |b: &Option<Datum>| vec![a.clone(), b.clone()];
        for (name, args, expected) in [
            ("_int_union", two.to_vec(), f[12]),
            ("_int_inter", two.to_vec(), f[13]),
            ("intset_subtract", two.to_vec(), f[14]),
            ("intarray_push_array", two.to_vec(), f[15]),
            ("intarray_push_elem", one(&x), f[16]),
            ("intarray_del_elem", one(&x), f[17]),
            ("intset_union_elem", one(&x), f[18]),
            ("sort", vec![a.clone()], f[20]),
            ("sort", one(&text("dEsC")), f[21]),
            ("sort_asc", vec![a.clone()], f[22]),
            ("sort_desc", vec![a.clone()], f[23]),
            ("uniq", vec![a.clone()], f[24]),
            ("subarray", one(&x), f[26]),
            ("subarray", vec![a.clone(), x.clone(), y], f[27]),
            ("intset", vec![x.clone()], f[28]),
        ] {
            let value = l.call(name, &args, &[]).unwrap().unwrap();
            assert_eq!(elements(l, &value), numbers(expected), "{name}: {line}");
        }
    }
}

#[test]
fn the_bounds_stay_where_the_reference_leaves_them() {
    let mut library = Library::new(&EXTENSION);
    let layout = library.kit.session.type_info(INT4OID).unwrap().layout;
    let mut given = |name: &str,
                     lengths: &[i32],
                     lower: &[i32],
                     ints: &[i32],
                     more: &[Option<Datum>]| {
        let values = ints.iter().map(|i| Some((*i).into())).collect();
        let array =
            Array { element: INT4OID, lengths: lengths.to_vec(), lower: lower.to_vec(), values };
        let args = [&[Some(array.to_datum(layout).unwrap())], more].concat();
        let value = library.call(name, &args, &[]).unwrap().unwrap();
        let array = apart(&mut library, &value);
        (array.lengths, array.lower)
    };
    assert_eq!(given("uniq", &[5], &[3], &[1, 1, 2, 2, 3], &[]), (vec![3], vec![3]));
    assert_eq!(given("sort", &[2], &[3], &[2, 1], &[]), (vec![2], vec![3]));
    let square = [1, 2, 2, 3];
    let del = "intarray_del_elem";
    assert_eq!(given(del, &[2, 2], &[1, 1], &square, &[int(1)]), (vec![3, 1], vec![1, 1]));
    assert_eq!(given(del, &[2, 2], &[2, 4], &square, &[int(9)]), (vec![2, 2], vec![2, 4]));
    assert_eq!(given("uniq", &[2, 2], &[1, 1], &[1; 4], &[]), (vec![1, 1], vec![1, 1]));
}

#[test]
fn a_query_that_is_not_one_is_an_error() {
    let mut library = Library::new(&EXTENSION);
    for wrong in
        ["", "1&", "1 2", "(1", "1)", "-", "2147483648", "0000000000000001", "()", "&1", "1!", "a"]
    {
        let error = library.call("bqarr_in", &[text(wrong)], &[]).unwrap_err();
        assert_eq!(
            (error.code, &*error.message),
            (states::SYNTAX_ERROR, "syntax error"),
            "{wrong}"
        );
    }
    assert_eq!(Query::parse("000000000000001").unwrap().to_string(), "1");
    let nots = |n: usize| Query::parse(&format!("{}1", "!".repeat(n)));
    assert!(nots(16).unwrap().to_string().ends_with("!( !1 ) ) ) ) ) ) ) ) ) ) ) ) ) ) )"));
    assert_eq!(nots(17).unwrap_err().message, "statement too complex");
    let right = |n: usize| Query::parse(&format!("1|(1{})", "|1".repeat(n)));
    assert!(right(16_383).is_ok());
    assert_eq!(right(16_384).unwrap_err().message, "query_int expression is too complex");
    // A long one costs no stack.
    let long = Query::parse(&format!("{}2{}", "(".repeat(100_000), "&2)".repeat(100_000))).unwrap();
    assert!(long.matches(|v| v == 2, true).unwrap());
    assert_eq!(Query::parse(&long.to_string()).unwrap(), long);
    for broken in [&[2, 0, 0][..], &[9, 0, 0, 0, 1, 0, 0, 0], &[3, 0, 255, 255, 33, 0, 0, 0]] {
        let args = [Some(Datum::text("")), Some(Datum::bytes(broken))];
        let error = library.call("boolop", &[Some(of_none()), args[1].clone()], &[]).unwrap_err();
        assert_eq!(error.message, "a query_int is broken");
    }
}

/// An empty array.
fn of_none() -> Datum {
    of(&mut Library::new(&EXTENSION), &[])
}

#[test]
fn the_arguments_out_of_range_are_errors() {
    let mut library = Library::new(&EXTENSION);
    let layout = library.kit.session.type_info(INT4OID).unwrap().layout;
    let null = Array::vector(INT4OID, vec![Some(1.into()), None]).to_datum(layout).unwrap();
    let null = Some(null);
    assert_eq!(library.text("icount", std::slice::from_ref(&null), &[]), "2");
    for (name, args) in [
        ("uniq", vec![null.clone()]),
        ("idx", vec![null.clone(), int(1)]),
        ("_int_union", vec![null.clone(), null.clone()]),
    ] {
        let error = library.call(name, &args, &[]).unwrap_err();
        assert_eq!(error.code, states::NULL_VALUE_NOT_ALLOWED);
        assert_eq!(error.message, "array must not contain nulls");
    }
    let pair = of(&mut library, &[2, 1]);
    let error = library.call("sort", &[Some(pair), text("up")], &[]).unwrap_err();
    assert_eq!(error.message, "second parameter must be \"ASC\" or \"DESC\"");
    for (name, message) in [
        ("querytree", "querytree is no longer implemented"),
        ("_intbig_in", "cannot accept a value of type intbig_gkey"),
        ("_intbig_out", "cannot display a value of type intbig_gkey"),
    ] {
        assert_eq!(library.call(name, &[text("1")], &[]).unwrap_err().message, message);
    }
}

#[test]
fn the_part_of_the_rows_comes_from_the_commonest_elements() {
    let common = Commonest { values: &[1, 5], frequencies: &[0.5, 0.25], least: 0.25 };
    let part = |text: &str, common| selectivity(&Query::parse(text).unwrap(), common).unwrap();
    assert_eq!(part("1", None), DEFAULT);
    assert_eq!(part("1", Some(common)), 0.5);
    assert_eq!(part("7", Some(common)), DEFAULT);
    assert_eq!(part("7", Some(Commonest { least: 0.002, ..common })), f64::from(0.001_f32));
    assert_eq!(part("1&5", Some(common)), 0.125);
    assert_eq!(part("1|5", Some(common)), 0.625);
    assert_eq!(part("!5", Some(common)), 0.75);
}

/// The rows of the tests of the indexes.
fn rows(library: &mut Library) -> Vec<Datum> {
    VECTORS.lines().take(200).map(|l| array(library, l.split('\t').next().unwrap())).collect()
}

/// What is asked of them: the number of the operator in its class, its function, which has the row first, and the query.
fn questions(library: &mut Library) -> Vec<(i16, &'static str, Datum)> {
    let mut all = Vec::new();
    for ints in [&[][..], &[1], &[3, 1], &[2, 2, 5], &[0, 4, 7, 9]] {
        let array = of(library, ints);
        for (number, function) in [
            (3, "_int_overlap"),
            (6, "_int_same"),
            (7, "_int_contains"),
            (13, "_int_contains"),
            (8, "_int_contained"),
            (14, "_int_contained"),
        ] {
            all.push((number, function, array.clone()));
        }
    }
    for text in ["1", "!1", "1&2", "(1|2)&!(3|4)", "!(!5|6)&7", "!3|!4"] {
        all.push((20, "boolop", query(text)));
    }
    all
}

fn meets(library: &mut Library, function: &str, row: &Datum, query: &Datum) -> bool {
    let args = [Some(row.clone()), Some(query.clone())];
    library.call(function, &args, &[]).unwrap().unwrap().as_bool().unwrap()
}

fn support<T: 'static>(
    library: &mut Library,
    name: &str,
    args: &[Option<Datum>],
    options: &Extra,
    data: T,
) -> SqlResult<(Option<Datum>, T)> {
    library.support(name, args, Oid::INVALID, options, data)
}

#[test]
fn gin_gives_the_rows_that_meet_the_condition() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let rows = rows(l);
    for (number, function, query) in questions(l) {
        let args = [Some(query.clone()), Some(PLACEHOLDER), Some(number.into())];
        let asked =
            support(l, "ginint4_queryextract", &args, &None, GinQuery::default()).unwrap().1;
        for row in &rows {
            let ints = elements(l, row);
            let has = |k: &Option<Datum>| ints.contains(&k.as_ref().unwrap().as_i32().unwrap());
            let check: Vec<Ternary> = asked
                .keys
                .iter()
                .map(|k| if has(k) { Ternary::True } else { Ternary::False })
                .collect();
            let reached = check.contains(&Ternary::True)
                || asked.search_mode == GinSearchMode::All
                || asked.search_mode == GinSearchMode::IncludeEmpty && ints.is_empty();
            let meets = meets(l, function, row, &query);
            if !reached {
                assert!(!meets, "{number} {query:?} {row:?}");
                continue;
            }
            let args = [
                Some(PLACEHOLDER),
                Some(number.into()),
                Some(query.clone()),
                Some((check.len() as i32).into()),
            ];
            let data =
                GinConsistent { check, keys: asked.keys.clone(), ..GinConsistent::default() };
            let (gives, data) = support(l, "ginint4_consistent", &args, &None, data).unwrap();
            let gives = gives.unwrap().as_bool().unwrap();
            assert!(
                if data.recheck { gives || !meets } else { gives == meets },
                "{number} {row:?}"
            );
        }
    }
    let args = [Some(of(l, &[1])), Some(PLACEHOLDER), Some(1_i16.into())];
    let error = support(l, "ginint4_queryextract", &args, &None, GinQuery::default());
    let message = "ginint4_queryextract: unknown strategy number: 1";
    assert_eq!(error.err().unwrap().message, message);
    let args = [Some(PLACEHOLDER), Some(1_i16.into()), Some(PLACEHOLDER), int(0)];
    let error = support(l, "ginint4_consistent", &args, &None, GinConsistent::default());
    let message = "ginint4_consistent: unknown strategy number: 1";
    assert_eq!(error.err().unwrap().message, message);
}

/// The prefix of the functions of a class for GiST and its options.
type Class<'a> = (&'a str, &'a Extra);

fn options(library: &mut Library, class: &str, name: &str, value: &str) -> SqlResult<Extra> {
    let data = OpclassOptions { given: vec![(name.to_owned(), value.to_owned())], made: None };
    let args = [Some(PLACEHOLDER)];
    support(library, &format!("{class}_options"), &args, &None, data).map(|r| r.1.made)
}

/// The key as the index has it after writing it and reading it.
fn stored(
    library: &mut Library,
    (class, options): Class<'_>,
    key: &Datum,
    leaf: bool,
) -> SqlResult<Datum> {
    let args = [Some(PLACEHOLDER)];
    let entry = GistEntry { key: key.clone(), leaf };
    let entry = support(library, &format!("{class}_compress"), &args, options, entry)?.1;
    let entry = GistEntry { leaf: false, ..entry };
    Ok(support(library, &format!("{class}_decompress"), &args, options, entry)?.1.key)
}

fn union(library: &mut Library, (class, options): Class<'_>, entries: &[Datum]) -> Datum {
    let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
    let data = GistUnion { entries: entries.to_vec() };
    let name = format!("{class}_union");
    let key = support(library, &name, &args, options, data).unwrap().0.unwrap();
    stored(library, (class, options), &key, false).unwrap()
}

#[test]
fn gist_gives_the_rows_that_meet_the_condition() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let rows = rows(l);
    let small = options(l, "g_int", "numranges", "8").unwrap();
    let short = options(l, "g_intbig", "siglen", "1").unwrap();
    for class in [("g_int", &None), ("g_int", &small), ("g_intbig", &None), ("g_intbig", &short)] {
        let keys: Vec<Datum> = rows.iter().map(|r| stored(l, class, r, true).unwrap()).collect();
        let pages: Vec<Datum> = keys.chunks(4).map(|k| union(l, class, k)).collect();
        let mut left_out = 0;
        for (number, function, query) in questions(l) {
            for (i, row) in rows.iter().enumerate() {
                let mut gives = |key: &Datum, leaf: bool| {
                    let args = [
                        Some(PLACEHOLDER),
                        Some(query.clone()),
                        Some(number.into()),
                        Some(INT4ARRAYOID.into()),
                        Some(PLACEHOLDER),
                    ];
                    let data = GistConsistent { key: key.clone(), leaf, recheck: true };
                    let name = format!("{}_consistent", class.0);
                    let (value, data) = support(l, &name, &args, class.1, data).unwrap();
                    (value.unwrap().as_bool().unwrap(), data.recheck)
                };
                let (of_row, recheck) = gives(&keys[i], true);
                let above = gives(&pages[i / 4], false).0;
                let meets = meets(l, function, row, &query);
                assert!(above || !of_row, "{class:?} {number} {query:?} {row:?}", class = class.0);
                assert!(
                    if recheck { of_row || !meets } else { of_row == meets },
                    "{} {number} {query:?} {row:?}",
                    class.0
                );
                left_out += usize::from(!above);
            }
        }
        assert!(left_out > 500, "{}: {left_out}", class.0);
    }
}

#[test]
fn gist_splits_a_page_without_losing_a_key() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let rows = rows(l);
    for class in [("g_int", &None), ("g_intbig", &None)] {
        let keys: Vec<Datum> = rows.iter().map(|r| stored(l, class, r, true).unwrap()).collect();
        for entries in [&keys[..], &keys[..2], &vec![keys[4].clone(); 9]] {
            let data = GistSplit { entries: entries.to_vec(), ..GistSplit::default() };
            let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
            let name = format!("{}_picksplit", class.0);
            let split = support(l, &name, &args, class.1, data).unwrap().1;
            let mut all = [&split.left[..], &split.right[..]].concat();
            all.sort_unstable();
            assert_eq!(all, (0..entries.len()).collect::<Vec<_>>());
            for (side, key) in [(&split.left, split.left_key), (&split.right, split.right_key)] {
                let members: Vec<Datum> = side.iter().map(|i| entries[*i].clone()).collect();
                assert_eq!(union(l, class, &members), key.unwrap());
            }
        }
    }
}

#[test]
fn gist_prefers_the_page_that_has_the_elements() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let (page, inside, outside) = (of(l, &[1, 2, 3]), of(l, &[2, 3]), of(l, &[3, 8, 9]));
    for class in [("g_int", &None), ("g_intbig", &None)] {
        let [page, inside, outside] =
            [&page, &inside, &outside].map(|k| stored(l, class, k, true).unwrap());
        let mut penalty = |new: &Datum| {
            let data = GistPenalty { original: page.clone(), new: new.clone(), penalty: -1.0 };
            let args = [Some(PLACEHOLDER), Some(PLACEHOLDER), Some(PLACEHOLDER)];
            let name = format!("{}_penalty", class.0);
            support(l, &name, &args, class.1, data).unwrap().1.penalty
        };
        // That of the signatures is a distance, and the page has a bit that the row has not.
        let inside =
            if class.0 == "g_int" { (penalty(&inside), 0.0) } else { (penalty(&inside), 1.0) };
        assert_eq!(inside.0, inside.1);
        assert!(penalty(&outside) >= 2.0);
        assert_eq!(penalty(&page), 0.0);
        let mut same = |a: &Datum, b: &Datum| {
            let args = [Some(a.clone()), Some(b.clone()), Some(PLACEHOLDER)];
            let name = format!("{}_same", class.0);
            support(l, &name, &args, class.1, GistSame::default()).unwrap().1.same
        };
        assert!(same(&page, &page) && !same(&page, &outside));
    }
}

#[test]
fn gist_does_not_take_what_does_not_fit() {
    let mut library = Library::new(&EXTENSION);
    let l = &mut library;
    let class = ("g_int", &None);
    let many = of(l, &(0..200).collect::<Vec<_>>());
    let error = stored(l, class, &many, true).unwrap_err();
    assert_eq!(error.code, states::PROGRAM_LIMIT_EXCEEDED);
    assert_eq!(
        error.message,
        "input array is too big (199 maximum allowed, 200 current), use gist__intbig_ops opclass instead"
    );
    let sparse = of(l, &(0..200).map(|i| i * 10_000_000 - 1_000_000_000).collect::<Vec<_>>());
    assert_eq!(
        stored(l, class, &sparse, false).unwrap_err().message,
        "data is too sparse, recreate index using gist__intbig_ops opclass instead"
    );
    // The key of a page that is made ranges has all it had.
    let spread: Vec<i32> = (0..400).map(|i| i * i % 1009).collect();
    let key = of(l, &spread);
    let key = union(l, class, &[key]);
    let back = elements(l, &key);
    assert!(spread.iter().all(|i| back.binary_search(i).is_ok()) && back.is_sorted());
    for (class, name, value, message) in [
        ("g_int", "numranges", "253", "value 253 out of bounds for option \"numranges\""),
        ("g_intbig", "siglen", "2025", "value 2025 out of bounds for option \"siglen\""),
    ] {
        assert_eq!(options(l, class, name, value).err().unwrap().message, message);
    }
}
