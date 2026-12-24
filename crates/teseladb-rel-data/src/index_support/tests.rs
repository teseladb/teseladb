//! The keys, the queries and the splits against what an index of the reference has, taken by `tests/index_support.py`.

use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::index_support::{
    Extra, GinConsistent, GinPartial, GinQuery, GinSearchMode, GinValue, GistConsistent, GistEntry,
    GistPenalty, GistSame, GistSplit, GistUnion, OpclassOptions, PLACEHOLDER, Ternary, call,
};
use teseladb_rel_core::{Datum, Oid, SqlResult};

use crate::range;
use crate::testing::{Test, describe};

const P: Option<Datum> = Some(PLACEHOLDER);

/// A class of operators for GIN: its functions 1 to 6.
struct Gin {
    compare: Oid,
    value: Oid,
    query: Oid,
    consistent: Oid,
    partial: Option<Oid>,
    ternary: Oid,
}

const JSONB: Gin = Gin {
    compare: f::F_GIN_COMPARE_JSONB,
    value: f::F_GIN_EXTRACT_JSONB,
    query: f::F_GIN_EXTRACT_JSONB_QUERY,
    consistent: f::F_GIN_CONSISTENT_JSONB,
    partial: None,
    ternary: f::F_GIN_TRICONSISTENT_JSONB,
};
const JSONB_PATH: Gin = Gin {
    compare: f::F_BTINT4CMP,
    value: f::F_GIN_EXTRACT_JSONB_PATH,
    query: f::F_GIN_EXTRACT_JSONB_QUERY_PATH,
    consistent: f::F_GIN_CONSISTENT_JSONB_PATH,
    partial: None,
    ternary: f::F_GIN_TRICONSISTENT_JSONB_PATH,
};
const TSVECTOR: Gin = Gin {
    compare: f::F_GIN_CMP_TSLEXEME,
    value: f::F_GIN_EXTRACT_TSVECTOR_TSVECTOR_INTERNAL_INTERNAL,
    query: f::F_GIN_EXTRACT_TSQUERY_TSVECTOR_INTERNAL_INT2_INTERNAL_INTERNAL_INTERNAL_INTERNAL,
    consistent:
        f::F_GIN_TSQUERY_CONSISTENT_INTERNAL_INT2_TSVECTOR_INT4_INTERNAL_INTERNAL_INTERNAL_INTERNAL,
    partial: Some(f::F_GIN_CMP_PREFIX),
    ternary: f::F_GIN_TSQUERY_TRICONSISTENT,
};

fn ask<D: 'static>(
    test: &mut Test,
    function: Oid,
    args: &[Option<Datum>],
    options: &Extra,
    data: D,
) -> (Option<Datum>, D) {
    let done = call(test.s(), function, Oid(100), args, options, data);
    done.unwrap_or_else(|e| panic!("{function}: {}", describe(e)))
}

impl Gin {
    fn named(name: &str) -> Gin {
        match name {
            "jsonb_ops" => JSONB,
            "jsonb_path_ops" => JSONB_PATH,
            _ => TSVECTOR,
        }
    }

    fn order(&self, test: &mut Test, a: &Datum, b: &Datum) -> i32 {
        let args = [Some(a.clone()), Some(b.clone())];
        ask(test, self.compare, &args, &None, ()).0.unwrap().as_i32().unwrap()
    }

    /// The keys of a value as the index has them: in order and once each.
    fn keys(&self, test: &mut Test, value: Datum) -> Vec<Datum> {
        let found = ask(test, self.value, &[Some(value), P, P], &None, GinValue::default()).1;
        let mut keys: Vec<Datum> = Vec::new();
        for key in found.keys.into_iter().flatten() {
            let after = keys.iter().position(|k| self.order(test, k, &key) >= 0);
            match after {
                Some(at) if self.order(test, &keys[at], &key) == 0 => {}
                Some(at) => keys.insert(at, key),
                None => keys.push(key),
            }
        }
        keys
    }

    /// How many of these rows the index gives for a query.
    fn count(&self, test: &mut Test, rows: &[Vec<Datum>], strategy: i16, query: Datum) -> usize {
        let args = [Some(query.clone()), P, Some(strategy.into()), P, P, P, P];
        let wanted = ask(test, self.query, &args, &None, GinQuery::default()).1;
        let count = wanted.keys.len();
        if count == 0 {
            return if wanted.search_mode == GinSearchMode::All { rows.len() } else { 0 };
        }
        let args = [P, Some(strategy.into()), Some(query), Some((count as i32).into()), P, P, P, P];
        let mut found = 0;
        for keys in rows {
            let mut check = Vec::new();
            for (n, wanted_key) in wanted.keys.iter().flatten().enumerate() {
                let partial = wanted.partial.get(n).copied().unwrap_or(false);
                check.push(keys.iter().any(|k| {
                    if !partial {
                        return self.order(test, wanted_key, k) == 0;
                    }
                    let args = [Some(wanted_key.clone()), Some(k.clone()), Some(1_i16.into()), P];
                    let data = GinPartial::default();
                    let order = ask(test, self.partial.unwrap(), &args, &None, data).0.unwrap();
                    order.as_i32().unwrap() == 0
                }));
            }
            if wanted.search_mode == GinSearchMode::Default && !check.contains(&true) {
                continue;
            }
            let of = |yes: &bool| if *yes { Ternary::True } else { Ternary::False };
            let data = GinConsistent {
                check: check.iter().map(of).collect(),
                keys: wanted.keys.clone(),
                extra: wanted.extra.clone(),
                ..GinConsistent::default()
            };
            let (yes, after) = ask(test, self.consistent, &args, &None, data.clone());
            let yes = yes.unwrap().as_bool().unwrap();
            let ternary =
                |test: &mut Test, data| ask(test, self.ternary, &args[..7], &None, data).1;
            let answer = ternary(test, data.clone()).answer;
            assert_eq!(yes, answer != Ternary::False);
            assert_eq!(after.recheck || !yes, answer != Ternary::True);
            // Without knowing one of the keys the answer is the same or is not known.
            for unknown in 0..count {
                let mut less = data.clone();
                less.check[unknown] = Ternary::Maybe;
                let less = ternary(test, less).answer;
                assert!(less == answer || less == Ternary::Maybe, "{less:?} {answer:?}");
            }
            found += usize::from(yes);
        }
        found
    }
}

/// A class of operators for GiST.
struct Gist {
    kind: Oid,
    consistent: Oid,
    union: Oid,
    compress: Option<Oid>,
    penalty: Oid,
    split: Oid,
    same: Oid,
    options: Extra,
}

impl Gist {
    fn named(test: &mut Test, name: &str) -> Gist {
        if name == "tsquery" {
            return Gist {
                kind: t::TSQUERYOID,
                consistent: f::F_GTSQUERY_CONSISTENT_INTERNAL_TSQUERY_INT2_OID_INTERNAL,
                union: f::F_GTSQUERY_UNION,
                compress: Some(f::F_GTSQUERY_COMPRESS),
                penalty: f::F_GTSQUERY_PENALTY,
                split: f::F_GTSQUERY_PICKSPLIT,
                same: f::F_GTSQUERY_SAME,
                options: None,
            };
        }
        if let Some(kind) = range_kind(name) {
            let many = kind == t::INT4MULTIRANGEOID;
            return Gist {
                kind,
                consistent: if many {
                    f::F_MULTIRANGE_GIST_CONSISTENT
                } else {
                    f::F_RANGE_GIST_CONSISTENT
                },
                union: f::F_RANGE_GIST_UNION,
                compress: many.then_some(f::F_MULTIRANGE_GIST_COMPRESS),
                penalty: f::F_RANGE_GIST_PENALTY,
                split: f::F_RANGE_GIST_PICKSPLIT,
                same: f::F_RANGE_GIST_SAME,
                options: None,
            };
        }
        let length = name.strip_prefix("gist").unwrap().to_owned();
        let given = OpclassOptions { given: vec![("siglen".into(), length)], made: None };
        Gist {
            kind: t::TSVECTOROID,
            consistent: f::F_GTSVECTOR_CONSISTENT_INTERNAL_TSVECTOR_INT2_OID_INTERNAL,
            union: f::F_GTSVECTOR_UNION,
            compress: Some(f::F_GTSVECTOR_COMPRESS),
            penalty: f::F_GTSVECTOR_PENALTY,
            split: f::F_GTSVECTOR_PICKSPLIT,
            same: f::F_GTSVECTOR_SAME,
            options: ask(test, f::F_GTSVECTOR_OPTIONS, &[P], &None, given).1.made,
        }
    }

    fn compress(&self, test: &mut Test, key: Datum, leaf: bool) -> Datum {
        let Some(compress) = self.compress else { return key };
        ask(test, compress, &[P], &self.options, GistEntry { key, leaf }).1.key
    }

    fn keys(&self, test: &mut Test, values: &[&str]) -> Vec<Datum> {
        let read = |v: &&str| {
            let value = test.val(self.kind, v).unwrap();
            self.compress(test, value, true)
        };
        values.iter().map(read).collect()
    }

    fn union(&self, test: &mut Test, entries: Vec<Datum>) -> Datum {
        let made = ask(test, self.union, &[P, P], &self.options, GistUnion { entries }).0;
        self.compress(test, made.unwrap(), false)
    }

    fn same(&self, test: &mut Test, a: &Datum, b: &Datum) -> bool {
        let args = [Some(a.clone()), Some(b.clone()), P];
        ask(test, self.same, &args, &self.options, GistSame::default()).1.same
    }

    fn penalty(&self, test: &mut Test, original: &Datum, new: &Datum) -> f32 {
        let data = GistPenalty { original: original.clone(), new: new.clone(), penalty: -1.0 };
        ask(test, self.penalty, &[P, P, P], &self.options, data).1.penalty
    }

    fn consistent(
        &self,
        test: &mut Test,
        (key, leaf): (&Datum, bool),
        query: &Datum,
        (strategy, subtype): (i16, Oid),
    ) -> bool {
        let args = [P, Some(query.clone()), Some(strategy.into()), Some(subtype.into()), P];
        let data = GistConsistent { key: key.clone(), leaf, recheck: true };
        ask(test, self.consistent, &args, &self.options, data).0.unwrap().as_bool().unwrap()
    }
}

fn range_kind(name: &str) -> Option<Oid> {
    match name {
        "int4range" => Some(t::INT4RANGEOID),
        "numrange" => Some(t::NUMRANGEOID),
        "int4multirange" => Some(t::INT4MULTIRANGEOID),
        _ => None,
    }
}

/// A key as the cases have it.
fn show(test: &mut Test, gist: &Gist, key: &Datum) -> String {
    if gist.union != f::F_RANGE_GIST_UNION {
        return hex(key);
    }
    let (info, range) = range::take_apart(test.s(), key).unwrap();
    let text = test.show(info.type_oid, &Some(key.clone()));
    text + if range.contains_empty { "*" } else { "" }
}

fn hex(value: &Datum) -> String {
    let bytes = match value {
        Datum::Int4(n) => n.to_le_bytes().to_vec(),
        Datum::Int8(n) => n.to_le_bytes().to_vec(),
        other => other.as_bytes().unwrap().to_vec(),
    };
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn lines(text: &'static str) -> impl Iterator<Item = Vec<&'static str>> {
    text.lines().map(|line| line.split('\t').collect())
}

fn is_gin(class: &str) -> bool {
    class.starts_with("jsonb") || class == "gin"
}

#[test]
fn the_keys_are_those_of_the_reference() {
    let mut test = Test::new();
    for case in lines(include_str!("cases/keys.tsv")) {
        let [class, value, keys] = case[..] else { panic!("{case:?}") };
        let found = if is_gin(class) {
            let kind = if class == "gin" { t::TSVECTOROID } else { t::JSONBOID };
            let value = test.val(kind, value).unwrap();
            let keys = Gin::named(class).keys(&mut test, value);
            keys.iter().map(hex).collect::<Vec<_>>().join(" ")
        } else {
            let class = Gist::named(&mut test, class);
            hex(&class.keys(&mut test, &[value])[0])
        };
        assert_eq!(found, keys, "{class} {value}");
    }
}

fn documents(kind: &str) -> Vec<&'static str> {
    lines(include_str!("cases/docs.tsv")).filter(|d| d[0] == kind).map(|d| d[1]).collect()
}

fn strategy(operator: &str, kind: Oid) -> i16 {
    match (operator, kind) {
        ("<<", _) => 1,
        ("&<", _) => 2,
        ("&&", _) => 3,
        ("&>", _) => 4,
        (">>", _) => 5,
        ("-|-", _) => 6,
        ("=", _) => 18,
        ("@>", t::INT4OID | t::NUMERICOID) => 16,
        ("@>", _) => 7,
        ("<@", _) => 8,
        ("?", _) => 9,
        ("?|", _) => 10,
        ("?&", _) => 11,
        ("@?", _) => 15,
        ("@@", t::JSONPATHOID) => 16,
        ("@@", _) => 1,
        _ => panic!("{operator}"),
    }
}

#[test]
fn a_query_gives_as_many_rows_as_in_the_reference() {
    let mut test = Test::new();
    let mut last = "";
    let mut rows: Vec<Vec<Datum>> = Vec::new();
    for case in lines(include_str!("cases/queries.tsv")) {
        let [class, operator, kind, query, count] = case[..] else { panic!("{case:?}") };
        let kind = match kind {
            "jsonb" => t::JSONBOID,
            "text" => t::TEXTOID,
            "text[]" => t::TEXTARRAYOID,
            "jsonpath" => t::JSONPATHOID,
            "int4" => t::INT4OID,
            "numeric" => t::NUMERICOID,
            "nummultirange" => t::NUMMULTIRANGEOID,
            _ => range_kind(kind).unwrap_or(t::TSQUERYOID),
        };
        let query_value = test.val(kind, query).unwrap();
        let strategy = strategy(operator, kind);
        let found = if is_gin(class) {
            let gin = Gin::named(class);
            if last != class {
                let (name, of) = match class {
                    "gin" => ("tsvector", t::TSVECTOROID),
                    _ => ("jsonb", t::JSONBOID),
                };
                let read = |d: &str| {
                    let value = test.val(of, d).unwrap();
                    gin.keys(&mut test, value)
                };
                rows = documents(name).into_iter().map(read).collect();
            }
            gin.count(&mut test, &rows, strategy, query_value)
        } else {
            let gist = Gist::named(&mut test, class);
            if last != class {
                let name = if class.starts_with("gist") { "tsvector" } else { class };
                rows =
                    gist.keys(&mut test, &documents(name)).into_iter().map(|k| vec![k]).collect();
            }
            // The type of the right side as the operators of the class have it.
            let subtype = match kind {
                t::INT4RANGEOID | t::NUMRANGEOID => t::ANYRANGEOID,
                t::INT4MULTIRANGEOID | t::NUMMULTIRANGEOID => t::ANYMULTIRANGEOID,
                t::INT4OID | t::NUMERICOID => t::ANYELEMENTOID,
                _ => Oid::INVALID,
            };
            let how = (strategy, subtype);
            // What is above some rows cannot leave any out.
            let mut found = 0;
            for page in rows.chunks(8) {
                let all = page.iter().map(|k| k[0].clone()).collect();
                let all = gist.union(&mut test, all);
                let above = gist.consistent(&mut test, (&all, false), &query_value, how);
                for key in page {
                    let yes = gist.consistent(&mut test, (&key[0], true), &query_value, how);
                    assert!(above || !yes, "{case:?}");
                    found += usize::from(yes);
                }
            }
            found
        };
        last = class;
        assert_eq!(found.to_string(), count, "{case:?}");
    }
}

#[test]
fn a_full_page_is_split_as_in_the_reference() {
    let mut test = Test::new();
    for (n, case) in lines(include_str!("cases/splits.tsv")).enumerate() {
        let [class, values, left, right, left_key, right_key, more, pages] = case[..] else {
            panic!("{case:?}")
        };
        let gist = Gist::named(&mut test, class);
        let values: Vec<&str> = values.split('\u{1e}').collect();
        let entries = gist.keys(&mut test, &values);
        let data = GistSplit { entries: entries.clone(), ..GistSplit::default() };
        let done = ask(&mut test, gist.split, &[P, P], &gist.options, data).1;
        let shown =
            |side: &[usize]| side.iter().map(usize::to_string).collect::<Vec<_>>().join(",");
        assert_eq!(shown(&done.left), left, "{n} {class}");
        assert_eq!(shown(&done.right), right, "{n} {class}");
        let mut keys = Vec::new();
        for (key, side, wanted) in
            [(done.left_key, &done.left, left_key), (done.right_key, &done.right, right_key)]
        {
            let key = gist.compress(&mut test, key.unwrap(), false);
            assert_eq!(show(&mut test, &gist, &key), wanted, "{n} {class}");
            let all = gist.union(&mut test, side.iter().map(|n| entries[*n].clone()).collect());
            assert!(gist.same(&mut test, &all, &key));
            keys.push(key);
        }
        assert!(!gist.same(&mut test, &keys[0], &keys[1]) || hex(&keys[0]) == hex(&keys[1]));
        // The next one goes to the page where it costs less.
        if !more.is_empty() {
            let new = gist.keys(&mut test, &[more]).remove(0);
            let costs = [0, 1].map(|n| gist.penalty(&mut test, &keys[n], &new));
            let page: usize = pages.parse().unwrap();
            assert!(costs[page - 1] <= costs[2 - page], "{n} {class} {costs:?} {page}");
        }
    }
}

fn option_error(test: &mut Test, given: &[(&str, &str)]) -> String {
    let given = given.iter().map(|(n, v)| ((*n).into(), (*v).into())).collect();
    let data = OpclassOptions { given, made: None };
    let done = call(test.s(), f::F_GTSVECTOR_OPTIONS, Oid(100), &[P], &None, data);
    done.map(|_| String::new()).unwrap_or_else(describe)
}

#[test]
fn the_length_of_a_signature_has_limits() {
    let mut test = Test::new();
    assert_eq!(option_error(&mut test, &[("siglen", "0x10")]), "");
    assert_eq!(
        option_error(&mut test, &[("siglen", "2025")]),
        "value 2025 out of bounds for option \"siglen\" DETAIL: Valid values are between \"1\" and \"2024\"."
    );
    assert_eq!(
        option_error(&mut test, &[("siglen", "a")]),
        "invalid value for integer option \"siglen\": a"
    );
    assert_eq!(option_error(&mut test, &[("foo", "1")]), "unrecognized parameter \"foo\"");
    assert_eq!(
        option_error(&mut test, &[("siglen", "1"), ("siglen", "2")]),
        "parameter \"siglen\" specified more than once"
    );
}

#[test]
fn a_gtsvector_shows_what_it_has() {
    let mut test = Test::new();
    let class = Gist::named(&mut test, "gist20");
    let words: Vec<String> = (0..200).map(|n| format!("w{n}")).collect();
    let values = ["a b c", &words.join(" ")];
    let mut keys = class.keys(&mut test, &values);
    keys.push(class.compress(&mut test, Datum::bytes([&[2][..], &[0xff; 20]].concat()), false));
    let shown: Vec<String> =
        keys.into_iter().map(|key| test.show(t::GTSVECTOROID, &Some(key))).collect();
    assert_eq!(shown, ["3 unique words", "116 true bits, 44 false bits", "all true bits"]);
    let error = test.try_f(f::F_GTSVECTORIN, &[(t::CSTRINGOID, "a")]);
    assert_eq!(describe(error.unwrap_err()), "cannot accept a value of type gtsvector");
}

/// The functions of an index do nothing out of it.
#[test]
fn nobody_calls_them_from_a_query() {
    let mut test = Test::new();
    let value = test.val(t::JSONBOID, "[1]");
    let done: SqlResult<_> = test.call(f::F_GIN_EXTRACT_JSONB, &[t::JSONBOID], &[value, P, P]);
    assert_eq!(describe(done.unwrap_err()), "function gin_extract_jsonb called outside an index");
    let old = f::F_GIN_EXTRACT_TSVECTOR_TSVECTOR_INTERNAL;
    let value = test.val(t::TSVECTOROID, "a");
    let done: SqlResult<_> = test.call(old, &[t::TSVECTOROID], &[value, P]);
    assert_eq!(describe(done.unwrap_err()), "gin_extract_tsvector requires three arguments");
}
