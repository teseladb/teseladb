//! `$vectorSearch` over the corpus measured on a 9.0.4 replica set with the reference search server 1.70.6
//! (01-11-2026): the documents of `scratchpad lane3g/v1.js`, query vector `[1, 0.2, 0.1]`.

use teseladb_bson::{Document, Value};

use super::*;
use crate::embed_source::testing::{FakeSource, fake_vector};

fn floats(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| Value::Double(*x)).collect())
}

/// The measured documents, keyed by their `_id`.
fn corpus() -> Vec<(Vec<u8>, Option<Document>)> {
    let d = |id: i32, v: Option<Value>, g: Value| {
        let mut doc = Document::new().with("_id", id);
        if let Some(v) = v {
            doc.push("v", v);
        }
        (vec![id as u8], Some(doc.with("g", g).with("n", id)))
    };
    vec![
        d(1, Some(floats(&[1.0, 0.0, 0.0])), "a".into()),
        d(2, Some(floats(&[0.0, 1.0, 0.0])), "b".into()),
        d(3, Some(floats(&[0.5, 0.5, 0.0])), "a".into()),
        d(4, Some(floats(&[1.0, 1.0, 1.0])), "b".into()),
        d(5, Some(floats(&[-1.0, 0.0, 0.5])), "a".into()),
        d(6, Some(floats(&[1.0, 2.0])), "a".into()),
        d(7, None, "b".into()),
        d(8, Some("str".into()), "a".into()),
        d(9, Some(floats(&[0.2, 0.3, 0.9])), Value::Array(vec!["a".into(), "b".into()])),
    ]
}

fn definition(similarity: &str) -> VectorDefinition {
    let field = |t: &str, p: &str| Value::Document(Document::new().with("type", t).with("path", p));
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", similarity);
    let def = Document::new().with(
        "fields",
        Value::Array(vec![Value::Document(vector), field("filter", "g"), field("filter", "n")]),
    );
    VectorDefinition::parse(&def).expect("valid")
}

fn indexer(similarity: &str) -> VectorIndexer {
    let mut ix = VectorIndexer::new(definition(similarity));
    ix.apply(corpus());
    ix
}

fn query(edit: impl FnOnce(&mut Document)) -> VectorQuery {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(&[1.0, 0.2, 0.1]))
        .with("numCandidates", 10)
        .with("limit", 10);
    edit(&mut d);
    VectorQuery::parse(&d).expect("valid")
}

/// `(_id, score)` of what `q` finds.
fn run(ix: &VectorIndexer, q: &VectorQuery) -> Vec<(i32, f64)> {
    ix.search(q)
        .expect("runs")
        .into_iter()
        .map(|f| match f.doc.get("_id") {
            Some(Value::Int32(id)) => (*id, f64::from(f.score)),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn ids(ix: &VectorIndexer, q: &VectorQuery) -> Vec<i32> {
    run(ix, q).into_iter().map(|(id, _)| id).collect()
}

#[test]
fn scores_like_the_reference() {
    let measured: [(&str, [(i32, f64); 6]); 3] = [
        (
            "euclidean",
            [
                (1, 0.9523810148239136),
                (3, 0.7407407164573669),
                (9, 0.43668124079704285),
                (4, 0.40816324949264526),
                (2, 0.37735846638679504),
                (5, 0.19230769574642181),
            ],
        ),
        (
            "cosine",
            [
                (1, 0.9879500865936279),
                (3, 0.9140393733978271),
                (4, 0.8662335276603699),
                (9, 0.6761487126350403),
                (2, 0.5975900292396545),
                (5, 0.0853860080242157),
            ],
        ),
        (
            "dotProduct",
            [
                (4, 1.1500000953674316),
                (1, 1.0),
                (3, 0.800000011920929),
                (9, 0.675000011920929),
                (2, 0.6000000238418579),
                (5, 0.025000005960464478),
            ],
        ),
    ];
    for (sim, want) in measured {
        let ix = indexer(sim);
        assert_eq!(ix.len(), 9);
        assert_eq!(run(&ix, &query(|_| {})), want.to_vec(), "{sim}");
        let exact = query(|d| {
            d.remove("numCandidates");
            d.push("exact", true);
        });
        assert_eq!(run(&ix, &exact), want.to_vec(), "{sim} exact");
    }
}

#[test]
fn limits_and_prefilters_like_the_reference() {
    let ix = indexer("euclidean");
    assert_eq!(ids(&ix, &query(|d| drop(d.insert("limit", 2)))), [1, 3]);
    let f = |f: Document| query(|d| d.push("filter", f));
    let op =
        |field: &str, op: &str, v: Value| Document::new().with(field, Document::new().with(op, v));
    assert_eq!(ids(&ix, &f(Document::new().with("g", "a"))), [1, 3, 9, 5]);
    let range = op("n", "$gte", 3.into())
        .with("g", Document::new().with("$in", Value::Array(vec!["b".into()])));
    assert_eq!(ids(&ix, &f(range)), [9, 4]);
    let or = Document::new().with(
        "$or",
        Value::Array(vec![
            Value::Document(Document::new().with("g", "b")),
            Value::Document(Document::new().with("n", 1)),
        ]),
    );
    assert_eq!(ids(&ix, &f(or)), [1, 9, 4, 2]);
    assert_eq!(ids(&ix, &f(op("n", "$eq", 3.into()))), [3]);
    assert_eq!(ids(&ix, &f(op("n", "$ne", 3.into()))), [1, 9, 4, 2, 5]);
    assert_eq!(ids(&ix, &f(op("g", "$nin", Value::Array(vec!["a".into()])))), [4, 2]);
    assert_eq!(ids(&ix, &f(op("n", "$exists", true.into()))), [1, 3, 9, 4, 2, 5]);
    assert_eq!(ids(&ix, &f(op("n", "$exists", false.into()))), Vec::<i32>::new());
    assert_eq!(ids(&ix, &f(op("n", "$not", Document::new().with("$gt", 3).into()))), [1, 3, 2]);
    assert_eq!(ids(&ix, &f(op("g", "$lt", "b".into()))), [1, 3, 9, 5]);
    assert_eq!(ids(&ix, &f(Document::new().with("g", Value::Null))), Vec::<i32>::new());
    assert_eq!(ids(&ix, &f(op("n", "$gt", "a".into()))), Vec::<i32>::new());
    assert_eq!(ids(&ix, &f(Document::new().with("n", 3.0))), [3]);
    let not_in =
        op("n", "$not", Document::new().with("$in", Value::Array(vec![1.into(), 2.into()])).into());
    assert_eq!(ids(&ix, &f(not_in)), [3, 9, 4, 5]);
    // Errors of the index come first.
    let bad = query(|d| drop(d.insert("path", "w")));
    assert_eq!(ix.search(&bad).expect_err("not vector").0, "w is not indexed as vector");
}

#[test]
fn segments_split_and_merge_without_changing_results() {
    let mut ix = indexer("cosine");
    let whole = run(&ix, &query(|_| {}));
    ix.reshape(&[(Vec::new(), vec![4]), (vec![4], vec![7]), (vec![7], Vec::new())]);
    assert_eq!(ix.segments(), 3);
    assert_eq!(ix.len(), 9);
    assert_eq!(run(&ix, &query(|_| {})), whole);
    let two = query(|d| drop(d.insert("limit", 2)));
    assert_eq!(ids(&ix, &two), [1, 3]);
    ix.reshape(&[]);
    assert_eq!(ix.segments(), 1);
    assert_eq!(run(&ix, &query(|_| {})), whole);
    // A delete and a replacement.
    ix.apply([
        (vec![1], None),
        (vec![2], Some(Document::new().with("_id", 2).with("v", floats(&[1.0, 0.2, 0.1])))),
    ]);
    assert_eq!(ids(&ix, &query(|d| drop(d.insert("limit", 2)))), [2, 3]);
    assert!(!ix.is_empty());
    assert_eq!(ix.definition().fields.len(), 3);
    // A key outside every segment is left out.
    ix.reshape(&[(vec![5], Vec::new())]);
    ix.apply([(vec![1], Some(Document::new().with("v", floats(&[1.0, 0.0, 0.0]))))]);
    assert_eq!(ix.len(), 5);
}

#[test]
fn reads_bson_vectors() {
    let mut f32_bytes = vec![FLOAT32, 0];
    for x in [1.0f32, 0.0, 0.0] {
        f32_bytes.extend_from_slice(&x.to_le_bytes());
    }
    let bin = |bytes: Vec<u8>| Value::Binary { subtype: VECTOR_SUBTYPE, bytes };
    assert_eq!(vector_of(&bin(f32_bytes)), Some(vec![1.0, 0.0, 0.0]));
    assert_eq!(vector_of(&bin(vec![INT8, 0, 1, 0xff])), Some(vec![1.0, -1.0]));
    assert_eq!(vector_of(&bin(vec![FLOAT32, 0, 1])), None);
    assert_eq!(vector_of(&bin(vec![0x10, 0, 1])), None);
    assert_eq!(vector_of(&Value::Binary { subtype: 0, bytes: vec![] }), None);
    assert_eq!(
        vector_of(&Value::Array(vec![Value::Int64(2), Value::Int32(1)])),
        Some(vec![2.0, 1.0])
    );
    assert_eq!(vector_of(&Value::Array(vec!["a".into()])), None);
    let mut ix = VectorIndexer::new(definition("euclidean"));
    let mut bytes = vec![FLOAT32, 0];
    for x in [1.0f32, 0.2, 0.1] {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    ix.apply([(vec![1], Some(Document::new().with("_id", 1).with("v", bin(bytes))))]);
    assert_eq!(run(&ix, &query(|_| {})), vec![(1, 1.0)]);
}

/// Equal scores go in `_id` order, a segment whose range stays keeps its graph, and an empty
/// segment finds nothing.
#[test]
fn ties_kept_segments_and_empty_segments() {
    let mut ix = VectorIndexer::new(definition("euclidean"));
    let same = |id: i32| {
        let d = Document::new().with("_id", id).with("v", floats(&[1.0, 0.0, 0.0]));
        (vec![id as u8], Some(d))
    };
    ix.apply([same(3), same(1), same(2)]);
    assert_eq!(ids(&ix, &query(|_| {})), [1, 2, 3]);
    // A document without `_id` keeps its place among the ties.
    ix.apply([(vec![4], Some(Document::new().with("v", floats(&[1.0, 0.0, 0.0]))))]);
    assert_eq!(ix.search(&query(|_| {})).expect("runs").len(), 4);
    ix.reshape(&[(Vec::new(), vec![3]), (vec![3], Vec::new())]);
    let four =
        [(Vec::new(), vec![3]), (vec![3], vec![4]), (vec![4], vec![9]), (vec![9], Vec::new())];
    ix.reshape(&four);
    assert_eq!(ix.segments(), 4);
    assert_eq!(ix.search(&query(|_| {})).expect("runs").len(), 4);
}

/// Deterministic pseudo-random vectors (SplitMix64) with components in [-1, 1).
fn random_vectors(n: usize, dims: usize, seed: u64) -> Vec<Vec<f64>> {
    let mut s = seed;
    let mut next = move || {
        s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f64 / (1u64 << 23) as f64 * 2.0 - 1.0
    };
    (0..n).map(|_| (0..dims).map(|_| next()).collect()).collect()
}

const DIMS: usize = 16;

fn wide_definition() -> VectorDefinition {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", DIMS as i32)
        .with("similarity", "euclidean");
    let def = Document::new().with("fields", Value::Array(vec![Value::Document(vector)]));
    VectorDefinition::parse(&def).expect("valid")
}

/// Document `id` with vector `v`, under a key in `_id` order.
fn numbered(id: usize, v: &[f64]) -> (Vec<u8>, Option<Document>) {
    let doc = Document::new().with("_id", id as i32).with("v", floats(v));
    ((id as u32).to_be_bytes().to_vec(), Some(doc))
}

fn key(id: usize) -> Vec<u8> {
    (id as u32).to_be_bytes().to_vec()
}

fn near(v: &[f64], limit: i32, exact: bool) -> VectorQuery {
    let mut d =
        Document::new().with("index", "ve").with("path", "v").with("queryVector", floats(v));
    d = d.with("limit", limit);
    d = if exact { d.with("exact", true) } else { d.with("numCandidates", limit * 10) };
    VectorQuery::parse(&d).expect("valid")
}

/// The mean recall@10 of `ix` over `queries` against the exact search.
fn recall(ix: &VectorIndexer, queries: &[Vec<f64>]) -> f64 {
    let (mut hits, mut total) = (0, 0);
    for q in queries {
        let want = ids(ix, &near(q, 10, true));
        let got = ids(ix, &near(q, 10, false));
        hits += want.iter().filter(|d| got.contains(d)).count();
        total += want.len();
    }
    hits as f64 / total as f64
}

/// Documents linked into every graph of `ix` so far: the work of building it.
fn insertions(ix: &VectorIndexer) -> u64 {
    ix.segments.iter().flat_map(|s| &s.graphs).map(|g| g.hnsw.insertions()).sum()
}

fn dead(ix: &VectorIndexer) -> usize {
    ix.segments.iter().map(|s| s.dead).sum()
}

/// Linking documents one change at a time, in an order that is not the key order, finds what a
/// segment built whole in key order finds.
#[test]
fn incremental_links_find_what_a_whole_build_finds() {
    let n = 1_500;
    let data = random_vectors(n, DIMS, 11);
    let queries = random_vectors(50, DIMS, 12);
    let mut ix = VectorIndexer::new(wide_definition());
    for i in 0..n {
        let id = i * 7_919 % n;
        ix.apply([numbered(id, &data[id])]);
    }
    assert_eq!((ix.len(), insertions(&ix), dead(&ix)), (n, n as u64, 0));
    let mut whole = ix.clone();
    let fields = whole.fields.clone();
    whole.segments.iter_mut().for_each(|s| s.rebuild(&fields));
    let (linked, built) = (recall(&ix, &queries), recall(&whole, &queries));
    assert!(linked >= 0.95, "incremental recall {linked}");
    assert!(linked >= built - 0.01, "incremental {linked}, whole {built}");
    // The same changes in the same order build the same graph.
    let mut again = VectorIndexer::new(wide_definition());
    for i in 0..n {
        let id = i * 7_919 % n;
        again.apply([numbered(id, &data[id])]);
    }
    let graph = |ix: &VectorIndexer| ix.segments[0].graphs[0].hnsw.encode();
    assert_eq!(graph(&again), graph(&ix));
}

/// Deleted and replaced versions stay in the graph as tombstones and are never returned; past
/// the share of tombstones the segment is built again without them.
#[test]
fn deleted_and_replaced_versions_are_never_returned() {
    let n = 400;
    let data = random_vectors(n, DIMS, 21);
    let mut ix = VectorIndexer::new(wide_definition());
    ix.apply((0..n).map(|i| numbered(i, &data[i])));
    let far = [5.0; DIMS];
    let deleted: Vec<usize> = (0..n).step_by(10).collect();
    let replaced: Vec<usize> = (1..n).step_by(10).collect();
    ix.apply(deleted.iter().map(|&i| (key(i), None)));
    ix.apply(replaced.iter().map(|&i| numbered(i, &far)));
    assert_eq!((ix.len(), dead(&ix)), (n - deleted.len(), deleted.len() + replaced.len()));
    let current = |id: i32| match id as usize {
        i if replaced.contains(&i) => far.to_vec(),
        i => data[i].clone(),
    };
    let check = |ix: &VectorIndexer, q: &[f64], exact: bool| {
        let found = run(ix, &near(q, 50, exact));
        assert_eq!(found.len(), 50);
        for (id, score) in found {
            assert!(!deleted.contains(&(id as usize)), "deleted {id} returned");
            let v: Vec<f32> = current(id).iter().map(|x| *x as f32).collect();
            let q: Vec<f32> = q.iter().map(|x| *x as f32).collect();
            assert_eq!(score, f64::from(Similarity::Euclidean.score(&v, &q)), "{id}");
        }
    };
    for &i in deleted.iter().chain(&replaced).take(20) {
        check(&ix, &data[i], true);
        check(&ix, &data[i], false);
    }
    // The replaced documents are found at their new vector, all copies of the same one: in the
    // graph and once built again whole.
    let replaced_ids: Vec<i32> = replaced.iter().map(|&i| i as i32).collect();
    let at_far = near(&far, replaced.len() as i32, false);
    assert_eq!(ids(&ix, &at_far), replaced_ids);
    let mut whole = ix.clone();
    let fields = whole.fields.clone();
    whole.segments.iter_mut().for_each(|s| s.rebuild(&fields));
    assert_eq!(ids(&whole, &at_far), replaced_ids);
    // More than a quarter of the nodes as tombstones builds the segment again, in key order.
    ix.apply((2..n).step_by(10).map(|i| (key(i), None)));
    assert_eq!(dead(&ix), 0);
    assert_eq!(ix.segments[0].nodes.len(), ix.len());
    assert!(ix.segments[0].docs.values().enumerate().all(|(i, d)| d.node as usize == i));
    check(&ix, &data[3], false);
}

/// The work of building grows with the changes, not with their square: one document per change,
/// then one replacement per change, then deletes.
#[test]
fn building_costs_grow_linearly_with_the_changes() {
    let cost = |n: usize| {
        let data = random_vectors(n, DIMS, 31);
        let mut ix = VectorIndexer::new(wide_definition());
        for (i, v) in data.iter().enumerate() {
            ix.apply([numbered(i, v)]);
        }
        assert_eq!(insertions(&ix), n as u64, "one link per new document");
        for (i, v) in data.iter().enumerate() {
            ix.apply([numbered(i, &v.iter().map(|x| -x).collect::<Vec<_>>())]);
        }
        for i in (0..n).step_by(2) {
            ix.apply([(key(i), None)]);
        }
        insertions(&ix)
    };
    let (small, large) = (cost(200), cost(400));
    // Each change links at most a few documents, rebuilds included.
    assert!(small <= 4 * 200 * 2, "{small}");
    assert!(large <= 4 * 400 * 2, "{large}");
    assert!(large as f64 <= 2.2 * small as f64, "200: {small}, 400: {large}");
}

/// Splitting and merging ranges reshapes the segments whose range changes (`reshape.rs`): a query finds the same, and
/// no tombstone travels.
#[test]
fn reshaping_changes_the_segments_whose_range_changes() {
    let n = 300;
    let data = random_vectors(n, DIMS, 41);
    let mut ix = VectorIndexer::new(wide_definition());
    for (i, v) in data.iter().enumerate() {
        ix.apply([numbered(i, v)]);
    }
    ix.apply((0..n).step_by(7).map(|i| (key(i), None)));
    assert!(dead(&ix) > 0);
    let q = near(&data[5], 10, true);
    let before = run(&ix, &q);
    ix.reshape(&[(Vec::new(), key(150)), (key(150), Vec::new())]);
    assert_eq!((ix.segments(), dead(&ix)), (2, 0));
    assert_eq!(run(&ix, &q), before);
    // A segment whose range stays keeps its graph and its tombstones.
    ix.apply([(key(1), None)]);
    let kept = ix.segments[0].graphs[0].hnsw.encode();
    ix.reshape(&[(Vec::new(), key(150)), (key(150), key(200)), (key(200), Vec::new())]);
    assert_eq!((ix.segments(), dead(&ix)), (3, 1));
    assert_eq!(ix.segments[0].graphs[0].hnsw.encode(), kept);
    let found = ids(&ix, &q);
    assert_eq!(found.len(), 10);
    assert!(!found.contains(&1));
}

/// Dimensions of the `autoEmbed` field of [`auto_definition`].
pub(crate) const AUTO_DIMS: i64 = 4;

/// A `vectorSearch` index with an `autoEmbed` field over `body` (euclidean, so that a vector
/// equal to the query scores 1) and a `vector` field `v`, checked against a catalog with the
/// static model.
fn auto_definition() -> VectorDefinition {
    use crate::definition::{
        CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState,
        TYPE_AUTO_EMBED,
    };
    let model = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
    let auto = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "body")
        .with("model", model)
        .with("modality", MODALITY_TEXT)
        .with("numDimensions", AUTO_DIMS)
        .with("similarity", "euclidean");
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let fields = Value::Array(vec![Value::Document(auto), Value::Document(vector)]);
    let models = [CatalogModel {
        name: model.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: AUTO_DIMS,
        matryoshka_dimensions: Vec::new(),
        max_tokens: None,
        normalized: true,
    }];
    let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
    VectorDefinition::parse_with(&Document::new().with("fields", fields), &ctx).expect("valid")
}

fn body(id: i32, body: impl Into<Value>) -> (Vec<u8>, Option<Document>) {
    (vec![id as u8], Some(Document::new().with("_id", id).with("body", body)))
}

/// An exact query with text over `body`, embedded as the coordinator embeds it: `text`'s vector.
fn text_query(text: &str) -> VectorQuery {
    let d = Document::new()
        .with("index", "ve")
        .with("path", "body")
        .with("query", Document::new().with("text", text))
        .with("exact", true)
        .with("limit", 10);
    let mut q = VectorQuery::parse(&d).expect("valid");
    q.vector = fake_vector(text, AUTO_DIMS as usize);
    q
}

/// 026 FR-031 (T091): a version with text gives the vector of its text to the segment, and a
/// query with that text finds it first with the score of an equal vector.
#[test]
fn a_version_with_text_gives_its_vector_to_the_segment() {
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    ix.apply_with([body(1, "gato negro"), body(2, "perro blanco")], &mut source);
    let want = fake_vector("gato negro", AUTO_DIMS as usize);
    assert_eq!(ix.vector(&[1], "body"), Some(&want[..]));
    let other = fake_vector("perro blanco", AUTO_DIMS as usize);
    assert_eq!(ix.vector(&[2], "body"), Some(&other[..]));
    let found = run(&ix, &text_query("gato negro"));
    assert_eq!(found.first(), Some(&(1, 1.0)));
    assert_eq!(found.len(), 2);
    assert!(found[1].1 < 1.0, "{found:?}");
    // One job a field, reused for every document.
    assert_eq!(source.jobs(), 1);
}

/// 026 FR-034 (T091): only strings are embedded. A value of another type, a missing field, an
/// empty string and an array (no `chunking`) give no vector, and the write goes on.
#[test]
fn values_that_are_not_text_give_no_vector() {
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    let missing = (vec![2], Some(Document::new().with("_id", 2)));
    let array = Value::Array(vec!["gato".into(), "perro".into()]);
    let changes = vec![
        body(1, 5),
        missing,
        body(3, ""),
        body(4, array),
        body(5, Document::new().with("t", "gato")),
        body(6, Value::Null),
    ];
    ix.apply_with(changes, &mut source);
    assert_eq!(ix.len(), 6);
    for k in 1..=6u8 {
        assert_eq!(ix.vector(&[k], "body"), None, "{k}");
    }
    assert_eq!(run(&ix, &text_query("gato")), []);
    assert_eq!(source.steps(), 0);
}

/// 026 FR-031 (T091): a new version retires the vector of the one before, and a deletion retires
/// every vector of the document.
#[test]
fn new_versions_and_deletions_retire_the_vectors() {
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    ix.apply_with([body(1, "gato")], &mut source);
    ix.apply_with([body(1, "perro")], &mut source);
    let perro = fake_vector("perro", AUTO_DIMS as usize);
    assert_eq!(ix.vector(&[1], "body"), Some(&perro[..]));
    let found = run(&ix, &text_query("gato"));
    assert_eq!(found.len(), 1);
    assert!(found[0].1 < 1.0, "{found:?}");
    assert_eq!(run(&ix, &text_query("perro")), [(1, 1.0)]);
    // A version without text retires the vector too.
    ix.apply_with([body(1, 7)], &mut source);
    assert_eq!(ix.vector(&[1], "body"), None);
    assert_eq!(run(&ix, &text_query("perro")), []);
    ix.apply_with([body(1, "perro")], &mut source);
    ix.apply_with([(vec![1], None)], &mut source);
    assert_eq!(ix.vector(&[1], "body"), None);
    assert!(ix.is_empty());
    assert_eq!(run(&ix, &text_query("perro")), []);
}

/// 026 FR-028 (T091): the job advances in steps of the source's token budget, and the vector is
/// the same with any budget.
#[test]
fn the_vector_does_not_depend_on_the_step_budget() {
    let text = "uno dos tres cuatro cinco seis siete ocho nueve diez once doce";
    let mut small = FakeSource::new(1);
    let mut large = FakeSource::new(1000);
    let mut a = VectorIndexer::new(auto_definition());
    let mut b = VectorIndexer::new(auto_definition());
    a.apply_with([body(1, text)], &mut small);
    b.apply_with([body(1, text)], &mut large);
    assert_eq!(a.vector(&[1], "body"), b.vector(&[1], "body"));
    assert!(a.vector(&[1], "body").is_some());
    assert_eq!((small.steps(), large.steps()), (12, 1));
}

/// 026 FR-035 (T091): a split or a merge of ranges keeps the vectors without embedding again, and
/// so does rebuilding a segment with many tombstones.
#[test]
fn reshaping_keeps_the_vectors_without_embedding_again() {
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    let texts: Vec<String> = (0..40).map(|i| format!("texto {i} palabra{}", i % 7)).collect();
    ix.apply_with(texts.iter().enumerate().map(|(i, t)| body(i as i32, t.as_str())), &mut source);
    let steps = source.steps();
    ix.reshape(&[(Vec::new(), vec![20]), (vec![20], Vec::new())]);
    ix.apply_with((0..30).map(|i| (vec![i as u8], None)), &mut source);
    ix.reshape(&[]);
    assert_eq!(source.steps(), steps);
    assert_eq!(ix.len(), 10);
    for (i, t) in texts.iter().enumerate().skip(30) {
        let want = fake_vector(t, AUTO_DIMS as usize);
        assert_eq!(ix.vector(&[i as u8], "body"), Some(&want[..]), "{i}");
    }
    let found = run(&ix, &text_query(&texts[33]));
    assert_eq!(found.first(), Some(&(33, 1.0)));
    assert!(found[1..].iter().all(|(_, score)| *score < 1.0), "{found:?}");
}

/// 026 FR-035 (T098): the embedded vectors go to the dumped segments, a passage per embedded text, and come back when
/// the segments are loaded, after a split and a merge too, without embedding again; the `vector` field is read again
/// from the documents. The loaded index finds what the one dumped finds.
#[test]
fn dumped_segments_keep_the_embedded_vectors() {
    use crate::segment::file::Segment as File;
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    let texts: Vec<String> = (0..40).map(|i| format!("texto {i} palabra{}", i % 7)).collect();
    let docs = texts.iter().enumerate().map(|(i, t)| {
        let doc = Document::new().with("_id", i as i32).with("body", t.as_str());
        let v = if i % 2 == 0 { floats(&[1.0, i as f64, 0.0]) } else { Value::Null };
        (vec![i as u8], Some(doc.with("v", v)))
    });
    ix.apply_with(docs, &mut source);
    ix.apply_with([body(40, 7)], &mut source);
    ix.apply_with((0..5).map(|i| (vec![i as u8], None)), &mut source);
    let steps = source.steps();
    let mark = teseladb_keys::Hlc { physical: 3, logical: 1 };
    let near_v = |ix: &VectorIndexer| {
        let d = Document::new()
            .with("index", "ve")
            .with("path", "v")
            .with("queryVector", floats(&[1.0, 0.2, 0.1]))
            .with("exact", true)
            .with("limit", 50);
        ids(ix, &VectorQuery::parse(&d).expect("valid"))
    };
    for cuts in [&[][..], &[20, 30][..], &[][..]] {
        let bounds: Vec<(Vec<u8>, Vec<u8>)> = match cuts {
            [] => Vec::new(),
            _ => vec![(Vec::new(), vec![20]), (vec![20], vec![30]), (vec![30], Vec::new())],
        };
        ix.reshape(&bounds);
        let files = ix.dump(mark);
        assert_eq!(files.len(), ix.segments());
        assert!(files.iter().all(|f| VectorIndexer::applied_of(&f.bytes) == Ok(mark)));
        let loaded = VectorIndexer::load(auto_definition(), &files).expect("loaded");
        assert_eq!((loaded.len(), loaded.passages_indexed()), (ix.len(), ix.passages_indexed()));
        for (i, t) in texts.iter().enumerate().skip(5) {
            let want = fake_vector(t, AUTO_DIMS as usize);
            assert_eq!(loaded.vector(&[i as u8], "body"), Some(&want[..]), "{i}");
        }
        assert_eq!(loaded.vector(&[40], "body"), None);
        assert_eq!(run(&loaded, &text_query(&texts[33])), run(&ix, &text_query(&texts[33])));
        assert_eq!(near_v(&loaded), near_v(&ix));
        // The passages of `body`: one a document with a vector, in key order.
        let first = File::open(&files[0].bytes).expect("a segment");
        let rows = first.passages("body").expect("passages of body");
        assert_eq!((rows[0].doc, rows[0].ordinal, rows[0].start), (0, 0, 0));
        assert_eq!(rows[0].end as usize, texts[5].len());
    }
    assert_eq!(source.steps(), steps);
    // Files whose ranges do not follow each other do not load.
    ix.reshape(&[(Vec::new(), vec![20]), (vec![20], Vec::new())]);
    let mut files = ix.dump(mark);
    files.reverse();
    assert!(VectorIndexer::load(auto_definition(), &files).is_err());
}

/// 026 FR-028, FR-035: a dump writes the graph each segment holds, its nodes numbered as the file's passages (in key
/// order), instead of linking every passage again. A build of an index wrote its file as it went and linked the whole
/// graph each time on its core, which then answered no command for seconds, more with every write (lane e026-jl).
/// With tombstones the file keeps the graph without their nodes ([`a_dump_drops_the_tombstones_from_the_graph`]).
#[test]
fn a_dump_writes_the_graph_its_segment_holds() {
    use crate::segment::file::Segment as File;
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    // Linked in the reverse order of their keys: the graph's order is not the file's.
    for i in (0..60).rev() {
        ix.apply_with([body(i, format!("texto {i} palabra{}", i % 7))], &mut source);
    }
    let mark = teseladb_keys::Hlc { physical: 3, logical: 1 };
    let file_graph = |ix: &VectorIndexer| {
        let files = ix.dump(mark);
        let file = File::open(&files[0].bytes).expect("a segment");
        file.vectors("body").expect("a graph").encode()
    };
    let s = &ix.segments[0];
    let order: Vec<u32> = (0..60u32).rev().collect();
    let held = s.graphs[0].hnsw.renumbered(&order).expect("a permutation");
    assert_eq!(file_graph(&ix), held.encode());
    // The file loads into the same index.
    let loaded = VectorIndexer::load(auto_definition(), &ix.dump(mark)).expect("loaded");
    let q = text_query("texto 33 palabra5");
    assert_eq!(run(&loaded, &q), run(&ix, &q));
    // A deletion leaves a tombstone, which the file leaves out.
    ix.apply_with([(vec![7], None)], &mut source);
    let loaded = VectorIndexer::load(auto_definition(), &ix.dump(mark)).expect("loaded");
    assert_eq!((loaded.len(), loaded.passages_indexed()), (59, 59));
    assert_eq!(run(&loaded, &q), run(&ix, &q));
}

/// 026 FR-028, FR-035: after updates and deletions the dump writes the segment's graph without the nodes of the
/// versions they left behind, each node next to one of them taking its neighbours, and links nothing: the file's graph
/// is the segment's, compacted. Before, a segment with a tombstone linked the file's graph over every passage again,
/// on the core and under the sessions' lock, at each write of the file after 1,024 changes.
#[test]
fn a_dump_drops_the_tombstones_from_the_graph() {
    use crate::segment::file::Segment as File;
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    // Linked in the reverse order of their keys: node 59 - k is the document of key k.
    for i in (0..60).rev() {
        ix.apply_with([body(i, format!("texto {i} palabra{}", i % 7))], &mut source);
    }
    // Key 7 deleted, keys 9 and 20 replaced: nodes 52, 50 and 39 are tombstones, 60 and 61 the new versions.
    ix.apply_with([(vec![7], None)], &mut source);
    ix.apply_with([body(9, "texto nuevo nueve"), body(20, "texto nuevo veinte")], &mut source);
    let s = &ix.segments[0];
    assert_eq!(s.dead, 3, "tombstones, below the share that builds the segment again");
    let node = |k: u32| match k {
        9 => 60,
        20 => 61,
        k => 59 - k,
    };
    let order: Vec<u32> = (0..60u32).filter(|&k| k != 7).map(node).collect();
    let held = s.graphs[0].hnsw.compacted(&order).expect("live nodes once each");
    let mark = teseladb_keys::Hlc { physical: 3, logical: 1 };
    let files = ix.dump(mark);
    let file = File::open(&files[0].bytes).expect("a segment");
    assert_eq!(file.vectors("body").expect("a graph").encode(), held.encode());
    let loaded = VectorIndexer::load(auto_definition(), &files).expect("loaded");
    assert_eq!((loaded.len(), loaded.passages_indexed()), (59, 59));
    for text in ["texto 33 palabra5", "texto nuevo nueve", "texto 8 palabra1"] {
        assert_eq!(run(&loaded, &text_query(text)), run(&ix, &text_query(text)), "{text}");
    }
}

/// 026 FR-047 (T091): an index without an automatic embedding field creates no job and takes no
/// step, and indexes as it did.
#[test]
fn an_index_without_auto_embed_runs_no_embedding_code() {
    let mut source = FakeSource::new(64);
    let mut with = VectorIndexer::new(definition("euclidean"));
    with.apply_with(corpus(), &mut source);
    assert_eq!((source.jobs(), source.steps()), (0, 0));
    let plain = indexer("euclidean");
    assert_eq!(run(&with, &query(|_| {})), run(&plain, &query(|_| {})));
}

/// 026 FR-045, FR-071: the index knows the passages it holds now, one per embedded text until `chunking`: a new
/// version or a deletion takes its document's away, a text that gives no vector adds none, and rebuilding segments,
/// splitting and merging ranges keep the count.
#[test]
fn the_index_knows_the_passages_it_holds() {
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    assert_eq!(ix.passages_indexed(), 0);
    let texts: Vec<String> = (0..40).map(|i| format!("texto {i}")).collect();
    ix.apply_with(texts.iter().enumerate().map(|(i, t)| body(i as i32, t.as_str())), &mut source);
    ix.apply_with([body(40, "   "), body(41, 7)], &mut source);
    assert_eq!(ix.passages_indexed(), 40);
    ix.apply_with([body(0, "otro texto"), body(1, 9)], &mut source);
    assert_eq!(ix.passages_indexed(), 39, "a version without text takes its passage away");
    ix.reshape(&[(Vec::new(), vec![20]), (vec![20], Vec::new())]);
    assert_eq!(ix.passages_indexed(), 39);
    // Deleting most documents rebuilds the segments with many tombstones.
    ix.apply_with((2..32).map(|i| (vec![i as u8], None)), &mut source);
    assert_eq!(ix.passages_indexed(), 9);
    ix.reshape(&[]);
    assert_eq!(ix.passages_indexed(), 9);
    assert_eq!(VectorIndexer::new(definition("euclidean")).passages_indexed(), 0);
}

/// 026 FR-045: the index counts what it embedded, for the metrics of its index: the tokens its jobs read, a passage
/// per text with its vector and a document whose text gave no vector. Taking the counts leaves them at zero, and a
/// version without text counts nothing.
#[test]
fn the_index_counts_what_it_embedded_until_the_counts_are_taken() {
    use crate::embed_source::EmbedTally;
    let mut ix = VectorIndexer::new(auto_definition());
    assert_eq!(ix.embed_models(), [teseladb_names::MODEL_STATIC_MULTILINGUAL_1]);
    let mut source = FakeSource::new(2);
    let changes = [body(1, "gato negro grande"), body(2, "perro"), body(3, "   "), body(4, 5)];
    ix.apply_with(changes, &mut source);
    let want = EmbedTally { tokens: 4, passages: 2, documents_failed: 1, ..EmbedTally::default() };
    assert_eq!(ix.take_tally(), want);
    assert_eq!(ix.take_tally(), EmbedTally::default());
    ix.apply_with([body(2, "perro blanco")], &mut source);
    assert_eq!(ix.take_tally().tokens, 2);
    // Without a source nothing is embedded, and nothing counts.
    ix.apply([body(5, "raton")]);
    assert_eq!(ix.take_tally(), EmbedTally::default());
    assert!(VectorIndexer::new(definition("euclidean")).embed_models().is_empty());
}

/// 026 FR-053: the search of one range of a SQL statement finds the keys of its span only, among the documents the
/// statement's prefilter accepts, over segments cut by other ranges as well; the whole span with every document
/// accepted finds what `$vectorSearch` finds.
#[test]
fn a_search_within_a_span_finds_its_keys_among_those_accepted() {
    let mut ix = indexer("euclidean");
    let all = |_: &[u8]| true;
    let whole = query(|_| {});
    let found = |ix: &VectorIndexer, span: (&[u8], &[u8]), accept: &dyn Fn(&[u8]) -> bool| {
        let keys: Vec<u8> =
            ix.search_in(&whole, span, accept).expect("runs").iter().map(|f| f.key[0]).collect();
        keys
    };
    let everything: Vec<u8> = ix.search(&whole).expect("runs").iter().map(|f| f.key[0]).collect();
    assert_eq!(found(&ix, (&[], &[]), &all), everything);
    assert_eq!(found(&ix, (&[3], &[6]), &all), [3, 4, 5], "keys 3 to 5, nearest first");
    assert_eq!(found(&ix, (&[4], &[]), &all), [9, 4, 5]);
    // The documents of group `a` only, as a prefilter the index does not know reads them.
    let group_a = |bytes: &[u8]| {
        RawDoc::from_bytes(bytes)
            .ok()
            .and_then(|d| d.get("g"))
            .is_some_and(|g| g == teseladb_bson::RawValue::String("a"))
    };
    assert_eq!(found(&ix, (&[], &[]), &group_a), [1, 3, 5]);
    // Over three segments, the same keys.
    ix.reshape(&[(Vec::new(), vec![4]), (vec![4], vec![7]), (vec![7], Vec::new())]);
    assert_eq!(found(&ix, (&[3], &[6]), &all), [3, 4, 5]);
    assert_eq!(found(&ix, (&[], &[]), &all), everything);
    let exact = query(|d| {
        d.remove("numCandidates");
        d.push("exact", true);
    });
    let keys: Vec<u8> =
        ix.search_in(&exact, (&[2], &[5]), &all).expect("runs").iter().map(|f| f.key[0]).collect();
    assert_eq!(keys, [3, 4, 2]);
}

/// F018 of the functional tests: the segments of a collection with partitions follow the spans of each partition,
/// with keys of other collections between them (025 FR-045), and their file reads back as written, vectors and
/// graphs included. Before, a read back asked the segments to chain end to start and refused the file: the node took
/// the index for one it had never built and embedded every document again from the start each time it read it back
/// (an index written out of memory, a restart), and its lag never came down.
#[test]
fn segments_over_spans_with_gaps_read_back_whole() {
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    ix.reshape(&[(vec![0], vec![20]), (vec![30], vec![50])]);
    let keys = (0..20).chain(30..50);
    ix.apply_with(keys.map(|i| body(i, format!("texto {i} palabra{}", i % 7))), &mut source);
    let steps = source.steps();
    let mark = teseladb_keys::Hlc { physical: 3, logical: 1 };
    let files = ix.dump(mark);
    assert_eq!(files.len(), 2);
    let loaded = VectorIndexer::load(auto_definition(), &files).expect("loaded");
    assert_eq!((loaded.len(), loaded.passages_indexed()), (ix.len(), ix.passages_indexed()));
    let q = text_query("texto 33 palabra5");
    assert_eq!(run(&loaded, &q), run(&ix, &q));
    assert_eq!(source.steps(), steps, "nothing embedded again");
    // Spans that overlap still make no index.
    let mut overlapping = files.clone();
    overlapping[1].start = vec![10];
    assert!(VectorIndexer::load(auto_definition(), &overlapping).is_err());
}

pub(crate) mod derived;
mod flat;
mod late;
mod matryoshka;
mod memory;
mod nested;
mod options;
pub(crate) mod passages;
mod rabitq;
mod recall;
mod rekey;
mod reshape;
mod settle;
mod stored;
mod trace;
