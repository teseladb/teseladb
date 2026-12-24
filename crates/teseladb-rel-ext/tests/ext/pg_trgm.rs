//! `pg_trgm` against what the reference answers (`vectors/pg_trgm.sql`), and its classes of operators against its own
//! operators: an index never leaves out a row that meets the condition.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::index_support::{
    Extra, GinConsistent, GinQuery, GinSearchMode, GinValue, GistConsistent, GistEntry,
    GistPenalty, GistSame, GistSplit, GistUnion, OpclassOptions, PLACEHOLDER, Ternary,
};
use teseladb_rel_core::{Datum, SqlResult, functions};
use teseladb_rel_ext::pg_trgm::EXTENSION;

use crate::common::{Library, text};

const VECTORS: &str = include_str!("vectors/pg_trgm.tsv");

fn fields(line: &str) -> Vec<&str> {
    line.split('\t').collect()
}

#[test]
fn every_text_gives_what_the_reference_answers() {
    let mut library = Library::new(&EXTENSION);
    assert_eq!(VECTORS.lines().count(), 1500);
    let layout = library.kit.session.type_info(TEXTOID).unwrap().layout;
    for line in VECTORS.lines() {
        let fields = fields(line);
        let args = [text(fields[0]), text(fields[1])];
        let shown = library.call("show_trgm", &args[..1], &[]).unwrap().unwrap();
        let shown: Vec<String> = Array::from_datum(&shown, layout)
            .unwrap()
            .values
            .iter()
            .map(|v| v.as_ref().unwrap().as_str().unwrap().to_owned())
            .map(|v| if v.contains(' ') { format!("\"{v}\"") } else { v })
            .collect();
        assert_eq!(format!("{{{}}}", shown.join(",")), fields[2], "{line}");
        for (name, expected) in [
            ("similarity", fields[3]),
            ("similarity_dist", fields[4]),
            ("word_similarity", fields[6]),
            ("word_similarity_dist_op", fields[9]),
            ("word_similarity_dist_commutator_op", fields[10]),
            ("strict_word_similarity", fields[11]),
            ("strict_word_similarity_dist_op", fields[14]),
            ("strict_word_similarity_dist_commutator_op", fields[15]),
        ] {
            let value = library.call(name, &args, &[]).unwrap().unwrap().as_f32().unwrap();
            assert_eq!(value, expected.parse::<f32>().unwrap(), "{name}: {line}");
        }
        for (name, expected) in [
            ("similarity_op", fields[5]),
            ("word_similarity_op", fields[7]),
            ("word_similarity_commutator_op", fields[8]),
            ("strict_word_similarity_op", fields[12]),
            ("strict_word_similarity_commutator_op", fields[13]),
        ] {
            let value = library.call(name, &args, &[]).unwrap().unwrap().as_bool().unwrap();
            assert_eq!(value, expected == "1", "{name}: {line}");
        }
    }
}

#[test]
fn the_variables_change_what_is_alike() {
    let mut library = Library::new(&EXTENSION);
    let args = [text("word"), text("words")];
    let alike = |library: &mut Library| {
        library.call("similarity_op", &args, &[]).unwrap().unwrap().as_bool().unwrap()
    };
    assert!(alike(&mut library));
    library.kit.session.guc.set("pg_trgm.similarity_threshold", "0.9");
    assert!(!alike(&mut library));
    let limit = library.call("show_limit", &[], &[]).unwrap();
    assert_eq!(limit, Some(0.9_f32.into()));
}

/// The rows of the tests of the indexes, and what is asked of them: the number of the operator in its class and its
/// function, whose arguments are the row and the query, or the other way round.
fn rows() -> Vec<Datum> {
    VECTORS.lines().take(300).map(|l| Datum::text(fields(l)[0])).collect()
}

const ALIKE: [(i16, &str); 3] = [
    (1, "similarity_op"),
    (7, "word_similarity_commutator_op"),
    (9, "strict_word_similarity_commutator_op"),
];

fn meets(library: &mut Library, function: &str, row: &Datum, query: &Datum) -> bool {
    let args = [Some(row.clone()), Some(query.clone())];
    library.call(function, &args, &[]).unwrap().unwrap().as_bool().unwrap()
}

/// Calls a support function with a struct and gives its result and the struct after it.
fn support<T: 'static>(
    library: &mut Library,
    name: &str,
    args: &[Option<Datum>],
    options: &Extra,
    data: T,
) -> SqlResult<(Option<Datum>, T)> {
    library.support(name, args, DEFAULT_COLLATION_OID, options, data)
}

fn gin_query(library: &mut Library, query: &Datum, number: i16) -> GinQuery {
    let args = [Some(query.clone()), Some(PLACEHOLDER), Some(number.into())];
    support(library, "gin_extract_query_trgm", &args, &None, GinQuery::default()).unwrap().1
}

/// Whether GIN would give the row, asking both functions, which have to agree.
fn gin_gives(library: &mut Library, row: &Datum, query: &GinQuery, number: i16) -> bool {
    let args = [Some(row.clone())];
    let value =
        support(library, "gin_extract_value_trgm", &args, &None, GinValue::default()).unwrap().1;
    if query.search_mode == GinSearchMode::All {
        return true;
    }
    let has = |k| if value.keys.contains(k) { Ternary::True } else { Ternary::False };
    let data = GinConsistent {
        check: query.keys.iter().map(has).collect(),
        keys: query.keys.clone(),
        extra: query.extra.clone(),
        ..GinConsistent::default()
    };
    let count = Some((query.keys.len() as i32).into());
    let args = [Some(PLACEHOLDER), Some(number.into()), Some(PLACEHOLDER), count];
    let (given, after) =
        support(library, "gin_trgm_consistent", &args, &None, data.clone()).unwrap();
    let given = given.unwrap().as_bool().unwrap();
    assert!(after.recheck);
    let after = support(library, "gin_trgm_triconsistent", &args, &None, data).unwrap().1;
    assert_eq!(after.answer, if given { Ternary::Maybe } else { Ternary::False });
    given
}

#[test]
fn gin_gives_every_row_that_is_alike() {
    let mut library = Library::new(&EXTENSION);
    let rows = rows();
    let mut left_out = 0;
    for (number, function) in ALIKE {
        for query in rows.iter().step_by(7) {
            let keys = gin_query(&mut library, query, number);
            for row in &rows {
                let gives = gin_gives(&mut library, row, &keys, number);
                assert!(gives || !meets(&mut library, function, row, query), "{row:?} {query:?}");
                left_out += usize::from(!gives);
            }
        }
    }
    assert!(left_out > 10_000, "{left_out}");
}

#[test]
fn gin_looks_for_patterns_and_expressions() {
    let mut library = Library::new(&EXTENSION);
    let rows: Vec<Datum> = ["xabcdx", "ABCD", "abc", "", "bcd abc"].map(Datum::text).to_vec();
    let given = |library: &mut Library, pattern: &str, number: i16| -> Vec<bool> {
        let query = gin_query(library, &Datum::text(pattern), number);
        rows.iter().map(|r| gin_gives(library, r, &query, number)).collect()
    };
    for number in [3, 4] {
        assert_eq!(given(&mut library, "%abcd%", number), [true, true, false, false, true]);
        assert_eq!(given(&mut library, "%a%", number), [true; 5]);
    }
    assert_eq!(given(&mut library, "abc", 11), [false, false, true, false, true]);
    for number in [5, 6] {
        assert_eq!(given(&mut library, "abcd", number), [true, true, false, false, true]);
    }
    let args = [text("a"), Some(PLACEHOLDER), Some(2_i16.into())];
    let error = support(&mut library, "gin_extract_query_trgm", &args, &None, GinQuery::default());
    assert_eq!(error.err().unwrap().message, "unrecognized strategy number: 2");
}

fn compress(library: &mut Library, key: &Datum, leaf: bool) -> Datum {
    let entry = GistEntry { key: key.clone(), leaf };
    let args = [Some(PLACEHOLDER)];
    support(library, "gtrgm_compress", &args, &None, entry).unwrap().1.key
}

fn union(library: &mut Library, entries: Vec<Datum>, options: &Extra) -> Datum {
    let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
    support(library, "gtrgm_union", &args, options, GistUnion { entries }).unwrap().0.unwrap()
}

fn gist(
    library: &mut Library,
    name: &str,
    (key, leaf): (&Datum, bool),
    query: &Datum,
    number: i16,
) -> SqlResult<(Datum, bool)> {
    let args = [
        Some(PLACEHOLDER),
        Some(query.clone()),
        Some(number.into()),
        Some(TEXTOID.into()),
        Some(PLACEHOLDER),
    ];
    let data = GistConsistent { key: key.clone(), leaf, recheck: true };
    let (value, data) = support(library, name, &args, &None, data)?;
    Ok((value.unwrap(), data.recheck))
}

#[test]
fn gist_gives_every_row_that_is_alike_and_no_distance_too_long() {
    let mut library = Library::new(&EXTENSION);
    let rows = rows();
    let keys: Vec<Datum> = rows.iter().map(|r| compress(&mut library, r, true)).collect();
    let pages: Vec<Datum> =
        keys.chunks(4).map(|c| union(&mut library, c.to_vec(), &None)).collect();
    let top = union(&mut library, pages.clone(), &None);
    let distances = [
        (2, "similarity_dist"),
        (8, "word_similarity_dist_commutator_op"),
        (10, "strict_word_similarity_dist_commutator_op"),
    ];
    let mut left_out = 0;
    for query in rows.iter().step_by(11) {
        for (i, row) in rows.iter().enumerate() {
            for (number, function) in ALIKE {
                let mut gives = |key: (&Datum, bool)| {
                    let (value, recheck) =
                        gist(&mut library, "gtrgm_consistent", key, query, number).unwrap();
                    (value.as_bool().unwrap(), recheck)
                };
                let (of_row, recheck) = gives((&keys[i], true));
                let above = gives((&pages[i / 4], false)).0 && gives((&top, false)).0;
                assert_eq!(recheck, number != 1);
                assert!(above || !of_row, "a page leaves out {row:?} for {query:?}");
                let meets = meets(&mut library, function, row, query);
                assert!(
                    if recheck { of_row || !meets } else { of_row == meets },
                    "{row:?} {query:?}"
                );
                left_out += usize::from(!above);
            }
            for (number, function) in distances {
                let mut far = |key: (&Datum, bool)| {
                    gist(&mut library, "gtrgm_distance", key, query, number)
                        .unwrap()
                        .0
                        .as_f64()
                        .unwrap()
                };
                let (of_row, above) = (far((&keys[i], true)), far((&pages[i / 4], false)));
                let args = [Some(row.clone()), Some(query.clone())];
                let real = library.call(function, &args, &[]).unwrap().unwrap().as_f32().unwrap();
                assert!(
                    above <= of_row + 1e-6 && of_row as f32 <= real + 1e-6,
                    "{row:?} {query:?}"
                );
            }
        }
    }
    assert!(left_out > 1000, "{left_out}");
}

#[test]
fn gist_looks_for_patterns_and_expressions() {
    let mut library = Library::new(&EXTENSION);
    let [row, other] = ["xabcdx", "zzz"].map(|r| compress(&mut library, &Datum::text(r), true));
    let [page, other_page] = [&row, &other].map(|k| union(&mut library, vec![k.clone()], &None));
    let all = Datum::bytes([6]);
    for (query, number) in [("%abcd%", 3), ("%ABCD%", 4), ("abcd", 5), ("abcd", 6), ("xabcdx", 11)]
    {
        for (key, leaf, expected) in [
            (&row, true, true),
            (&other, true, false),
            (&page, false, true),
            (&other_page, false, false),
            (&all, false, true),
        ] {
            let query = Datum::text(query);
            let given = gist(&mut library, "gtrgm_consistent", (key, leaf), &query, number);
            assert_eq!(given.unwrap(), (expected.into(), true), "{query:?} {number}");
        }
    }
    let far = gist(&mut library, "gtrgm_distance", (&all, false), &Datum::text("a"), 2).unwrap();
    assert_eq!(far, (0.0_f64.into(), false));
    for (name, number) in [("gtrgm_consistent", 2), ("gtrgm_distance", 1), ("gtrgm_distance", 12)] {
        let error = gist(&mut library, name, (&row, true), &Datum::text("a"), number);
        let message = format!("unrecognized strategy number: {number}");
        assert_eq!(error.unwrap_err().message, message);
    }
}

#[test]
fn gist_splits_a_page_without_losing_a_key() {
    let mut library = Library::new(&EXTENSION);
    let keys: Vec<Datum> = rows().iter().map(|r| compress(&mut library, r, true)).collect();
    let mut pages: Vec<Datum> =
        keys.chunks(5).map(|c| union(&mut library, c.to_vec(), &None)).collect();
    pages.push(Datum::bytes([6]));
    for entries in [&keys[..60], &pages[..], &keys[..2]] {
        let data = GistSplit { entries: entries.to_vec(), ..GistSplit::default() };
        let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
        let split = support(&mut library, "gtrgm_picksplit", &args, &None, data).unwrap().1;
        let mut all = [&split.left[..], &split.right[..]].concat();
        all.sort_unstable();
        assert_eq!(all, (0..entries.len()).collect::<Vec<_>>());
        assert!(!split.left.is_empty() && !split.right.is_empty());
        for (side, key) in [(&split.left, split.left_key), (&split.right, split.right_key)] {
            let mut with = vec![key.clone().unwrap()];
            with.extend(side.iter().map(|i| entries[*i].clone()));
            let whole = union(&mut library, with, &None);
            // The key of the side has the bits of all its entries already.
            let [whole, key] = [whole, key.unwrap()].map(|k| compress(&mut library, &k, false));
            assert_eq!(whole.as_bytes().unwrap().len(), key.as_bytes().unwrap().len());
        }
    }
}

#[test]
fn gist_prefers_the_page_that_has_the_trigrams() {
    let mut library = Library::new(&EXTENSION);
    let [a, b] = ["words", "日本語"].map(|r| compress(&mut library, &Datum::text(r), true));
    let page = union(&mut library, vec![a.clone()], &None);
    let all = Datum::bytes([6]);
    let mut penalty = |original: &Datum, new: &Datum| {
        let data = GistPenalty { original: original.clone(), new: new.clone(), penalty: 0.0 };
        let args = [Some(PLACEHOLDER), Some(PLACEHOLDER), Some(PLACEHOLDER)];
        support(&mut library, "gtrgm_penalty", &args, &None, data).unwrap().1.penalty
    };
    let (same, other, full) = (penalty(&page, &a), penalty(&page, &b), penalty(&all, &a));
    assert!(same < other && (0.0..1.0).contains(&full), "{same} {other} {full}");
    assert_eq!((penalty(&page, &page), penalty(&all, &all)), (0.0, 0.0));
    let mut same = |a: &Datum, b: &Datum| {
        let args = [Some(a.clone()), Some(b.clone()), Some(PLACEHOLDER)];
        support(&mut library, "gtrgm_same", &args, &None, GistSame::default()).unwrap().1.same
    };
    assert!(same(&page, &page) && same(&all, &all) && !same(&page, &all));
}

#[test]
fn the_length_of_the_signatures_is_an_option() {
    let mut library = Library::new(&EXTENSION);
    let mut made = |given: &[(&str, &str)]| {
        let given = given.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
        let data = OpclassOptions { given, made: None };
        support(&mut library, "gtrgm_options", &[Some(PLACEHOLDER)], &None, data).map(|r| r.1.made)
    };
    let length = made(&[("siglen", "100")]).unwrap();
    for (given, message) in [
        (&[("siglen", "2025")][..], "value 2025 out of bounds for option \"siglen\""),
        (&[("siglen", "0")], "value 0 out of bounds for option \"siglen\""),
        (&[("siglen", "x")], "invalid value for integer option \"siglen\": x"),
        (&[("other", "1")], "unrecognized parameter \"other\""),
        (&[("siglen", "1"), ("siglen", "2")], "parameter \"siglen\" specified more than once"),
    ] {
        assert_eq!(made(given).err().unwrap().message, message);
    }
    let default = made(&[]).unwrap();
    let key = compress(&mut library, &Datum::text("word"), true);
    // A byte of the key says what it is.
    for (options, bytes) in [(length, 101), (default, 13)] {
        let page = union(&mut library, vec![key.clone()], &options);
        assert_eq!(page.as_bytes().unwrap().len(), bytes);
    }
    let full = Datum::from([&[2][..], &[0xff; 12]].concat());
    assert_eq!(compress(&mut library, &full, false), Datum::bytes([6]));
    assert_eq!(union(&mut library, vec![key, Datum::bytes([6])], &None), Datum::bytes([6]));
}

#[test]
fn the_keys_of_pages_are_not_written_or_read() {
    let mut library = Library::new(&EXTENSION);
    for (name, message) in [
        ("gtrgm_in", "cannot accept a value of type gtrgm"),
        ("gtrgm_out", "cannot display a value of type gtrgm"),
        ("gin_extract_trgm", "unexpected number of arguments to gin_extract_trgm"),
    ] {
        assert_eq!(library.call(name, &[text("a")], &[]).unwrap_err().message, message);
    }
}

/// The rows of a table and what the reference looks at of them for each expression (`vectors/pg_trgm_regexp.sql`).
#[test]
fn an_expression_gives_the_rows_that_the_reference_looks_at() {
    let library = &mut Library::new(&EXTENSION);
    let vectors = include_str!("vectors/pg_trgm_regexp.tsv");
    let of = |kind: &'static str| vectors.lines().filter_map(move |l| l.strip_prefix(kind));
    let rows: Vec<Datum> = of("row\t").map(Datum::text).collect();
    let keys: Vec<Datum> = rows.iter().map(|r| compress(library, r, true)).collect();
    assert_eq!((rows.len(), of("ask\t").count()), (400, 47));
    for line in of("ask\t") {
        let [pattern, looked, found] = line.split('\t').collect::<Vec<_>>()[..] else {
            panic!("{line}")
        };
        let pattern = Datum::text(pattern);
        let query = gin_query(library, &pattern, 5);
        let given: Vec<bool> = rows.iter().map(|r| gin_gives(library, r, &query, 5)).collect();
        assert_eq!(given.iter().filter(|g| **g).count().to_string(), looked, "{line}");
        let mut matching = 0;
        for ((row, key), given) in rows.iter().zip(&keys).zip(given) {
            let args = [Some(row.clone()), Some(pattern.clone())];
            let s = &mut library.kit.session;
            let matches = s.call(functions::F_TEXTREGEXEQ, DEFAULT_COLLATION_OID, &args);
            if matches.unwrap().unwrap().as_bool().unwrap() {
                matching += 1;
                assert!(given, "{line} {row:?}");
                let (of_key, _) =
                    gist(library, "gtrgm_consistent", (key, true), &pattern, 5).unwrap();
                assert_eq!(of_key, true.into(), "{line} {row:?}");
            }
        }
        assert_eq!(matching.to_string(), found, "{line}");
    }
    let error = support(
        library,
        "gin_extract_query_trgm",
        &[Some(Datum::text("a(")), Some(PLACEHOLDER), Some(5i16.into())],
        &None,
        GinQuery::default(),
    );
    let error = error.err().unwrap();
    assert_eq!(error.message, "invalid regular expression: parentheses () not balanced");
}
