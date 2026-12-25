//! The OpenAPI 3.1 document of `GET /v1/openapi.json` (FR-014), generated from
//! [`crate::routes::ROUTES`], the same table the server matches requests against.

use std::fmt::Write;

use crate::media::{ARROW_STREAM, BSON, CANONICAL_JSON, JSON};
use crate::problem::PROBLEM_JSON;
use crate::routes::{BASE, Op, ROUTES, Route};

/// The OpenAPI version of the document.
pub const OPENAPI_VERSION: &str = "3.1.0";

/// The body of `POST /v1/sql` (025 FR-073, the contract of the HTTP and Flight SQL ports).
const SQL_BODY: &str = "{\"type\":\"object\",\"required\":[\"sql\"],\"additionalProperties\":false,\
    \"properties\":{\"sql\":{\"type\":\"string\"},\"parameters\":{\"type\":\"array\"},\
    \"database\":{\"type\":\"string\",\"minLength\":1},\"batchSize\":{\"type\":\"integer\",\"minimum\":0},\
    \"maxTimeMS\":{\"type\":\"integer\",\"minimum\":0}}}";

/// The JSON reply of `POST /v1/sql`: the columns, the rows as arrays in their order and the cursor's public id.
const SQL_RESULT: &str = "{\"type\":\"object\",\"required\":[\"columns\",\"rows\",\"cursor\"],\
    \"properties\":{\"columns\":{\"type\":\"array\",\"items\":{\"type\":\"object\",\"required\":[\"name\",\"type\"],\
    \"properties\":{\"name\":{\"type\":\"string\"},\"type\":{\"type\":\"string\"}}}},\
    \"rows\":{\"type\":\"array\",\"items\":{\"type\":\"array\"}},\"cursor\":{\"type\":[\"string\",\"null\"]}}}";

/// The answer of `GET /v1/cursors/{id}`: the next rows and the id of the cursor of those left.
const NEXT_RESULT: &str = "{\"type\":\"object\",\"required\":[\"rows\",\"cursor\"],\
    \"properties\":{\"rows\":{\"type\":\"array\",\"items\":{\"type\":\"array\"}},\
    \"cursor\":{\"type\":[\"string\",\"null\"]}}}";

/// The answer of `DELETE /v1/cursors/{id}`: no cursor is left.
const CLOSED_RESULT: &str = "{\"type\":\"object\",\"required\":[\"cursor\"],\"properties\":{\"cursor\":{\"type\":\"null\"}}}";

/// The rows to read, in the query of `GET /v1/cursors/{id}`.
const BATCH_SIZE: &str = "{\"name\":\"batchSize\",\"in\":\"query\",\"required\":false,\
    \"schema\":{\"type\":\"integer\",\"minimum\":0}}";

/// The `operationId` of `route`: its method and path, unique in the table.
pub fn operation_id(route: &Route) -> String {
    let mut id = route.method.to_ascii_lowercase();
    for seg in route.path.split('/').filter(|s| !s.is_empty()) {
        let seg = seg.trim_start_matches('{').trim_end_matches('}');
        let mut chars = seg.chars().filter(char::is_ascii_alphanumeric);
        if let Some(first) = chars.next() {
            id.push(first.to_ascii_uppercase());
            id.extend(chars);
        }
    }
    id
}

/// The path parameters of a template.
fn parameters(path: &str) -> Vec<&str> {
    path.split('/').filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}'))).collect()
}

fn content(schema: &str) -> String {
    [JSON, CANONICAL_JSON, BSON]
        .iter()
        .map(|t| format!("\"{t}\":{{\"schema\":{schema}}}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn operation(route: &Route) -> String {
    let mut o =
        format!("\"operationId\":\"{}\",\"summary\":\"{}\"", operation_id(route), route.summary);
    let mut params: Vec<String> = parameters(route.path)
        .iter()
        .map(|p| format!("{{\"name\":\"{p}\",\"in\":\"path\",\"required\":true,\"schema\":{{\"type\":\"string\"}}}}"))
        .collect();
    if route.op == Op::NextRows {
        params.push(BATCH_SIZE.to_owned());
    }
    if !params.is_empty() {
        let _ = write!(o, ",\"parameters\":[{}]", params.join(","));
    }
    if route.body {
        let _ = write!(
            o,
            ",\"requestBody\":{{\"required\":true,\"content\":{{{}}}}}",
            content(SQL_BODY)
        );
    }
    let ok = match route.op {
        Op::Sql => format!(
            "{},\"{ARROW_STREAM}\":{{\"schema\":{{\"type\":\"string\",\"format\":\"binary\"}}}}",
            content(SQL_RESULT)
        ),
        Op::NextRows => content(NEXT_RESULT),
        Op::CloseCursor => content(CLOSED_RESULT),
        Op::OpenApi => format!("\"{JSON}\":{{\"schema\":{{\"type\":\"object\"}}}}"),
    };
    let _ = write!(
        o,
        ",\"responses\":{{\"200\":{{\"description\":\"The answer\",\"content\":{{{ok}}}}},\
         \"default\":{{\"description\":\"An error\",\"content\":{{\"{PROBLEM_JSON}\":{{\"schema\":{{\"$ref\":\"#/components/schemas/Problem\"}}}}}}}}}}"
    );
    format!("{{{o}}}")
}

/// The document.
pub fn document() -> String {
    let mut paths: Vec<(&str, Vec<&Route>)> = Vec::new();
    for route in ROUTES {
        match paths.iter_mut().find(|(p, _)| *p == route.path) {
            Some((_, rs)) => rs.push(route),
            None => paths.push((route.path, vec![route])),
        }
    }
    let paths: Vec<String> = paths
        .iter()
        .map(|(path, routes)| {
            let ops: Vec<String> = routes
                .iter()
                .map(|r| format!("\"{}\":{}", r.method.to_ascii_lowercase(), operation(r)))
                .collect();
            format!("\"{path}\":{{{}}}", ops.join(","))
        })
        .collect();
    let problem = "{\"type\":\"object\",\"required\":[\"type\",\"title\",\"status\"],\"properties\":{\
        \"type\":{\"type\":\"string\"},\"title\":{\"type\":\"string\"},\"status\":{\"type\":\"integer\"},\
        \"code\":{\"type\":\"integer\"},\"codeName\":{\"type\":\"string\"},\"errmsg\":{\"type\":\"string\"},\
        \"errorLabels\":{\"type\":\"array\",\"items\":{\"type\":\"string\"}},\
        \"sqlState\":{\"type\":\"string\"},\"detail\":{\"type\":\"string\"},\"hint\":{\"type\":\"string\"},\
        \"position\":{\"type\":\"integer\"}}}";
    format!(
        "{{\"openapi\":\"{OPENAPI_VERSION}\",\"info\":{{\"title\":\"TeselaDB REST API\",\"version\":\"1\"}},\
         \"servers\":[{{\"url\":\"{BASE}\"}}],\"paths\":{{{}}},\"components\":{{\"schemas\":{{\"Problem\":{problem}}}}}}}",
        paths.join(",")
    )
}
