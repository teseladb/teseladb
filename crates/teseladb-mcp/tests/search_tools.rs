//! 026 T356 (FR-100, FR-107, FR-114, 019 `mcp-server.md`): the tools `semantic-search` and `hybrid-search`. Both only
//! read; their arguments are those of `vector_search()` and `hybrid_search()` of the SQL with the names of MCP; each
//! runs one `aggregate` whose stages are the ones those functions run (`contracts/sql-vector.md`): `$vectorSearch` with
//! the text of the query on the index's embedded field, and its fusion with the first k of `$search` over every field,
//! by `$rankFusion` or by `$scoreFusion` with `minMaxScaler`. Their documents go in the untrusted block within the
//! documents and bytes of the call, and a node's refusal (a caller that cannot `find` on the collection) is the call's
//! error.

use std::collections::VecDeque;

use teseladb_bson::{Document, Value as Bson, extjson};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_json::{Object, Value, parse};
use teseladb_mcp::calls::{Ctx, Limits, Output, call};
use teseladb_mcp::tools::{TOOLS, check_args, input_schema, listing, tool};
use teseladb_rest::api::Executor;

#[derive(Default)]
struct Fake {
    script: VecDeque<Document>,
    ran: Vec<(String, Document)>,
}

fn d(t: &str) -> Document {
    extjson::parse(t).expect("extended JSON")
}

impl Executor for Fake {
    fn run(&mut self, db: &str, command: Document) -> Document {
        self.ran.push((db.to_owned(), command));
        self.script.pop_front().unwrap_or_else(|| d(r#"{"ok":1.0}"#))
    }
    fn node(&self) -> u64 {
        7
    }
    fn cursor_ns(&mut self, _: i64) -> Option<String> {
        None
    }
    fn object_id(&mut self) -> [u8; 12] {
        [0xab; 12]
    }
    fn forward(&mut self, _: u64, _: &Request) -> Option<Response> {
        None
    }
    fn random(&mut self, out: &mut [u8]) {
        out.fill(1);
    }
    fn now_ms(&self) -> u64 {
        0
    }
    fn principal(&self) -> String {
        String::new()
    }
    fn run_internal(&mut self, db: &str, command: Document) -> Document {
        self.run(db, command)
    }
}

const LIMITS: Limits = Limits { max_documents: 100, max_bytes: 1 << 20, max_time_ms: 500 };
const SEMANTIC: &str = "semantic-search";
const HYBRID: &str = "hybrid-search";

fn args(json: &str) -> Object {
    match parse(json.as_bytes()).expect("JSON") {
        Value::Object(o) => o,
        other => panic!("{other:?}"),
    }
}

fn run(
    name: &str,
    script: Vec<Document>,
    limits: Limits,
    json: &str,
) -> (Result<Output, String>, Vec<(String, Document)>) {
    let mut f = Fake { script: script.into(), ..Fake::default() };
    let mut c = Ctx { exec: &mut f, limits, connection_id: "7.s", comment: None, on_batch: None };
    let a = args(json);
    let checked = check_args(tool(name).expect("the tool"), &a);
    let out = checked.and_then(|()| call(&mut c, name, &a));
    drop(c);
    (out, f.ran)
}

/// The reply of `$listSearchIndexes` for the `autoEmbed` index `vi` on field `body`, as the node lists it, with its
/// type.
fn indexes() -> Document {
    d(r#"{"cursor":{"id":0,"ns":"shop.docs","firstBatch":[{"name":"vi","type":"vectorSearch",
        "latestDefinition":{"fields":[{"type":"filter","path":"lang"},
            {"type":"autoEmbed","path":"body","model":"teseladb/default"}]}}]},"ok":1.0}"#)
}

/// A reply of `aggregate` with `docs`.
fn found(docs: &str) -> Document {
    d(&format!(r#"{{"cursor":{{"id":0,"ns":"shop.docs","firstBatch":{docs}}},"ok":1.0}}"#))
}

fn names(v: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = match v {
        Some(Value::Object(o)) => o.iter().map(|(k, _)| k.to_owned()).collect(),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    out.sort();
    out
}

fn sorted(items: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = items.iter().map(|s| (*s).to_owned()).collect();
    out.sort();
    out
}

/// The pipeline of the `aggregate` command `cmd`.
fn pipeline(cmd: &Document) -> Vec<Document> {
    match cmd.get("pipeline") {
        Some(Bson::Array(stages)) => stages.iter().filter_map(Bson::as_document).cloned().collect(),
        other => panic!("{other:?} in {cmd:?}"),
    }
}

fn sub(d: &Document, key: &str) -> Document {
    d.get(key).and_then(Bson::as_document).cloned().unwrap_or_else(|| panic!("{key} in {d:?}"))
}

#[test]
fn both_tools_are_listed_as_read_only_with_the_arguments_of_the_table_functions() {
    for (name, required, optional) in [
        (
            SEMANTIC,
            &["connectionId", "database", "collection", "index", "query", "limit"][..],
            &["filter", "numCandidates", "exact", "responseBytesLimit"][..],
        ),
        (
            HYBRID,
            &[
                "connectionId",
                "database",
                "collection",
                "vectorIndex",
                "textIndex",
                "query",
                "limit",
            ][..],
            &["method", "responseBytesLimit"][..],
        ),
    ] {
        let t = TOOLS.iter().find(|t| t.name == name).unwrap_or_else(|| panic!("{name} listed"));
        assert!(t.read_only && !t.destructive, "{name}");
        let listed = listing(t);
        let hints = listed.get("annotations").and_then(Value::as_object).expect("annotations");
        assert_eq!(hints.get("readOnlyHint"), Some(&Value::Bool(true)), "{name}");
        assert_eq!(hints.get("destructiveHint"), Some(&Value::Bool(false)), "{name}");
        let schema = input_schema(t);
        assert_eq!(names(schema.get("required")), sorted(required), "{name}");
        let all: Vec<&str> = required.iter().chain(optional).copied().collect();
        assert_eq!(names(schema.get("properties")), sorted(&all), "{name}");
        assert_eq!(schema.get("additionalProperties"), Some(&Value::Bool(false)), "{name}");
        let out = listed.get("outputSchema").and_then(Value::as_object).expect("an outputSchema");
        assert_eq!(names(out.get("properties")), sorted(&["documents", "count", "appliedLimits"]));
    }
    // `method` is `rrf`, the default, or `score`.
    let schema = input_schema(tool(HYBRID).unwrap());
    let method = schema.get("properties").and_then(|p| p.get("method")).expect("method").clone();
    assert_eq!(method.get("default"), Some(&Value::from("rrf")));
    assert_eq!(names(method.get("enum")), sorted(&["rrf", "score"]));
    // The tools stay listed with a read-only server.
    assert!(teseladb_mcp::tools::allowed(tool(SEMANTIC).unwrap(), true, false));
    assert!(teseladb_mcp::tools::allowed(tool(HYBRID).unwrap(), true, false));
}

#[test]
fn semantic_search_runs_vector_search_with_the_text_on_the_embedded_field() {
    let docs = r#"[{"_id":1,"body":"un gato negro","score":0.9,
        "passage":{"ordinal":0,"start":0,"end":13,"text":"un gato negro"}},{"_id":2,"body":"un perro","score":0.5}]"#;
    let (out, ran) = run(
        SEMANTIC,
        vec![indexes(), found(docs)],
        LIMITS,
        r#"{"connectionId":"7.s","database":"shop","collection":"docs","index":"vi","query":"gatos",
            "limit":2,"filter":{"lang":"es"}}"#,
    );
    let out = out.expect("the call answers");
    // First the index, to find the field it embeds, then one `aggregate`.
    assert_eq!(ran.len(), 2, "{ran:?}");
    assert!(ran.iter().all(|(db, _)| db == "shop"));
    let search = &ran[1].1;
    assert_eq!(search.get("aggregate"), Some(&Bson::from("docs")));
    let stages = pipeline(search);
    let spec = sub(&stages[0], "$vectorSearch");
    // The spec `vector_search('docs', 'vi', 'gatos', 2, '{"lang":"es"}')` runs: ten candidates a row.
    let want =
        d(r#"{"index":"vi","path":"body","limit":{"$numberLong":"2"},"query":{"text":"gatos"},
        "numCandidates":{"$numberLong":"20"},"filter":{"lang":"es"}}"#);
    assert_eq!(spec, want);
    // Each document with its score and its passage.
    let add = sub(&stages[1], "$addFields");
    assert_eq!(
        add,
        d(r#"{"score":{"$meta":"vectorSearchScore"},"passage":{"$meta":"vectorSearchPassage"}}"#)
    );
    assert_eq!(out.structured.get("count").and_then(Value::as_i64), Some(2));
    let documents = out.structured.get("documents").and_then(Value::as_array).expect("documents");
    assert_eq!(documents.len(), 2);
    assert!(
        out.data.as_deref().is_some_and(|t| t.contains("un gato negro")),
        "the documents are data"
    );
    assert!(out.summary.contains('2'), "{}", out.summary);
}

#[test]
fn semantic_search_takes_the_candidates_or_the_exact_search_as_vector_search_does() {
    for (extra, want) in [
        (r#","numCandidates":50"#, r#""numCandidates":{"$numberLong":"50"}"#),
        // Fewer candidates than rows: as many as the rows.
        (r#","numCandidates":1"#, r#""numCandidates":{"$numberLong":"3"}"#),
        (r#","exact":true"#, r#""exact":true"#),
        (r#","exact":false"#, r#""numCandidates":{"$numberLong":"30"}"#),
    ] {
        let (out, ran) = run(
            SEMANTIC,
            vec![indexes(), found("[]")],
            LIMITS,
            &format!(
                r#"{{"connectionId":"7.s","database":"shop","collection":"docs","index":"vi","query":"q",
                    "limit":3{extra}}}"#
            ),
        );
        out.expect("answers");
        let spec = sub(&pipeline(&ran[1].1)[0], "$vectorSearch");
        let want = d(&format!(
            r#"{{"index":"vi","path":"body","limit":{{"$numberLong":"3"}},"query":{{"text":"q"}},{want}}}"#
        ));
        assert_eq!(spec, want, "{extra}");
    }
}

#[test]
fn hybrid_search_fuses_the_vector_and_the_text_search_by_rank_or_by_score() {
    for (method, stage) in [
        ("", "$rankFusion"),
        (r#","method":"rrf""#, "$rankFusion"),
        (r#","method":"score""#, "$scoreFusion"),
    ] {
        let (out, ran) = run(
            HYBRID,
            vec![indexes(), found(r#"[{"_id":1,"body":"un gato negro","score":0.03}]"#)],
            LIMITS,
            &format!(
                r#"{{"connectionId":"7.s","database":"shop","collection":"docs","vectorIndex":"vi",
                    "textIndex":"ti","query":"gato","limit":5{method}}}"#
            ),
        );
        let out = out.expect("answers");
        assert_eq!(ran.len(), 2, "{method}");
        let stages = pipeline(&ran[1].1);
        let fusion = sub(&stages[0], stage);
        let input = sub(&fusion, "input");
        let pipelines = sub(&input, "pipelines");
        let vector =
            d(r#"{"v":[{"$vectorSearch":{"index":"vi","path":"body","limit":{"$numberLong":"5"},
            "query":{"text":"gato"},"numCandidates":{"$numberLong":"50"}}}]}"#);
        assert_eq!(pipelines.get("vector"), vector.get("v"), "{method}");
        let text =
            d(r#"{"t":[{"$search":{"index":"ti","text":{"query":"gato","path":{"wildcard":"*"}}}},
            {"$limit":{"$numberLong":"5"}}]}"#);
        assert_eq!(pipelines.get("text"), text.get("t"), "{method}");
        if stage == "$scoreFusion" {
            assert_eq!(input.get("normalization"), Some(&Bson::from("minMaxScaler")));
        } else {
            assert_eq!(input.get("normalization"), None);
        }
        assert_eq!(stages[1], d(r#"{"$limit":{"$numberLong":"5"}}"#), "{method}");
        assert_eq!(stages[2], d(r#"{"$addFields":{"score":{"$meta":"score"}}}"#), "{method}");
        assert_eq!(out.structured.get("count").and_then(Value::as_i64), Some(1));
        assert!(out.data.as_deref().is_some_and(|t| t.contains("un gato negro")));
    }
    let (out, ran) = run(
        HYBRID,
        Vec::new(),
        LIMITS,
        r#"{"connectionId":"7.s","database":"shop","collection":"docs","vectorIndex":"vi","textIndex":"ti",
            "query":"gato","limit":5,"method":"max"}"#,
    );
    assert!(
        out.is_err() && ran.is_empty(),
        "a method that is not rrf or score is refused before sending"
    );
}

#[test]
fn the_documents_are_limited_in_number_and_in_bytes() {
    let docs = r#"[{"_id":1,"t":"xxxxxxxxxxxxxxxxxxxxxxxx"},{"_id":2,"t":"y"},{"_id":3,"t":"z"}]"#;
    let (out, _) = run(
        SEMANTIC,
        vec![indexes(), found(docs)],
        LIMITS,
        r#"{"connectionId":"7.s","database":"shop","collection":"docs","index":"vi","query":"q","limit":3,
            "responseBytesLimit":10}"#,
    );
    let applied = out.expect("answers").structured.get("appliedLimits").cloned();
    assert_eq!(applied, Some(Value::Array(vec![Value::from("tool.responseBytesLimit")])));
    let two = Limits { max_documents: 2, ..LIMITS };
    let (out, ran) = run(
        HYBRID,
        vec![indexes(), found(docs)],
        two,
        r#"{"connectionId":"7.s","database":"shop","collection":"docs","vectorIndex":"vi","textIndex":"ti",
            "query":"q","limit":3}"#,
    );
    let out = out.expect("answers");
    let applied = out.structured.get("appliedLimits").cloned();
    assert_eq!(applied, Some(Value::Array(vec![Value::from("config.maxDocumentsPerQuery")])));
    assert_eq!(out.structured.get("documents").and_then(Value::as_array).map(|a| a.len()), Some(2));
    // The search asks for the rows of the call, as `hybrid_search()` with the same k; the documents of the call cut
    // what it answers.
    assert_eq!(pipeline(&ran[1].1)[1], d(r#"{"$limit":{"$numberLong":"3"}}"#));
}

/// FR-107: a caller that cannot `find` on the collection is refused by the node, whose message is the call's error; an
/// index that is not a vector index is refused before the search.
#[test]
fn the_nodes_refusal_is_the_calls_error() {
    let refused = || {
        d(
            r#"{"ok":0.0,"errmsg":"not authorized on shop to execute command","code":13,"codeName":"Unauthorized"}"#,
        )
    };
    for (name, json) in [
        (
            SEMANTIC,
            r#"{"connectionId":"7.s","database":"shop","collection":"docs","index":"vi","query":"q","limit":3}"#,
        ),
        (
            HYBRID,
            r#"{"connectionId":"7.s","database":"shop","collection":"docs","vectorIndex":"vi","textIndex":"ti",
                "query":"q","limit":3}"#,
        ),
    ] {
        let (out, ran) = run(name, vec![refused()], LIMITS, json);
        assert!(out.expect_err("refused").contains("not authorized"), "{name}");
        assert_eq!(ran.len(), 1, "{name}: nothing more after the refusal");
    }
    let none = d(r#"{"cursor":{"id":0,"firstBatch":[]},"ok":1.0}"#);
    let (out, ran) = run(
        SEMANTIC,
        vec![none],
        LIMITS,
        r#"{"connectionId":"7.s","database":"shop","collection":"docs","index":"nope","query":"q","limit":3}"#,
    );
    assert!(out.expect_err("no index").contains("nope"));
    assert_eq!(ran.len(), 1);
}

/// An index without an `autoEmbed` field searches its field of vectors; one with neither has no field to search.
#[test]
fn semantic_search_falls_back_to_the_field_of_vectors() {
    let listed = |fields: &str| {
        d(&format!(
            r#"{{"cursor":{{"id":0,"ns":"shop.docs","firstBatch":[{{"name":"vi","type":"vectorSearch",
            "latestDefinition":{{"fields":{fields}}}}}]}},"ok":1.0}}"#
        ))
    };
    let call = r#"{"connectionId":"7.s","database":"shop","collection":"docs","index":"vi","query":"q","limit":1}"#;
    let vectors = listed(
        r#"[{"type":"filter","path":"lang"},{"type":"vector","path":"emb","numDimensions":4,"similarity":"cosine"}]"#,
    );
    let (out, ran) = run(SEMANTIC, vec![vectors, found("[]")], LIMITS, call);
    out.expect("the call answers");
    let spec = sub(&pipeline(&ran[1].1)[0], "$vectorSearch");
    assert_eq!(spec.get("path"), Some(&Bson::from("emb")));
    let (out, ran) =
        run(SEMANTIC, vec![listed(r#"[{"type":"filter","path":"lang"}]"#)], LIMITS, call);
    assert!(out.expect_err("no field").contains("has no field to search"));
    assert_eq!(ran.len(), 1);
}
