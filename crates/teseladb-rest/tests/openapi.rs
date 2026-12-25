//! The OpenAPI document against the route table (019 T014, FR-014): every route of the table is
//! an operation of the document and the document has no other.

use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_json::{Value, parse};
use teseladb_rest::api::{Answer, Executor, handle};
use teseladb_rest::error::CommandError;
use teseladb_rest::media::ARROW_STREAM;
use teseladb_rest::openapi::{OPENAPI_VERSION, document, operation_id};
use teseladb_rest::routes::{BASE, Op, ROUTES};
use teseladb_rest::sql::BODY_FIELDS;
use teseladb_rest::statement::{Ask, Batch};

fn doc() -> Value {
    parse(document().as_bytes()).expect("the document is JSON")
}

#[test]
fn document_and_table_agree() {
    let d = doc();
    assert_eq!(d.get("openapi").and_then(Value::as_str), Some(OPENAPI_VERSION));
    let servers = d.get("servers").and_then(Value::as_array).unwrap();
    assert_eq!(servers[0].get("url").and_then(Value::as_str), Some(BASE));
    let paths = d.get("paths").and_then(Value::as_object).unwrap();
    let mut in_doc = Vec::new();
    for (path, ops) in paths.iter() {
        for (method, op) in ops.as_object().unwrap().iter() {
            in_doc.push((method.to_ascii_uppercase(), path.to_owned()));
            let route = ROUTES
                .iter()
                .find(|r| r.method.eq_ignore_ascii_case(method) && r.path == path)
                .unwrap_or_else(|| panic!("{method} {path} is in the document, not in the table"));
            assert_eq!(
                op.get("operationId").and_then(Value::as_str),
                Some(operation_id(route).as_str())
            );
            assert_eq!(op.get("requestBody").is_some(), route.body, "{method} {path}");
            let params = op.get("parameters").and_then(Value::as_array).map_or(0, <[Value]>::len);
            let in_query = usize::from(route.op == Op::NextRows);
            assert_eq!(params, path.matches('{').count() + in_query, "{method} {path}");
        }
    }
    let in_table: Vec<(String, String)> =
        ROUTES.iter().map(|r| (r.method.to_owned(), r.path.to_owned())).collect();
    let mut a = in_doc.clone();
    let mut b = in_table;
    a.sort();
    b.sort();
    assert_eq!(a, b);
    let mut ids: Vec<String> = ROUTES.iter().map(operation_id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), ROUTES.len(), "operationIds are unique");
}

#[test]
fn served_at_its_route() {
    struct Nothing;
    impl Executor for Nothing {
        fn run(&mut self, _: &str, _: Ask) -> Result<Batch, CommandError> {
            unreachable!()
        }
        fn next(&mut self, _: i64, _: usize) -> Result<Batch, CommandError> {
            unreachable!()
        }
        fn kill(&mut self, _: i64) -> Result<(), CommandError> {
            unreachable!()
        }
        fn node(&self) -> u64 {
            1
        }
        fn forward(&mut self, _: u64, _: &Request) -> Option<Response> {
            None
        }
    }
    let Answer::Whole(r) = handle(&Request::new("GET", "/v1/openapi.json"), &mut Nothing) else {
        panic!("a stream")
    };
    assert_eq!(r.status, 200);
    assert_eq!(r.body, document().into_bytes());
}

#[test]
fn the_statement_has_its_body_and_both_answers() {
    let d = doc();
    let at = |keys: &[&str]| {
        keys.iter().try_fold(&d, |v, k| v.get(k)).unwrap_or_else(|| panic!("{keys:?}"))
    };
    let post = ["paths", "/sql", "post"];
    let body = ["requestBody", "content", "application/json", "schema", "properties"];
    let mut names: Vec<&str> =
        at(&[&post[..], &body].concat()).as_object().unwrap().iter().map(|(k, _)| k).collect();
    let mut expected = BODY_FIELDS;
    names.sort_unstable();
    expected.sort_unstable();
    assert_eq!(names, expected);
    let answers = at(&[&post[..], &["responses", "200", "content"]].concat());
    assert!(answers.get(ARROW_STREAM).is_some() && answers.get("application/json").is_some());
}
