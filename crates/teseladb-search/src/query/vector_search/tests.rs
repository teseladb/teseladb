//! `$vectorSearch` queries as the reference search server 1.70.6 reads them on a 9.0.4 replica set (measured
//! 01-11-2026, index `ve`: `v` vector of 3 dimensions with `euclidean`, filters `g` and `n`).

use teseladb_bson::{Document, Value};

use super::*;

fn floats(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| Value::Double(*x)).collect())
}

/// A valid approximate query, changed by `edit`.
fn spec(edit: impl FnOnce(&mut Document)) -> Document {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(&[1.0, 0.2, 0.1]))
        .with("numCandidates", 10)
        .with("limit", 10);
    edit(&mut d);
    d
}

fn set(d: &mut Document, k: &str, v: impl Into<Value>) {
    d.remove(k);
    d.push(k, v.into());
}

fn err(d: Document) -> String {
    VectorQuery::parse(&d).expect_err("an error").0
}

fn definition() -> VectorDefinition {
    let field = |t: &str, p: &str| Value::Document(Document::new().with("type", t).with("path", p));
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let def = Document::new().with(
        "fields",
        Value::Array(vec![Value::Document(vector), field("filter", "g"), field("filter", "n")]),
    );
    VectorDefinition::parse(&def).expect("valid")
}

fn filter(f: Document) -> Document {
    spec(|d| set(d, "filter", f))
}

fn op(field: &str, op: &str, v: impl Into<Value>) -> Document {
    Document::new().with(field, Document::new().with(op, v.into()))
}

#[test]
fn reads_a_valid_query() {
    let q = VectorQuery::parse(&spec(|_| {})).expect("valid");
    assert_eq!(q.index, "ve");
    assert_eq!(q.path, "v");
    assert!(!q.exact);
    assert_eq!((q.num_candidates, q.limit), (10, 10));
    assert_eq!(q.vector, vec![1.0, 0.2, 0.1]);
    assert_eq!(q.check(&definition()).expect("indexed").0, 3);
    let q = VectorQuery::parse(&spec(|d| {
        d.remove("numCandidates");
        set(d, "exact", true);
        set(d, "limit", Value::Int64(3_000_000));
    }))
    .expect("valid");
    assert!(q.exact);
    assert_eq!(q.limit, 3_000_000);
    // An integral double and a long are integers.
    let q = VectorQuery::parse(&spec(|d| {
        set(d, "limit", 2.0);
        set(d, "numCandidates", Value::Int64(5));
        set(d, "queryVector", Value::Array(vec![Value::Int64(1), Value::Int32(0), 0.5.into()]));
    }))
    .expect("valid");
    assert_eq!((q.num_candidates, q.limit), (5, 2));
}

#[test]
fn checks_fields_in_the_reference_order() {
    assert_eq!(err(spec(|d| drop(d.remove("index")))), "\"index\" is required");
    assert_eq!(err(spec(|d| set(d, "index", 5))), "\"index\" must be a string");
    assert_eq!(err(spec(|d| drop(d.remove("path")))), "\"path\" is required");
    assert_eq!(err(spec(|d| set(d, "path", 5))), "\"path\" must be a string");
    assert_eq!(err(spec(|d| set(d, "exact", "y"))), "\"exact\" must be a boolean");
    assert_eq!(
        err(spec(|d| set(d, "exact", true))),
        "\"numCandidates\" must be omitted when \"exact\" is set to true"
    );
    let no_nc = "numCandidates is required for approximate vector search";
    assert_eq!(err(spec(|d| drop(d.remove("numCandidates")))), no_nc);
    assert_eq!(
        err(spec(|d| {
            d.remove("numCandidates");
            set(d, "exact", false);
            set(d, "queryVector", "x");
        })),
        no_nc
    );
    let bounds = "\"numCandidates\" must be within bounds [1..10000]";
    for n in [Value::Int32(0), Value::Int32(-1), Value::Int32(10_001), Value::Double(20_000.0)] {
        assert_eq!(err(spec(|d| set(d, "numCandidates", n))), bounds);
    }
    assert_eq!(err(spec(|d| set(d, "numCandidates", 5.5))), "\"numCandidates\" must be an integer");
    assert_eq!(err(spec(|d| set(d, "numCandidates", "5"))), "\"numCandidates\" must be a integer");
    assert_eq!(err(spec(|d| drop(d.remove("limit")))), "\"limit\" is required");
    assert_eq!(err(spec(|d| set(d, "limit", 2.5))), "\"limit\" must be an integer");
    // Beyond 32 bits (`m88.js` of lane 3, the reference search server 1.70.6).
    let over = "\"numCandidates\" overflowed, must fit in a 32 bit integer";
    let under = "\"numCandidates\" underflowed, must fit in a 32 bit integer";
    for (n, want) in [
        (Value::Double(1e19), over),
        (Value::Double(f64::INFINITY), over),
        (Value::Double(3e9), over),
        (Value::Int64(3_000_000_000), over),
        (Value::Double(-1e19), under),
        (Value::Double(f64::NEG_INFINITY), under),
        (Value::Int64(-3_000_000_000), under),
        (Value::Double(f64::NAN), "\"numCandidates\" must be an integer"),
    ] {
        assert_eq!(err(spec(|d| set(d, "numCandidates", n))), want);
    }
    let limit = "\"limit\" overflowed, must fit in a 32 bit integer";
    assert_eq!(err(spec(|d| set(d, "limit", f64::INFINITY))), limit);
    assert_eq!(
        err(spec(|d| {
            d.remove("numCandidates");
            set(d, "exact", true);
            set(d, "limit", Value::Int64(3_000_000_000));
        })),
        "\"limit\" overflowed, must fit in a 32 bit integer"
    );
    let over = "limit should be less than or equal to numCandidates";
    assert_eq!(err(spec(|d| set(d, "numCandidates", 2))), over);
    let exactly = "Exactly one and only one of query and queryVector can be present";
    assert_eq!(err(spec(|d| drop(d.remove("queryVector")))), exactly);
    assert_eq!(err(spec(|d| set(d, "query", "x"))), exactly);
    assert_eq!(
        err(spec(|d| set(d, "queryVector", "x"))),
        "\"queryVector\" Unexpected type found when parsing vector"
    );
    assert_eq!(
        err(spec(|d| set(d, "queryVector", Value::Array(vec![1.0.into(), "a".into()])))),
        "Unsupported BsonValue type: STRING"
    );
    assert_eq!(
        err(spec(|d| set(d, "queryVector", floats(&[f64::NAN, 0.0])))),
        "'queryVector' contains a non-finite value (Infinity or NaN) at position [0]. All values in \"queryVector\" must be finite."
    );
    // The query vector before the filter.
    assert_eq!(
        err(spec(|d| {
            set(d, "queryVector", floats(&[f64::NAN]));
            set(d, "filter", op("n", "$in", Value::Array(vec![])));
        })),
        "'queryVector' contains a non-finite value (Infinity or NaN) at position [0]. All values in \"queryVector\" must be finite."
    );
}

/// A query with text over `body`, changed by `edit`.
fn text_spec(edit: impl FnOnce(&mut Document)) -> Document {
    let mut d = Document::new()
        .with("index", "ae")
        .with("path", "body")
        .with("query", Document::new().with("text", "gato negro"))
        .with("numCandidates", 10)
        .with("limit", 10);
    edit(&mut d);
    d
}

/// Dimensions of the `autoEmbed` field of [`auto_embed_definition`].
const AUTO_DIMENSIONS: i64 = 4;

/// An index with a `vector` field `v`, an `autoEmbed` field over `body` and a filter `g`, read as
/// stored (its model was checked against the catalog when the index was created).
fn auto_embed_definition() -> VectorDefinition {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let auto = Document::new()
        .with("type", crate::definition::TYPE_AUTO_EMBED)
        .with("path", "body")
        .with("model", teseladb_names::MODEL_STATIC_MULTILINGUAL_1)
        .with("modality", crate::definition::MODALITY_TEXT)
        .with("numDimensions", AUTO_DIMENSIONS);
    let filter = Document::new().with("type", "filter").with("path", "g");
    let fields = vec![Value::Document(vector), Value::Document(auto), Value::Document(filter)];
    VectorDefinition::read(&Document::new().with("fields", Value::Array(fields))).expect("valid")
}

/// 026 FR-038 (T100): `query` with text over an `autoEmbed` field, in the reference's form
/// (`query: {text}`, and the bare string the reference search server 1.79.1 also took), with the
/// optional `model`; the vector comes from the coordinator's embedding (FR-039).
#[test]
fn reads_query_text_over_an_auto_embed_field() {
    let mut q = VectorQuery::parse(&text_spec(|_| {})).expect("valid");
    let want = QueryText { text: "gato negro".to_owned(), model: None };
    assert_eq!(q.text, Some(want.clone()));
    assert!(q.vector.is_empty());
    let bare = VectorQuery::parse(&text_spec(|d| set(d, "query", "gato negro"))).expect("valid");
    assert_eq!(bare.text, Some(want));
    let with_model = VectorQuery::parse(&text_spec(|d| {
        set(d, "model", teseladb_names::MODEL_STATIC_EN_1);
    }))
    .expect("valid");
    let model = Some(teseladb_names::MODEL_STATIC_EN_1.to_owned());
    assert_eq!(with_model.text.as_ref().map(|t| t.model.clone()), Some(model));
    let def = auto_embed_definition();
    assert_eq!(q.text_field(&def).expect("autoEmbed").source, "body");
    assert_eq!(q.check(&def).expect_err("not embedded").0, "query text of body is not embedded");
    q.vector = vec![0.5; AUTO_DIMENSIONS as usize];
    assert_eq!(q.check(&def).expect("embedded").0, AUTO_DIMENSIONS);
    // A text longer than any model is carried whole: the reference sends the query text without
    // truncation and the embedding answers for its length.
    let long = "palabra ".repeat(100_000);
    let q = VectorQuery::parse(&text_spec(|d| {
        set(d, "query", Document::new().with("text", long.as_str()))
    }))
    .expect("valid");
    assert_eq!(q.text.map(|t| t.text.len()), Some(long.len()));
}

/// 026 FR-038 (T100), FR-072 (T202): the errors of `query` with text, in the words of the reference search server
/// 1.79.1 with its embedding service.
#[test]
fn query_text_errors() {
    let def = auto_embed_definition();
    let over_vector = VectorQuery::parse(&text_spec(|d| set(d, "path", "v"))).expect("valid");
    let not_defined = "Path 'v' is not defined in Automated Embedding index 'ae'";
    assert_eq!(over_vector.text_field(&def).expect_err("vector").0, not_defined);
    assert_eq!(over_vector.check(&def).expect_err("vector").0, not_defined);
    let missing = VectorQuery::parse(&text_spec(|d| set(d, "path", "nope"))).expect("valid");
    assert_eq!(
        missing.check(&def).expect_err("missing").0,
        "Path 'nope' is not defined in Automated Embedding index 'ae'"
    );
    // A query vector over an `autoEmbed` field.
    let vector_over_text = VectorQuery::parse(&spec(|d| set(d, "path", "body"))).expect("valid");
    assert_eq!(vector_over_text.check(&def).expect_err("text").0, "body is not indexed as vector");
    let exactly = "Exactly one and only one of query and queryVector can be present";
    assert_eq!(err(text_spec(|d| set(d, "queryVector", floats(&[1.0])))), exactly);
    let empty = "'query' field cannot be empty when querying Automated Embedding index";
    let cases: Vec<(Value, &str)> = vec![
        (Document::new().with("text", "").into(), empty),
        (Document::new().with("text", "  \n").into(), empty),
        ("".into(), empty),
        (Document::new().into(), empty),
        (Document::new().with("text", 5).into(), "\"text\" must be a string"),
        (
            Document::new().with("text", "a").with("x", 1).into(),
            "\"query\" unrecognized field \"x\"",
        ),
        (Value::Int32(5), "query must be a string or document, but got INT32"),
        (Value::Boolean(true), "query must be a string or document, but got BOOLEAN"),
    ];
    for (query, want) in cases {
        assert_eq!(err(text_spec(|d| set(d, "query", query.clone()))), want, "{query:?}");
    }
    assert_eq!(err(text_spec(|d| set(d, "model", 5))), "\"model\" must be a string");
    assert_eq!(
        err(spec(|d| set(d, "model", teseladb_names::MODEL_STATIC_EN_1))),
        "\"model\" can only be set with \"query\""
    );
}

#[test]
fn names_bson_types_as_the_reference() {
    let cases: [(Value, &str); 8] = [
        (Value::Document(Document::new()), "DOCUMENT"),
        (Value::Array(vec![]), "ARRAY"),
        (Value::Boolean(true), "BOOLEAN"),
        (Value::Null, "NULL"),
        (Value::ObjectId([0; 12]), "OBJECT_ID"),
        (Value::DateTime(0), "DATE_TIME"),
        (Value::Binary { subtype: 0, bytes: vec![] }, "BINARY"),
        (Value::MinKey, "MIN_KEY"),
    ];
    for (v, name) in cases {
        let got = err(spec(|d| set(d, "queryVector", Value::Array(vec![v]))));
        assert_eq!(got, format!("Unsupported BsonValue type: {name}"));
    }
}

#[test]
fn checks_the_filter_shape() {
    let types = "must be a boolean, objectId, number, string, date, uuid, or null";
    let sub = Document::new().with("x", 1);
    assert_eq!(err(filter(Document::new().with("g", sub.clone()))), format!("\"filter\" {types}"));
    let arr = Value::Array(vec!["a".into()]);
    assert_eq!(err(filter(Document::new().with("g", arr.clone()))), format!("\"filter\" {types}"));
    assert_eq!(
        err(filter(op("g", "$elemMatch", Document::new().with("$eq", "a")))),
        "\"filter.g\" at least one of [$gt, $gte, $lt, $lte, $eq, $ne, $in, $nin, $exists, $not] must be present"
    );
    assert_eq!(err(filter(op("n", "$eq", sub.clone()))), format!("\"filter.n.$eq\" {types}"));
    assert_eq!(err(filter(op("n", "$ne", arr))), format!("\"filter.n.$ne\" {types}"));
    assert_eq!(
        err(filter(op("n", "$gt", Value::Null))),
        "\"filter.n.$gt\" Type is not supported: NULL"
    );
    assert_eq!(err(filter(op("n", "$lt", sub.clone()))), format!("\"filter.n.$lt\" {types}"));
    assert_eq!(
        err(filter(op("n", "$in", Value::Array(vec![])))),
        "\"filter.n.$in\" cannot be empty"
    );
    assert_eq!(
        err(filter(op("n", "$nin", Value::Array(vec![])))),
        "\"filter.n.$nin\" cannot be empty"
    );
    assert_eq!(
        err(filter(op("n", "$in", Value::Array(vec![Value::Null])))),
        "\"filter.n.$in[0]\" value type cannot be null"
    );
    assert_eq!(
        err(filter(op("n", "$in", Value::Array(vec![Value::Document(sub)])))),
        format!("\"filter.n.$in[0]\" {types}")
    );
    assert_eq!(
        err(filter(op("n", "$in", Value::Array(vec![3.into(), "x".into()])))),
        "\"filter.n.$in\" must have elements of the same type"
    );
    assert_eq!(err(filter(op("n", "$in", 3))), "\"filter.n.$in\" must be an array");
    assert_eq!(err(filter(op("n", "$exists", 1))), "\"filter.n.$exists\" must be a boolean");
    let in_empty = op("n", "$in", Value::Array(vec![]));
    let or = Document::new().with("$or", Value::Array(vec![Value::Document(in_empty)]));
    assert_eq!(err(filter(or)), "\"filter[0].n.$in\" cannot be empty");
    let bad_or = Document::new().with("$or", 5);
    assert_eq!(err(filter(bad_or)), format!("\"filter\" {types}"));
    let bad_clause = Document::new().with("$and", Value::Array(vec![5.into()]));
    assert_eq!(err(filter(bad_clause)), format!("\"filter[0]\" {types}"));
    let not_eq = op("n", "$not", 3);
    assert!(err(filter(not_eq)).starts_with("\"filter.n\" at least one of"));
    let expr = op("$expr", "$eq", Value::Array(vec!["$n".into(), 1.into()]));
    assert_eq!(err(filter(expr)), format!("\"filter.$expr.$eq\" {types}"));
    assert_eq!(err(spec(|d| set(d, "filter", 5))), format!("\"filter\" {types}"));
}

#[test]
fn accepts_the_reference_filters() {
    let uuid = Value::Binary { subtype: 4, bytes: vec![0; 16] };
    let fine = [
        op("n", "$gt", true),
        op("n", "$gte", "a"),
        op("n", "$lte", Value::DateTime(0)),
        op("n", "$ne", Value::Null),
        op("n", "$eq", uuid),
        op("n", "$in", Value::Array(vec![1.into(), 2.5.into(), Value::Int64(3)])),
        op("n", "$exists", false),
        op("n", "$not", Document::new().with("$not", Document::new().with("$gt", 1))),
        Document::new().with("n", Document::new().with("$gt", 1).with("$lt", 4)),
        Document::new().with("g", Value::ObjectId([1; 12])).with("n", 3),
        Document::new().with(
            "$and",
            Value::Array(vec![Value::Document(
                Document::new()
                    .with("$or", Value::Array(vec![Value::Document(Document::new().with("n", 1))])),
            )]),
        ),
    ];
    for f in fine {
        VectorQuery::parse(&filter(f.clone())).unwrap_or_else(|e| panic!("{f:?}: {}", e.0));
    }
    let q = VectorQuery::parse(&filter(Document::new().with("n", 1).with("g", "a").with("n", 2)))
        .expect("valid");
    assert_eq!(q.filter_paths, vec!["n".to_owned(), "g".to_owned()]);
}

#[test]
fn checks_against_the_index() {
    let def = definition();
    let q = |edit: fn(&mut Document)| VectorQuery::parse(&spec(edit)).expect("valid");
    assert_eq!(
        q(|d| set(d, "path", "w")).check(&def).expect_err("not vector").0,
        "w is not indexed as vector"
    );
    assert_eq!(
        q(|d| set(d, "path", "g")).check(&def).expect_err("not vector").0,
        "g is not indexed as vector"
    );
    assert_eq!(
        q(|d| set(d, "queryVector", floats(&[1.0, 2.0]))).check(&def).expect_err("dims").0,
        "vector field is indexed with 3 dimensions but queried with 2"
    );
    assert_eq!(
        q(|d| set(d, "queryVector", Value::Array(vec![]))).check(&def).expect_err("dims").0,
        "vector field is indexed with 3 dimensions but queried with 0"
    );
    // The dimensions before the filter's paths.
    let both = |d: &mut Document| {
        set(d, "queryVector", floats(&[1.0]));
        set(d, "filter", Document::new().with("z", 1));
    };
    assert_eq!(
        q(both).check(&def).expect_err("dims").0,
        "vector field is indexed with 3 dimensions but queried with 1"
    );
    for path in ["z", "v", "g.x"] {
        let got = VectorQuery::parse(&filter(Document::new().with(path, 1)))
            .expect("valid")
            .check(&def)
            .expect_err("not a filter")
            .0;
        assert_eq!(got, format!("Path '{path}' needs to be indexed as filter"));
    }
    assert_eq!(not_vector("v").0, "v must be indexed as \"vector\".");
    assert_eq!(not_search("ve").0, "Cannot execute $search over vectorSearch index 've'");
}

mod matryoshka;
mod rescoring;

/// 026 T133 (FR-041): a search over passages. Each document is a key of one byte with `body`
/// cut by `fixed` passages of 16 words and a filter field `g`.
mod over_passages {
    use teseladb_bson::Document;

    use super::super::passages::ScoreMode;
    use super::super::*;
    use crate::embed_source::testing::{FakeSource, fake_vector};
    use crate::vector_indexer::VectorIndexer;
    use crate::vector_indexer::tests::AUTO_DIMS;
    use crate::vector_indexer::tests::passages::fixed16;

    /// 16 words `{prefix}0 … {prefix}15`, one passage.
    fn block(prefix: &str) -> String {
        (0..16).map(|i| format!("{prefix}{i}")).collect::<Vec<_>>().join(" ")
    }

    /// The index over `(id, group, text)`.
    fn index(docs: &[(u8, &str, String)]) -> VectorIndexer {
        let mut ix = VectorIndexer::new(fixed16());
        let changes = docs.iter().map(|(id, g, text)| {
            let doc = Document::new()
                .with("_id", i32::from(*id))
                .with("g", *g)
                .with("body", text.as_str());
            (vec![*id], Some(doc))
        });
        ix.apply_with(changes, &mut FakeSource::new(64));
        ix
    }

    /// A query with the vector of `text`, changed by `edit`.
    fn query(text: &str, edit: impl FnOnce(&mut Document)) -> VectorQuery {
        let mut d = Document::new()
            .with("index", "ve")
            .with("path", "body")
            .with("query", Document::new().with("text", text))
            .with("exact", true)
            .with("limit", 10);
        edit(&mut d);
        let mut q = VectorQuery::parse(&d).expect("valid");
        q.vector = fake_vector(text, AUTO_DIMS as usize);
        q
    }

    fn approximate(d: &mut Document, candidates: i32, limit: i32) {
        d.remove("exact");
        d.remove("limit");
        d.push("numCandidates", candidates);
        d.push("limit", limit);
    }

    fn score_mode(d: &mut Document, mode: &str) {
        d.push("nestedOptions", Document::new().with("scoreMode", mode));
    }

    /// `(id, score)` of what `q` finds.
    fn found(ix: &VectorIndexer, q: &VectorQuery) -> Vec<(u8, f32)> {
        ix.search(q).expect("runs").iter().map(|f| (f.key[0], f.score)).collect()
    }

    /// Document 1: a passage of `x` words and one of `y` words; document 2: `z` words; document
    /// 3: the `y` passage alone.
    fn three() -> VectorIndexer {
        let two = format!("{} {}", block("x"), block("y"));
        index(&[(1, "a", two), (2, "b", block("z")), (3, "a", block("y"))])
    }

    #[test]
    fn two_passages_of_one_document_give_one_result() {
        let ix = three();
        for q in [query(&block("x"), |_| {}), query(&block("x"), |d| approximate(d, 10, 10))] {
            let got = found(&ix, &q);
            assert_eq!(got.iter().filter(|(id, _)| *id == 1).count(), 1, "{got:?}");
            assert_eq!(got.first(), Some(&(1, 1.0)));
            assert_eq!(got.len(), 3, "{got:?}");
        }
        // The best passage also when it is not the first one.
        let got = found(&ix, &query(&block("y"), |_| {}));
        assert_eq!(got.iter().filter(|(_, s)| *s == 1.0).count(), 2, "{got:?}");
    }

    #[test]
    fn score_mode_takes_the_best_passage_or_the_mean() {
        let ix = three();
        let x = block("x");
        let max = found(&ix, &query(&x, |d| score_mode(d, "max")));
        assert_eq!(max, found(&ix, &query(&x, |_| {})), "max is the default");
        let avg = found(&ix, &query(&x, |d| score_mode(d, "avg")));
        let of = |got: &[(u8, f32)], id: u8| got.iter().find(|(i, _)| *i == id).expect("found").1;
        // Document 3 is document 1's `y` passage alone: its score is that passage's.
        let mean = (1.0 + of(&avg, 3)) / 2.0;
        assert!((of(&avg, 1) - mean).abs() < 1e-6, "{avg:?}");
        assert_eq!((of(&max, 1), of(&avg, 2)), (1.0, of(&max, 2)));
        // With the mean, document 1 is no longer first for `y`: document 3 scores 1.
        let avg_y = found(&ix, &query(&block("y"), |d| score_mode(d, "avg")));
        assert_eq!(avg_y.first(), Some(&(3, 1.0)), "{avg_y:?}");
    }

    #[test]
    fn num_candidates_and_limit_count_documents() {
        // Ten documents of three equal passages each, ever farther from the query.
        let docs: Vec<(u8, &str, String)> = (0..10u8)
            .map(|i| {
                let one = format!("{} {}", block("q"), "far ".repeat(usize::from(i)));
                let words: Vec<&str> = one.split_whitespace().take(16).collect();
                let text = [words.join(" "), words.join(" "), words.join(" ")].join(" ");
                (i, "a", text)
            })
            .collect();
        let ix = index(&docs);
        let q = |c, l| query(&block("q"), |d| approximate(d, c, l));
        let got = found(&ix, &q(4, 4));
        assert_eq!(got.len(), 4, "four documents, not four passages: {got:?}");
        let ids: std::collections::BTreeSet<u8> = got.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), 4, "{got:?}");
        assert_eq!(found(&ix, &q(6, 3)).len(), 3);
        assert_eq!(found(&ix, &query(&block("q"), |d| super::set(d, "limit", 5))).len(), 5);
    }

    #[test]
    fn a_prefilter_reads_the_fields_of_the_document() {
        let ix = three();
        let a = Document::new().with("g", "a");
        let got = found(&ix, &query(&block("y"), |d| d.push("filter", a)));
        let ids: Vec<u8> = got.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), 2, "{got:?}");
        assert!(ids.contains(&1) && ids.contains(&3), "{got:?}");
    }

    #[test]
    fn nested_options_are_read() {
        let base = || query(&block("x"), |_| {});
        assert_eq!(base().score_mode, ScoreMode::Max);
        assert_eq!(query(&block("x"), |d| score_mode(d, "avg")).score_mode, ScoreMode::Avg);
        let parse = |edit: &dyn Fn(&mut Document)| {
            let mut d = Document::new()
                .with("index", "ve")
                .with("path", "body")
                .with("query", "gato")
                .with("exact", true)
                .with("limit", 10);
            edit(&mut d);
            VectorQuery::parse(&d).map(|q| q.score_mode).map_err(|e| e.0)
        };
        // The reference search server's words (1.70.6, 026 T203).
        let bad = parse(&|d| score_mode(d, "sum")).expect_err("refused");
        assert_eq!(
            bad,
            "scoreMode: \"sum\" is not supported. Accepted values are \"max\" or \"avg\""
        );
        let other = parse(&|d| d.push("nestedOptions", Document::new().with("x", 1)));
        assert!(other.expect_err("refused").contains("nestedOptions"));
        let shape = parse(&|d| d.push("nestedOptions", 5)).expect_err("refused");
        assert!(shape.contains("nestedOptions"), "{shape}");
        assert_eq!(parse(&|d| d.push("nestedOptions", Document::new())), Ok(ScoreMode::Max));
    }
}
