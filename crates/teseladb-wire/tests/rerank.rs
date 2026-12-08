//! `$rerank` through `aggregate` and `explain` (026 T324, FR-086, FR-088, `contracts/rerank.md`): each line of
//! `tests/aggregate/rerank.out` is a command over collection `r` and its reply (JSON or `!! ` with the code, its name
//! and the message), with the tenant's catalog of a `READY`
//! cross encoder, a cross encoder still registering and an embedding model, and a node whose scorer gives each text
//! the number of words of the query it holds. The other tests check what the node is asked, the time budget, the
//! tenant's token cap, a node without inference threads and `explain`.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, RawDoc, Value, extjson};
use teseladb_search::definition::{ModelKind, ModelLevel, ModelState};
use teseladb_wire::commands::search_indexes::CatalogModel;
use teseladb_wire::error::CommandError;

const DB: &str = "xa";
const DOCS: &str = r#"[{"_id":1,"t":"green pear"},{"_id":2,"t":"red apple pie"},{"_id":3,"t":"a red car"},
    {"_id":4},{"_id":5,"t":"apple"}]"#;
const CROSS: &str = teseladb_names::MODEL_CROSS_ENCODER_EN_1;

fn model(name: &str, kind: ModelKind, state: ModelState) -> CatalogModel {
    CatalogModel {
        name: name.to_owned(),
        level: ModelLevel::Encoder,
        kind,
        state,
        dimensions: 1,
        matryoshka_dimensions: Vec::new(),
        max_tokens: Some(512),
        normalized: true,
    }
}

/// A node with collection `r` and the tenant's catalog.
fn node(inference_threads: bool) -> Mem {
    let mut m = Mem::new();
    m.embed_catalog.models = vec![
        model(CROSS, ModelKind::CrossEncoder, ModelState::Ready),
        model(
            teseladb_names::MODEL_CROSS_ENCODER_MULTILINGUAL_1,
            ModelKind::CrossEncoder,
            ModelState::Registering,
        ),
        model(teseladb_names::MODEL_ENCODER_EN_1, ModelKind::Embedding, ModelState::Ready),
        // The static model the default alias names, as the catalog lists it.
        CatalogModel {
            level: ModelLevel::Static,
            ..model(
                teseladb_names::MODEL_STATIC_MULTILINGUAL_1,
                ModelKind::Embedding,
                ModelState::Ready,
            )
        },
    ];
    m.embed_catalog.inference_threads = inference_threads;
    let holder = extjson::parse(&format!(r#"{{"d":{DOCS}}}"#)).expect("documents");
    let docs = holder.get("d").cloned().expect("d");
    let r = m.run(DB, Document::new().with("insert", "r").with("documents", docs));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    m
}

fn canonical(d: &Document) -> String {
    let bytes = d.to_bytes().expect("small");
    extjson::to_canonical(RawDoc::from_bytes(&bytes).expect("a document"))
}

/// The reply as the file writes it: `=> ` and the document, or `!! ` with the code, its name and the message.
fn shown(r: &Document) -> String {
    match (r.get("ok"), r.get("code"), r.get("codeName"), r.get("errmsg")) {
        (
            Some(Value::Double(x)),
            Some(Value::Int32(code)),
            Some(Value::String(name)),
            Some(Value::String(msg)),
        ) if *x == 0.0 => {
            format!("!! {code}\t{name}\t{msg}")
        }
        _ => {
            let ok =
                r.iter().map(|(k, v)| (k, if k == "ok" { Value::Double(1.0) } else { v.clone() }));
            format!("=> {}", canonical(&ok.fold(Document::new(), |d, (k, v)| d.with(k, v))))
        }
    }
}

fn run(m: &mut Mem, cmd: &str) -> Document {
    m.run(DB, extjson::parse(cmd).expect("command"))
}

fn pipeline(stages: &str) -> String {
    format!(r#"{{"aggregate":"r","pipeline":{stages},"cursor":{{}}}}"#)
}

fn rerank(num_docs: usize) -> String {
    format!(
        r#"{{"$rerank":{{"query":{{"text":"red apple"}},"path":"t","numDocsToRerank":{num_docs},"model":"{CROSS}"}}}}"#
    )
}

#[test]
fn rerank_answers_as_the_contract() {
    let mut m = node(true);
    let mut wrong = Vec::new();
    // `@CROSS@`, `@REGISTERING@` and `@EMBEDDING@` stand for three models of the catalog, `@DEFAULT@` for the alias
    // of its static model (F003: a model of the catalog that is not a cross encoder, under its alias).
    let file = include_str!("aggregate/rerank.out")
        .replace("@DEFAULT@", teseladb_names::MODEL_DEFAULT)
        .replace("@CROSS@", CROSS)
        .replace("@REGISTERING@", teseladb_names::MODEL_CROSS_ENCODER_MULTILINGUAL_1)
        .replace("@EMBEDDING@", teseladb_names::MODEL_ENCODER_EN_1);
    for line in file.lines().filter(|l| !l.is_empty()) {
        let (cmd, want) = line.split_once('\t').expect("a command and its reply");
        let got = shown(&run(&mut m, cmd));
        let want = match want.strip_prefix("=> ") {
            Some(json) => shown(&extjson::parse(json).expect("reply")),
            None => want.to_owned(),
        };
        if got != want {
            wrong.push(format!("{cmd}\n   got  {got}\n   want {want}"));
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn the_node_is_asked_for_the_tenant_the_model_the_query_and_the_texts() {
    let mut m = node(true);
    let r = run(&mut m, &pipeline(&format!(r#"[{{"$sort":{{"_id":1}}}},{}]"#, rerank(10))));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let first = doc(&[("_id", Value::Int32(2)), ("t", Value::from("red apple pie"))]);
    assert_eq!(field(&r, "cursor.firstBatch.0"), &Value::Document(first), "{r:?}");
    let texts: Vec<String> = ["green pear", "red apple pie", "a red car", "apple"]
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    assert_eq!(m.reranked, vec![(0, CROSS.to_owned(), "red apple".to_owned(), texts)]);
}

#[test]
fn the_time_budget_and_the_token_cap_stop_it() {
    let mut m = node(true);
    let many: Vec<String> = (10..110).map(|i| format!(r#"{{"_id":{i},"t":"red"}}"#)).collect();
    let r = run(&mut m, &format!(r#"{{"insert":"r","documents":[{}]}}"#, many.join(",")));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    m.rerank_time_after = Some(1);
    let r = run(&mut m, &pipeline(&format!("[{}]", rerank(1000))));
    assert_eq!(r.get("code"), Some(&Value::Int32(50)), "{r:?}");
    assert_eq!(m.reranked.len(), 1);

    let mut m = node(true);
    m.rerank_refuse = Some(CommandError::new(
        teseladb_wire::error::EMBEDDING_QUOTA_EXCEEDED,
        "tenant t1 is past its embedTokensPerSecond of 10",
    ));
    let r = run(&mut m, &pipeline(&format!("[{}]", rerank(10))));
    assert_eq!(r.get("code"), Some(&Value::Int32(1_000_000_008)), "{r:?}");
    assert_eq!(r.get("codeName"), Some(&Value::from("EmbeddingQuotaExceeded")), "{r:?}");
}

#[test]
fn a_node_without_inference_threads_refuses_a_cross_encoder() {
    let mut m = node(false);
    let r = run(&mut m, &pipeline(&format!("[{}]", rerank(10))));
    assert_eq!(r.get("code"), Some(&Value::Int32(1_000_000_006)), "{r:?}");
    assert!(m.reranked.is_empty());
}

/// The stage of `explain`'s reply that holds `$rerank`.
fn rerank_stage(v: &Value) -> Option<Document> {
    match v {
        Value::Document(d) if d.get(teseladb_names::STAGE_RERANK).is_some() => Some(d.clone()),
        Value::Document(d) => d.iter().find_map(|(_, x)| rerank_stage(x)),
        Value::Array(a) => a.iter().find_map(rerank_stage),
        _ => None,
    }
}

#[test]
fn explain_shows_what_it_scored_only_when_it_runs() {
    let stages = format!(r#"[{{"$match":{{"_id":{{"$lte":3}}}}}},{},{{"$limit":2}}]"#, rerank(10));
    let mut m = node(true);
    let cmd = format!(
        r#"{{"explain":{{"aggregate":"r","pipeline":{stages},"cursor":{{}}}},"verbosity":"queryPlanner"}}"#
    );
    let r = run(&mut m, &cmd);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let stage = rerank_stage(&Value::Document(r)).expect("the stage");
    assert!(stage.get(teseladb_names::RERANK_EXPLAIN).is_none(), "{stage:?}");
    assert!(m.reranked.is_empty(), "queryPlanner scores nothing");

    let cmd = cmd.replace("queryPlanner", "executionStats");
    let r = run(&mut m, &cmd);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let stage = rerank_stage(&Value::Document(r)).expect("the stage");
    let Some(Value::Document(shown)) = stage.get(teseladb_names::RERANK_EXPLAIN) else {
        panic!("no rerank: {stage:?}");
    };
    let keys: Vec<&str> = shown.iter().map(|(k, _)| k).collect();
    assert_eq!(keys, vec!["model", "documentsScored", "millis"]);
    assert_eq!(shown.get("model"), Some(&Value::from(CROSS)));
    assert_eq!(shown.get("documentsScored"), Some(&Value::Int64(3)));
    assert!(matches!(shown.get("millis"), Some(Value::Int64(n)) if *n >= 0), "{shown:?}");
}
