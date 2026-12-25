//! The search indexes and the functions of `tesela_search` over rows in memory. The scores are those of the search of 011.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::fmgr::AggState;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::{
    BOOLOID, BPCHAROID, DATEOID, FLOAT4OID, FLOAT8OID, INT4ARRAYOID, INT4OID, INT8OID, JSONBOID,
    NUMERICOID, TEXTARRAYOID, TEXTOID, TIMESTAMPOID, UUIDOID, XMLOID,
};
use teseladb_rel_core::ids::{CacheId, pg_class, pg_language, pg_type};
use teseladb_rel_core::index_method::{
    ExtensionMethod, MethodAnswer, Search, SearchColumn, SearchIndex, SearchRows, Searches, by_name,
};
use teseladb_rel_core::index_support::{PLACEHOLDER, Support};
use teseladb_rel_core::record::form;
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{
    Datum, FnCall, FnInfo, FnState, FnTable, Oid, Row, SqlError, SqlResult, TupleDesc, states,
};
use teseladb_rel_data::json::jsonb;
use teseladb_rel_search::{EXTENSION, Models, SessionModels, Use};
use teseladb_rel_testkit::Kit;

const MATCHES: Oid = Oid(60_001);
/// The type of the rows of the table.
const ROW_TYPE: Oid = Oid(60_002);

type Values = Vec<Option<Datum>>;

/// A table with a search index on all its columns.
struct Bench {
    kit: Kit,
    table: Oid,
    index: Rc<dyn SearchIndex>,
    rows: Vec<Values>,
}

fn info(name: &str, types: &[Oid]) -> FnInfo {
    let function = EXTENSION.functions.iter().find(|(n, _)| *n == name).expect("a function");
    FnInfo {
        oid: if name == "tesela_matches" { MATCHES } else { Oid::INVALID },
        name: name.into(),
        source: name.into(),
        language: pg_language::CLANGUAGE_ID,
        strict: false,
        returns_set: false,
        arg_types: types.to_vec(),
        result_type: Oid::INVALID,
        variadic: false,
        function: Some(function.1),
    }
}

fn call_in(
    kit: &mut Kit,
    name: &str,
    args: &[Option<Datum>],
    types: &[Oid],
    state: &mut FnState,
) -> SqlResult<Option<Datum>> {
    let info = info(name, types);
    kit.session.invoke(&mut FnCall { args, collation: Oid::INVALID, info: &info, state })
}

fn call(kit: &mut Kit, name: &str, args: &[Option<Datum>]) -> SqlResult<Option<Datum>> {
    let types: Vec<Oid> = args
        .iter()
        .map(|a| if matches!(a, Some(Datum::Int4(_))) { INT4OID } else { TEXTOID })
        .collect();
    call_in(kit, name, args, &types, &mut FnState::default())
}

fn text(value: &str) -> Option<Datum> {
    Some(Datum::text(value))
}

fn json(kit: &mut Kit, value: &str) -> Option<Datum> {
    let tree = jsonb::from_text(&mut kit.session, value.as_bytes(), false).map_err(SqlError::from);
    Some(tree.unwrap().to_datum().unwrap())
}

fn array(kit: &mut Kit, element: Oid, values: Vec<Option<Datum>>) -> Option<Datum> {
    let layout = kit.session.type_info(element).unwrap().layout;
    Some(Array::vector(element, values).to_datum(layout).unwrap())
}

fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    teseladb_rel_data::register(&mut table);
    Kit::with_table(table)
}

fn try_open(
    kit: &mut Kit,
    columns: &[(&str, Oid)],
    options: &[(&str, &str)],
) -> SqlResult<Rc<dyn SearchIndex>> {
    let support = Rc::new(Support { options: None, data: RefCell::new(MethodAnswer(None)) });
    let mut state = FnState { context: Some(support.clone()), ..FnState::default() };
    call_in(kit, "tesela_search_handler", &[Some(PLACEHOLDER)], &[], &mut state)?;
    let Some(ExtensionMethod::Search(method)) = support.get().0 else { panic!("no method") };
    let column = |(name, type_oid): &(&str, Oid)| SearchColumn {
        name: (*name).to_owned(),
        type_oid: *type_oid,
    };
    let columns: Vec<_> = columns.iter().map(column).collect();
    let options: Vec<_> = options.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())).collect();
    (method.open)(&mut kit.session, &columns, &options)
}

impl Bench {
    fn new(
        columns: &[(&str, Oid)],
        options: &[(&str, &str)],
        rows: impl FnOnce(&mut Kit) -> Vec<Values>,
    ) -> Bench {
        let mut kit = kit();
        let index = try_open(&mut kit, columns, options).unwrap();
        let table = kit.table("t", columns, &[]);
        let s = &mut kit.session;
        let other =
            s.need(CacheId::Typeoid, &[pg_class::RELATION_RELATION_ROWTYPE_ID.into()]).unwrap();
        let row_type = (*other)
            .clone()
            .with(pg_type::OID, Some(ROW_TYPE.into()))
            .with(pg_type::TYPNAME, Some("t".into()))
            .with(pg_type::TYPRELID, Some(table.into()));
        s.catalog().insert(s, pg_type::TYPE_RELATION_ID, row_type).unwrap();
        let rows = rows(&mut kit);
        Bench { kit, table, index, rows }
    }

    fn texts(options: &[(&str, &str)], rows: &[[&str; 2]]) -> Bench {
        let rows = rows.iter().map(|r| r.iter().map(|v| text(v)).collect()).collect();
        Bench::new(&[("title", TEXTOID), ("body", TEXTOID)], options, |_| rows)
    }

    /// The rows some conditions find, each a column, a strategy and its right side. The session remembers the search.
    fn find(&mut self, conditions: &[(i16, u16, &str)]) -> SqlResult<Vec<usize>> {
        let s = &mut self.kit.session;
        let mut rows = self.index.rows();
        for (i, row) in self.rows.iter().enumerate() {
            rows.put(&[i as u8], self.index.entry(s, row)?.as_deref())?;
        }
        let key = |(column, strategy, argument): &(i16, u16, &str)| ScanKey {
            column: *column,
            strategy: *strategy,
            subtype: TEXTOID,
            collation: Oid::INVALID,
            function: MATCHES,
            argument: text(argument),
            any_of: false,
        };
        let keys: Vec<ScanKey> = conditions.iter().map(key).collect();
        self.look(&*rows, keys)
    }

    /// Looks for some conditions in the rows of an index.
    fn look(&mut self, rows: &dyn SearchRows, keys: Vec<ScanKey>) -> SqlResult<Vec<usize>> {
        let s = &mut self.kit.session;
        let prepared = self.index.prepare(s, &keys)?;
        let found = rows.find(&prepared, None)?;
        // Fewer rows are the first ones.
        for most in [1, 2] {
            assert_eq!(rows.find(&prepared, Some(most))?, found[..most.min(found.len())]);
        }
        let index = self.index.clone();
        s.slot::<Searches>().remember(Search {
            relation: self.table,
            index_oid: Oid(1),
            index: self.index.clone(),
            name_of: Rc::new(move |s, row: &Row| index.name_of(s, &row.0)),
            keys,
            prepared,
            found: by_name(&*self.index, &found)?,
        });
        assert!(found.windows(2).all(|w| w[0].score >= w[1].score));
        Ok(found.iter().map(|m| usize::from(m.key[0])).collect())
    }

    /// The rows a text finds in a column.
    fn text(&mut self, column: i16, query: &str) -> Vec<usize> {
        self.find(&[(column, 1, query)]).unwrap()
    }

    /// The rows a query made by a function finds in a column, in their order in the table.
    fn made(&mut self, column: i16, function: &str, args: &[Option<Datum>]) -> Vec<usize> {
        let query = call(&mut self.kit, function, args).unwrap().unwrap();
        self.query(column, query.as_str().unwrap())
    }

    fn query(&mut self, column: i16, query: &str) -> Vec<usize> {
        let mut found = self.find(&[(column, 2, query)]).unwrap();
        found.sort_unstable();
        found
    }

    fn row(&mut self, n: usize) -> Option<Datum> {
        let s = &mut self.kit.session;
        let desc = (*s.relation(self.table).unwrap().desc).clone();
        let desc = TupleDesc { type_oid: ROW_TYPE, ..desc };
        Some(form(s, &desc, Row(self.rows[n].clone())).unwrap())
    }

    fn score(&mut self, n: usize) -> Option<f32> {
        let row = self.row(n);
        let score = call(&mut self.kit, "tesela_score", &[row]).unwrap();
        score.map(|s| s.as_f32().unwrap())
    }

    fn highlight(&mut self, n: usize, field: &str) -> Option<Vec<String>> {
        let args = [self.row(n), text(field), text("<b>"), text("</b>"), Some(5.into())];
        let texts = call(&mut self.kit, "tesela_highlight", &args).unwrap()?;
        let layout = self.kit.session.type_info(TEXTOID).unwrap().layout;
        let texts = Array::from_datum(&texts, layout).unwrap().values;
        Some(texts.iter().flatten().map(|t| t.as_str().unwrap().to_owned()).collect())
    }
}

const ANIMALS: [[&str; 2]; 5] = [
    ["Cats", "The cat sleeps on the sofa. Another cat eats."],
    ["Dogs", "A dog runs after the cat."],
    ["Birds", "Some birds sing at dawn"],
    ["Cooking", "The dog waits by the kitchen, and the kitchen is hot"],
    ["", ""],
];

#[test]
fn a_text_is_looked_for_in_its_column_the_best_rows_first() {
    let mut b = Bench::texts(&[], &ANIMALS);
    assert_eq!(b.text(2, "cat"), [0, 1]);
    assert!(b.text(1, "cat").is_empty());
    assert_eq!(b.text(2, "dog AND NOT cat"), [3]);
    assert_eq!(b.text(2, "\"kitchen is hot\""), [3]);
    assert_eq!(b.text(2, "title:birds"), [2]);
    // Two conditions are one search.
    assert_eq!(b.find(&[(1, 1, "dogs"), (2, 1, "cat")]).unwrap(), [1]);
    let error = b.find(&[(2, 1, "(cat")]).unwrap_err();
    assert_eq!(error.message, "the search query is wrong");
    assert_eq!(error.code, states::INVALID_PARAMETER_VALUE);
}

#[test]
fn the_language_of_the_index_finds_the_other_forms_of_a_word() {
    let mut plain = Bench::texts(&[], &ANIMALS);
    assert!(plain.text(2, "bird").is_empty());
    let mut english = Bench::texts(&[("language", "english")], &ANIMALS);
    assert_eq!(english.text(2, "bird"), [2]);
    let mut spanish =
        Bench::texts(&[("language", "spanish")], &[["", "los perros duermen"], ["", "un gato"]]);
    assert_eq!(spanish.text(2, "perro"), [0]);
}

#[test]
fn the_functions_write_queries() {
    let mut b = Bench::texts(&[], &ANIMALS);
    let (none, yes, no) = (None::<Datum>, Some(true.into()), Some(false.into()));
    let int = |n: i32| Some(Datum::from(n));
    assert_eq!(b.made(2, "tesela_match", &[text("dog sofa"), no, none.clone()]), [0, 1, 3]);
    assert_eq!(b.made(2, "tesela_match", &[text("dog cat"), yes, none.clone()]), [1]);
    assert_eq!(b.made(2, "tesela_match", &[text("cats"), Some(false.into()), text("title")]), [0]);
    assert_eq!(b.made(2, "tesela_phrase", &[text("dog after"), int(0), none.clone()]), [0; 0]);
    assert_eq!(b.made(2, "tesela_phrase", &[text("dog after"), int(1), none.clone()]), [1]);
    assert_eq!(b.made(2, "tesela_prefix", &[text("Kit"), none.clone()]), [3]);
    assert_eq!(b.made(2, "tesela_prefix", &[text("*"), none.clone()]), [0; 0]);
    assert_eq!(b.made(2, "tesela_fuzzy", &[text("bords"), int(1), int(0), none.clone()]), [2]);
    assert_eq!(b.made(2, "tesela_fuzzy", &[text("bords"), int(1), int(2), none.clone()]), [0; 0]);
    assert_eq!(b.made(2, "tesela_parse", &[text("dog"), text("title")]), [0; 0]);
    assert_eq!(b.made(1, "tesela_term", &[text("Dogs"), none.clone()]), [1]);
    assert_eq!(b.made(1, "tesela_term", &[text("dogs"), none.clone()]), [0; 0]);
    let ends = [text("Birds"), text("Cooking"), text("[)"), none.clone()];
    assert_eq!(b.made(1, "tesela_range", &ends), [2, 0].into_iter().rev().collect::<Vec<_>>());
    let like = json(&mut b.kit, r#"{"body": "the dog and the kitchen"}"#);
    assert_eq!(b.made(2, "tesela_more_like", &[like]), [0, 1, 3]);
}

#[test]
fn queries_go_together_in_a_boolean_one_and_weigh_more_or_less() {
    let mut b = Bench::texts(&[], &ANIMALS);
    let query = |b: &mut Bench, name: &str, value: &str| {
        call(&mut b.kit, name, &[text(value), None]).unwrap()
    };
    let (dog, cat) = (query(&mut b, "tesela_parse", "dog"), query(&mut b, "tesela_parse", "cat"));
    let must = array(&mut b.kit, TEXTOID, vec![dog.clone()]);
    let must_not = array(&mut b.kit, TEXTOID, vec![cat.clone()]);
    assert_eq!(b.made(2, "tesela_boolean", &[must, None, must_not, None]), [3]);
    let error = call(&mut b.kit, "tesela_boolean", &[None, None, None, None]).unwrap_err();
    assert_eq!(error.message, "a boolean search query needs at least one query");

    b.query(2, dog.as_ref().unwrap().as_str().unwrap());
    let plain = b.score(3).unwrap();
    let boosted = call(&mut b.kit, "tesela_boost", &[dog, Some(3.0f32.into())]).unwrap().unwrap();
    b.query(2, boosted.as_str().unwrap());
    assert!((b.score(3).unwrap() - plain * 3.0).abs() < 1e-4);
}

#[test]
fn a_query_is_written_and_read_as_json() {
    let mut kit = kit();
    let mut read = |value: &str| {
        let value = call(&mut kit, "tesela_query_in", &[text(value)])?;
        let written = call(&mut kit, "tesela_query_out", &[value])?.unwrap();
        Ok::<_, SqlError>(written.as_str()?.to_owned())
    };
    assert_eq!(read(r#" { "text": {"query":"a"} }"#).unwrap(), r#"{"text":{"query":"a"}}"#);
    for bad in ["cat", "{}", r#"{"nothing": {}}"#, r#"{"text": {}, "phrase": {}}"#] {
        let error = read(bad).unwrap_err();
        assert_eq!(error.code, states::INVALID_TEXT_REPRESENTATION);
        assert_eq!(error.message, format!("invalid input syntax for type tesela_query: \"{bad}\""));
    }
}

/// The rows that a range from `low` to `high`, both in it, finds in the only column of a type.
fn between(type_oid: Oid, values: Vec<Datum>, low: Datum, high: Datum) -> Vec<usize> {
    let rows = values.into_iter().map(|v| vec![Some(v)]).collect();
    let mut b = Bench::new(&[("v", type_oid)], &[], |_| rows);
    let args = [Some(low), Some(high), text("[]"), None];
    let types = [type_oid, type_oid, TEXTOID, TEXTOID];
    let query = call_in(&mut b.kit, "tesela_range", &args, &types, &mut FnState::default());
    b.query(1, query.unwrap().unwrap().as_str().unwrap())
}

#[test]
fn the_values_of_each_type_have_their_order() {
    let ints = |v: [i32; 4]| v.map(Datum::from).to_vec();
    assert_eq!(between(INT4OID, ints([1, 5, 9, -3]), 1.into(), 5.into()), [0, 1]);
    let floats = [0.5, 2.5, -1.0].map(|v: f64| v.into()).to_vec();
    assert_eq!(between(FLOAT8OID, floats, 0.0f64.into(), 1.0f64.into()), [0]);
    // The days of the dates, one of them without an end.
    let days = ints([0, 31, i32::MAX, -1]);
    assert_eq!(between(DATEOID, days, 0.into(), 40.into()), [0, 1]);
    let times = [0i64, 1_500_000, -1].map(Datum::Int8).to_vec();
    assert_eq!(between(TIMESTAMPOID, times, Datum::Int8(0), Datum::Int8(2_000_000)), [0, 1]);
    let number = |v: &str| {
        let number = teseladb_rel_types::numeric::parse(v, -1).unwrap();
        Datum::bytes(number.to_bytes())
    };
    let numbers = ["1.25", "10", "-7.5"].map(number).to_vec();
    assert_eq!(between(NUMERICOID, numbers, number("1"), number("10")), [0, 1]);
}

#[test]
fn a_value_is_found_by_its_equality() {
    let found = |type_oid: Oid, values: Vec<Datum>, wanted: Datum| {
        let rows = values.into_iter().map(|v| vec![Some(v)]).collect();
        let mut b = Bench::new(&[("v", type_oid)], &[], |_| rows);
        let mut state = FnState::default();
        let types = [type_oid, TEXTOID];
        let query = call_in(&mut b.kit, "tesela_term", &[Some(wanted), None], &types, &mut state);
        b.query(1, query.unwrap().unwrap().as_str().unwrap())
    };
    assert_eq!(found(BOOLOID, vec![true.into(), false.into()], false.into()), [1]);
    let uuids = vec![Datum::bytes([1; 16]), Datum::bytes([2; 16])];
    assert_eq!(found(UUIDOID, uuids, Datum::bytes([2; 16])), [1]);
    let padded = vec![Datum::text("ab   "), Datum::text("b    ")];
    assert_eq!(found(BPCHAROID, padded, Datum::text("ab")), [0]);
}

#[test]
fn an_array_is_found_by_any_of_its_elements() {
    let columns = [("tags", TEXTARRAYOID), ("sizes", INT4ARRAYOID)];
    let mut b = Bench::new(&columns, &[], |kit| {
        let tags = array(kit, TEXTOID, vec![text("red car"), None, text("fast")]);
        let sizes = array(kit, INT4OID, vec![Some(3.into()), Some(4.into())]);
        vec![vec![tags, None], vec![None, sizes], vec![None, None]]
    });
    assert_eq!(b.text(1, "car"), [0]);
    assert_eq!(b.made(2, "tesela_term", &[Some(4.into()), None]), [1]);
    assert_eq!(b.made(1, "tesela_exists", &[None]), [0]);
    // The row with nothing meets what the others do not have.
    let exists = |path: &str| format!(r#"{{"exists": {{"path": "{path}"}}}}"#);
    let query =
        format!(r#"{{"compound": {{"mustNot": [{}, {}]}}}}"#, exists("tags"), exists("sizes"));
    assert_eq!(b.query(1, &query), [2]);
}

#[test]
fn the_fields_of_a_document_are_looked_for_together_or_by_their_path() {
    let mut b = Bench::new(&[("data", JSONBOID)], &[], |kit| {
        [
            r#"{"title": "red cat", "author": {"name": "Ana"}, "pages": 10}"#,
            r#"{"title": "dog", "tags": ["cat", "red"], "pages": 20.5, "$set": null}"#,
            r#"["cat"]"#,
        ]
        .map(|v| vec![json(kit, v)])
        .to_vec()
    });
    let mut found = b.text(1, "cat");
    found.sort_unstable();
    assert_eq!(found, [0, 1]);
    assert_eq!(b.text(1, "data.author.name:ana"), [0]);
    assert_eq!(b.made(1, "tesela_match", &[text("cat"), Some(false.into()), None]), [0, 1]);
    let range = [Some(15.into()), None, text("(]"), text("data.pages")];
    assert_eq!(b.made(1, "tesela_range", &range), [1]);
}

#[test]
fn the_score_and_the_highlights_are_of_the_last_search_that_found_the_row() {
    let mut b = Bench::texts(&[], &ANIMALS);
    assert_eq!((b.score(0), b.highlight(0, "body")), (None, None));
    b.text(2, "cat");
    let (first, second) = (b.score(0).unwrap(), b.score(1).unwrap());
    assert!(first > second && second > 0.0);
    assert_eq!(b.score(2), None);
    let marked = "The <b>cat</b> sleeps on the sofa. ";
    let marked = [marked.to_owned(), "Another <b>cat</b> eats.".to_owned()];
    assert_eq!(b.highlight(0, "body").unwrap(), marked);
    assert!(b.highlight(0, "title").unwrap().is_empty());
    b.text(2, "dog");
    assert_eq!(b.score(0), Some(first));
    assert_eq!(b.highlight(1, "body").unwrap(), ["A <b>dog</b> runs after the cat."]);
}

#[test]
fn the_facets_count_the_rows_they_are_given() {
    let columns = [("kind", TEXTOID), ("price", INT4OID)];
    let mut b = Bench::new(&columns, &[], |_| {
        [("book", 5), ("book", 15), ("pen", 2), ("pen", 30)]
            .map(|(kind, price)| vec![text(kind), Some(price.into())])
            .to_vec()
    });
    let facets = r#"{"kinds": {"type": "string", "path": "kind"},
        "prices": {"type": "number", "path": "price", "boundaries": [0, 10, 20]}}"#;
    let facets = json(&mut b.kit, facets);
    let mut state = FnState::default();
    let agg = AggState { internal: None, input_types: Vec::new(), direct_args: 0, window: false };
    state.agg = Some(agg);
    let row = b.row(0);
    let args = [None, row, facets.clone()];
    let error = call_in(&mut b.kit, "tesela_facets_step", &args, &[], &mut state).unwrap_err();
    assert_eq!(error.message, "function tesela_facets needs a search index");
    b.text(1, "book OR pen");
    for n in 0..3 {
        let args = [None, b.row(n), facets.clone()];
        call_in(&mut b.kit, "tesela_facets_step", &args, &[], &mut state).unwrap();
    }
    let counts = call_in(&mut b.kit, "tesela_facets_end", &[None], &[], &mut state).unwrap();
    let counts = counts.unwrap();
    let counts = jsonb::to_text(jsonb::Container::new(&counts).unwrap()).unwrap();
    assert_eq!(
        String::from_utf8(counts).unwrap(),
        concat!(
            r#"{"kinds": {"buckets": [{"_id": "book", "count": 2}, {"_id": "pen", "count": 1}]}, "#,
            r#""prices": {"buckets": [{"_id": 0, "count": 2}, {"_id": 10, "count": 1}]}}"#
        )
    );
}

#[test]
fn the_operator_needs_an_index_and_checks_a_row_with_the_one_of_its_search() {
    let mut b = Bench::texts(&[], &ANIMALS);
    let ask = |b: &mut Bench, value: &str, query: &str| {
        let args = [text(value), text(query)];
        call(&mut b.kit, "tesela_matches", &args).map(|v| v.unwrap().as_bool().unwrap())
    };
    let error = ask(&mut b, "a cat", "cat").unwrap_err();
    assert_eq!(
        (error.code, &*error.message),
        (states::FEATURE_NOT_SUPPORTED, "operator @@@ needs a search index")
    );
    assert!(error.fields.hint.is_some());
    b.text(2, "cat");
    assert_eq!(ask(&mut b, "a cat", "cat"), Ok(true));
    assert_eq!(ask(&mut b, "a dog", "cat"), Ok(false));
    assert!(ask(&mut b, "a dog", "dog").is_err());
    b.text(2, "title:cats");
    assert_eq!(
        ask(&mut b, "a dog", "title:cats").unwrap_err().code,
        states::T_R_SERIALIZATION_FAILURE
    );
}

#[test]
fn an_index_that_cannot_be_says_why() {
    let mut kit = kit();
    let mut open = |columns: &[(&str, Oid)], options: &[(&str, &str)]| {
        let error = try_open(&mut kit, columns, options).unwrap_err();
        (error.message.clone(), error.fields.detail.clone().unwrap_or_default())
    };
    let column = [("a", TEXTOID)];
    let message = |text: &str| (text.to_owned(), String::new());
    assert_eq!(
        open(&column, &[("language", "klingon")]),
        message("unrecognized search language \"klingon\"")
    );
    assert_eq!(
        open(&column, &[("language", "english"), ("analyzer", "x")]),
        message("options \"language\" and \"analyzer\" are not given together")
    );
    assert_eq!(
        open(&column, &[("fields", "[")]),
        message("option \"fields\" is not a valid JSON object")
    );
    let (text, detail) = open(&column, &[("fields", r#"{"b": {"type": "string"}}"#)]);
    assert_eq!(text, "option \"fields\" names the column \"b\"");
    assert_eq!(detail, "The index does not have that column.");
    let (text, detail) = open(&column, &[("fields", r#"{"a": {"type": "none"}}"#)]);
    assert_eq!(text, "the definition of a column of the search index is wrong");
    assert!(detail.contains("must be one of"), "{detail}");
    assert_eq!(open(&[("a.b", TEXTOID)], &[]).0, "column \"a.b\" cannot be searched");
    assert_eq!(open(&[("a", XMLOID)], &[]).0, "the search does not index values of type xml");
}

#[test]
fn a_column_can_have_its_own_definition() {
    let fields = r#"{"title": {"type": "autocomplete"}}"#;
    let mut b = Bench::texts(&[("fields", fields)], &ANIMALS);
    assert_eq!(b.query(1, r#"{"autocomplete": {"query": "coo"}}"#), [3]);
}

/// A model whose vectors say whether a text is about animals, about food, or neither.
struct Topics;

impl Models for Topics {
    fn dimensions(&mut self, model: &str) -> SqlResult<usize> {
        if model == "topics" {
            return Ok(3);
        }
        Err(SqlError::new(states::UNDEFINED_OBJECT, format!("no model {model}")))
    }

    fn embed(&mut self, _: &str, text: &str, what_for: Use) -> SqlResult<Vec<f32>> {
        let has = |words: &[&str]| f32::from(u8::from(words.iter().any(|w| text.contains(w))));
        let little = if what_for == Use::Query { 0.0 } else { 0.1 };
        Ok(vec![has(&["cat", "dog", "pets"]), has(&["kitchen", "food"]), little])
    }

    fn rerank(&mut self, _: &str, query: &str, text: &str) -> SqlResult<f64> {
        Ok(query.split(' ').filter(|w| text.contains(w)).count() as f64)
    }
}

#[test]
fn an_index_with_a_model_finds_the_texts_by_their_meaning() {
    let mut kit = kit();
    kit.session.slot::<SessionModels>().0 = Some(Rc::new(RefCell::new(Topics)));
    let columns = [("title", TEXTOID), ("body", TEXTOID)];
    let index = try_open(&mut kit, &columns, &[("model", "topics")]).unwrap();
    let mut b = Bench::texts(&[], &ANIMALS);
    b.kit.session.slot::<SessionModels>().0 = Some(Rc::new(RefCell::new(Topics)));
    let args = [text("pets"), Some(2.into()), None];
    let query = call(&mut b.kit, "tesela_semantic", &args).unwrap().unwrap();
    // The index without a model says so.
    let error = b.find(&[(2, 2, query.as_str().unwrap())]).unwrap_err();
    assert_eq!(error.message, "the search index has no vectors");
    b.index = index;
    assert_eq!(b.query(2, query.as_str().unwrap()), [0, 1]);
    assert_eq!(b.made(1, "tesela_semantic", &[text("food"), Some(1.into()), text("body")]), [3]);
    // Together with the words, in one query.
    let words = call(&mut b.kit, "tesela_parse", &[text("sofa"), None]).unwrap();
    let both = array(&mut b.kit, TEXTOID, vec![Some(query), words]);
    assert_eq!(b.made(2, "tesela_boolean", &[both, None, None, None]), [0]);

    let error = try_open(&mut kit, &columns, &[("model", "other")]).unwrap_err();
    assert_eq!(error.message, "no model other");
    let error = try_open(&mut kit, &[("n", INT4OID)], &[("model", "topics")]).unwrap_err();
    assert_eq!(error.message, "option \"model\" needs a column of text");
}

/// Models of a database that has no turn left.
struct Spent;

impl Models for Spent {
    fn turn(&mut self, s: &mut teseladb_rel_core::Session) -> SqlResult<()> {
        Err(SqlError::new(states::QUERY_CANCELED, format!("no turn for {}", s.database)))
    }

    fn dimensions(&mut self, _: &str) -> SqlResult<usize> {
        Ok(3)
    }

    fn embed(&mut self, _: &str, _: &str, _: Use) -> SqlResult<Vec<f32>> {
        unreachable!("it goes after its turn")
    }

    fn rerank(&mut self, _: &str, _: &str, _: &str) -> SqlResult<f64> {
        Ok(0.5)
    }
}

#[test]
fn a_row_without_a_text_does_not_hide_those_with_one() {
    let mut kit = kit();
    kit.session.slot::<SessionModels>().0 = Some(Rc::new(RefCell::new(Topics)));
    let index = try_open(&mut kit, &[("t", TEXTOID)], &[("model", "topics")]).unwrap();
    let rows = vec![vec![text("cat")], vec![None], vec![text("food")], vec![text("")]];
    let mut b = Bench::new(&[("t", TEXTOID)], &[], |_| rows);
    b.kit.session.slot::<SessionModels>().0 = Some(Rc::new(RefCell::new(Topics)));
    b.index = index;
    assert_eq!(b.made(1, "tesela_semantic", &[text("pets"), Some(2.into()), None]), [0, 2]);
}

#[test]
fn a_text_is_embedded_when_it_is_its_turn() {
    let mut kit = kit();
    kit.session.slot::<SessionModels>().0 = Some(Rc::new(RefCell::new(Spent)));
    let refused = format!("no turn for {}", kit.session.database);
    let args = [text("topics"), text("a cat"), Some(false.into())];
    assert_eq!(call(&mut kit, "tesela_embed", &args).unwrap_err().message, refused);
    let index = try_open(&mut kit, &[("body", TEXTOID)], &[("model", "topics")]).unwrap();
    let error = index.entry(&mut kit.session, &[text("a cat")]).unwrap_err();
    assert_eq!(error.message, refused);
    let args = [text("topics"), text("red cat"), text("a cat")];
    assert_eq!(call(&mut kit, "tesela_rerank", &args).unwrap().unwrap().as_f64(), Ok(0.5));
}

/// Models that note what they are asked, and fail with the text «bad».
struct Noted(Vec<&'static str>);

impl Models for Noted {
    fn turn(&mut self, _: &mut teseladb_rel_core::Session) -> SqlResult<()> {
        self.0.push("turn");
        Ok(())
    }

    fn paid(&mut self, _: &mut teseladb_rel_core::Session) {
        self.0.push("paid");
    }

    fn dimensions(&mut self, _: &str) -> SqlResult<usize> {
        Ok(1)
    }

    fn embed(&mut self, _: &str, text: &str, _: Use) -> SqlResult<Vec<f32>> {
        self.0.push("embed");
        if text == "bad" {
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, "a bad text"));
        }
        Ok(vec![1.0])
    }

    fn rerank(&mut self, _: &str, _: &str, _: &str) -> SqlResult<f64> {
        Ok(0.5)
    }
}

#[test]
fn a_text_is_paid_once_it_has_its_vector() {
    let mut kit = kit();
    let noted = Rc::new(RefCell::new(Noted(Vec::new())));
    kit.session.slot::<SessionModels>().0 = Some(noted.clone());
    call(&mut kit, "tesela_embed", &[text("m"), text("good"), Some(false.into())]).unwrap();
    call(&mut kit, "tesela_embed", &[text("m"), text("bad"), Some(false.into())]).unwrap_err();
    assert_eq!(noted.borrow().0, ["turn", "embed", "paid", "turn", "embed"]);
}

/// The score and the highlights of the rows found come from what the search left: a provider is not asked again for each row.
#[test]
fn what_a_search_found_is_told_without_asking_the_models() {
    let mut kit = kit();
    let noted = Rc::new(RefCell::new(Noted(Vec::new())));
    kit.session.slot::<SessionModels>().0 = Some(noted.clone());
    let index = try_open(&mut kit, &[("t", TEXTOID)], &[("model", "m")]).unwrap();
    let rows = ["cat", "a dog and a cat"].map(|t| vec![text(t)]).to_vec();
    let mut b = Bench::new(&[("t", TEXTOID)], &[], |_| rows);
    b.kit.session.slot::<SessionModels>().0 = Some(noted.clone());
    b.index = index;
    let near = call(&mut b.kit, "tesela_semantic", &[text("pets"), Some(5.into()), None]).unwrap();
    let words = call(&mut b.kit, "tesela_parse", &[text("cat"), None]).unwrap();
    let both = array(&mut b.kit, TEXTOID, vec![near, words]);
    assert_eq!(b.made(1, "tesela_boolean", &[both, None, None, None]), [0, 1]);
    noted.borrow_mut().0.clear();
    assert!(b.score(0) > b.score(1), "the shorter text is the better one");
    assert_eq!(b.highlight(1, "t").unwrap(), ["a dog and a <b>cat</b>"]);
    assert_eq!(noted.borrow().0, [""; 0]);
}

#[test]
fn the_models_are_functions_too() {
    let mut kit = kit();
    let args = [text("topics"), text("a cat"), Some(false.into())];
    let error = call(&mut kit, "tesela_embed", &args).unwrap_err();
    assert_eq!(error.message, "this server has no embedding models");
    kit.session.slot::<SessionModels>().0 = Some(Rc::new(RefCell::new(Topics)));
    let vector = call(&mut kit, "tesela_embed", &args).unwrap().unwrap();
    let layout = kit.session.type_info(FLOAT4OID).unwrap().layout;
    let values = Array::from_datum(&vector, layout).unwrap().values;
    let values: Vec<f32> = values.iter().flatten().map(|v| v.as_f32().unwrap()).collect();
    assert_eq!(values, [1.0, 0.0, 0.1]);
    let args = [text("topics"), text("red cat"), text("a cat")];
    let score = call(&mut kit, "tesela_rerank", &args).unwrap().unwrap();
    assert_eq!(score.as_f64(), Ok(1.0));
}

#[test]
fn the_places_in_several_lists_make_one_score() {
    let mut kit = kit();
    let mut score = |ranks: &[Option<i64>]| {
        let ranks = ranks.iter().map(|r| r.map(Datum::from)).collect();
        let ranks = array(&mut kit, INT8OID, ranks);
        call(&mut kit, "tesela_rrf", &[ranks]).map(|v| v.unwrap().as_f64().unwrap())
    };
    assert_eq!(score(&[Some(1), Some(3)]), Ok(1.0 / 61.0 + 1.0 / 63.0));
    assert_eq!(score(&[None, Some(1)]), Ok(1.0 / 61.0));
    assert_eq!(score(&[]), Ok(0.0));
    assert_eq!(score(&[Some(0)]).unwrap_err().message, "the places of a list start at 1");
}

/// The rows a comparison with a value finds in a column of a type: those of the index, which may be some more than those that
/// meet it.
fn compared(type_oid: Oid, values: &[Datum], strategy: u16, value: (Oid, Datum)) -> Vec<usize> {
    let rows = values.iter().map(|v| vec![Some(v.clone())]).chain([vec![None]]).collect();
    let mut b = Bench::new(&[("v", type_oid)], &[], |_| rows);
    let mut rows = b.index.rows();
    for (i, row) in b.rows.iter().enumerate() {
        rows.put(&[i as u8], b.index.entry(&mut b.kit.session, row).unwrap().as_deref()).unwrap();
    }
    let mut key = filter(strategy, value.0, value.1);
    key.collation = if type_oid == TEXTOID { DEFAULT_COLLATION_OID } else { Oid::INVALID };
    b.look(&*rows, vec![key]).unwrap()
}

fn filter(strategy: u16, subtype: Oid, argument: Datum) -> ScanKey {
    ScanKey {
        column: 1,
        strategy,
        subtype,
        collation: Oid::INVALID,
        function: Oid(1),
        argument: Some(argument),
        any_of: false,
    }
}

#[test]
fn the_conditions_that_are_not_a_search_leave_rows_out() {
    let ints = [1, 5, 9].map(Datum::from);
    let five = |strategy| compared(INT4OID, &ints, strategy, (INT8OID, Datum::Int8(5)));
    // The one with the same value stays with `<` and `>`: the store looks at it again.
    assert_eq!(
        [3, 4, 5, 6, 7].map(five),
        [vec![0, 1], vec![0, 1], vec![1], vec![1, 2], vec![1, 2]]
    );
    // What is not a number goes after all of them, and the null is left to the store.
    let floats = [0.5, f64::NAN, 3.0].map(Datum::from);
    assert_eq!(compared(FLOAT8OID, &floats, 7, (FLOAT8OID, 1.0f64.into())), [1, 2, 3]);
    assert_eq!(compared(FLOAT8OID, &floats, 3, (FLOAT8OID, 1.0f64.into())), [0]);
    assert_eq!(compared(FLOAT8OID, &floats, 5, (FLOAT8OID, f64::NAN.into())), [0, 1, 2, 3]);
    // The last times are after what a date of the search can be, and still before the one without an end.
    let times = [0, i64::MAX - 1, i64::MAX].map(Datum::Int8);
    assert_eq!(compared(TIMESTAMPOID, &times, 7, (TIMESTAMPOID, times[1].clone())), [1, 2]);
    let texts = ["a", "A", "b"].map(Datum::text);
    assert_eq!(compared(TEXTOID, &texts, 5, (TEXTOID, Datum::text("a"))), [0]);
    let long = Datum::text("x".repeat(40_000));
    assert_eq!(compared(TEXTOID, &texts, 5, (TEXTOID, long)), [0, 1, 2, 3]);
    let flags = [true, false].map(Datum::from);
    assert_eq!(compared(BOOLOID, &flags, 5, (BOOLOID, true.into())), [0]);
}

#[test]
fn a_filter_does_not_change_the_scores() {
    let columns = [("price", INT4OID), ("body", TEXTOID)];
    let mut b = Bench::new(&columns, &[], |_| {
        [(5, "a cat"), (15, "a cat and a dog"), (20, "a dog"), (30, "cat cat")]
            .map(|(price, body)| vec![Some(price.into()), text(body)])
            .to_vec()
    });
    assert_eq!(b.text(2, "cat"), [3, 0, 1]);
    let all = b.score(1);
    let mut rows = b.index.rows();
    for (i, row) in b.rows.iter().enumerate() {
        rows.put(&[i as u8], b.index.entry(&mut b.kit.session, row).unwrap().as_deref()).unwrap();
    }
    let search = ScanKey { column: 2, ..filter(1, TEXTOID, Datum::text("cat")) };
    let found = b.look(&*rows, vec![search, filter(7, INT4OID, 10.into())]).unwrap();
    assert_eq!(found, [3, 1]);
    assert_eq!(b.score(1), all);
}

#[test]
fn the_rows_change_one_by_one() {
    let mut b = Bench::texts(&[], &ANIMALS);
    let mut rows = b.index.rows();
    let entry = |b: &mut Bench, body: &str| {
        b.index.entry(&mut b.kit.session, &[None, text(body)]).unwrap().unwrap()
    };
    let (cat, dog) = (entry(&mut b, "a cat"), entry(&mut b, "a dog"));
    assert_eq!(rows.entry(&[1]), Ok(None));
    // So many changes that what is left of the old ones is thrown away.
    for n in 0..3_000 {
        rows.put(&[1], Some(if n % 2 == 0 { &cat } else { &dog })).unwrap();
    }
    rows.put(&[2], Some(&cat)).unwrap();
    assert_eq!(rows.entry(&[1]), Ok(Some(dog.clone())));
    let look = |b: &mut Bench, rows: &dyn SearchRows, word: &str| {
        let key = ScanKey { column: 2, ..filter(1, TEXTOID, Datum::text(word)) };
        b.look(rows, vec![key]).unwrap()
    };
    assert_eq!(look(&mut b, &*rows, "cat"), [2]);
    assert_eq!(look(&mut b, &*rows, "dog"), [1]);
    // An index takes a block of its lists at least.
    let bytes = rows.bytes();
    assert!(bytes > 0 && bytes < 60_000, "{bytes}");
    rows.put(&[1], None).unwrap();
    assert_eq!(look(&mut b, &*rows, "dog"), [0; 0]);
}
