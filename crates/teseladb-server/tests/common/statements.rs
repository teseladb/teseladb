//! A client of the statements of the HTTP port of a node: `POST /v1/sql`, its cursors and the `sql` tool of MCP.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use teseladb_bson::{Document, Value, extjson};
use teseladb_http::http1::{Limits, Request, Response, ResponseReader};
use teseladb_names::rel::PRODUCT_LOWER;

use crate::common::{until, until_in};

/// The password of the initial role.
pub const OWNER: &str = "of the owner";
pub const ROOT: Who<'static> = Who(PRODUCT_LOWER, OWNER);

/// Who sends a request.
#[derive(Clone, Copy)]
pub struct Who<'a>(pub &'a str, pub &'a str);

/// The statements of a node.
pub struct Statements {
    /// Its HTTP port.
    pub at: SocketAddr,
    /// Its number.
    pub node: u64,
}

pub fn with(who: Option<Who<'_>>, target: &str, body: &str) -> Request {
    let request = Request::new("POST", target)
        .header("Host", "h")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(body.as_bytes().to_vec());
    let Some(Who(role, password)) = who else { return request };
    let given = teseladb_x509::pem::base64_encode(format!("{role}:{password}").as_bytes());
    request.header("Authorization", &format!("Basic {given}"))
}

/// A text inside of one of JSON.
pub fn quoted(text: &str) -> String {
    teseladb_json::to_string(&teseladb_json::Value::String(text.into())).unwrap()
}

/// The body of a statement, with other fields as `, "name": value`.
pub fn body(text: &str, rest: &str) -> String {
    format!("{{\"sql\": {}{rest}}}", quoted(text))
}

impl Statements {
    pub fn open(&self, request: Request) -> TcpStream {
        let mut s = TcpStream::connect(self.at).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(120))).unwrap();
        s.write_all(&request.encode().unwrap()).unwrap();
        s
    }

    pub fn send(&self, request: Request) -> Response {
        let mut s = self.open(request);
        let mut reader = ResponseReader::new(Limits::default());
        let mut buf = [0u8; 65536];
        loop {
            let n = s.read(&mut buf).unwrap();
            assert!(n > 0, "closed before the answer");
            if let Some(r) = reader.feed(&buf[..n]).unwrap() {
                return r;
            }
        }
    }

    pub fn sql(&self, who: Who<'_>, text: &str, rest: &str) -> (u16, Document) {
        let r = self.send(with(Some(who), "/v1/sql", &body(text, rest)));
        (r.status, extjson::parse(std::str::from_utf8(&r.body).unwrap()).unwrap_or_default())
    }

    /// The rows of a statement that has to go well, as `value|value` each.
    pub fn rows(&self, who: Who<'_>, text: &str, rest: &str) -> Vec<String> {
        let (status, answer) = self.sql(who, text, rest);
        assert_eq!(status, 200, "{text}: {answer:?}");
        let Some(Value::Array(rows)) = answer.get("rows") else { panic!("{text}: {answer:?}") };
        let shown = |v: &Value| match v {
            Value::String(text) => text.clone(),
            Value::Int32(n) => n.to_string(),
            Value::Int64(n) => n.to_string(),
            Value::Boolean(on) => on.to_string(),
            other => format!("{other:?}"),
        };
        let row = |v: &Value| {
            let Value::Array(row) = v else { panic!("{text}: {v:?}") };
            row.iter().map(shown).collect::<Vec<_>>().join("|")
        };
        rows.iter().map(row).collect()
    }

    /// The status and the code of SQL of a statement that has to fail.
    pub fn fails(&self, who: Who<'_>, text: &str, rest: &str) -> (u16, String) {
        let (status, answer) = self.sql(who, text, rest);
        let Some(Value::String(state)) = answer.get("sqlState") else {
            panic!("{text}: {status} {answer:?}")
        };
        (status, state.clone())
    }

    pub fn call(&self, text: &str, rest: &str) -> String {
        let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}"#;
        let arguments = format!(r#"{{"database":"{PRODUCT_LOWER}","sql":{}{rest}}}"#, quoted(text));
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{{meta},"name":"sql","arguments":{arguments}}}}}"#
        )
    }

    /// What the tool answers: whether it is an error, and the whole answer as a text.
    pub fn tool(&self, who: Who<'_>, text: &str, rest: &str) -> (bool, String) {
        let r = self.send(with(Some(who), "/mcp", &self.call(text, rest)));
        let shown = String::from_utf8(r.body).unwrap();
        if r.status != 200 {
            return (true, format!("{} {shown}", r.status));
        }
        (shown.contains("\"isError\":true"), shown)
    }

    /// Waits until no other session runs a statement with some text.
    pub fn waits_end(&self, text: &str) {
        let look =
            "select count(*) from pg_stat_activity where query like $1 and pid <> pg_backend_pid()";
        let rest = format!(", \"parameters\": [\"%{text}%\"]");
        until("the statement to stop", || (self.rows(ROOT, look, &rest) == ["0"]).then_some(()));
    }

    pub fn waits_start(&self, text: &str) {
        let look = "select count(*) from pg_stat_activity where query like $1 and state = 'active' and pid <> pg_backend_pid()";
        let rest = format!(", \"parameters\": [\"%{text}%\"]");
        until("the statement to start", || (self.rows(ROOT, look, &rest) == ["1"]).then_some(()));
    }

    /// Waits for the cluster to be made, which happens after the ports are open.
    pub fn wait_made(&self) {
        wait_made(|| self.sql(ROOT, "select 1 as one", "").0);
    }

    /// What a request about a cursor gets.
    pub fn cursor(&self, who: Who<'_>, method: &str, id: &str) -> (u16, String) {
        let mut request = with(Some(who), &format!("/v1/cursors/{id}"), "");
        request.method = method.into();
        let r = self.send(request);
        (r.status, String::from_utf8(r.body).unwrap())
    }
}

/// Waits until a statement gets a 200, which is seconds in a machine that does nothing else.
pub fn wait_made(mut status: impl FnMut() -> u16) {
    until_in(Duration::from_secs(180), "the cluster", || {
        let status = status();
        assert!([200, 503].contains(&status), "{status}");
        (status == 200).then_some(())
    });
}
