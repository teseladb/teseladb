//! The OpenAPI 3.1 document of `GET /v1/openapi.json` (FR-014), generated from
//! [`crate::routes::ROUTES`], the same table the server matches requests against.

use std::fmt::Write;

use crate::media::{ARROW_STREAM, BSON, CANONICAL_JSON, JSON};
use crate::problem::PROBLEM_JSON;
use crate::routes::{BASE, Op, ROUTES, Route};
use teseladb_http::sse::EVENT_STREAM;

/// The OpenAPI version of the document.
pub const OPENAPI_VERSION: &str = "3.1.0";

/// The body of `POST /v1/sql` (025 FR-073, the contract of the HTTP and Flight SQL ports).
const SQL_BODY: &str = "{\"type\":\"object\",\"required\":[\"sql\"],\"additionalProperties\":false,\
    \"properties\":{\"sql\":{\"type\":\"string\"},\"parameters\":{\"type\":\"array\"},\
    \"database\":{\"type\":\"string\",\"minLength\":1},\"batchSize\":{\"type\":\"integer\",\"minimum\":0},\
    \"maxTimeMS\":{\"type\":\"integer\",\"minimum\":0},\"readConcern\":{\"type\":\"object\"},\
    \"readPreference\":{\"type\":\"object\"}}}";

/// The JSON reply of `POST /v1/sql`: the columns, the rows as arrays in their order and the cursor's public id.
const SQL_RESULT: &str = "{\"type\":\"object\",\"required\":[\"columns\",\"rows\",\"cursor\"],\
    \"properties\":{\"columns\":{\"type\":\"array\",\"items\":{\"type\":\"object\",\"required\":[\"name\",\"type\"],\
    \"properties\":{\"name\":{\"type\":\"string\"},\"type\":{\"type\":\"string\"}}}},\
    \"rows\":{\"type\":\"array\",\"items\":{\"type\":\"array\"}},\"cursor\":{\"type\":[\"string\",\"null\"]}}}";

/// The body of `POST /v1/embeddings` (026 FR-099, `contracts/rest-embeddings.md`).
const EMBEDDINGS_BODY: &str = "{\"type\":\"object\",\"required\":[\"model\",\"input\"],\
    \"properties\":{\"model\":{\"type\":\"string\",\"minLength\":1},\
    \"input\":{\"oneOf\":[{\"type\":\"string\"},{\"type\":\"array\",\"items\":{\"type\":\"string\"},\
    \"minItems\":1,\"maxItems\":256}]},\"input_type\":{\"enum\":[\"query\",\"document\"]},\
    \"dimensions\":{\"type\":\"integer\",\"minimum\":1},\"encoding_format\":{\"enum\":[\"float\",\"base64\"]}}}";

/// The reply of `POST /v1/embeddings`: the vector of each text in its order and the tokens counted.
const EMBEDDINGS_RESULT: &str = "{\"type\":\"object\",\"required\":[\"object\",\"model\",\"data\",\"usage\"],\
    \"properties\":{\"object\":{\"const\":\"list\"},\"model\":{\"type\":\"string\"},\
    \"data\":{\"type\":\"array\",\"items\":{\"type\":\"object\",\"required\":[\"object\",\"index\",\"embedding\"],\
    \"properties\":{\"object\":{\"const\":\"embedding\"},\"index\":{\"type\":\"integer\"},\
    \"embedding\":{\"oneOf\":[{\"type\":\"array\",\"items\":{\"type\":\"number\"}},{\"type\":\"string\"}]}}}},\
    \"usage\":{\"type\":\"object\",\"properties\":{\"prompt_tokens\":{\"type\":\"integer\"},\
    \"total_tokens\":{\"type\":\"integer\"}}}}}";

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
    let mut o = format!("\"operationId\":\"{}\"", operation_id(route));
    if !route.command.is_empty() {
        let _ = write!(o, ",\"summary\":\"{}\"", route.command);
    }
    let params: Vec<String> = parameters(route.path)
        .iter()
        .map(|p| format!("{{\"name\":\"{p}\",\"in\":\"path\",\"required\":true,\"schema\":{{\"type\":\"string\"}}}}"))
        .collect();
    if !params.is_empty() {
        let _ = write!(o, ",\"parameters\":[{}]", params.join(","));
    }
    match route.op {
        Op::Sql => o.push_str(",\"x-teseladb-specification\":\"025\""),
        Op::Embeddings => o.push_str(",\"x-teseladb-specification\":\"026\""),
        _ => {}
    }
    if route.body {
        let (required, schema) = match route.op {
            Op::Sql => (true, SQL_BODY),
            Op::Embeddings => (true, EMBEDDINGS_BODY),
            _ => (false, "{\"type\":\"object\"}"),
        };
        let _ = write!(
            o,
            ",\"requestBody\":{{\"required\":{required},\"content\":{{{}}}}}",
            content(schema)
        );
    }
    let ok = match route.op {
        Op::WatchCollection | Op::WatchDatabase | Op::WatchCluster => {
            format!("\"{EVENT_STREAM}\":{{\"schema\":{{\"type\":\"string\"}}}}")
        }
        Op::Sql => format!(
            "{},\"{ARROW_STREAM}\":{{\"schema\":{{\"type\":\"string\",\"format\":\"binary\"}}}}",
            content(SQL_RESULT)
        ),
        Op::Embeddings => format!("\"{JSON}\":{{\"schema\":{EMBEDDINGS_RESULT}}}"),
        _ => content("{\"type\":\"object\"}"),
    };
    let _ = write!(
        o,
        ",\"responses\":{{\"200\":{{\"description\":\"The command's result\",\"content\":{{{ok}}}}},\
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
        \"errorLabels\":{\"type\":\"array\",\"items\":{\"type\":\"string\"}}}}";
    format!(
        "{{\"openapi\":\"{OPENAPI_VERSION}\",\"info\":{{\"title\":\"TeselaDB REST API\",\"version\":\"1\"}},\
         \"servers\":[{{\"url\":\"{BASE}\"}}],\"paths\":{{{}}},\"components\":{{\"schemas\":{{\"Problem\":{problem}}}}}}}",
        paths.join(",")
    )
}
