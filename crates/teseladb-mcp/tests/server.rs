//! `/mcp` against a node whose answers the tests write (019 FR-019 to FR-026): the revisions with and without a session, the
//! tool, the untrusted block, the resources, the progress and the cancellation.

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common::{Asked, Fake, batch, refusal};
use teseladb_http::http1::Request;
use teseladb_http::server::Response;
use teseladb_json::{Object, Value, parse};
use teseladb_mcp::calls::Limits;
use teseladb_mcp::server::{Call, IDLE_MS, Options, SESSION_HEADER, Server};
use teseladb_mcp::tools::output_schema;

const OPTIONS: Options =
    Options { limits: Limits { max_rows: 2, max_bytes: 1 << 20, max_time_ms: 30_000 } };
/// The metadata of a request without a session.
const META: &str = r#""io.modelcontextprotocol/protocolVersion":"2026-07-28""#;
const SELECT: &str = r#""name":"sql","arguments":{"database":"db","sql":"select n, t from kept"}"#;

fn send_at(server: &Server, node: &mut Fake, req: &Request, now_ms: u64) -> Response {
    let mut n = 0u8;
    let mut random = || {
        n += 1;
        [n; 16]
    };
    let mut call = Call {
        exec: node,
        options: OPTIONS,
        now_ms,
        given_up: Arc::default(),
        random: &mut random,
        progress: Vec::new(),
        stream: None,
    };
    server.http(req, &mut call)
}

fn request(body: &str, session: Option<&str>) -> Request {
    let req = Request::new("POST", "/mcp").body(body.as_bytes().to_vec());
    match session {
        Some(sid) => req.header(SESSION_HEADER, sid),
        None => req,
    }
}

fn post(server: &Server, node: &mut Fake, body: &str, session: Option<&str>) -> (Response, Value) {
    let r = send_at(server, node, &request(body, session), 1_000);
    let v = parse(&r.body).unwrap_or(Value::Null);
    (r, v)
}

/// A request with an id.
fn ask(id: u32, method: &str, params: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{{{params}}}}}"#)
}

/// Opens a session of a revision.
fn open(server: &Server, node: &mut Fake, revision: &str) -> String {
    let init = ask(1, "initialize", &format!(r#""protocolVersion":"{revision}""#));
    let (r, v) = post(server, node, &init, None);
    assert_eq!(result(&v).get("protocolVersion").and_then(Value::as_str), Some(revision));
    r.headers.iter().find(|(k, _)| k == SESSION_HEADER).map(|(_, v)| v.clone()).unwrap()
}

fn result(v: &Value) -> &Object {
    v.get("result").and_then(Value::as_object).unwrap_or_else(|| panic!("{v:?}"))
}

fn error_code(v: &Value) -> Option<i64> {
    v.get("error")?.get("code")?.as_i64()
}

fn has_type(r: &Response, kind: &str) -> bool {
    r.headers.iter().any(|(k, v)| k == "Content-Type" && v == kind)
}

#[test]
fn a_session_lists_the_tool_and_calls_it() {
    let (server, mut node) = (Server::new(7), Fake::default());
    let sid = open(&server, &mut node, "2025-11-25");
    assert!(sid.starts_with("7."), "{sid}");
    let note = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
    assert_eq!(post(&server, &mut node, note, Some(&sid)).0.status, 202);

    let (_, v) = post(&server, &mut node, &ask(2, "tools/list", ""), Some(&sid));
    let tools = result(&v).get("tools").and_then(Value::as_array).unwrap();
    let names: Vec<_> =
        tools.iter().filter_map(|t| t.get("name").and_then(Value::as_str)).collect();
    assert_eq!(names, ["sql"]);
    let other = ask(3, "tools/call", r#""name":"find","arguments":{"database":"db"}"#);
    let (_, v) = post(&server, &mut node, &other, Some(&sid));
    assert_eq!(error_code(&v), Some(-32602));
    for arguments in ["[]", r#"{"database":"db"}"#] {
        let call = ask(3, "tools/call", &format!(r#""name":"sql","arguments":{arguments}"#));
        let (_, v) = post(&server, &mut node, &call, Some(&sid));
        assert_eq!(error_code(&v), Some(-32602), "{arguments}");
    }
    assert!(node.asked.is_empty(), "{:?}", node.asked);

    node.answers.push_back(Ok(batch(1..=2, 0)));
    let (_, v) = post(&server, &mut node, &ask(4, "tools/call", SELECT), Some(&sid));
    let r = result(&v);
    assert_eq!(r.get("isError"), Some(&Value::Bool(false)));
    let content = r.get("content").and_then(Value::as_array).unwrap();
    assert_eq!(content[0].get("text").and_then(Value::as_str), Some("Returning 2 rows."));
    let block = content[1].get("text").and_then(Value::as_str).unwrap();
    assert!(block.contains("<untrusted-user-data-") && block.contains(r#""t":"t1""#), "{block}");
    // The SDKs check the object against the schema.
    let structured = r.get("structuredContent").unwrap();
    assert_eq!(breaks(&output_schema(), structured, "sql"), Vec::<String>::new());

    // A statement that fails is a result with `isError`.
    node.answers.push_back(Err(refusal("permission denied for table kept")));
    let (_, v) = post(&server, &mut node, &ask(5, "tools/call", SELECT), Some(&sid));
    assert_eq!(result(&v).get("isError"), Some(&Value::Bool(true)));
    assert!(format!("{v:?}").contains("Error running sql: permission denied for table kept"));
    assert!(result(&v).get("structuredContent").is_none());
}

#[test]
fn a_session_is_of_its_node_and_ends() {
    let (server, mut node) = (Server::new(7), Fake::default());
    let sid = open(&server, &mut node, "2025-06-18");
    let ping = ask(6, "ping", "");
    assert_eq!(post(&server, &mut node, &ping, Some("7.zz")).0.status, 404);
    post(&server, &mut node, &ping, Some("8.zz"));
    assert_eq!(node.forwarded, [8]);
    assert_eq!(post(&server, &mut node, &ping, Some(&sid)).0.status, 200);
    let delete = Request::new("DELETE", "/mcp").header(SESSION_HEADER, &sid);
    assert_eq!(send_at(&server, &mut node, &delete, 2_000).status, 200);
    assert_eq!(post(&server, &mut node, &ping, Some(&sid)).0.status, 404);
    for method in ["GET", "DELETE"] {
        assert_eq!(send_at(&server, &mut node, &Request::new(method, "/mcp"), 0).status, 405);
    }
    // Nobody used it for an hour.
    let sid = open(&server, &mut node, "2025-06-18");
    let late = request(&ping, Some(&sid));
    assert_eq!(send_at(&server, &mut node, &late, 1_000 + IDLE_MS).status, 404);
}

#[test]
fn a_revision_without_sessions_says_its_version_in_each_request() {
    let (server, mut node) = (Server::new(7), Fake::default());
    let (_, v) = post(&server, &mut node, &ask(1, "server/discover", ""), None);
    assert!(result(&v).get("supportedVersions").is_some());
    let meta = format!(r#""_meta":{{{META}}}"#);
    let call = ask(2, "tools/call", &format!("{meta},{SELECT}"));
    let (_, v) = post(&server, &mut node, &call, None);
    let structured = result(&v).get("structuredContent").unwrap();
    assert_eq!(structured.get("count").and_then(Value::as_i64), Some(1));
    assert_eq!(result(&v).get("resultType").and_then(Value::as_str), Some("complete"));
    for method in ["tools/list", "resources/list", "resources/templates/list"] {
        let (_, v) = post(&server, &mut node, &ask(5, method, &meta), None);
        let r = result(&v);
        assert_eq!(r.get("resultType").and_then(Value::as_str), Some("complete"), "{method}");
        assert_eq!(r.get("ttlMs").and_then(Value::as_i64), Some(0), "{method}");
        assert_eq!(r.get("cacheScope").and_then(Value::as_str), Some("private"), "{method}");
    }
    assert_eq!(post(&server, &mut node, &ask(3, "nothing", &meta), None).0.status, 404);
    let (r, v) = post(&server, &mut node, &ask(4, "tools/list", ""), None);
    assert_eq!((r.status, v.get("error").is_some()), (400, true));
    assert_eq!(post(&server, &mut node, "{", None).0.status, 400);
}

/// The tool and the resources never change, so the server does not promise to tell when they do.
#[test]
fn the_capabilities_have_no_notifications() {
    let (server, mut node) = (Server::new(7), Fake::default());
    let (_, v) = post(&server, &mut node, &ask(1, "initialize", r#""protocolVersion":"x""#), None);
    let capabilities = result(&v).get("capabilities").cloned();
    let expected = parse(br#"{"tools":{},"resources":{}}"#).unwrap();
    assert_eq!(capabilities, Some(expected));
}

#[test]
fn a_batch_reads_the_options_in_force() {
    let (server, mut node) = (Server::new(7), Fake::default());
    let sid = open(&server, &mut node, "2025-03-26");
    let batch = [
        ask(3, "resources/list", ""),
        ask(4, "resources/templates/list", ""),
        ask(5, "resources/read", r#""uri":"config://config""#),
        ask(6, "resources/read", r#""uri":"teseladb://db/c/schema""#),
        ask(7, "resources/read", ""),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":"s1","method":"tools/list"}"#.to_owned(),
        r#"{"jsonrpc":"2.0","id":[1],"method":"x"}"#.to_owned(),
    ];
    let (_, v) = post(&server, &mut node, &format!("[{}]", batch.join(",")), Some(&sid));
    let replies = v.as_array().unwrap();
    assert_eq!(replies.len(), 7, "a notification has none");
    let listed = result(&replies[0]).get("resources").and_then(Value::as_array).unwrap();
    let uris: Vec<_> = listed.iter().filter_map(|r| r.get("uri").and_then(Value::as_str)).collect();
    assert_eq!(uris, ["config://config"]);
    let templates = result(&replies[1]).get("resourceTemplates").and_then(Value::as_array);
    assert_eq!(templates, Some(&[][..]));
    let contents = result(&replies[2]).get("contents").and_then(Value::as_array).unwrap();
    let expected =
        r#"{"maxRows":2,"maxBytes":1048576,"maxTimeMS":30000,"protocolVersion":"2025-03-26"}"#;
    assert_eq!(contents[0].get("text").and_then(Value::as_str), Some(expected));
    assert_eq!([error_code(&replies[3]), error_code(&replies[4])], [Some(-32602); 2]);
    assert_eq!(replies[5].get("id").and_then(Value::as_str), Some("s1"));
    assert!(replies[6].get("error").is_some());
    let notes = r#"[{"jsonrpc":"2.0","method":"notifications/initialized"}]"#;
    assert_eq!(post(&server, &mut node, notes, Some(&sid)).0.status, 202);
}

/// 019 FR-026: a call with a `progressToken` tells how many rows it has after each batch, in the stream that is open, or
/// before its result when its client accepts one.
#[test]
fn a_call_tells_its_progress() {
    let server = Server::new(7);
    let two = || Fake::with([Ok(batch(1..=1, 5)), Ok(batch(2..=2, 0))]);
    let body =
        ask(5, "tools/call", &format!(r#""_meta":{{{META},"progressToken":"p1"}},{SELECT}"#));
    let accepting = |kinds: &str| request(&body, None).header("Accept", kinds);
    let both = accepting("application/json, text/event-stream");
    let r = send_at(&server, &mut two(), &both, 0);
    assert!(r.status == 200 && has_type(&r, "text/event-stream"), "{r:?}");
    let events = teseladb_http::sse::Reader::default().feed(&r.body);
    assert_eq!(events.len(), 3, "{events:?}");
    for (event, n) in events.iter().zip(1..=2) {
        let note = format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/progress","params":{{"progressToken":"p1","progress":{n}}}}}"#
        );
        assert_eq!(event.data, note);
    }
    assert!(events[2].data.contains(r#""id":5"#));

    let mut sent = Vec::new();
    let mut send = |note: Value| sent.push(note);
    let mut random = || [1u8; 16];
    let mut call = Call {
        exec: &mut two(),
        options: OPTIONS,
        now_ms: 0,
        given_up: Arc::default(),
        random: &mut random,
        progress: Vec::new(),
        stream: Some(&mut send),
    };
    let r = server.http(&both, &mut call);
    assert!(call.progress.is_empty() && has_type(&r, "application/json"), "{r:?}");
    assert_eq!(sent.len(), 2, "{sent:?}");

    let r = send_at(&server, &mut two(), &accepting("application/json"), 0);
    assert!(has_type(&r, "application/json"), "{r:?}");
}

/// Sends `calls` in a session while a notification of the session `of` cancels the call `id`, and says of each statement
/// whether it was told to stop.
fn cancelled(server: &Arc<Server>, sid: &str, calls: &str, of: &str, id: &str) -> Vec<bool> {
    let given_up = Arc::<AtomicBool>::default();
    let seen = Rc::new(RefCell::new(Vec::new()));
    let cancel = format!(
        r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#
    );
    let act = {
        let (server, stop, seen, of) =
            (server.clone(), given_up.clone(), seen.clone(), of.to_owned());
        move || {
            if seen.borrow().is_empty() {
                let (r, _) = post(&server, &mut Fake::default(), &cancel, Some(&of));
                assert!([202, 404].contains(&r.status), "{r:?}");
            }
            seen.borrow_mut().push(stop.load(Ordering::Relaxed));
        }
    };
    let mut node = Fake { meanwhile: Some(Box::new(act)), ..Fake::default() };
    let mut random = || [1u8; 16];
    let mut call = Call {
        exec: &mut node,
        options: OPTIONS,
        now_ms: 1_000,
        given_up: given_up.clone(),
        random: &mut random,
        progress: Vec::new(),
        stream: None,
    };
    assert_eq!(server.http(&request(calls, Some(sid)), &mut call).status, 200);
    assert!(!given_up.load(Ordering::Relaxed), "it is over");
    let ran = node.asked.iter().filter(|a| matches!(a, Asked::Run(..))).count();
    assert_eq!(ran, seen.borrow().len());
    seen.take()
}

#[test]
fn a_notification_of_the_session_stops_its_call_and_no_other() {
    let server = Arc::new(Server::new(7));
    let mut node = Fake::default();
    let sid = open(&server, &mut node, "2025-03-26");
    let one = ask(5, "tools/call", SELECT);
    assert_eq!(cancelled(&server, &sid, &one, &sid, "5"), [true]);
    for (of, id) in [(sid.as_str(), "6"), (&sid, "\"5\""), (&sid, "null"), ("7.other", "5")] {
        assert_eq!(cancelled(&server, &sid, &one, of, id), [false], "{of} {id}");
    }
    let two = format!("[{one},{}]", ask(6, "tools/call", SELECT));
    assert_eq!(cancelled(&server, &sid, &two, &sid, "5"), [true, false]);
    // One that ended is no longer there.
    let late = r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}"#;
    assert_eq!(post(&server, &mut node, late, Some(&sid)).0.status, 202);
}

/// Every rule of `schema` that `v` breaks, at `path`: the subset of JSON Schema that
/// `outputSchema` uses (`type`, `enum`, `required`, `properties`, `additionalProperties: false`
/// and `items`), as the SDKs that validate results apply it.
fn breaks(schema: &Object, v: &Value, path: &str) -> Vec<String> {
    let mut found = Vec::new();
    let kind = match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    if let Some(t) = schema.get("type").and_then(Value::as_str)
        && t != kind
        && !(t == "integer" && v.as_i64().is_some())
    {
        found.push(format!("{path}: {kind}, not {t}"));
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(v)
    {
        found.push(format!("{path}: {v:?} is not one of {allowed:?}"));
    }
    if let Value::Object(o) = v {
        let props = schema.get("properties").and_then(Value::as_object);
        for r in schema.get("required").and_then(Value::as_array).unwrap_or_default() {
            let r = r.as_str().unwrap_or_default();
            if o.get(r).is_none() {
                found.push(format!("{path}: {r} is required"));
            }
        }
        for (k, x) in o.iter() {
            match props.and_then(|p| p.get(k)).and_then(Value::as_object) {
                Some(sub) => found.extend(breaks(sub, x, &format!("{path}/{k}"))),
                None if schema.get("additionalProperties") == Some(&Value::Bool(false)) => {
                    found.push(format!("{path}: {k} is not allowed"));
                }
                None => {}
            }
        }
    }
    if let (Value::Array(a), Some(items)) = (v, schema.get("items").and_then(Value::as_object)) {
        for (i, x) in a.iter().enumerate() {
            found.extend(breaks(items, x, &format!("{path}/{i}")));
        }
    }
    found
}
