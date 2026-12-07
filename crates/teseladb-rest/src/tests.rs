//! 026 T354 (FR-099, `contracts/rest-embeddings.md`): `POST /v1/embeddings` from the request to the answer against an
//! executor that records what it was asked and answers with what the test queues: one text and several, the modes and
//! the encodings, the requests the route refuses itself, each error of the node with its status, and the route in the
//! table and in the OpenAPI document.

use teseladb_bson::{Document, Value, extjson};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_wire::error::{
    BAD_VALUE, CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_KIND_MISMATCH,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, EMBEDDING_PROVIDER_UNAVAILABLE,
    EMBEDDING_QUOTA_EXCEEDED, UNAUTHORIZED,
};

use crate::api::{Executor, handle};
use crate::embeddings::{
    Embedded, EmbeddingsAsk, InputType, MAX_INPUT_BYTES, MAX_TEXTS, RETRY_AFTER_SECONDS,
};

const MODEL: &str = "acme/static-small";
const PATH: &str = "/v1/embeddings";

/// Records each ask and answers with `answer`.
struct Fake {
    asked: Vec<EmbeddingsAsk>,
    answer: Result<Embedded, CommandError>,
}

impl Fake {
    fn answering(answer: Result<Embedded, CommandError>) -> Fake {
        Fake { asked: Vec::new(), answer }
    }

    /// One vector `[i, -i]` for text `i`, two tokens each.
    fn vectors(n: usize) -> Fake {
        let vectors = (0..n).map(|i| vec![i as f32, -(i as f32)]).collect();
        Fake::answering(Ok(Embedded { vectors, tokens: 2 * n as u64 }))
    }
}

impl Executor for Fake {
    fn run(&mut self, _db: &str, _command: Document) -> Document {
        panic!("the route runs no command")
    }
    fn node(&self) -> u64 {
        1
    }
    fn cursor_ns(&mut self, _id: i64) -> Option<String> {
        None
    }
    fn object_id(&mut self) -> [u8; 12] {
        [0; 12]
    }
    fn forward(&mut self, _node: u64, _request: &Request) -> Option<Response> {
        None
    }
    fn random(&mut self, out: &mut [u8]) {
        out.fill(0);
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
    fn embeddings(&mut self, ask: &EmbeddingsAsk) -> Result<Embedded, CommandError> {
        self.asked.push(ask.clone());
        self.answer.clone()
    }
}

fn post(f: &mut Fake, body: &str) -> Response {
    let req = Request::new("POST", PATH)
        .header("Content-Type", "application/json")
        .body(body.as_bytes().to_vec());
    handle(&req, f)
}

fn json(r: &Response) -> Document {
    extjson::parse(std::str::from_utf8(&r.body).unwrap()).unwrap()
}

fn header<'a>(r: &'a Response, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn data(d: &Document) -> Vec<Document> {
    match d.get("data") {
        Some(Value::Array(items)) => {
            items.iter().map(|v| v.as_document().cloned().expect("an embedding object")).collect()
        }
        other => panic!("data: {other:?} in {d:?}"),
    }
}

fn floats(v: Option<&Value>) -> Vec<f64> {
    match v {
        Some(Value::Array(xs)) => xs
            .iter()
            .map(|x| match x {
                Value::Double(f) => *f,
                Value::Int32(n) => f64::from(*n),
                Value::Int64(n) => *n as f64,
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("embedding: {other:?}"),
    }
}

#[test]
fn one_text_is_one_embedding_in_the_shape_of_the_contract() {
    let mut f = Fake::vectors(1);
    let r = post(&mut f, &format!(r#"{{"model":"{MODEL}","input":"gato negro"}}"#));
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(header(&r, "Content-Type"), Some("application/json"));
    let d = json(&r);
    assert_eq!(d.get("object"), Some(&Value::from("list")));
    assert_eq!(d.get("model"), Some(&Value::from(MODEL)));
    let items = data(&d);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].get("object"), Some(&Value::from("embedding")));
    assert_eq!(items[0].get("index"), Some(&Value::Int32(0)));
    assert_eq!(floats(items[0].get("embedding")), [0.0, -0.0]);
    let usage = d.get("usage").and_then(Value::as_document).expect("usage");
    assert_eq!(usage.get("prompt_tokens"), Some(&Value::Int32(2)));
    assert_eq!(usage.get("total_tokens"), Some(&Value::Int32(2)));
    // The node is asked for the text in the document mode, the default, in the model's own dimensions.
    let ask = &f.asked[0];
    assert_eq!(ask.model, MODEL);
    assert_eq!(ask.texts, ["gato negro"]);
    assert_eq!(ask.input_type, InputType::Document);
    assert_eq!(ask.dimensions, None);
}

#[test]
fn several_texts_come_back_in_their_order_with_the_mode_and_dimensions_asked() {
    let mut f = Fake::vectors(3);
    let body = format!(
        r#"{{"model":"{MODEL}","input":["a","b","c"],"input_type":"query","dimensions":2,"encoding_format":"float"}}"#
    );
    let r = post(&mut f, &body);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let items = data(&json(&r));
    let order: Vec<Option<&Value>> = items.iter().map(|d| d.get("index")).collect();
    assert_eq!(order, [Some(&Value::Int32(0)), Some(&Value::Int32(1)), Some(&Value::Int32(2))]);
    assert_eq!(floats(items[2].get("embedding")), [2.0, -2.0]);
    let ask = &f.asked[0];
    assert_eq!(ask.texts, ["a", "b", "c"]);
    assert_eq!(ask.input_type, InputType::Query);
    assert_eq!(ask.dimensions, Some(2));
}

#[test]
fn base64_gives_the_little_endian_floats_of_each_vector() {
    let mut f = Fake::answering(Ok(Embedded { vectors: vec![vec![1.0, -0.5]], tokens: 1 }));
    let body = format!(r#"{{"model":"{MODEL}","input":["x"],"encoding_format":"base64"}}"#);
    let r = post(&mut f, &body);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let items = data(&json(&r));
    let bytes: Vec<u8> = [1.0f32, -0.5].iter().flat_map(|x| x.to_le_bytes()).collect();
    let want = teseladb_bson::extjson::base64::encode(&bytes);
    assert_eq!(items[0].get("embedding"), Some(&Value::from(want.as_str())));
}

#[test]
fn a_request_the_contract_refuses_is_a_bad_request_and_reaches_no_model() {
    let bad = [
        r#"{"input":"x"}"#.to_owned(),
        format!(r#"{{"model":"{MODEL}"}}"#),
        format!(r#"{{"model":"{MODEL}","input":7}}"#),
        format!(r#"{{"model":"{MODEL}","input":["x",7]}}"#),
        format!(r#"{{"model":"{MODEL}","input":[]}}"#),
        format!(r#"{{"model":"{MODEL}","input":"x","input_type":"passage"}}"#),
        format!(r#"{{"model":"{MODEL}","input":"x","encoding_format":"int8"}}"#),
        format!(r#"{{"model":"{MODEL}","input":"x","dimensions":0}}"#),
        format!(r#"{{"model":"{MODEL}","input":"x","dimensions":"2"}}"#),
        r#"{"model":"","input":"x"}"#.to_owned(),
    ];
    for body in bad {
        let mut f = Fake::vectors(1);
        let r = post(&mut f, &body);
        assert_eq!(r.status, 400, "{body}: {}", String::from_utf8_lossy(&r.body));
        assert_eq!(header(&r, "Content-Type"), Some(crate::problem::PROBLEM_JSON), "{body}");
        assert!(f.asked.is_empty(), "{body}");
    }
}

#[test]
fn too_many_texts_or_too_many_bytes_are_too_large() {
    let many: Vec<String> = (0..=MAX_TEXTS).map(|i| format!("\"t{i}\"")).collect();
    let mut f = Fake::vectors(1);
    let r = post(&mut f, &format!(r#"{{"model":"{MODEL}","input":[{}]}}"#, many.join(",")));
    assert_eq!(r.status, 413);
    let long = "a".repeat(MAX_INPUT_BYTES / 2 + 1);
    let r = post(&mut f, &format!(r#"{{"model":"{MODEL}","input":["{long}","{long}"]}}"#));
    assert_eq!(r.status, 413);
    assert!(f.asked.is_empty());
    // The limits themselves pass.
    let mut f = Fake::vectors(MAX_TEXTS);
    let many: Vec<String> = (0..MAX_TEXTS).map(|i| format!("\"t{i}\"")).collect();
    let r = post(&mut f, &format!(r#"{{"model":"{MODEL}","input":[{}]}}"#, many.join(",")));
    assert_eq!(r.status, 200);
}

#[test]
fn each_error_of_the_node_answers_its_status() {
    let cases = [
        (
            CommandError::new(
                EMBEDDING_MODEL_NOT_FOUND,
                format!("embedding model not found: {MODEL}"),
            ),
            404,
        ),
        (CommandError::new(EMBEDDING_MODEL_NOT_READY, "not ready"), 404),
        (CommandError::new(EMBEDDING_MODEL_KIND_MISMATCH, "a cross encoder"), 400),
        (CommandError::new(BAD_VALUE, "no dimension 3"), 400),
        (CommandError::new(UNAUTHORIZED, "not authorized to embed"), 403),
        (CommandError::new(EMBEDDING_PROVIDER_UNAVAILABLE, "down"), 503),
        (CommandError::new(EMBEDDING_INFERENCE_UNAVAILABLE, "no threads"), 503),
        (CommandError::new(EMBEDDING_QUOTA_EXCEEDED, "past embedTokensPerSecond"), 429),
    ];
    for (e, status) in cases {
        let mut f = Fake::answering(Err(e.clone()));
        let r = post(&mut f, &format!(r#"{{"model":"{MODEL}","input":"x"}}"#));
        assert_eq!(r.status, status, "{e:?}");
        let d = json(&r);
        assert_eq!(d.get("status"), Some(&Value::Int32(i32::from(status))), "{d:?}");
        assert_eq!(d.get("code"), Some(&Value::Int32(e.code.code)), "{d:?}");
        assert_eq!(d.get("errmsg"), Some(&Value::from(e.errmsg.as_str())), "{d:?}");
        let retry = header(&r, "Retry-After");
        match status {
            429 => assert_eq!(retry, Some(RETRY_AFTER_SECONDS.to_string().as_str())),
            _ => assert_eq!(retry, None),
        }
    }
}

#[test]
fn the_route_takes_post_only_and_is_in_the_openapi_document() {
    let mut f = Fake::vectors(1);
    let r = handle(&Request::new("GET", PATH), &mut f);
    assert_eq!(r.status, 405);
    assert_eq!(header(&r, "Allow"), Some("POST"));
    let doc = crate::openapi::document();
    assert!(extjson::parse(&doc).is_ok(), "the document is JSON");
    let at = doc.find("\"/embeddings\"").expect("the route in the document");
    let after = &doc[at..];
    assert!(after.contains("\"operationId\":\"postEmbeddings\""), "{after}");
    for field in
        ["\"model\"", "\"input\"", "\"input_type\"", "\"dimensions\"", "\"encoding_format\""]
    {
        assert!(after.contains(field), "{field} in the body's schema");
    }
    assert!(after.contains("\"x-teseladb-specification\":\"026\""));
}

/// An executor with only what every node gives: it neither embeds texts nor answers SQL in the Arrow stream.
struct Bare;

impl Executor for Bare {
    fn run(&mut self, _db: &str, _command: Document) -> Document {
        Document::new()
    }
    fn node(&self) -> u64 {
        1
    }
    fn cursor_ns(&mut self, _id: i64) -> Option<String> {
        None
    }
    fn object_id(&mut self) -> [u8; 12] {
        [0; 12]
    }
    fn forward(&mut self, _node: u64, _request: &Request) -> Option<Response> {
        None
    }
    fn random(&mut self, out: &mut [u8]) {
        out.fill(0);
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

#[test]
fn a_node_that_does_not_embed_or_stream_sql_says_so_with_its_code() {
    let ask = EmbeddingsAsk {
        model: MODEL.to_owned(),
        texts: vec!["hola".to_owned()],
        input_type: InputType::Document,
        dimensions: None,
    };
    let embed = Bare.embeddings(&ask).unwrap_err();
    assert_eq!(embed.code, teseladb_wire::error::COMMAND_NOT_SUPPORTED);
    assert!(embed.errmsg.contains("embed"), "{}", embed.errmsg);
    let sql = Bare.sql_batches("db", Document::new()).map(|_| ()).unwrap_err();
    assert_eq!(sql.code, teseladb_wire::error::COMMAND_NOT_SUPPORTED);
    assert!(sql.errmsg.contains("SQL"), "{}", sql.errmsg);
}
