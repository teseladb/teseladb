//! `createSearchIndexes`, `listSearchIndexes`, `updateSearchIndex` and `dropSearchIndex` (011
//! FR-008, T038): the answers and errors of a 9.0.4 replica set with the reference search server
//! 1.70.6 (measured 01-11-2026).

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_meta::indexes::{IndexCommand, SearchModelPin};
use teseladb_names::{
    MODEL_CROSS_ENCODER_EN_1, MODEL_ENCODER_EN_1, MODEL_ENCODER_EN_2, MODEL_PREFIX,
    MODEL_STATIC_MULTILINGUAL_1, PROVIDER_MODEL_GEN4,
};
use teseladb_search::definition::{
    CatalogModel, MODALITY_TEXT, ModelKind, ModelLevel, ModelState, TYPE_AUTO_EMBED,
};
use teseladb_wire::commands::search_indexes::EmbedCatalog;

const DB: &str = "t";

fn arr(v: Vec<Document>) -> Value {
    Value::Array(v.into_iter().map(Value::Document).collect())
}

fn dynamic(on: bool) -> Document {
    Document::new().with("mappings", Document::new().with("dynamic", on))
}

fn index(name: &str, definition: Document) -> Document {
    Document::new().with("name", name).with("definition", definition)
}

fn create(m: &mut Mem, coll: &str, specs: Vec<Document>) -> Document {
    m.run(DB, Document::new().with("createSearchIndexes", coll).with("indexes", arr(specs)))
}

fn error(r: &Document) -> (i32, String) {
    match (r.get("code"), r.get("errmsg")) {
        (Some(Value::Int32(c)), Some(Value::String(m))) => (*c, m.clone()),
        _ => panic!("no error: {r:?}"),
    }
}

fn batch(r: &Document) -> Vec<Document> {
    let Value::Array(b) = field(r, "cursor.firstBatch") else { panic!("{r:?}") };
    b.iter()
        .map(|v| match v {
            Value::Document(d) => d.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

fn list(m: &mut Mem, extra: &[(&str, Value)]) -> Document {
    let mut cmd = Document::new().with("listSearchIndexes", "c");
    for (k, v) in extra {
        cmd.push(*k, v.clone());
    }
    m.run(DB, cmd)
}

fn with_collection() -> Mem {
    let mut m = Mem::new();
    m.now = 1_793_559_095_123;
    let docs = arr(vec![doc(&[("_id", 1.into()), ("t", "hola mundo".into())])]);
    m.run(DB, Document::new().with("insert", "c").with("documents", docs));
    m
}

fn id_of(r: &Document, i: usize) -> String {
    let Value::Array(created) = field(r, "indexesCreated") else { panic!("{r:?}") };
    let Some(Value::Document(d)) = created.get(i) else { panic!("{r:?}") };
    match d.get("id") {
        Some(Value::String(s)) => s.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn indexes_are_created_listed_and_given_back_when_asked_again() {
    let mut m = with_collection();
    let r = create(&mut m, "c", vec![index("i1", dynamic(true))]);
    let id = id_of(&r, 0);
    assert_eq!(id.len(), 24);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)));
    // The same name and definition again gives the same index.
    assert_eq!(id_of(&create(&mut m, "c", vec![index("i1", dynamic(true))]), 0), id);
    // Without a name the index is `default`.
    let unnamed = Document::new().with("definition", dynamic(true));
    let r = create(&mut m, "c", vec![unnamed]);
    let Value::Array(created) = field(&r, "indexesCreated") else { panic!() };
    assert_eq!(created.len(), 1);
    assert_eq!(field(&r, "indexesCreated.0.name"), &Value::from("default"));
    let all = batch(&list(&mut m, &[]));
    assert_eq!(all.len(), 2);
    let first = &all[0];
    let version =
        Document::new().with("version", 0).with("createdAt", Value::DateTime(1_793_559_095_000));
    // Built over the collection's documents when created: `READY`, with what this node serves
    // (measured: the definition completed with `fields: {}`).
    let completed = Document::new()
        .with("mappings", Document::new().with("dynamic", true).with("fields", Document::new()));
    let main = Document::new()
        .with("status", "READY")
        .with("queryable", true)
        .with("definitionVersion", version.clone())
        .with("definition", completed);
    let detail = Document::new()
        .with("hostname", "000000000000000000000001")
        .with("status", "READY")
        .with("queryable", true)
        .with("mainIndex", main);
    let want = Document::new()
        .with("id", id.clone())
        .with("name", "i1")
        .with("type", "search")
        .with("status", "READY")
        .with("queryable", true)
        .with("latestDefinitionVersion", version)
        .with("latestDefinition", dynamic(true))
        .with("statusDetail", Value::Array(vec![Value::Document(detail)]));
    assert_eq!(first, &want);
    assert_eq!(field(&list(&mut m, &[]), "cursor.ns"), &Value::from("t.c"));
    assert_eq!(field(&list(&mut m, &[]), "cursor.id"), &Value::Int64(0));
    // By name or by identifier.
    assert_eq!(batch(&list(&mut m, &[("name", "i1".into())])), vec![want.clone()]);
    assert_eq!(batch(&list(&mut m, &[("id", id.into())])), vec![want]);
    assert!(batch(&list(&mut m, &[("name", "nope".into())])).is_empty());
    assert!(batch(&list(&mut m, &[("id", "6ae78b5a64236d09bf4d2903".into())])).is_empty());
}

#[test]
fn a_create_with_one_wrong_index_creates_none() {
    let mut m = with_collection();
    create(&mut m, "c", vec![index("i1", dynamic(true))]);
    let r = create(&mut m, "c", vec![index("x1", dynamic(true)), index("i1", dynamic(false))]);
    assert_eq!(
        error(&r),
        (
            68,
            "Index i1 already exists with a different definition. Drop it first if needed."
                .to_owned()
        )
    );
    assert_eq!(batch(&list(&mut m, &[])).len(), 1);
}

#[test]
fn create_refuses_what_the_reference_search_refuses() {
    let mut m = with_collection();
    let cases: Vec<(Document, i32, &str)> = vec![
        (
            Document::new()
                .with("createSearchIndexes", "nope")
                .with("indexes", arr(vec![index("x", dynamic(true))])),
            26,
            "Error retrieving collection UUID and view info :: caused by :: Collection 't.nope' does not exist.",
        ),
        (
            Document::new()
                .with("createSearchIndexes", "c")
                .with("indexes", arr(vec![Document::new().with("name", "y")])),
            40414,
            "BSON field 'createSearchIndexes.indexes.definition' is missing but a required field",
        ),
        (
            Document::new().with("createSearchIndexes", "c").with("indexes", 5),
            14,
            "BSON field 'createSearchIndexes.indexes' is the wrong type 'int', expected type 'array'",
        ),
        (
            Document::new().with("createSearchIndexes", "c"),
            40414,
            "BSON field 'createSearchIndexes.indexes' is missing but a required field",
        ),
        (
            Document::new().with("createSearchIndexes", 5).with("indexes", arr(vec![])),
            73,
            "Collection name has invalid type int",
        ),
        (
            Document::new()
                .with("createSearchIndexes", "c")
                .with("indexes", arr(vec![index("z", dynamic(true)).with("type", "foo")])),
            8,
            "\"userCommand.indexes[0].type\" must be one of [search, vectorSearch]",
        ),
        (
            Document::new().with("createSearchIndexes", "c").with(
                "indexes",
                arr(vec![index("vb", dynamic(true)).with("type", "vectorSearch")]),
            ),
            8,
            "\"userCommand.indexes[0].fields\" is required",
        ),
        (
            Document::new().with("createSearchIndexes", "c").with(
                "indexes",
                arr(vec![
                    index("sf", Document::new().with("fields", Value::Array(vec![])))
                        .with("type", "search"),
                ]),
            ),
            8,
            "\"userCommand.indexes[0].mappings\" is required",
        ),
        (
            Document::new().with("createSearchIndexes", "c").with(
                "indexes",
                arr(vec![index(
                    "bd",
                    Document::new().with("mappings", Document::new().with("dynamic", "x")),
                )]),
            ),
            8,
            "\"userCommand.indexes[0].mappings.dynamic\" must be a boolean or document",
        ),
        (
            Document::new()
                .with("createSearchIndexes", "c")
                .with("indexes", arr(vec![index("uf", dynamic(true)).with("foo", 1)])),
            40415,
            "BSON field 'createSearchIndexes.indexes.foo' is an unknown field.",
        ),
        (
            Document::new().with("createSearchIndexes", "c").with(
                "indexes",
                arr(vec![Document::new().with("name", 5).with("definition", dynamic(true))]),
            ),
            14,
            "BSON field 'createSearchIndexes.indexes.name' is the wrong type 'int', expected type 'string'",
        ),
        (
            Document::new().with("createSearchIndexes", "c").with(
                "indexes",
                arr(vec![Document::new().with("name", "q").with("definition", 5)]),
            ),
            14,
            "BSON field 'createSearchIndexes.indexes.definition' is the wrong type 'int', expected type 'object'",
        ),
    ];
    for (cmd, code, msg) in cases {
        assert_eq!(error(&m.run(DB, cmd.clone())), (code, msg.to_owned()), "{cmd:?}");
    }
    let wrong = Document::new()
        .with("type", "string")
        .with("analyzer", "nope1")
        .with("searchAnalyzer", "nope2");
    let def = Document::new()
        .with("mappings", Document::new().with("fields", Document::new().with("t", wrong)));
    assert_eq!(
        error(&create(&mut m, "c", vec![index("an", def)])),
        (125, "references non-existent analyzers: nope1, nope2".to_owned())
    );
    let r = create(&mut m, "c", vec![]);
    assert_eq!(field(&r, "indexesCreated"), &Value::Array(vec![]));
}

#[test]
fn an_index_on_a_view_belongs_to_the_collection_it_reads() {
    let mut m = with_collection();
    m.run(
        DB,
        Document::new()
            .with("create", "vw")
            .with("viewOn", "c")
            .with("pipeline", Value::Array(vec![])),
    );
    create(&mut m, "vw", vec![index("v", dynamic(true))]);
    let r = m.run(DB, Document::new().with("listSearchIndexes", "vw"));
    assert_eq!(field(&r, "cursor.ns"), &Value::from("t.c"));
    assert_eq!(batch(&r).len(), 1);
    assert_eq!(batch(&list(&mut m, &[])).len(), 1);
}

#[test]
fn list_update_and_drop_check_name_and_id() {
    let mut m = with_collection();
    let both = [("id", Value::from("6ae78b5a64236d09bf4d2903")), ("name", "x".into())];
    assert_eq!(error(&list(&mut m, &both)), (72, "Cannot set both 'name' and 'id'.".to_owned()));
    assert_eq!(
        error(&list(&mut m, &[("foo", 1.into())])),
        (40415, "BSON field 'listSearchIndexes.foo' is an unknown field.".to_owned())
    );
    let missing = m.run(DB, Document::new().with("listSearchIndexes", "nope"));
    assert_eq!(error(&missing).0, 26);
    let upd = |extra: Vec<(&str, Value)>| {
        let mut d = Document::new().with("updateSearchIndex", "c");
        for (k, v) in extra {
            d.push(k, v);
        }
        d
    };
    let cases: Vec<(Document, i32, &str)> = vec![
        (
            upd(vec![("name", "i1".into())]),
            40414,
            "BSON field 'updateSearchIndex.definition' is missing but a required field",
        ),
        (upd(vec![("definition", dynamic(true).into())]), 72, "Must set either 'name' or 'id'."),
        (
            upd(vec![
                ("name", "b".into()),
                ("id", "6ae78b5a64236d09bf4d2903".into()),
                ("definition", dynamic(true).into()),
            ]),
            72,
            "Cannot set both 'name' and 'id'.",
        ),
        (
            upd(vec![("name", "zz".into()), ("definition", dynamic(true).into())]),
            27,
            "No index with name zz exists in namespace t.c",
        ),
        (
            Document::new().with("dropSearchIndex", "c"),
            8,
            "\"userCommand\" one of [id, name] must be present",
        ),
        (
            Document::new().with("dropSearchIndex", "c").with("id", "abc"),
            8,
            "\"userCommand.id\" is invalid ObjectId format",
        ),
        (
            Document::new().with("dropSearchIndex", "c").with("name", "zz"),
            27,
            "No index with name zz exists in namespace t.c",
        ),
        (
            Document::new().with("dropSearchIndex", "c").with("id", "6ae78b5a64236d09bf4d2903"),
            27,
            "No index with id 6ae78b5a64236d09bf4d2903 exists in namespace t.c",
        ),
        (
            Document::new()
                .with("dropSearchIndex", "c")
                .with("name", "a")
                .with("id", "6ae78b5a64236d09bf4d2903"),
            72,
            "Cannot set both 'name' and 'id'.",
        ),
    ];
    for (cmd, code, msg) in cases {
        assert_eq!(error(&m.run(DB, cmd.clone())), (code, msg.to_owned()), "{cmd:?}");
    }
}

#[test]
fn an_update_makes_a_new_version_and_a_drop_removes_the_index() {
    let mut m = with_collection();
    let r = create(&mut m, "c", vec![index("a", dynamic(true)), index("b", dynamic(true))]);
    let a = id_of(&r, 0);
    let b = id_of(&r, 1);
    m.now += 17_000;
    let cmd = Document::new()
        .with("updateSearchIndex", "c")
        .with("id", a.clone())
        .with("definition", dynamic(false));
    assert_eq!(m.run(DB, cmd), Document::new().with("ok", 1.0));
    let after = batch(&list(&mut m, &[("name", "a".into())]));
    assert_eq!(after[0].get("latestDefinition"), Some(&Value::Document(dynamic(false))));
    let version =
        Document::new().with("version", 1).with("createdAt", Value::DateTime(1_793_559_112_000));
    assert_eq!(after[0].get("latestDefinitionVersion"), Some(&Value::Document(version)));
    assert_eq!(after[0].get("status"), Some(&Value::from("READY")));
    assert_eq!(
        field(&after[0], "statusDetail.0.mainIndex.definitionVersion.version"),
        &Value::Int32(1)
    );
    let bad = Document::new()
        .with("updateSearchIndex", "c")
        .with("name", "b")
        .with("definition", Document::new().with("mappings", Document::new().with("dynamic", "x")));
    assert_eq!(
        error(&m.run(DB, bad)),
        (125, "\"mappings.dynamic\" must be a boolean or document".to_owned())
    );
    let drop = Document::new().with("dropSearchIndex", "c").with("id", b);
    assert_eq!(m.run(DB, drop), Document::new().with("ok", 1.0));
    let names: Vec<Value> =
        batch(&list(&mut m, &[])).iter().filter_map(|d| d.get("name").cloned()).collect();
    assert_eq!(names, vec![Value::from("a")]);
    let drop = Document::new().with("dropSearchIndex", "c").with("name", "a");
    assert_eq!(m.run(DB, drop), Document::new().with("ok", 1.0));
    assert!(batch(&list(&mut m, &[])).is_empty());
}

fn agg(m: &mut Mem, coll: Value, stages: Vec<Document>) -> Document {
    m.run(
        DB,
        Document::new()
            .with("aggregate", coll)
            .with("pipeline", arr(stages))
            .with("cursor", Document::new()),
    )
}

fn stage(spec: Value) -> Document {
    Document::new().with("$listSearchIndexes", spec)
}

#[test]
fn the_list_stage_gives_the_same_documents_and_its_errors() {
    let mut m = with_collection();
    create(&mut m, "c", vec![index("i1", dynamic(true)), index("v1", dynamic(true))]);
    m.run(
        DB,
        Document::new()
            .with("create", "vw")
            .with("viewOn", "c")
            .with("pipeline", Value::Array(vec![])),
    );
    let listed = batch(&list(&mut m, &[]));
    assert_eq!(batch(&agg(&mut m, "c".into(), vec![stage(Document::new().into())])), listed);
    assert_eq!(batch(&agg(&mut m, "vw".into(), vec![stage(Document::new().into())])), listed);
    let by_name = stage(Document::new().with("name", "v1").into());
    let project = Document::new().with("$project", Document::new().with("name", 1).with("_id", 0));
    assert_eq!(
        batch(&agg(&mut m, "c".into(), vec![by_name, project])),
        vec![Document::new().with("name", "v1")]
    );
    assert!(batch(&agg(&mut m, "nope".into(), vec![stage(Document::new().into())])).is_empty());
    let cases: Vec<(Value, Vec<Document>, i32, &str)> = vec![
        (
            "c".into(),
            vec![stage(5.into())],
            9,
            "The $listSearchIndexes stage specification must be an object. Found: int",
        ),
        (
            "c".into(),
            vec![stage(Document::new().with("foo", 1).into())],
            40415,
            "BSON field '$listSearchIndexes.foo' is an unknown field.",
        ),
        (
            "c".into(),
            vec![stage(Document::new().with("name", 5).into())],
            14,
            "BSON field '$listSearchIndexes.name' is the wrong type 'int', expected type 'string'",
        ),
        (
            "c".into(),
            vec![stage(Document::new().with("id", 5).into())],
            14,
            "BSON field '$listSearchIndexes.id' is the wrong type 'int', expected type 'string'",
        ),
        (
            "c".into(),
            vec![stage(Document::new().with("id", "x").with("name", "y").into())],
            72,
            "Cannot set both 'name' and 'id' for $listSearchIndexes.",
        ),
        (
            "c".into(),
            vec![stage(Document::new().with("id", "x").into())],
            8,
            "Executor error during aggregate command on namespace: t.c :: caused by :: \"userCommand.$listSearchIndexes.id\" is invalid ObjectId format",
        ),
        (
            "c".into(),
            vec![Document::new().with("$match", Document::new()), stage(Document::new().into())],
            40602,
            "$listSearchIndexes is only valid as the first stage in a pipeline",
        ),
        (
            1.into(),
            vec![stage(Document::new().into())],
            73,
            "{aggregate: 1} is not valid for '$listSearchIndexes'; a collection is required.",
        ),
    ];
    for (coll, stages, code, msg) in cases {
        assert_eq!(error(&agg(&mut m, coll, stages.clone())), (code, msg.to_owned()), "{stages:?}");
    }
    let mut wrong_type = |cmd: Document| error(&m.run(DB, cmd));
    assert_eq!(
        wrong_type(Document::new().with("listSearchIndexes", "c").with("name", 5)),
        (
            14,
            "BSON field 'listSearchIndexes.name' is the wrong type 'int', expected type 'string'"
                .to_owned()
        )
    );
    let mut m2 = with_collection();
    assert_eq!(
        error(&m2.run(DB, Document::new().with("listSearchIndexes", "c").with("id", "abc"))),
        (8, "\"userCommand.id\" is invalid ObjectId format".to_owned())
    );
    assert_eq!(
        error(&m2.run(DB, Document::new().with("dropSearchIndex", "c").with("name", 5))),
        (
            14,
            "BSON field 'dropSearchIndex.name' is the wrong type 'int', expected type 'string'"
                .to_owned()
        )
    );
}

fn search(m: &mut Mem, coll: &str, stage: &str, spec: Document) -> Document {
    agg(m, coll.into(), vec![Document::new().with(stage, spec)])
}

fn text(q: &str) -> Document {
    Document::new().with("text", Document::new().with("query", q).with("path", "t"))
}

fn scored() -> Document {
    let s = Document::new().with("$meta", "searchScore");
    Document::new().with("$project", Document::new().with("s", s))
}

fn insert(m: &mut Mem, docs: Vec<Document>) {
    m.run(DB, Document::new().with("insert", "c").with("documents", arr(docs)));
}

/// The measured run of 01-11-2026: documents `{_id: 1, t: "hola mundo"}` and
/// `{_id: 2, t: "adios mundo cruel"}`, index `default` `{mappings: {dynamic: true}}`.
#[test]
fn search_serves_the_index_with_the_reference_search_scores_and_follows_the_writes() {
    let mut m = with_collection();
    insert(&mut m, vec![doc(&[("_id", 2.into()), ("t", "adios mundo cruel".into())])]);
    // Before the index exists a query finds nothing and `$searchMeta` counts no document.
    assert!(batch(&search(&mut m, "c", "$search", text("mundo"))).is_empty());
    let none = Document::new().with("count", Document::new().with("total", 0i64));
    assert_eq!(batch(&search(&mut m, "c", "$searchMeta", text("mundo"))), vec![none]);
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    let pipeline = vec![Document::new().with("$search", text("mundo")), scored()];
    let got = batch(&agg(&mut m, "c".into(), pipeline.clone()));
    let want = |id: i32, s: f64| doc(&[("_id", id.into()), ("s", Value::Double(s))]);
    assert_eq!(got, vec![want(1, 0.09025818854570389), want(2, 0.07660569995641708)]);
    // A write is seen by the next query (FR-020), with the scores the reference search server gives
    // once it has it.
    insert(&mut m, vec![doc(&[("_id", 3.into()), ("t", "mundo mundo".into())])]);
    let got = batch(&agg(&mut m, "c".into(), pipeline.clone()));
    assert_eq!(
        got,
        vec![
            want(3, 0.08695067465305328),
            want(1, 0.06446342915296555),
            want(2, 0.05434416979551315)
        ]
    );
    let del = Document::new().with("q", doc(&[("_id", 1.into())])).with("limit", 1);
    m.run(DB, Document::new().with("delete", "c").with("deletes", arr(vec![del])));
    let got = batch(&agg(&mut m, "c".into(), pipeline));
    assert_eq!(got, vec![want(3, 0.12074275314807892), want(2, 0.07660569995641708)]);
    // The whole documents, and `$searchMeta`'s count.
    let docs = batch(&search(&mut m, "c", "$search", text("cruel")));
    assert_eq!(docs, vec![doc(&[("_id", 2.into()), ("t", "adios mundo cruel".into())])]);
    let two = Document::new().with("count", Document::new().with("lowerBound", 2i64));
    assert_eq!(batch(&search(&mut m, "c", "$searchMeta", text("mundo"))), vec![two]);
}

#[test]
fn search_errors_and_missing_indexes_answer_as_measured() {
    let mut m = with_collection();
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    let named = |n: Value| text("hola").with("index", n);
    assert!(batch(&search(&mut m, "c", "$search", named("nope".into()))).is_empty());
    assert!(batch(&search(&mut m, "zz", "$search", text("hola"))).is_empty());
    assert!(batch(&search(&mut m, "zz", "$searchMeta", text("hola"))).is_empty());
    let r = search(&mut m, "c", "$search", named(5.into()));
    assert_eq!(error(&r), (8, "\"index\" must be a string".to_owned()));
    let nopath = Document::new().with("text", Document::new().with("query", "a"));
    assert_eq!(
        error(&search(&mut m, "c", "$search", nopath)),
        (8, "\"text.path\" is required".to_owned())
    );
    // `$searchMeta`'s errors come from running it.
    let nopath = Document::new().with("text", Document::new().with("query", "a"));
    assert_eq!(
        error(&search(&mut m, "c", "$searchMeta", nopath)),
        (8, format!("{EXECUTOR}\"text.path\" is required"))
    );
    // `$vectorSearch` on a `search` index.
    let r = search(&mut m, "c", "$vectorSearch", vector_query("default", &[1.0, 0.2, 0.1]));
    assert_eq!(error(&r), (8, format!("{EXECUTOR}v must be indexed as \"vector\".")));
    // A dropped index is forgotten and serves nothing.
    m.run(DB, Document::new().with("dropSearchIndex", "c").with("name", "default"));
    assert!(batch(&search(&mut m, "c", "$search", text("hola"))).is_empty());
}

/// The prefix of an error of a running pipeline on `t.c`.
const EXECUTOR: &str = "Executor error during aggregate command on namespace: t.c :: caused by :: ";

fn floats(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| Value::Double(*x)).collect())
}

fn vector_query(index: &str, v: &[f64]) -> Document {
    Document::new()
        .with("index", index)
        .with("path", "v")
        .with("queryVector", floats(v))
        .with("numCandidates", 10)
        .with("limit", 10)
}

/// The measured run of 01-11-2026 (`lane3g/v2.js`): a `vectorSearch` index `ve` with `v`
/// (3 dimensions, `euclidean`) and the filter `g`.
#[test]
fn vector_search_serves_the_index_with_the_reference_search_scores() {
    let mut m = with_collection();
    let row =
        |id: i32, v: &[f64], g: &str| doc(&[("_id", id.into()), ("v", floats(v)), ("g", g.into())]);
    insert(
        &mut m,
        vec![
            row(11, &[1.0, 0.0, 0.0], "a"),
            row(12, &[0.0, 1.0, 0.0], "b"),
            row(13, &[0.5, 0.5, 0.0], "a"),
            row(16, &[1.0, 2.0], "a"),
        ],
    );
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let def = Document::new().with(
        "fields",
        arr(vec![vector, Document::new().with("type", "filter").with("path", "g")]),
    );
    create(&mut m, "c", vec![index("ve", def).with("type", "vectorSearch")]);
    let s = Document::new().with("$meta", "vectorSearchScore");
    let project = Document::new().with("$project", Document::new().with("s", s));
    let run = |m: &mut Mem, q: Document| {
        batch(&agg(m, "c".into(), vec![Document::new().with("$vectorSearch", q), project.clone()]))
    };
    let want = |id: i32, s: f64| doc(&[("_id", id.into()), ("s", Value::Double(s))]);
    let q = vector_query("ve", &[1.0, 0.2, 0.1]);
    assert_eq!(
        run(&mut m, q.clone()),
        vec![
            want(11, 0.9523810148239136),
            want(13, 0.7407407164573669),
            want(12, 0.37735846638679504)
        ]
    );
    // A write is seen by the next query, and the prefilter keeps what it accepts.
    insert(&mut m, vec![row(14, &[1.0, 1.0, 1.0], "b")]);
    let filtered = q.clone().with("filter", Document::new().with("g", "b"));
    assert_eq!(
        run(&mut m, filtered),
        vec![want(14, 0.40816324949264526), want(12, 0.37735846638679504)]
    );
    // The reference search server's errors carry the executor's prefix; a reference replica set
    // member's come first and do not.
    let unfiltered = q.clone().with("filter", Document::new().with("z", 1));
    let r = agg(&mut m, "c".into(), vec![Document::new().with("$vectorSearch", unfiltered)]);
    assert_eq!(error(&r), (8, format!("{EXECUTOR}Path 'z' needs to be indexed as filter")));
    let r = search(&mut m, "c", "$vectorSearch", vector_query("ve", &[1.0]));
    assert_eq!(
        error(&r),
        (8, format!("{EXECUTOR}vector field is indexed with 3 dimensions but queried with 1"))
    );
    let mut negative = q.clone();
    negative.insert("limit", -1);
    let r = search(&mut m, "c", "$vectorSearch", negative);
    assert_eq!(error(&r), (7_912_700, "Expected limit to be positive".to_owned()));
    // A missing index or collection finds nothing; `$search` on a vector index is refused.
    assert!(batch(&search(&mut m, "c", "$vectorSearch", vector_query("nope", &[1.0]))).is_empty());
    assert!(batch(&search(&mut m, "zz", "$vectorSearch", vector_query("ve", &[1.0]))).is_empty());
    let on_vector = text("a").with("index", "ve");
    assert_eq!(
        error(&search(&mut m, "c", "$search", on_vector)),
        (8, "Cannot execute $search over vectorSearch index 've'".to_owned())
    );
    let meta =
        Document::new().with("index", "ve").with("exists", Document::new().with("path", "g"));
    assert_eq!(
        error(&search(&mut m, "c", "$searchMeta", meta)),
        (8, format!("{EXECUTOR}Cannot execute $search over vectorSearch index 've'"))
    );
    let bad = Document::new().with("index", "ve").with("text", Document::new().with("path", "g"));
    assert_eq!(
        error(&search(&mut m, "c", "$search", bad)),
        (8, "\"text.query\" is required".to_owned())
    );
    // `$listSearchIndexes` shows it served.
    let listed = batch(&agg(
        &mut m,
        "c".into(),
        vec![Document::new().with("$listSearchIndexes", Document::new())],
    ));
    assert_eq!(listed[0].get("status"), Some(&Value::String("READY".to_owned())));
}

/// A search waits for the segments to reach its mark (FR-010): a range whose resolved mark lags
/// is read again after a pause, and past the command's time the search fails.
#[test]
fn search_waits_for_the_segments_to_reach_its_mark() {
    let mut m = with_collection();
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    m.changes_lag = 2;
    m.pauses_left = 2;
    assert_eq!(batch(&search(&mut m, "c", "$search", text("hola"))).len(), 1);
    assert_eq!(m.changes_lag, 0);
    m.changes_lag = 3;
    m.pauses_left = 1;
    let r = search(&mut m, "c", "$search", text("hola"));
    assert_eq!(error(&r), (50, "operation exceeded time limit".to_owned()));
}

/// A range's leader answers a read of its changes at most a window past its start (014 FR-004):
/// segments far behind the search's mark read and apply one window after another until they
/// reach it, without spending the command's time on pauses.
#[test]
fn segments_far_behind_catch_up_one_window_at_a_time() {
    let mut m = with_collection();
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    assert_eq!(batch(&search(&mut m, "c", "$search", text("hola"))).len(), 1);
    m.changes_window_ms = 1_000;
    m.now += 10_000;
    let docs = arr(vec![doc(&[("_id", 2.into()), ("t", "hola otra vez".into())])]);
    m.run(DB, Document::new().with("insert", "c").with("documents", docs));
    m.pauses_left = 0;
    let before = m.change_reads;
    assert_eq!(batch(&search(&mut m, "c", "$search", text("hola"))).len(), 2);
    assert!(m.change_reads - before >= 10, "{} reads", m.change_reads - before);
}

fn view(m: &mut Mem, name: &str, on: &str, stages: Vec<Document>) {
    let cmd = Document::new().with("create", name).with("viewOn", on).with("pipeline", arr(stages));
    m.run(DB, cmd);
}

/// The measured run of 01-11-2026 (`lane3g/w2.js`): indexes on views follow the view's
/// `$addFields`, `$set` and `$match` with `$expr`, and refuse other stages (FR-021, T027).
#[test]
fn indexes_on_views_follow_the_view_stages() {
    let mut m = with_collection();
    let t = |id: i32, s: &str, n: i32| doc(&[("_id", id.into()), ("t", s.into()), ("n", n.into())]);
    m.run(
        DB,
        Document::new().with("delete", "c").with(
            "deletes",
            arr(vec![Document::new().with("q", Document::new()).with("limit", 0)]),
        ),
    );
    insert(&mut m, vec![t(1, "hola mundo", 1), t(2, "adios mundo", 2), t(3, "hola casa", 3)]);
    let gte = Document::new().with("$gte", Value::Array(vec!["$n".into(), 2.into()]));
    let concat = Document::new().with("$concat", Value::Array(vec!["$t".into(), " extra".into()]));
    view(
        &mut m,
        "v",
        "c",
        vec![
            Document::new().with("$match", Document::new().with("$expr", gte)),
            Document::new().with("$addFields", Document::new().with("u", concat)),
        ],
    );
    view(&mut m, "vv", "v", vec![Document::new().with("$set", Document::new().with("k", 1))]);
    view(&mut m, "ve", "c", vec![]);
    view(&mut m, "vl", "c", vec![Document::new().with("$limit", 5)]);
    view(&mut m, "vm", "c", vec![Document::new().with("$match", Document::new().with("n", 1))]);
    let r = create(&mut m, "vl", vec![index("default", dynamic(true))]);
    let incompatible = teseladb_names::ERR_SEARCH_VIEW_INCOMPATIBLE;
    assert_eq!(error(&r), (10_623_000, format!("{incompatible}$limit is not allowed")));
    let r = create(&mut m, "vm", vec![index("default", dynamic(true))]);
    assert_eq!(
        error(&r),
        (10_623_001, format!("{incompatible}$match stage can only contain $expr"))
    );
    let r = m.run(DB, Document::new().with("listSearchIndexes", "vm"));
    assert_eq!(error(&r).0, 10_623_001);
    create(&mut m, "v", vec![index("default", dynamic(true))]);
    create(&mut m, "ve", vec![index("idx", dynamic(true))]);
    // The same name and definition on the collection gives back the view's index.
    let again = create(&mut m, "c", vec![index("default", dynamic(true))]);
    assert!(field(&again, "ok") == &Value::Double(1.0));
    let listed = batch(&list(&mut m, &[]));
    assert_eq!(listed.len(), 2);
    assert_eq!(field(&listed[0], "latestDefinition"), &Value::Document(dynamic(true)));
    let score = |s: f64| Value::Double(s);
    let on = |m: &mut Mem, coll: &str, spec: Document| {
        batch(&agg(m, coll.into(), vec![Document::new().with("$search", spec), scored()]))
    };
    let s = |id: i32, v: f64| doc(&[("_id", id.into()), ("s", score(v))]);
    assert_eq!(on(&mut m, "v", text("mundo")), vec![s(2, 0.3150668740272522)]);
    let extra =
        Document::new().with("text", Document::new().with("query", "extra").with("path", "u"));
    assert_eq!(on(&mut m, "v", extra), vec![s(2, 0.08287343382835388), s(3, 0.08287343382835388)]);
    assert_eq!(on(&mut m, "c", text("mundo")), vec![s(2, 0.3150668740272522)]);
    // On the view the documents come through it; on an empty view as stored.
    let whole = batch(&search(&mut m, "v", "$search", text("mundo")));
    assert_eq!(whole[0].get("u"), Some(&Value::from("adios mundo extra")));
    let plain = batch(&search(&mut m, "ve", "$search", text("mundo")));
    assert_eq!(plain, vec![t(2, "adios mundo", 2)]);
    let both = batch(&search(&mut m, "ve", "$search", text("mundo").with("index", "idx")));
    assert_eq!(both.len(), 2);
    // Another view's index finds nothing; `$searchMeta` counts on the view.
    assert!(batch(&search(&mut m, "vv", "$search", text("mundo"))).is_empty());
    let one = Document::new().with("count", Document::new().with("lowerBound", 1i64));
    assert_eq!(batch(&search(&mut m, "v", "$searchMeta", text("mundo"))), vec![one]);
    // A write is seen through the view.
    insert(&mut m, vec![t(4, "mundo nuevo", 9)]);
    let ids: Vec<Value> = batch(&search(&mut m, "v", "$search", text("mundo")))
        .iter()
        .map(|d| d.get("_id").cloned().unwrap_or(Value::Null))
        .collect();
    assert_eq!(ids.len(), 2);
    // A query on an incompatible view is refused.
    let r = search(&mut m, "vm", "$search", text("mundo"));
    assert_eq!(error(&r).0, 10_623_001);
    // An update keeps the view.
    let upd = Document::new().with("updateSearchIndex", "v").with("name", "default").with(
        "definition",
        Document::new()
            .with("mappings", Document::new().with("dynamic", true))
            .with("analyzer", teseladb_names::ANALYZER_STANDARD),
    );
    m.run(DB, upd);
    let casa = on(&mut m, "v", text("casa"));
    assert_eq!(
        casa.iter().map(|d| d.get("_id").cloned()).collect::<Vec<_>>(),
        vec![Some(3.into())]
    );
    assert!(batch(&search(&mut m, "vv", "$search", text("casa"))).is_empty());
    let listed = batch(&list(&mut m, &[]));
    let analyzer = field(&listed[0], "latestDefinition.analyzer");
    assert_eq!(analyzer, &Value::from(teseladb_names::ANALYZER_STANDARD));
}

/// A custom analyzer with `nGram` `minGram: 0` passes the definition and fails when it first
/// analyzes a text (measured: `FAILED`, `replication failed (action=drop): minGram must be greater
/// than zero`, and a query names the index and its state); unused, it is never built.
#[test]
fn an_analyzer_that_cannot_be_built_fails_the_index() {
    let mut m = with_collection();
    let grams = doc(&[("type", "nGram".into()), ("minGram", 0.into()), ("maxGram", 2.into())]);
    let analyzer = doc(&[("name", "a".into()), ("tokenizer", grams.into())]);
    let defined = |used: bool| {
        let d = dynamic(true).with("analyzers", arr(vec![analyzer.clone()]));
        if used { d.with("analyzer", "a") } else { d }
    };
    create(&mut m, "c", vec![index("bad", defined(true)), index("unused", defined(false))]);
    let listed = batch(&list(&mut m, &[]));
    assert_eq!(field(&listed[0], "status"), &Value::from("FAILED"));
    assert_eq!(field(&listed[0], "queryable"), &Value::Boolean(false));
    let Value::Array(detail) = field(&listed[0], "statusDetail") else { panic!("{listed:?}") };
    let Some(Value::Document(detail)) = detail.first() else { panic!("{listed:?}") };
    assert_eq!(field(detail, "mainIndex.status"), &Value::from("FAILED"));
    let message = "replication failed (action=drop): minGram must be greater than zero";
    assert_eq!(field(detail, "mainIndex.message"), &Value::from(message));
    assert_eq!(field(&listed[1], "status"), &Value::from("READY"));
    let (code, msg) = error(&search(&mut m, "c", "$search", text("hola").with("index", "bad")));
    assert_eq!(code, 8);
    let Value::String(id) = field(&listed[0], "id") else { panic!("{listed:?}") };
    let start = format!("cannot query search index {id} (index bad collection c (");
    assert!(msg.starts_with(&start), "{msg}");
    assert!(msg.ends_with(") in database t) while in state FAILED"), "{msg}");
    assert!(
        batch(&search(&mut m, "c", "$search", text("hola").with("index", "unused"))).len() == 1
    );
    // A new definition that builds leaves the failure behind.
    let update = Document::new()
        .with("updateSearchIndex", "c")
        .with("name", "bad")
        .with("definition", dynamic(true));
    let r = m.run(DB, update);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert_eq!(batch(&search(&mut m, "c", "$search", text("hola").with("index", "bad"))).len(), 1);
    assert_eq!(field(&batch(&list(&mut m, &[]))[0], "status"), &Value::from("READY"));
}

/// Segments left a whole history retention behind start over from what the ranges hold, so a
/// deletion the GC dropped is not missed (T049).
#[test]
fn segments_behind_the_history_retention_start_over() {
    let mut m = with_collection();
    insert(&mut m, vec![doc(&[("_id", 2.into()), ("t", "adios mundo cruel".into())])]);
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    assert_eq!(batch(&search(&mut m, "c", "$search", text("mundo"))).len(), 2);
    m.now += 25 * 60 * 60 * 1000;
    let del = Document::new().with("q", doc(&[("_id", 1.into())])).with("limit", 1);
    m.run(DB, Document::new().with("delete", "c").with("deletes", arr(vec![del])));
    let pipeline = vec![Document::new().with("$search", text("mundo")), scored()];
    let got = batch(&agg(&mut m, "c".into(), pipeline));
    assert_eq!(got, vec![doc(&[("_id", 2.into()), ("s", Value::Double(0.13076457381248474))])]);
}

fn id_bytes(hex: &str) -> [u8; 12] {
    let mut out = [0u8; 12];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex");
    }
    out
}

/// A new replica receives the segment files with the SST files of the ranges and serves them,
/// catching up from the mark they cover instead of analyzing every document again (FR-012,
/// FR-013).
#[test]
fn segment_files_shipped_with_the_ranges_are_served_without_a_rebuild() {
    use teseladb_search::definition::Definition;
    use teseladb_search::indexer::{Indexer, SegmentFile};
    use teseladb_wire::commands::lock;
    use teseladb_wire::commands::search_ops::Shipped;

    let mut m = with_collection();
    insert(&mut m, vec![doc(&[("_id", 2.into()), ("t", "adios mundo cruel".into())])]);
    let id = id_bytes(&id_of(&create(&mut m, "c", vec![index("default", dynamic(true))]), 0));
    let pipeline = vec![Document::new().with("$search", text("mundo")), scored()];
    let before = batch(&agg(&mut m, "c".into(), pipeline.clone()));
    let shipped = lock(&m.shared).search.ship(&id).expect("built");
    assert_eq!(shipped.files.len(), 1);

    // The replica serves the files it received: the same answer.
    lock(&m.shared).search.receive(id, shipped.clone());
    assert_eq!(batch(&agg(&mut m, "c".into(), pipeline.clone())), before);

    // Files whose mark is ahead of a later write prove the index came from them: a rebuild from
    // the ranges would see the write, the catch-up from their mark does not read it.
    let def = Definition::parse(&dynamic(true)).expect("valid");
    let ix = Indexer::load(def, &shipped.files).expect("read back");
    let ahead = teseladb_keys::Hlc { physical: u64::MAX / 2, logical: 0 };
    let files: Vec<SegmentFile> = ix.dump(ahead);
    lock(&m.shared).search.receive(id, Shipped { files, ..shipped.clone() });
    insert(&mut m, vec![doc(&[("_id", 3.into()), ("t", "mundo mundo".into())])]);
    assert_eq!(batch(&agg(&mut m, "c".into(), pipeline.clone())), before);

    // Files of another version, or damaged ones, are not served: the index is built again.
    let mut damaged = shipped.clone();
    let n = damaged.files[0].bytes.len();
    damaged.files[0].bytes[n - 5] ^= 1;
    for wrong in [Shipped { version: shipped.version + 1, ..shipped.clone() }, damaged] {
        lock(&m.shared).search.receive(id, wrong);
        assert_eq!(batch(&agg(&mut m, "c".into(), pipeline.clone())).len(), 3);
    }
    // The file of the range snapshot that carries them.
    let carried = shipped.encode(&id);
    assert_eq!(Shipped::decode(&carried), Ok((id, shipped.clone())));
    assert!(Shipped::decode(&carried[..carried.len() - 1]).is_err());
    assert!(Shipped::decode(&carried[1..]).is_err());
    // A dropped index forgets what it received.
    lock(&m.shared).search.receive(id, shipped);
    assert_eq!(lock(&m.shared).search.forget(&id), Ok(()));
    assert!(lock(&m.shared).search.ship(&id).is_none());
}

/// A range snapshot carries the segment files of the indexes with a segment over its intervals
/// (FR-013); a replica takes them unless it already serves that version.
#[test]
fn a_range_snapshot_carries_the_segments_over_its_intervals() {
    use teseladb_wire::commands::lock;
    use teseladb_wire::commands::search_ops::{SearchIndexes, Shipped};

    let mut m = with_collection();
    let id = id_bytes(&id_of(&create(&mut m, "c", vec![index("default", dynamic(true))]), 0));
    let pipeline = vec![Document::new().with("$search", text("mundo")), scored()];
    let before = batch(&agg(&mut m, "c".into(), pipeline.clone()));
    let shipped = lock(&m.shared).search.ship(&id).expect("built");
    let (start, end) = (shipped.files[0].start.clone(), shipped.files[0].end.clone());
    let everything = vec![(Vec::new(), Vec::new())];
    let carried = lock(&m.shared).search.ship_over(&everything);
    assert_eq!(carried, vec![shipped.encode(&id)]);
    assert_eq!(lock(&m.shared).search.ship_over(&[(start.clone(), end.clone())]), carried);
    // Intervals before or after the segment carry nothing.
    let below = (Vec::new(), start.clone());
    let mut past = end.clone();
    past.push(0);
    let above = (if end.is_empty() { vec![0xff; 16] } else { end.clone() }, past);
    assert!(lock(&m.shared).search.ship_over(&[below, above]).is_empty());

    // The node that serves the index keeps what it built; a newer version is taken.
    assert!(lock(&m.shared).search.restore(&carried[0]));
    assert_eq!(batch(&agg(&mut m, "c".into(), pipeline.clone())), before);
    let mut fresh = SearchIndexes::default();
    assert!(fresh.restore(&carried[0]));
    lock(&m.shared).search = fresh;
    assert_eq!(batch(&agg(&mut m, "c".into(), pipeline)), before);
    assert_eq!(lock(&m.shared).search.ship_over(&everything), carried);
    let newer = Shipped { version: shipped.version + 1, ..shipped.clone() }.encode(&id);
    assert!(lock(&m.shared).search.restore(&newer));
    assert!(!lock(&m.shared).search.restore(b"damaged"));
}

/// Segment files kept in memory, as the server keeps them in `<dbpath>/search`.
#[derive(Debug, Default)]
struct MemStore {
    files: std::sync::Mutex<std::collections::BTreeMap<[u8; 12], Vec<u8>>>,
    broken: std::sync::atomic::AtomicBool,
}

impl teseladb_wire::commands::search_ops::SegmentStore for MemStore {
    fn put(&self, id: &[u8; 12], bytes: &[u8]) -> Result<(), String> {
        if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("disk full".into());
        }
        self.files.lock().unwrap().insert(*id, bytes.to_vec());
        Ok(())
    }
    fn remove(&self, id: &[u8; 12]) -> Result<(), String> {
        if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("read-only".into());
        }
        self.files.lock().unwrap().remove(id);
        Ok(())
    }
    fn get(&self, id: &[u8; 12]) -> Result<Option<Vec<u8>>, String> {
        if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("unreadable".into());
        }
        Ok(self.files.lock().unwrap().get(id).cloned())
    }
}

/// With the node's part of memory for search segments (012 FR-013, D-105), indexes past it are
/// written to their file and leave memory, the largest first; the next query that needs one
/// reads it back from its file and gives the same results.
#[test]
fn indexes_past_the_memory_part_are_written_out_and_read_back() {
    use std::sync::Arc;
    use teseladb_wire::commands::lock;
    use teseladb_wire::commands::search_ops::search_metrics;

    let store = Arc::new(MemStore::default());
    let mut m = with_collection();
    lock(&m.shared).search.set_store(store.clone());
    let reply = create(&mut m, "c", vec![index("a", dynamic(true)), index("b", dynamic(true))]);
    let (a, b) = (id_bytes(&id_of(&reply, 0)), id_bytes(&id_of(&reply, 1)));
    let on = |name: &str| {
        let q = text("mundo").with("index", name);
        vec![Document::new().with("$search", q), scored()]
    };
    let first_a = batch(&agg(&mut m, "c".into(), on("a")));
    let first_b = batch(&agg(&mut m, "c".into(), on("b")));
    let both = search_metrics(&m.shared).memory_bytes;
    assert!(both > 0);
    // A part that holds one index: using `b` leaves `a` out of memory, in its file.
    lock(&m.shared).search.set_memory_limit(Some(both / 2 + 1));
    assert_eq!(batch(&agg(&mut m, "c".into(), on("b"))), first_b);
    assert!(search_metrics(&m.shared).memory_bytes <= both / 2 + 1);
    assert_eq!(lock(&m.shared).search.evicted(), 1);
    assert!(store.files.lock().unwrap().contains_key(&a));
    assert!(!lock(&m.shared).search.in_memory(&a), "out of memory");
    assert!(lock(&m.shared).search.served(&a).is_some(), "still served, from its file");
    // `a` comes back from its file, and `b` leaves in turn.
    assert_eq!(batch(&agg(&mut m, "c".into(), on("a"))), first_a);
    assert!(lock(&m.shared).search.in_memory(&a));
    assert!(!lock(&m.shared).search.in_memory(&b));
    assert_eq!(lock(&m.shared).search.evicted(), 2);
    // Without a part nothing leaves.
    lock(&m.shared).search.set_memory_limit(None);
    assert_eq!(batch(&agg(&mut m, "c".into(), on("b"))), first_b);
    assert!(
        lock(&m.shared).search.served(&a).is_some() && lock(&m.shared).search.served(&b).is_some()
    );
}

/// Only an index that can be read back from its file leaves memory (012 FR-013): one on a view
/// has no file (a replica builds it from the documents) and stays; without a store, or when its
/// file cannot be written, the index stays too.
#[test]
fn indexes_that_cannot_come_back_from_a_file_stay_in_memory() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use teseladb_wire::commands::lock;

    let on = |name: &str| {
        let q = text("mundo").with("index", name);
        vec![Document::new().with("$search", q), scored()]
    };
    // Without a store nothing leaves.
    let mut m = with_collection();
    create(&mut m, "c", vec![index("a", dynamic(true)), index("b", dynamic(true))]);
    let (first_a, first_b) =
        (batch(&agg(&mut m, "c".into(), on("a"))), batch(&agg(&mut m, "c".into(), on("b"))));
    lock(&m.shared).search.set_memory_limit(Some(1));
    assert_eq!(batch(&agg(&mut m, "c".into(), on("b"))), first_b);
    assert_eq!(batch(&agg(&mut m, "c".into(), on("a"))), first_a);
    assert_eq!(lock(&m.shared).search.evicted(), 0);

    // An index on a view stays; the collection's one leaves for its file.
    let store = Arc::new(MemStore::default());
    let mut m = with_collection();
    lock(&m.shared).search.set_store(store.clone());
    view(&mut m, "v", "c", vec![Document::new().with("$set", Document::new().with("k", 1))]);
    let onview = id_bytes(&id_of(&create(&mut m, "v", vec![index("onview", dynamic(true))]), 0));
    let r = create(&mut m, "c", vec![index("a", dynamic(true))]);
    let a = id_bytes(&id_of(&r, 0));
    let first_view = batch(&agg(&mut m, "v".into(), on("onview")));
    assert!(!first_view.is_empty());
    let first_a = batch(&agg(&mut m, "c".into(), on("a")));
    lock(&m.shared).search.set_memory_limit(Some(1));
    assert_eq!(batch(&agg(&mut m, "v".into(), on("onview"))), first_view);
    assert!(!lock(&m.shared).search.in_memory(&a), "the collection's index left");
    assert_eq!(batch(&agg(&mut m, "c".into(), on("a"))), first_a);
    assert!(lock(&m.shared).search.in_memory(&a), "back from its file");
    assert!(lock(&m.shared).search.in_memory(&onview), "the view's stayed");
    assert_eq!(lock(&m.shared).search.evicted(), 1);

    // A file that cannot be written keeps its index in memory.
    store.broken.store(true, Ordering::Relaxed);
    assert_eq!(batch(&agg(&mut m, "v".into(), on("onview"))), first_view);
    assert!(lock(&m.shared).search.in_memory(&a), "a stays: its file cannot be written");
    assert_eq!(lock(&m.shared).search.evicted(), 1);
}

/// The segments of an index are handed to the node's store when it is built, and after a
/// restart they are served from what the store kept (FR-012); a damaged file is refused and a
/// drop removes the index's file.
#[test]
fn segments_are_written_to_the_node_store_and_read_back() {
    use std::sync::Arc;
    use teseladb_wire::commands::lock;
    use teseladb_wire::commands::search_ops::SearchIndexes;

    let store = Arc::new(MemStore::default());
    let mut m = with_collection();
    lock(&m.shared).search.set_store(store.clone());
    let id = id_bytes(&id_of(&create(&mut m, "c", vec![index("default", dynamic(true))]), 0));
    let pipeline = vec![Document::new().with("$search", text("mundo")), scored()];
    let before = batch(&agg(&mut m, "c".into(), pipeline.clone()));
    let written = store.files.lock().unwrap().get(&id).cloned().expect("file written");
    assert_eq!(written, lock(&m.shared).search.ship(&id).unwrap().encode(&id));

    // A restart takes the file back and serves it.
    let mut restarted = SearchIndexes::default();
    assert!(!restarted.restore(b"broken"), "a damaged file is refused");
    assert!(restarted.restore(&written));
    restarted.set_store(store.clone());
    lock(&m.shared).search = restarted;
    assert_eq!(batch(&agg(&mut m, "c".into(), pipeline)), before);
    let drop = Document::new().with("dropSearchIndex", "c").with("name", "default");
    assert_eq!(m.run(DB, drop), Document::new().with("ok", 1.0));
    assert!(store.files.lock().unwrap().is_empty(), "a dropped index loses its file");
}

/// A store that cannot write or remove fails the command that needed it, with the reason: the
/// build of a new index writes its file.
#[test]
fn a_failing_segment_store_fails_the_command() {
    use std::sync::Arc;
    use teseladb_wire::commands::lock;

    let mut m = with_collection();
    lock(&m.shared)
        .search
        .set_store(Arc::new(MemStore { broken: true.into(), ..MemStore::default() }));
    let (_, err) = error(&create(&mut m, "c", vec![index("default", dynamic(true))]));
    assert!(err.contains("cannot write a search segment: disk full"), "{err}");
    let drop = Document::new().with("dropSearchIndex", "c").with("name", "default");
    let (_, err) = error(&m.run(DB, drop));
    assert!(err.contains("cannot remove a search segment: read-only"), "{err}");
}

/// `wildcard` and `regex` reach the index through `$search` (measured behaviour in
/// `teseladb-search`'s `pattern_tests`: a constant score of 1 per query and path that matches).
#[test]
fn pattern_operators_are_served() {
    let mut m = with_collection();
    insert(&mut m, vec![doc(&[("_id", 2.into()), ("t", "adios mundo cruel".into())])]);
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    let want = |id: i32| doc(&[("_id", id.into()), ("s", Value::Double(1.0))]);
    for (op, q) in [("wildcard", "MUND*"), ("regex", "c.*l")] {
        let spec = Document::new().with(
            op,
            Document::new().with("query", q).with("path", "t").with("allowAnalyzedField", true),
        );
        let got =
            batch(&agg(&mut m, "c".into(), vec![Document::new().with("$search", spec), scored()]));
        let ids: Vec<i32> = if op == "wildcard" { vec![1, 2] } else { vec![2] };
        assert_eq!(got, ids.into_iter().map(want).collect::<Vec<_>>(), "{op}");
    }
    let refused =
        Document::new().with("regex", Document::new().with("query", "x").with("path", "t"));
    let r = search(&mut m, "c", "$search", refused);
    assert_eq!(
        error(&r),
        (
            8,
            "Field t is analyzed. Use a keyword analyzed field or set allowAnalyzedField to true."
                .into()
        )
    );
}

/// `sort` and the sequence token of each result, which `searchAfter` takes (011 T024).
#[test]
fn sort_and_sequence_tokens_are_served() {
    let mut m = with_collection();
    insert(&mut m, vec![doc(&[("_id", 2.into()), ("t", "adios mundo cruel".into())])]);
    insert(&mut m, vec![doc(&[("_id", 3.into()), ("t", "mundo mundo".into())])]);
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    let sorted = text("mundo").with("sort", Document::new().with("_id", -1));
    let token = Document::new().with("$meta", "searchSequenceToken");
    let project = Document::new().with("$project", Document::new().with("k", token));
    let got = batch(&agg(
        &mut m,
        "c".into(),
        vec![Document::new().with("$search", sorted.clone()), project],
    ));
    let ids: Vec<Value> = got.iter().map(|d| d.get("_id").cloned().expect("_id")).collect();
    assert_eq!(ids, vec![Value::from(3), 2.into(), 1.into()]);
    let Some(Value::String(first)) = got[0].get("k").cloned() else { panic!("no token: {got:?}") };
    let after = sorted.with("searchAfter", first);
    let rest =
        batch(&agg(&mut m, "c".into(), vec![Document::new().with("$search", after), scored()]));
    let ids: Vec<Value> = rest.iter().map(|d| d.get("_id").cloned().expect("_id")).collect();
    assert_eq!(ids, vec![Value::from(2), 1.into()]);
}

/// `scoreDetails`: the explanation as metadata, and the type checks of the reference replica set
/// member (`$search`) and the reference search server (`$searchMeta`), measured on 9.0.4 (011
/// T025).
#[test]
fn score_details_are_served_and_checked() {
    let mut m = with_collection();
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    let details = Document::new().with("$meta", "searchScoreDetails");
    let project = Document::new().with("$project", Document::new().with("d", details));
    let spec = text("hola").with("scoreDetails", true);
    let got = batch(&agg(&mut m, "c".into(), vec![Document::new().with("$search", spec), project]));
    let Some(Value::Document(d)) = got[0].get("d").cloned() else { panic!("no details: {got:?}") };
    assert_eq!(
        d.get("description"),
        Some(&Value::from("$type:string/t:hola [BM25Similarity], result of:"))
    );
    let wrong = search(&mut m, "c", "$search", text("hola").with("scoreDetails", "x"));
    assert_eq!(error(&wrong), (13111, "wrong type for field (scoreDetails) string != bool".into()));
    let wrong = search(&mut m, "c", "$searchMeta", text("hola").with("scoreDetails", 1));
    assert_eq!(error(&wrong).0, 8);
    assert!(error(&wrong).1.ends_with("\"scoreDetails\" must be a boolean"), "{wrong:?}");
}

/// The search metrics of the node (011 FR-026, T044): queries counted, segments of the indexes
/// served and their memory.
#[test]
fn search_metrics_count_queries_and_segments() {
    let mut m = with_collection();
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    let before = teseladb_wire::commands::search_ops::search_metrics(&m.shared);
    batch(&search(&mut m, "c", "$search", text("hola")));
    let after = teseladb_wire::commands::search_ops::search_metrics(&m.shared);
    assert!(after.queries > before.queries);
    assert!(after.segments >= 1, "{after:?}");
    assert!(after.memory_bytes > 0, "{after:?}");
}

/// A `vectorSearch` index next to a `search` one: the metrics count the segments of the `search`
/// indexes alone, a memory part reckons the vector index at no bytes and never writes it out, and
/// past the history retention it starts over from the documents too.
#[test]
fn a_vector_index_stays_out_of_the_metrics_and_the_memory_part() {
    use std::sync::Arc;
    use teseladb_wire::commands::lock;
    use teseladb_wire::commands::search_ops::search_metrics;

    let mut m = with_collection();
    lock(&m.shared).search.set_store(Arc::new(MemStore::default()));
    let row =
        |id: i32, v: &[f64]| doc(&[("_id", id.into()), ("t", "hola".into()), ("v", floats(v))]);
    insert(&mut m, vec![row(21, &[1.0, 0.0, 0.0]), row(22, &[0.0, 1.0, 0.0])]);
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let def = Document::new().with("fields", arr(vec![vector]));
    let reply = create(&mut m, "c", vec![index("ve", def).with("type", "vectorSearch")]);
    let ve = id_bytes(&id_of(&reply, 0));
    create(&mut m, "c", vec![index("default", dynamic(true))]);
    let vs = || vec![Document::new().with("$vectorSearch", vector_query("ve", &[1.0, 0.0, 0.0]))];
    assert_eq!(batch(&agg(&mut m, "c".into(), vs())).len(), 2);
    batch(&search(&mut m, "c", "$search", text("hola")));
    // The one segment of the `search` index; the vector index adds none.
    let metrics = search_metrics(&m.shared);
    assert_eq!(metrics.segments, 1, "{metrics:?}");
    // A part of one byte writes the `search` index out and keeps the vector index.
    lock(&m.shared).search.set_memory_limit(Some(1));
    assert_eq!(batch(&agg(&mut m, "c".into(), vs())).len(), 2);
    assert!(lock(&m.shared).search.in_memory(&ve));
    lock(&m.shared).search.set_memory_limit(None);
    // Past the history retention the vector index starts over without the deleted document.
    m.now += 25 * 60 * 60 * 1000;
    let del = Document::new().with("q", doc(&[("_id", 21.into())])).with("limit", 1);
    m.run(DB, Document::new().with("delete", "c").with("deletes", arr(vec![del])));
    assert_eq!(batch(&agg(&mut m, "c".into(), vs())).len(), 1);
}

/// The generic arguments every command takes, an index that is no object and a view whose
/// `$match` holds more than `$expr`.
#[test]
fn create_takes_generic_arguments_and_checks_each_index() {
    let mut m = with_collection();
    let cmd = Document::new()
        .with("createSearchIndexes", "c")
        .with("indexes", arr(vec![index("default", dynamic(true))]))
        .with("comment", "generic");
    let r = m.run(DB, cmd);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let cmd = Document::new()
        .with("createSearchIndexes", "c")
        .with("indexes", Value::Array(vec![1.into()]));
    assert_eq!(error(&m.run(DB, cmd)).0, 14);
    let both = Document::new()
        .with("$expr", Document::new().with("$gte", Value::Array(vec!["$n".into(), 2.into()])))
        .with("n", 1);
    view(&mut m, "vx", "c", vec![Document::new().with("$match", both)]);
    let r = create(&mut m, "vx", vec![index("default", dynamic(true))]);
    assert_eq!(error(&r).0, 10_623_001);
}

/// After 1 024 changed documents an index writes its file out, even when no build started.
#[test]
fn many_changed_documents_write_the_index_file() {
    use std::sync::Arc;
    use teseladb_wire::commands::lock;

    let store = Arc::new(MemStore::default());
    let mut m = with_collection();
    lock(&m.shared).search.set_store(store.clone());
    let reply = create(&mut m, "c", vec![index("default", dynamic(true))]);
    let id = id_bytes(&id_of(&reply, 0));
    batch(&search(&mut m, "c", "$search", text("hola")));
    store.files.lock().unwrap().clear();
    let docs: Vec<Document> =
        (100..1_200).map(|i: i32| doc(&[("_id", i.into()), ("t", "hola".into())])).collect();
    insert(&mut m, docs);
    batch(&search(&mut m, "c", "$search", text("hola")));
    assert!(store.files.lock().unwrap().contains_key(&id));
}

/// A `vectorSearch` index made on a view serves that view and its collection (as it stores them),
/// and nothing through another view of the collection (measured 03-11-2026 on the reference search
/// server 1.70.6, `scratchpad/lane3s/m95.js` and `m96.js`).
#[test]
fn a_vector_index_on_a_view_serves_its_view_and_collection_only() {
    let mut m = with_collection();
    insert(&mut m, vec![doc(&[("_id", 31.into()), ("v", floats(&[1.0, 0.0, 0.0]))])]);
    view(&mut m, "vw", "c", vec![Document::new().with("$set", Document::new().with("k", 1))]);
    view(&mut m, "vw2", "c", vec![Document::new().with("$set", Document::new().with("k", 2))]);
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let def = Document::new().with("fields", arr(vec![vector]));
    create(&mut m, "vw", vec![index("vi", def).with("type", "vectorSearch")]);
    let vs = || vec![Document::new().with("$vectorSearch", vector_query("vi", &[1.0, 0.0, 0.0]))];
    let one = |k: Option<i32>| {
        let d = doc(&[("_id", 31.into()), ("v", floats(&[1.0, 0.0, 0.0]))]);
        vec![match k {
            Some(k) => d.with("k", k),
            None => d,
        }]
    };
    let found = |r: Document| {
        batch(&r)
            .into_iter()
            .map(|mut d| {
                d.remove("s");
                d
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(found(agg(&mut m, "vw".into(), vs())), one(Some(1)));
    assert_eq!(found(agg(&mut m, "c".into(), vs())), one(None));
    assert!(batch(&agg(&mut m, "vw2".into(), vs())).is_empty());
}

/// Dimensions of the models of the catalog below.
const MODEL_DIMENSIONS: i64 = 256;
/// `BadValue`.
const BAD_VALUE: i32 = 2;

fn catalog_model(
    name: &str,
    level: ModelLevel,
    kind: ModelKind,
    state: ModelState,
) -> CatalogModel {
    CatalogModel {
        name: name.to_owned(),
        level,
        kind,
        state,
        dimensions: MODEL_DIMENSIONS,
        matryoshka_dimensions: vec![64],
        max_tokens: Some(MODEL_MAX_TOKENS),
        normalized: true,
    }
}

/// The maximum length of the fake catalog's models.
const MODEL_MAX_TOKENS: usize = 512;

/// A node whose catalog has a static model, a ready encoder, an encoder still registering and a
/// cross-encoder, with inference threads when `threads`, and no provider.
fn with_catalog(threads: bool) -> Mem {
    let mut m = with_collection();
    m.embed_catalog = EmbedCatalog {
        models: vec![
            catalog_model(
                MODEL_STATIC_MULTILINGUAL_1,
                ModelLevel::Static,
                ModelKind::Embedding,
                ModelState::Ready,
            ),
            catalog_model(
                MODEL_ENCODER_EN_1,
                ModelLevel::Encoder,
                ModelKind::Embedding,
                ModelState::Ready,
            ),
            catalog_model(
                MODEL_ENCODER_EN_2,
                ModelLevel::Encoder,
                ModelKind::Embedding,
                ModelState::Registering,
            ),
            catalog_model(
                MODEL_CROSS_ENCODER_EN_1,
                ModelLevel::Encoder,
                ModelKind::CrossEncoder,
                ModelState::Ready,
            ),
        ],
        provider_configured: false,
        inference_threads: threads,
        pins: Vec::new(),
    };
    m
}

/// An `autoEmbed` field of a `vectorSearch` index over `path` with `model`.
fn auto_embed_field(path: &str, model: &str) -> Document {
    Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", path)
        .with("model", model)
        .with("modality", MODALITY_TEXT)
}

fn vector_index(name: &str, fields: Vec<Document>) -> Document {
    index(name, Document::new().with("fields", arr(fields))).with("type", "vectorSearch")
}

/// A `search` index with an `autoEmbed` field `t` of `model`.
fn search_auto_embed(name: &str, model: &str) -> Document {
    let t = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("model", model)
        .with("modality", MODALITY_TEXT);
    let mappings =
        Document::new().with("dynamic", false).with("fields", Document::new().with("t", t));
    index(name, Document::new().with("mappings", mappings))
}

/// 026 FR-029, FR-030 (T090): `createSearchIndexes` checks the automatic embedding fields against
/// the catalog the node hands in and answers each refusal with `BadValue`, as the reference search
/// server refuses a model it does not take (`contracts/embed-index.md`).
#[test]
fn create_checks_auto_embed_fields_against_the_catalog() {
    let mut m = with_catalog(false);
    let created = create(
        &mut m,
        "c",
        vec![vector_index("ok", vec![auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)])],
    );
    assert_eq!(created.get("ok"), Some(&Value::Double(1.0)), "{created:?}");
    let refused = |m: &mut Mem, spec: Document| error(&create(m, "c", vec![spec]));
    let not_found = format!("{MODEL_PREFIX}nope");
    let cases: Vec<(Document, String)> = vec![
        (
            vector_index("a", vec![auto_embed_field("t", &not_found)]),
            format!("embedding model not found: {not_found}"),
        ),
        (
            vector_index("b", vec![auto_embed_field("t", MODEL_ENCODER_EN_2)]),
            format!("embedding model not ready: {MODEL_ENCODER_EN_2} is REGISTERING"),
        ),
        (
            vector_index("c", vec![auto_embed_field("t", MODEL_CROSS_ENCODER_EN_1)]),
            format!("embedding model kind mismatch: {MODEL_CROSS_ENCODER_EN_1} is cross-encoder"),
        ),
        (
            vector_index("d", vec![auto_embed_field("t", MODEL_ENCODER_EN_1)]),
            "no inference threads configured".to_owned(),
        ),
        (
            vector_index(
                "e",
                vec![auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1).with("numDimensions", 100)],
            ),
            format!(
                "numDimensions 100 for autoEmbed path \"t\" is not supported by model \
                 {MODEL_STATIC_MULTILINGUAL_1}. Supported values: [64, {MODEL_DIMENSIONS}]."
            ),
        ),
        (search_auto_embed("f", &not_found), format!("embedding model not found: {not_found}")),
    ];
    for (spec, msg) in cases {
        assert_eq!(refused(&mut m, spec.clone()), (BAD_VALUE, msg), "{spec:?}");
    }
    // With inference threads the encoder is taken.
    let mut threads = with_catalog(true);
    let r = create(
        &mut threads,
        "c",
        vec![vector_index("enc", vec![auto_embed_field("t", MODEL_ENCODER_EN_1)])],
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
}

/// 026 FR-030 (T090): a field encrypted in use (017) cannot be embedded.
#[test]
fn create_refuses_to_embed_a_field_encrypted_in_use() {
    let mut m = with_catalog(false);
    let key = Value::Binary { subtype: 4, bytes: vec![7; 16] };
    let secret =
        Document::new().with("path", "secret").with("keyId", key).with("bsonType", "string");
    let fields = Document::new().with("fields", arr(vec![secret]));
    let made = m.run(DB, Document::new().with("create", "e").with("encryptedFields", fields));
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let r = create(
        &mut m,
        "e",
        vec![vector_index("s", vec![auto_embed_field("secret", MODEL_STATIC_MULTILINGUAL_1)])],
    );
    assert_eq!(error(&r), (BAD_VALUE, "cannot embed an encrypted field: secret".to_owned()));
    let plain = create(
        &mut m,
        "e",
        vec![vector_index("p", vec![auto_embed_field("open", MODEL_STATIC_MULTILINGUAL_1)])],
    );
    assert_eq!(plain.get("ok"), Some(&Value::Double(1.0)), "{plain:?}");
}

/// 026 FR-030 (T090): `updateSearchIndex` refuses what the catalog does not allow with `BadValue`
/// too, and still takes a provider's model the tenant has no provider for (011 T052).
#[test]
fn update_checks_auto_embed_fields_against_the_catalog() {
    let mut m = with_catalog(false);
    let made = create(
        &mut m,
        "c",
        vec![vector_index("u", vec![auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)])],
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let update = |m: &mut Mem, model: &str| {
        let definition = Document::new().with("fields", arr(vec![auto_embed_field("t", model)]));
        m.run(
            DB,
            Document::new()
                .with("updateSearchIndex", "c")
                .with("name", "u")
                .with("definition", definition),
        )
    };
    assert_eq!(
        error(&update(&mut m, MODEL_ENCODER_EN_2)),
        (BAD_VALUE, format!("embedding model not ready: {MODEL_ENCODER_EN_2} is REGISTERING"))
    );
    let not_found = format!("{MODEL_PREFIX}nope");
    assert_eq!(
        error(&update(&mut m, &not_found)),
        (BAD_VALUE, format!("embedding model not found: {not_found}"))
    );
    assert_eq!(update(&mut m, PROVIDER_MODEL_GEN4), Document::new().with("ok", 1.0));
}

/// 026 FR-017, FR-022, FR-030 (T129): `chunking` past the model's length is refused with
/// `BadValue` when creating and when updating, and the stored definition pins the chunker version,
/// with which the same definition still gives back the same index.
#[test]
fn chunking_is_checked_and_the_stored_definition_pins_the_chunker_version() {
    use teseladb_search::definition::{CHUNKER_VERSION, STRATEGY_FIXED};
    let mut m = with_catalog(false);
    let chunked = |max: i32| {
        let c = Document::new().with("strategy", STRATEGY_FIXED).with("maxTokens", max);
        auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1).with("chunking", c)
    };
    let r = create(&mut m, "c", vec![vector_index("long", vec![chunked(600)])]);
    let msg =
        format!("chunking of t: maxTokens must be between 16 and {MODEL_MAX_TOKENS}, not 600");
    assert_eq!(error(&r), (BAD_VALUE, msg.clone()));
    let spec = vector_index("p", vec![chunked(100)]);
    let r = create(&mut m, "c", vec![spec.clone()]);
    let id = id_of(&r, 0);
    assert_eq!(id_of(&create(&mut m, "c", vec![spec]), 0), id, "the same definition again");
    let listed = batch(&list(&mut m, &[("name", "p".into())]));
    let Value::Array(fields) = field(&listed[0], "latestDefinition.fields") else { panic!() };
    let Value::Document(first) = &fields[0] else { panic!() };
    let version = i32::try_from(CHUNKER_VERSION).expect("small");
    let want = Document::new()
        .with("strategy", STRATEGY_FIXED)
        .with("maxTokens", 100)
        .with("version", version);
    assert_eq!(first.get("chunking"), Some(&Value::Document(want)));
    let update = Document::new()
        .with("updateSearchIndex", "c")
        .with("name", "p")
        .with("definition", Document::new().with("fields", arr(vec![chunked(600)])));
    assert_eq!(error(&m.run(DB, update)), (BAD_VALUE, msg));
}

/// 026 FR-017 and `contracts/embed-index.md` (`numDimensions`, «la del modelo si falta»): an
/// automatic embedding field created or updated without `numDimensions` is stored with the
/// dimensions of its model, as `latestDefinition` shows, so that its segments index its vectors;
/// one that names its dimensions keeps them, and the same definition gives back the same index.
#[test]
fn the_stored_definition_pins_the_dimensions_of_the_model() {
    let mut m = with_catalog(false);
    let dims_of = |m: &mut Mem, name: &str, at: &str| {
        let listed = batch(&list(m, &[("name", name.into())]));
        field(&listed[0], at).clone()
    };
    let first_dims = |v: Value| {
        let Value::Array(fields) = v else { panic!("{v:?}") };
        let Some(Value::Document(first)) = fields.first() else { panic!("{fields:?}") };
        first.get("numDimensions").cloned()
    };
    let model_dims = Some(Value::Int32(i32::try_from(MODEL_DIMENSIONS).expect("small")));
    let spec = vector_index("v", vec![auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)]);
    let id = id_of(&create(&mut m, "c", vec![spec.clone()]), 0);
    assert_eq!(first_dims(dims_of(&mut m, "v", "latestDefinition.fields")), model_dims);
    assert_eq!(id_of(&create(&mut m, "c", vec![spec]), 0), id, "the same definition again");
    let short = auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1).with("numDimensions", 64);
    create(&mut m, "c", vec![vector_index("s", vec![short])]);
    assert_eq!(first_dims(dims_of(&mut m, "s", "latestDefinition.fields")), Some(Value::Int32(64)));
    create(&mut m, "c", vec![search_auto_embed("f", MODEL_STATIC_MULTILINGUAL_1)]);
    let Value::Document(t) = dims_of(&mut m, "f", "latestDefinition.mappings.fields.t") else {
        panic!()
    };
    assert_eq!(t.get("numDimensions").cloned(), model_dims);
    let update = Document::new().with("updateSearchIndex", "c").with("name", "s").with(
        "definition",
        Document::new()
            .with("fields", arr(vec![auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)])),
    );
    assert_eq!(m.run(DB, update), Document::new().with("ok", 1.0));
    assert_eq!(first_dims(dims_of(&mut m, "s", "latestDefinition.fields")), model_dims);
}

/// What an index of `name` pins in the fake catalog: version 1, a SHA-256 of `seed`, tokenizer
/// version 2 and chunker version 3.
fn pin_of(name: &str, seed: u8) -> SearchModelPin {
    SearchModelPin {
        name: name.to_owned(),
        version: 1,
        sha256: [seed; 32],
        tokenizer_version: 2,
        chunker_version: 3,
    }
}

/// [`with_catalog`] with the pins of its static model and its ready encoder.
fn with_pins(threads: bool) -> Mem {
    let mut m = with_catalog(threads);
    m.embed_catalog.pins =
        vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51), pin_of(MODEL_ENCODER_EN_1, 0xE1)];
    m
}

/// The models the last search index command of `m` pins.
fn last_pin(m: &Mem) -> Vec<SearchModelPin> {
    m.index_log
        .iter()
        .rev()
        .find_map(|c| match c {
            IndexCommand::CreateSearch { models, .. }
            | IndexCommand::UpdateSearch { models, .. } => Some(models.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The models search index `name` keeps pinned in the catalog of `m`.
fn kept_pin(m: &Mem, name: &str) -> Vec<SearchModelPin> {
    let coll = m
        .index_log
        .iter()
        .find_map(|c| match c {
            IndexCommand::CreateSearch { collection, name: n, .. } if n == name => {
                Some(*collection)
            }
            _ => None,
        })
        .expect("created");
    m.indexes.search_of(coll).find(|e| e.name == name).map(|e| e.models.clone()).unwrap_or_default()
}

/// 026 FR-017 (T089): `createSearchIndexes` of an `autoEmbed` index whose model is in the catalog
/// sends the pin of that model (name, version, SHA-256, tokenizer and chunker versions) in the
/// same index command, for both kinds of index and the default model's alias; an index without
/// `autoEmbed` pins nothing.
#[test]
fn create_pins_the_model_of_an_auto_embed_index() {
    let mut m = with_pins(true);
    let made = create(
        &mut m,
        "c",
        vec![vector_index("vs", vec![auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)])],
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let want = vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51)];
    assert_eq!(last_pin(&m), want);
    assert_eq!(kept_pin(&m, "vs"), want);
    let made = create(&mut m, "c", vec![search_auto_embed("se", MODEL_ENCODER_EN_1)]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    assert_eq!(last_pin(&m), vec![pin_of(MODEL_ENCODER_EN_1, 0xE1)]);
    let made = create(
        &mut m,
        "c",
        vec![vector_index("df", vec![auto_embed_field("t", teseladb_names::MODEL_DEFAULT)])],
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    assert_eq!(last_pin(&m), want, "the default model's alias pins the static model");
    let made = create(&mut m, "c", vec![index("plain", dynamic(true))]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    assert_eq!(last_pin(&m), Vec::new());
    assert_eq!(kept_pin(&m, "plain"), Vec::new());
}

/// 026 FR-017, FR-072 (T188): with the tenant's provider configured, an `autoEmbed` index of one
/// of its models is created with the provider's pin of that model;
/// without the provider the same index is refused with `BadValue`.
#[test]
fn create_pins_the_providers_model_of_an_auto_embed_index() {
    let mut m = with_pins(true);
    let auto = || auto_embed_field("t", PROVIDER_MODEL_GEN4);
    let r = create(&mut m, "c", vec![vector_index("none", vec![auto()])]);
    assert_eq!(error(&r).0, BAD_VALUE, "no provider yet: {r:?}");
    m.embed_catalog.provider_configured = true;
    m.embed_catalog.models.push(CatalogModel {
        name: PROVIDER_MODEL_GEN4.to_owned(),
        level: ModelLevel::Provider,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: 1024,
        matryoshka_dimensions: Vec::new(),
        max_tokens: None,
        normalized: true,
    });
    let pin = SearchModelPin::provider(PROVIDER_MODEL_GEN4, 3);
    m.embed_catalog.pins.push(pin.clone());
    let made = create(&mut m, "c", vec![vector_index("remote", vec![auto()])]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    assert_eq!(last_pin(&m), vec![pin.clone()]);
    assert_eq!(kept_pin(&m, "remote"), vec![pin]);
}

/// 026 FR-017: each `autoEmbed` field carries its own model, so an index whose fields use two
/// models of the catalog pins both, in the order of the definition, and one whose two fields use
/// the same model (here once by name and once by the default alias) pins it once.
#[test]
fn create_pins_every_distinct_model_of_the_index() {
    let mut m = with_pins(true);
    let two = vec![
        auto_embed_field("a", MODEL_ENCODER_EN_1),
        auto_embed_field("b", MODEL_STATIC_MULTILINGUAL_1),
    ];
    let made = create(&mut m, "c", vec![vector_index("two", two)]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let both = vec![pin_of(MODEL_ENCODER_EN_1, 0xE1), pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51)];
    assert_eq!(last_pin(&m), both);
    assert_eq!(kept_pin(&m, "two"), both);
    let same = vec![
        auto_embed_field("a", MODEL_STATIC_MULTILINGUAL_1),
        auto_embed_field("b", teseladb_names::MODEL_DEFAULT),
    ];
    let made = create(&mut m, "c", vec![vector_index("same", same)]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    assert_eq!(last_pin(&m), vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51)]);
    assert_eq!(kept_pin(&m, "same"), vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51)]);
}

/// 026 FR-017: `updateSearchIndex` sends the new set of models, so the models the old definition
/// used and the new one does not are let go.
#[test]
fn update_pins_the_new_set_of_models() {
    let mut m = with_pins(true);
    let made = create(
        &mut m,
        "c",
        vec![vector_index("u", vec![auto_embed_field("a", MODEL_ENCODER_EN_1)])],
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let update = |m: &mut Mem, fields: Vec<Document>| {
        let definition = Document::new().with("fields", arr(fields));
        m.run(
            DB,
            Document::new()
                .with("updateSearchIndex", "c")
                .with("name", "u")
                .with("definition", definition),
        )
    };
    let ok = Document::new().with("ok", 1.0);
    let two = vec![
        auto_embed_field("b", MODEL_STATIC_MULTILINGUAL_1),
        auto_embed_field("a", MODEL_ENCODER_EN_1),
    ];
    assert_eq!(update(&mut m, two), ok);
    let both = vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51), pin_of(MODEL_ENCODER_EN_1, 0xE1)];
    assert_eq!(last_pin(&m), both);
    assert_eq!(kept_pin(&m, "u"), both);
    assert_eq!(update(&mut m, vec![auto_embed_field("a", MODEL_ENCODER_EN_1)]), ok);
    assert_eq!(last_pin(&m), vec![pin_of(MODEL_ENCODER_EN_1, 0xE1)], "the static model goes");
    assert_eq!(kept_pin(&m, "u"), vec![pin_of(MODEL_ENCODER_EN_1, 0xE1)]);
}

/// 026 FR-017 (T089): `updateSearchIndex` sends the pin of the new definition's model, and none
/// when the new definition has no `autoEmbed` field or names a provider's model.
#[test]
fn update_pins_the_model_of_the_new_definition() {
    let mut m = with_pins(true);
    let made = create(&mut m, "c", vec![index("u", dynamic(true))]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let update = |m: &mut Mem, definition: Document| {
        m.run(
            DB,
            Document::new()
                .with("updateSearchIndex", "c")
                .with("name", "u")
                .with("definition", definition),
        )
    };
    let mapped = |model: &str| {
        let t = Document::new()
            .with("type", TYPE_AUTO_EMBED)
            .with("model", model)
            .with("modality", MODALITY_TEXT);
        let mappings =
            Document::new().with("dynamic", false).with("fields", Document::new().with("t", t));
        Document::new().with("mappings", mappings)
    };
    let ok = Document::new().with("ok", 1.0);
    assert_eq!(update(&mut m, mapped(MODEL_ENCODER_EN_1)), ok);
    let want = vec![pin_of(MODEL_ENCODER_EN_1, 0xE1)];
    assert_eq!(last_pin(&m), want);
    assert_eq!(kept_pin(&m, "u"), want);
    assert_eq!(update(&mut m, mapped(PROVIDER_MODEL_GEN4)), ok);
    assert_eq!(last_pin(&m), Vec::new());
    assert_eq!(update(&mut m, mapped(MODEL_STATIC_MULTILINGUAL_1)), ok);
    assert_eq!(last_pin(&m), vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51)]);
    assert_eq!(update(&mut m, dynamic(true)), ok);
    assert_eq!(last_pin(&m), Vec::new());
    assert_eq!(kept_pin(&m, "u"), Vec::new());
}

/// `$vectorSearch` over index `ae` with `query`.
fn text_search(path: &str, query: impl Into<Value>) -> Document {
    Document::new()
        .with("index", "ae")
        .with("path", path)
        .with("query", query)
        .with("numCandidates", 10)
        .with("limit", 5)
}

/// 026 FR-038 (T100): `$vectorSearch` with `query` text over an `autoEmbed` field asks the node
/// to embed the text with the field's model, and refuses it over a `vector` field, beside
/// `queryVector` or empty, with the reference search server's code 8.
#[test]
fn vector_search_takes_query_text_over_an_auto_embed_field() {
    let mut m = with_catalog(false);
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let made = create(
        &mut m,
        "c",
        vec![vector_index("ae", vec![vector, auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)])],
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let run = |m: &mut Mem, spec: Document| {
        agg(m, "c".into(), vec![Document::new().with("$vectorSearch", spec)])
    };
    // The node the test runs has no embedder: it records the request and refuses it.
    let r = run(&mut m, text_search("t", Document::new().with("text", "gato negro")));
    assert_eq!(error(&r), (1, format!("{EXECUTOR}{}", common::NO_EMBEDDER)));
    let mut asked = vec![(MODEL_STATIC_MULTILINGUAL_1.to_owned(), "gato negro".to_owned())];
    assert_eq!(m.embedded, asked);
    // A text longer than the model goes whole to the embedding, which answers for its length
    // (the reference sends the query text without truncation).
    let long = "palabra ".repeat(100_000);
    let r = run(&mut m, text_search("t", Document::new().with("text", long.as_str())));
    assert_eq!(error(&r).0, 1);
    asked.push((MODEL_STATIC_MULTILINGUAL_1.to_owned(), long));
    assert_eq!(m.embedded, asked);
    let cases: Vec<(Document, &str)> = vec![
        (text_search("v", "gato"), "Path 'v' is not defined in Automated Embedding index 'ae'"),
        (
            text_search("t", "gato").with("queryVector", floats(&[1.0, 0.0, 0.0])),
            "Exactly one and only one of query and queryVector can be present",
        ),
        (
            text_search("t", Document::new().with("text", "")),
            "'query' field cannot be empty when querying Automated Embedding index",
        ),
    ];
    for (spec, msg) in cases {
        assert_eq!(error(&run(&mut m, spec.clone())), (8, format!("{EXECUTOR}{msg}")), "{spec:?}");
    }
    // None of them reached the embedding.
    assert_eq!(m.embedded, asked);
}

/// 026 FR-039 (T102): the coordinator embeds the query text of `$vectorSearch` once, for the
/// tenant of the command and with the models the index pins, and hands the vector to the ranges.
#[test]
fn vector_search_embeds_its_text_with_the_pinned_model() {
    let mut m = with_pins(false);
    m.embed_answer = Some((vec![0.5; MODEL_DIMENSIONS as usize], 0));
    let made = create(
        &mut m,
        "c",
        vec![vector_index("ae", vec![auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)])],
    );
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    insert(&mut m, vec![doc(&[("_id", 1.into()), ("t", "gato".into())])]);
    let spec = text_search("t", Document::new().with("text", "gato negro"));
    let r = agg(&mut m, "c".into(), vec![Document::new().with("$vectorSearch", spec)]);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert_eq!(m.embedded, vec![(MODEL_STATIC_MULTILINGUAL_1.to_owned(), "gato negro".to_owned())]);
    let pins = vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51)];
    assert_eq!(m.embed_asked, vec![(teseladb_meta::tenants::DEFAULT_TENANT, pins)]);
}

/// 026 FR-028, FR-031, FR-047 (T093): the versions an index with an automatic embedding field applies go through the
/// node's document embedder with the models the index pins, so `$vectorSearch` with text finds the documents by the
/// vectors of their texts; a document without a text has no vector. An index without such a field never asks for
/// the embedder.
#[test]
fn the_documents_of_an_auto_embed_index_are_embedded_with_its_pins() {
    let mut m = with_pins(false);
    m.embeds_documents = true;
    let mut query = vec![0.0f32; 64];
    (query[0], query[common::KEYWORDS.len()]) = (1.0, 0.1);
    m.embed_answer = Some((query, 0));
    let field = auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)
        .with("numDimensions", 64)
        .with("similarity", "cosine");
    let made = create(&mut m, "c", vec![vector_index("ae", vec![field])]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    insert(
        &mut m,
        vec![
            doc(&[("_id", 11.into()), ("t", "gato gato".into())]),
            doc(&[("_id", 12.into()), ("t", "perro".into())]),
            doc(&[("_id", 13.into()), ("t", "pez gato perro".into())]),
            doc(&[("_id", 14.into()), ("t", 5.into())]),
        ],
    );
    let spec = text_search("t", Document::new().with("text", "gato"));
    let r = agg(&mut m, "c".into(), vec![Document::new().with("$vectorSearch", spec)]);
    let ids: Vec<Option<Value>> = batch(&r).iter().map(|d| d.get("_id").cloned()).collect();
    // By cosine with the query's vector: «hola mundo» (the collection's first document) has only the constant.
    let want = [11, 13, 1, 12].map(|id| Some(Value::Int32(id)));
    assert_eq!(ids, want, "{r:?}");
    let pins = vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51)];
    assert!(!m.embed_documents_asked.is_empty());
    assert!(m.embed_documents_asked.iter().all(|p| *p == pins), "{:?}", m.embed_documents_asked);
    // Neither a `search` index nor a `vectorSearch` index without automatic embedding fields asks for it.
    let asked = m.embed_documents_asked.len();
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 2)
        .with("similarity", "euclidean");
    create(&mut m, "c", vec![index("plain", dynamic(true)), vector_index("ve", vec![vector])]);
    insert(
        &mut m,
        vec![doc(&[("_id", 15.into()), ("t", "gato".into()), ("v", floats(&[1.0, 0.0]))])],
    );
    assert_eq!(
        batch(&search(&mut m, "c", "$search", text("gato").with("index", "plain"))).len(),
        3
    );
    let found = batch(&search(&mut m, "c", "$vectorSearch", vector_query("ve", &[1.0, 0.0])));
    assert_eq!(found.len(), 1);
    assert_eq!(
        m.embed_documents_asked.len(),
        asked,
        "no embedder for an index that embeds nothing"
    );
}

/// 026 FR-035 (T098): the segment files of a `vectorSearch` index with automatic embedding fields carry the embedded
/// vectors. A replica that receives them, or a node that reads them back after a restart, serves the same answer
/// without asking for an embedder, even with none; a `vectorSearch` index that embeds nothing still ships no file.
#[test]
fn the_segments_of_an_auto_embed_index_carry_their_vectors() {
    use teseladb_wire::commands::lock;
    use teseladb_wire::commands::search_ops::SearchIndexes;
    let mut m = with_pins(false);
    m.embeds_documents = true;
    let mut query = vec![0.0f32; 64];
    (query[0], query[common::KEYWORDS.len()]) = (1.0, 0.1);
    m.embed_answer = Some((query, 0));
    let field = auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)
        .with("numDimensions", 64)
        .with("similarity", "cosine");
    let made = create(&mut m, "c", vec![vector_index("ae", vec![field])]);
    let id = id_bytes(&id_of(&made, 0));
    insert(
        &mut m,
        vec![
            doc(&[("_id", 11.into()), ("t", "gato gato".into())]),
            doc(&[("_id", 12.into()), ("t", "perro".into())]),
            doc(&[("_id", 13.into()), ("t", "pez gato perro".into())]),
        ],
    );
    let spec = text_search("t", Document::new().with("text", "gato"));
    let pipeline = vec![Document::new().with("$vectorSearch", spec)];
    let before = batch(&agg(&mut m, "c".into(), pipeline.clone()));
    assert_eq!(before.len(), 4, "{before:?}");
    let shipped = lock(&m.shared).search.ship(&id).expect("the index ships its segments");
    let carried = lock(&m.shared).search.ship_over(&[(Vec::new(), Vec::new())]);
    assert_eq!(carried, vec![shipped.encode(&id)]);
    // A node without an embedder that takes the files serves the same answer and embeds nothing.
    m.embeds_documents = false;
    let asked = m.embed_documents_asked.len();
    let mut fresh = SearchIndexes::default();
    assert!(fresh.restore(&carried[0]));
    lock(&m.shared).search = fresh;
    assert_eq!(batch(&agg(&mut m, "c".into(), pipeline)), before);
    assert_eq!(m.embed_documents_asked.len(), asked, "the vectors came with the files");
    // A `vectorSearch` index without automatic embedding fields has its file too, with its documents (F008): a node
    // that takes it links the graph again from them and serves the same answer.
    insert(
        &mut m,
        vec![doc(&[
            ("_id", 14.into()),
            ("v", Value::Array(vec![Value::Double(1.0), Value::Double(0.0)])),
        ])],
    );
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 2)
        .with("similarity", "euclidean");
    let plain = id_bytes(&id_of(&create(&mut m, "c", vec![vector_index("ve", vec![vector])]), 0));
    let near = || vector_query("ve", &[1.0, 0.0]);
    let first = batch(&search(&mut m, "c", "$vectorSearch", near()));
    assert_eq!(first.len(), 1, "{first:?}");
    let file =
        lock(&m.shared).search.ship(&plain).expect("the index ships its documents").encode(&plain);
    let mut again = SearchIndexes::default();
    assert!(again.restore(&file));
    lock(&m.shared).search = again;
    assert_eq!(batch(&search(&mut m, "c", "$vectorSearch", near())), first);
}

/// The segment files a snapshot over every key takes from the search indexes of `shared`: those in memory and those
/// read from the node's store (026 FR-035, 011 FR-013).
fn snapshot_segments(shared: &teseladb_wire::commands::Shared) -> Vec<Vec<u8>> {
    let everything = [(Vec::new(), Vec::new())];
    let (mut files, stored) = {
        let indexes = teseladb_wire::commands::lock(shared);
        (indexes.search.ship_over(&everything), indexes.search.stored_over(&everything))
    };
    files.extend(stored.map(|s| s.read()).unwrap_or_default());
    files
}

/// A node that joins: its search indexes take only the segment files `carried` came with a range snapshot.
fn joins_with(m: &mut Mem, carried: &[Vec<u8>]) {
    use teseladb_wire::commands::lock;
    use teseladb_wire::commands::search_ops::SearchIndexes;
    let mut fresh = SearchIndexes::default();
    for file in carried {
        assert!(fresh.restore(file));
    }
    lock(&m.shared).search = fresh;
}

/// 026 FR-035: a range snapshot carries the segment files of an index written out of memory to keep within the
/// node's part for segments (012 FR-013): it takes them from the node's store as they were written, and the node that
/// receives them serves the same answer from them. Only a `search` index leaves memory: the segments of a
/// `vectorSearch` index stay out of the memory part.
#[test]
fn a_snapshot_carries_the_segments_of_an_index_out_of_memory() {
    use std::sync::Arc;
    use teseladb_wire::commands::lock;
    let mut m = with_collection();
    lock(&m.shared).search.set_store(Arc::new(MemStore::default()));
    let reply = create(&mut m, "c", vec![index("a", dynamic(true)), index("b", dynamic(true))]);
    let a = id_bytes(&id_of(&reply, 0));
    let on = |name: &str| {
        let q = text("mundo").with("index", name);
        vec![Document::new().with("$search", q), scored()]
    };
    let before = batch(&agg(&mut m, "c".into(), on("a")));
    assert!(!before.is_empty());
    batch(&agg(&mut m, "c".into(), on("b")));
    let in_memory = lock(&m.shared).search.ship(&a).expect("built").encode(&a);
    // A part of one byte: using `b` writes `a` out of memory, to its file.
    lock(&m.shared).search.set_memory_limit(Some(1));
    batch(&agg(&mut m, "c".into(), on("b")));
    assert!(!lock(&m.shared).search.in_memory(&a), "out of memory");
    let carried = snapshot_segments(&m.shared);
    assert_eq!(carried.len(), 2, "both indexes travel, in memory or not");
    assert!(carried.contains(&in_memory), "the file of `a` as it left memory");
    // Intervals past every segment carry nothing from the store either.
    let past = [(vec![0xff; 16], Vec::new())];
    let stored = lock(&m.shared).search.stored_over(&past);
    assert!(stored.is_none_or(|s| s.read().is_empty()));

    joins_with(&mut m, &carried);
    assert_eq!(batch(&agg(&mut m, "c".into(), on("a"))), before);
}

/// The catalog entry of `name` that [`pin_of`] pins with `seed`, of `level`.
fn model_entry(
    name: &str,
    level: ModelLevel,
    seed: u8,
) -> teseladb_meta::embedding_models::ModelEntry {
    teseladb_meta::embedding_models::ModelEntry {
        name: name.to_owned(),
        version: 1,
        level,
        kind: ModelKind::Embedding,
        executor: String::new(),
        architecture: Vec::new(),
        sha256: [seed; 32],
        dimensions: MODEL_DIMENSIONS as u32,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 2,
        max_tokens: 512,
        pooling: 0,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: String::new(),
        origin: String::new(),
        source: teseladb_meta::embedding_models::ModelSource::Loaded,
        state: ModelState::Ready,
        pinned_by: std::collections::BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    }
}

/// The `embedding` document of index `name` in a reply of `listSearchIndexes`.
fn embedding_of(r: &Document, name: &str) -> Option<Document> {
    let found = batch(r).into_iter().find(|d| d.get("name") == Some(&Value::from(name)));
    match found.expect("listed").get("embedding") {
        Some(Value::Document(d)) => Some(d.clone()),
        None => None,
        other => panic!("{other:?}"),
    }
}

/// The `{model, version, level}` of a pinned model as the listing shows it.
fn shown_model(name: &str, level: i32) -> Document {
    Document::new().with("model", name).with("version", 1).with("level", level)
}

/// 026 FR-037 (T099): `listSearchIndexes` and `$listSearchIndexes` show, of each `autoEmbed`
/// index, the `embedding` document: the first pinned model with its version and level, every
/// pinned model in `models`, the lag, the documents without a vector and whether it sends text out
/// of the cluster; an index without `autoEmbed` has none.
#[test]
fn the_listing_shows_the_embedding_of_each_auto_embed_index() {
    let mut m = with_pins(true);
    for e in [
        model_entry(MODEL_STATIC_MULTILINGUAL_1, ModelLevel::Static, 0x51),
        model_entry(MODEL_ENCODER_EN_1, ModelLevel::Encoder, 0xE1),
    ] {
        m.embed_models.models.models.insert(e.key(), e);
    }
    let one = vector_index("one", vec![auto_embed_field("t", MODEL_STATIC_MULTILINGUAL_1)]);
    let two = vector_index(
        "two",
        vec![
            auto_embed_field("a", MODEL_ENCODER_EN_1),
            auto_embed_field("b", teseladb_names::MODEL_DEFAULT),
        ],
    );
    let made = create(&mut m, "c", vec![one, two, index("plain", dynamic(true))]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    let first = shown_model(MODEL_STATIC_MULTILINGUAL_1, 1);
    // The segments reached the read's mark and no document waits for room or for derived
    // vectors: no lag (026 FR-045), as after an update that embedded everything.
    let want_one = first
        .clone()
        .with("models", Value::Array(vec![first.clone().into()]))
        .with("lagMillis", Value::Int64(0))
        .with("lagDocuments", Value::Int64(0))
        .with("failedDocuments", Value::Int64(0))
        .with("sendsTextOutside", false);
    let encoder = shown_model(MODEL_ENCODER_EN_1, 2);
    let want_two = encoder
        .clone()
        .with("models", Value::Array(vec![encoder.clone().into(), first.clone().into()]))
        .with("lagMillis", Value::Int64(0))
        .with("lagDocuments", Value::Int64(0))
        .with("failedDocuments", Value::Int64(0))
        .with("sendsTextOutside", false);
    let command = list(&mut m, &[]);
    let staged = agg(&mut m, "c".into(), vec![stage(Document::new().into())]);
    for r in [command, staged] {
        assert_eq!(embedding_of(&r, "one"), Some(want_one.clone()), "{r:?}");
        assert_eq!(embedding_of(&r, "two"), Some(want_two.clone()), "{r:?}");
        assert_eq!(embedding_of(&r, "plain"), None, "{r:?}");
    }
}

/// 026 FR-038, FR-039 (T102): the `vectorSearch` operator of `$search` with query text over an
/// `autoEmbed` field is embedded once by the coordinator, so the ranges score its vector; before,
/// every range refused it as not embedded.
#[test]
fn search_embeds_the_text_of_its_vector_search_operator() {
    let mut m = with_pins(false);
    m.embed_answer = Some((vec![0.5; MODEL_DIMENSIONS as usize], 0));
    let made = create(&mut m, "c", vec![search_auto_embed("ae", MODEL_STATIC_MULTILINGUAL_1)]);
    assert_eq!(made.get("ok"), Some(&Value::Double(1.0)), "{made:?}");
    insert(&mut m, vec![doc(&[("_id", 1.into()), ("t", "gato".into())])]);
    let operator = Document::new()
        .with("path", "t")
        .with("query", "gato negro")
        .with("limit", 5)
        .with("numCandidates", 10);
    let spec = Document::new().with("index", "ae").with("vectorSearch", operator);
    let r = search(&mut m, "c", "$search", spec);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert_eq!(m.embedded, vec![(MODEL_STATIC_MULTILINGUAL_1.to_owned(), "gato negro".to_owned())]);
    let pins = vec![pin_of(MODEL_STATIC_MULTILINGUAL_1, 0x51)];
    assert_eq!(m.embed_asked, vec![(teseladb_meta::tenants::DEFAULT_TENANT, pins)]);
}
