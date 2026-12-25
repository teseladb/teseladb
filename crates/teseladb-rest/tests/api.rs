//! The requests of the HTTP port from their route to their answer (036 FR-013), against an executor that keeps what it is
//! asked and gives what the test queues.

use std::collections::VecDeque;

use teseladb_bson::{Document, Value, extjson};
use teseladb_columns::array::Array;
use teseladb_columns::ipc::{END_OF_STREAM, StreamItem, StreamReader};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_rest::api::{Answer, Executor, handle};
use teseladb_rest::cursors::{cursor_id, node_of, parse_id, public_id};
use teseladb_rest::error::{
    CURSOR_NOT_FOUND, CommandError, INTERRUPTED, MAX_TIME_MS_EXPIRED, UNAUTHORIZED,
};
use teseladb_rest::media::{ARROW_STREAM, BSON};
use teseladb_rest::sql::DEFAULT_DATABASE;
use teseladb_rest::statement::{Ask, Batch, Column, Wrong, no_cursor};

const NODE: u64 = 3;

const INT4: u32 = 23;
const TEXT: u32 = 25;

/// What the executor was asked.
#[derive(Debug, PartialEq, Eq)]
enum Did {
    Run(String, Ask),
    Next(i64, usize),
    Kill(i64),
    Forward(u64),
}

#[derive(Default)]
struct Fake {
    did: Vec<Did>,
    gives: VecDeque<Result<Batch, CommandError>>,
}

impl Fake {
    fn giving(gives: impl IntoIterator<Item = Result<Batch, CommandError>>) -> Fake {
        Fake { did: Vec::new(), gives: gives.into_iter().collect() }
    }

    fn give(&mut self) -> Result<Batch, CommandError> {
        self.gives.pop_front().expect("nothing more is asked")
    }
}

impl Executor for Fake {
    fn run(&mut self, database: &str, ask: Ask) -> Result<Batch, CommandError> {
        self.did.push(Did::Run(database.to_owned(), ask));
        self.give()
    }
    fn next(&mut self, id: i64, rows: usize) -> Result<Batch, CommandError> {
        self.did.push(Did::Next(id, rows));
        self.give()
    }
    fn kill(&mut self, id: i64) -> Result<(), CommandError> {
        self.did.push(Did::Kill(id));
        if id == cursor() { Ok(()) } else { Err(no_cursor(id)) }
    }
    fn node(&self) -> u64 {
        NODE
    }
    fn forward(&mut self, node: u64, _: &Request) -> Option<Response> {
        self.did.push(Did::Forward(node));
        (node == 4).then(|| Response { status: 299, headers: Vec::new(), body: Vec::new() })
    }
}

fn cursor() -> i64 {
    cursor_id(NODE, 42)
}

/// Rows of a number and a text.
fn batch(rows: &[(&str, &str)], cursor: i64) -> Batch {
    let column = |name: &str, kind, type_name: &str| Column {
        name: name.to_owned(),
        kind,
        type_name: type_name.to_owned(),
    };
    let text = |t: &str| Some(t.as_bytes().to_vec());
    Batch {
        columns: vec![column("n", INT4, "integer"), column("n", TEXT, "text")],
        rows: rows.iter().map(|(n, t)| vec![text(n), text(t)]).collect(),
        cursor,
    }
}

fn whole(req: &Request, f: &mut Fake) -> Response {
    match handle(req, f) {
        Answer::Whole(r) => r,
        Answer::Rows(..) => panic!("a stream"),
    }
}

fn post(f: &mut Fake, body: &str) -> Response {
    whole(&Request::new("POST", "/v1/sql").body(body.as_bytes().to_vec()), f)
}

fn get(f: &mut Fake, method: &str, target: &str) -> Response {
    whole(&Request::new(method, target), f)
}

fn json(r: &Response) -> Document {
    extjson::parse(std::str::from_utf8(&r.body).expect("UTF-8")).expect("a JSON body")
}

fn doc(text: &str) -> Document {
    extjson::parse(text).expect("Extended JSON")
}

fn header<'a>(r: &'a Response, name: &str) -> Option<&'a str> {
    r.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn code(r: &Response) -> (u16, Option<Value>) {
    (r.status, json(r).remove("code"))
}

#[test]
fn a_body_becomes_a_statement_in_its_database() {
    let mut f = Fake::giving([Ok(batch(&[], 0)), Ok(batch(&[], 0))]);
    post(
        &mut f,
        r#"{"sql":"select $1","parameters":[100,null],"database":"app","batchSize":2,"maxTimeMS":7}"#,
    );
    post(&mut f, r#"{"sql":"select 1","batchSize":0.0,"maxTimeMS":0}"#);
    let first = Ask {
        text: "select $1".into(),
        values: vec![Some("100".into()), None],
        batch: 2,
        limit: Some(7),
        read_only: false,
    };
    let second = Ask { text: "select 1".into(), ..Ask::default() };
    assert_eq!(f.did, [Did::Run("app".into(), first), Did::Run(DEFAULT_DATABASE.into(), second)]);
}

#[test]
fn a_wrong_body_is_refused_before_anything_runs() {
    let mut f = Fake::default();
    for (body, expected) in [
        ("", 9),
        ("{}", 9),
        ("{no json", 2),
        ("[1]", 2),
        (r#"{"sql":1}"#, 14),
        (r#"{"sql":"s","parameters":{"a":1}}"#, 14),
        (r#"{"sql":"s","parameters":[{"$minKey":1}]}"#, 2),
        (r#"{"sql":"s","database":""}"#, 2),
        (r#"{"sql":"s","database":7}"#, 2),
        (r#"{"sql":"s","batchSize":-1}"#, 2),
        (r#"{"sql":"s","batchSize":1.5}"#, 2),
        (r#"{"sql":"s","batchSize":"2"}"#, 2),
        (r#"{"sql":"s","batchSize":{"$numberDouble":"Infinity"}}"#, 2),
        (r#"{"sql":"s","maxTimeMS":"soon"}"#, 2),
        (r#"{"sql":"s","readConcern":{"level":"majority"}}"#, 2),
        (r#"{"sql":"s","readPreference":{"mode":"secondary"}}"#, 2),
        (r#"{"sql":"s","lsid":{"id":1}}"#, 2),
    ] {
        let r = post(&mut f, body);
        assert_eq!(code(&r), (400, Some(Value::Int32(expected))), "{body}");
        assert_eq!(header(&r, "Content-Type"), Some("application/problem+json"), "{body}");
    }
    assert!(f.did.is_empty());
}

#[test]
fn the_first_rows_come_with_their_columns_and_the_cursor() {
    let mut f = Fake::giving([Ok(batch(&[("7", "a"), ("8", "b")], cursor()))]);
    let r = post(&mut f, r#"{"sql":"s"}"#);
    assert_eq!((r.status, header(&r, "Content-Type")), (200, Some("application/json")));
    let expected = format!(
        r#"{{"columns":[{{"name":"n","type":"integer"}},{{"name":"n_2","type":"text"}}],
            "rows":[[7,"a"],[8,"b"]],"cursor":"{NODE}.{}"}}"#,
        cursor()
    );
    assert_eq!(json(&r), doc(&expected));

    let mut f = Fake::giving([Ok(batch(&[("7", "a")], 0))]);
    let r = post(&mut f, r#"{"sql":"s"}"#);
    assert_eq!(json(&r).get("cursor"), Some(&Value::Null));
}

#[test]
fn a_cursor_is_read_and_closed_by_its_routes() {
    let id = cursor();
    let target = format!("/v1/cursors/{NODE}.{id}");
    let mut f = Fake::giving([Ok(batch(&[("7", "a")], id)), Ok(batch(&[], 0)), Ok(batch(&[], 0))]);
    let r = get(&mut f, "GET", &format!("{target}?batchSize=1"));
    assert_eq!(r.status, 200);
    assert_eq!(json(&r), doc(&format!(r#"{{"rows":[[7,"a"]],"cursor":"{NODE}.{id}"}}"#)));
    let over = doc(r#"{"rows":[],"cursor":null}"#);
    assert_eq!(json(&get(&mut f, "GET", &target)), over);
    assert_eq!(json(&get(&mut f, "GET", &format!("{target}?batchSize=0"))), over);
    let r = get(&mut f, "DELETE", &target);
    assert_eq!((r.status, json(&r)), (200, doc(r#"{"cursor":null}"#)));
    let next = |rows| Did::Next(id, rows);
    assert_eq!(f.did, [next(1), next(1_000), next(1_000), Did::Kill(id)]);
}

#[test]
fn a_cursor_that_is_not_there_is_a_404_and_a_wrong_parameter_a_400() {
    let id = cursor();
    let mut f = Fake::giving([Err(no_cursor(id))]);
    let gone = Some(Value::Int32(CURSOR_NOT_FOUND.code));
    assert_eq!(code(&get(&mut f, "GET", &format!("/v1/cursors/{NODE}.{id}"))), (404, gone.clone()));
    let other = cursor_id(NODE, 43);
    let r = get(&mut f, "DELETE", &format!("/v1/cursors/{NODE}.{other}"));
    assert_eq!(code(&r), (404, gone.clone()));
    f.did.clear();
    for wrong in ["7", "x.y", "3.0", &format!("4.{id}")] {
        assert_eq!(code(&get(&mut f, "GET", &format!("/v1/cursors/{wrong}"))), (404, gone.clone()));
    }
    for wrong in ["batchSize=-1", "batchSize=x", "batchSize", "maxTimeMS=1", "batchSize=%zz"] {
        let r = get(&mut f, "GET", &format!("/v1/cursors/{NODE}.{id}?{wrong}"));
        assert_eq!(code(&r), (400, Some(Value::Int32(2))), "{wrong}");
    }
    assert!(f.did.is_empty());
}

#[test]
fn a_cursor_of_another_node_is_read_there() {
    let mut f = Fake::default();
    let of = |node| format!("/v1/cursors/{node}.{}", cursor_id(node, 42));
    assert_eq!(get(&mut f, "GET", &of(4)).status, 299);
    assert_eq!(get(&mut f, "DELETE", &of(4)).status, 299);
    assert_eq!(get(&mut f, "GET", &of(5)).status, 404, "it does not answer");
    assert_eq!(f.did, [Did::Forward(4), Did::Forward(4), Did::Forward(5)]);
}

#[test]
fn the_id_of_a_cursor_says_its_node() {
    for (node, random) in [(1, 0), (3, u64::MAX), (1_023, 7)] {
        let id = cursor_id(node, random);
        assert_eq!(node_of(id), node);
        let public = public_id(id).expect("a cursor");
        assert_eq!(parse_id(&public), Ok((node, id)));
    }
    assert_eq!(public_id(0), None);
}

#[test]
fn an_error_is_a_problem_with_its_sqlstate() {
    let wrong = |state, message| {
        Err(CommandError::from(Wrong { state, message, position: Some(8), ..Wrong::default() }))
    };
    let mut f = Fake::giving([
        wrong("42601", "syntax error"),
        wrong("42P01", "no table"),
        wrong("42501", "permission denied"),
        wrong("57014", "too long"),
        wrong("57P03", "the node starts"),
    ]);
    let r = post(&mut f, r#"{"sql":"s"}"#);
    let expected = r#"{"type":"urn:teseladb:error:FailedToParse","title":"FailedToParse","status":400,"code":9,
        "codeName":"FailedToParse","errmsg":"syntax error","sqlState":"42601","position":8}"#;
    assert_eq!((r.status, json(&r)), (400, doc(expected)));
    assert_eq!(header(&r, "Content-Type"), Some("application/problem+json"));
    for status in [404, 403, 504, 503] {
        assert_eq!(post(&mut f, r#"{"sql":"s"}"#).status, status);
    }
}

#[test]
fn routes_and_media_types_that_are_not_there() {
    let mut f = Fake::default();
    for target in ["/v1", "/v1/", "/v1/sqls", "/v2/sql", "/v1/cursors/", "/v1/cursors/1/2", "/"] {
        assert_eq!(get(&mut f, "GET", target).status, 404, "{target}");
    }
    for old in ["/v1/databases", "/v1/apiKeys", "/v1/transactions", "/v1/embeddings"] {
        assert_eq!(get(&mut f, "POST", old).status, 404, "{old}");
    }
    let r = get(&mut f, "GET", "/v1/sql");
    assert_eq!((r.status, header(&r, "Allow")), (405, Some("POST")));
    let r = get(&mut f, "PUT", "/v1/cursors/1.2");
    assert_eq!((r.status, header(&r, "Allow")), (405, Some("GET, DELETE")));
    let sql = |name: &str, value: &str| {
        let body = br#"{"sql":"s"}"#.to_vec();
        Request::new("POST", "/v1/sql").header(name, value).body(body)
    };
    assert_eq!(whole(&sql("Content-Type", "text/csv"), &mut f).status, 415);
    assert_eq!(whole(&sql("Accept", "text/csv"), &mut f).status, 406);
    let arrow = Request::new("GET", "/v1/cursors/1.2").header("Accept", ARROW_STREAM);
    assert_eq!(whole(&arrow, &mut f).status, 406, "only the rows of a statement go in Arrow");
    assert!(f.did.is_empty());
    assert_eq!(get(&mut f, "HEAD", "/v1/openapi.json").status, 200);
}

#[test]
fn an_answer_and_a_problem_go_in_bson() {
    let mut f =
        Fake::giving([Ok(batch(&[("7", "a")], 0)), Err(CommandError::new(UNAUTHORIZED, "no"))]);
    let body = Document::new().with("sql", "s").to_bytes().expect("BSON");
    let req = Request::new("POST", "/v1/sql")
        .header("Content-Type", BSON)
        .header("Accept", BSON)
        .body(body);
    for status in [200, 403] {
        let r = whole(&req, &mut f);
        assert_eq!((r.status, header(&r, "Content-Type")), (status, Some(BSON)));
        let read = teseladb_bson::RawDoc::from_bytes(&r.body).map(Document::from).expect("BSON");
        assert_eq!(read.get("rows").is_some(), status == 200);
    }
}

fn in_arrow(f: &mut Fake, body: &str) -> Answer {
    let req = Request::new("POST", "/v1/sql")
        .header("Accept", &format!("application/json;q=0.5, {ARROW_STREAM}"))
        .body(body.as_bytes().to_vec());
    handle(&req, f)
}

/// The pieces of a stream, and the error that cut it.
fn pieces(answer: Answer, f: &mut Fake) -> (Vec<Vec<u8>>, Option<CommandError>) {
    let Answer::Rows(head, mut rows) = answer else { panic!("no stream") };
    assert_eq!(head.status, 200);
    assert_eq!(header(&head, "Content-Type"), Some(ARROW_STREAM));
    assert_eq!(header(&head, "Cache-Control"), Some("no-store"));
    let mut out = Vec::new();
    loop {
        match rows.next(f) {
            Ok(Some(piece)) => out.push(piece),
            Ok(None) => return (out, None),
            Err(e) => {
                assert_eq!(rows.next(f), Ok(None), "nothing goes after an error");
                return (out, Some(e));
            }
        }
    }
}

/// The rows of each batch of a stream, and whether it ended.
fn read(pieces: &[Vec<u8>]) -> (Vec<usize>, bool) {
    let mut reader = StreamReader::default();
    pieces.iter().for_each(|piece| reader.push(piece));
    let (mut rows, mut ended) = (Vec::new(), false);
    while let Some(item) = reader.next_item().expect("a valid stream") {
        match item {
            StreamItem::Schema(schema) => {
                let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
                assert_eq!(names, ["n", "n_2"]);
            }
            StreamItem::Batch(b) => {
                assert_eq!(b.column(0).null_count(), 0);
                rows.push(b.num_rows());
            }
            StreamItem::End => {
                ended = true;
                break;
            }
        }
    }
    (rows, ended)
}

#[test]
fn rows_in_arrow_go_as_they_are_read() {
    let id = cursor();
    let mut f = Fake::giving([
        Ok(batch(&[("1", "a"), ("2", "b")], id)),
        Ok(batch(&[], id)),
        Ok(batch(&[("3", "c")], 0)),
    ]);
    let answer = in_arrow(&mut f, r#"{"sql":"s","batchSize":2}"#);
    assert_eq!(f.did.len(), 1, "the other rows wait for their client");
    let (out, cut) = pieces(answer, &mut f);
    assert_eq!((out.len(), cut), (3, None));
    assert_eq!(out.last().map(Vec::as_slice), Some(&END_OF_STREAM[..]));
    assert_eq!(read(&out), (vec![2, 1], true));
    let ask = Ask { text: "s".into(), batch: 4_096, ..Ask::default() };
    let next = || Did::Next(id, 4_096);
    assert_eq!(f.did, [Did::Run(DEFAULT_DATABASE.into(), ask), next(), next()]);
}

#[test]
fn rows_in_arrow_go_from_thread_to_thread() {
    fn goes<T: Send>() {}
    goes::<teseladb_rest::sql::ArrowRows>();
}

#[test]
fn no_rows_in_arrow_are_the_schema_and_the_marker() {
    let mut f = Fake::giving([Ok(batch(&[], 0))]);
    let answer = in_arrow(&mut f, r#"{"sql":"s"}"#);
    let (out, cut) = pieces(answer, &mut f);
    assert_eq!((read(&out), cut), ((Vec::new(), true), None));
}

#[test]
fn an_error_halfway_cuts_the_stream_without_its_marker() {
    let id = cursor();
    let error = CommandError::new(INTERRUPTED, "stopped");
    let mut f = Fake::giving([Ok(batch(&[("1", "a")], id)), Err(error.clone())]);
    let answer = in_arrow(&mut f, r#"{"sql":"s"}"#);
    let (out, cut) = pieces(answer, &mut f);
    assert_eq!((read(&out), cut), ((vec![1], false), Some(error)));
}

#[test]
fn an_error_before_the_first_rows_is_a_problem() {
    let mut f = Fake::giving([Err(CommandError::new(MAX_TIME_MS_EXPIRED, "too long"))]);
    let Answer::Whole(r) = in_arrow(&mut f, r#"{"sql":"s"}"#) else { panic!("a stream") };
    assert_eq!((r.status, header(&r, "Content-Type")), (504, Some("application/problem+json")));
    let answer = in_arrow(&mut f, r#"{"sql":1}"#);
    assert_eq!(answer.status(), 400);
    assert_eq!(f.did.len(), 1);
}

#[test]
fn a_client_that_leaves_a_stream_leaves_its_cursor() {
    let id = cursor();
    let mut f = Fake::giving([Ok(batch(&[("1", "a")], id))]);
    let Answer::Rows(_, mut rows) = in_arrow(&mut f, r#"{"sql":"s"}"#) else { panic!("no stream") };
    rows.leave(&mut f);
    rows.leave(&mut f);
    assert_eq!(rows.next(&mut f), Ok(None));
    assert_eq!(f.did[1..], [Did::Kill(id)]);
}
