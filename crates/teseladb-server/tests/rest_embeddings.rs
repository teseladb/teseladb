//! 026 T354 (FR-099, `contracts/rest-embeddings.md`) on a node in a process of its own that asks for authentication:
//! `POST /v1/embeddings` with the API keys of 019 gives the vectors of one text and of several with a model of the
//! catalog, the same ones `embed()` of the SQL gives, and answers 401 without a credential, 403 to a key that reads no
//! database, 404 for a model that does not exist, 400 for a model that is not of kind `embedding` and for dimensions
//! the model does not have, 413 past the texts of a request and 429 with `Retry-After` past the tenant's
//! `embedTokensPerSecond`. Each call leaves its line in the audit log with the model and the number of texts, without
//! the texts.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/graph_model.rs"]
mod graph_model;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "../../teseladb-embed/src/import/tests/onnx.rs"]
mod onnx;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
mod secured;

#[cfg(target_os = "linux")]
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::net::{SocketAddr, TcpStream};
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, ok, until};
#[cfg(target_os = "linux")]
use secured::{PASSWORD, ROOT_PASSWORD, admin_out, login};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value, extjson};
#[cfg(target_os = "linux")]
use teseladb_http::http1::{Limits, Request, Response, ResponseReader};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};
#[cfg(target_os = "linux")]
use teseladb_wire::error::EMBEDDING_QUOTA_EXCEEDED;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "the_route_embeds_with_the_catalog_under_the_keys_and_limits_of_019",
                the_route_embeds_with_the_catalog_under_the_keys_and_limits_of_019,
            ),
            (
                "the_mcp_tools_search_as_the_table_functions_beside_the_route",
                the_mcp_tools_search_as_the_table_functions_beside_the_route,
            ),
        ],
        &[("rest", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// The cross encoder of the catalog, a model whose kind is not `embedding`.
#[cfg(target_os = "linux")]
const CROSS: &str = "acme/cross";
/// An embedding model of level 2 of the catalog.
#[cfg(target_os = "linux")]
const ENCODER: &str = "acme/encoder";
/// The path of the route.
#[cfg(target_os = "linux")]
const PATH: &str = "/v1/embeddings";

/// A node that asks for authentication, with `root`, the administration and HTTP ports, one inference thread, and
/// its audit log in JSON at the parameter `audit`.
#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    let base = secured::config(a.join.clone());
    let mut client = base.client.clone().expect("a client port");
    if let Some(path) = a.param("audit") {
        let opts = teseladb_server::audit_log::AuditOpts {
            destination: Some("file".into()),
            format: Some("JSON".into()),
            path: Some(path.into()),
            ..teseladb_server::audit_log::AuditOpts::default()
        };
        client.audit = teseladb_server::audit_log::AuditLog::open(&opts).unwrap();
    }
    let http = teseladb_server::http_listener::HttpPortConfig {
        addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        tls: None,
        settings: teseladb_http::server::Settings::default(),
    };
    let mut inference = teseladb_server::node_versions::inference(&[], embed::MEMORY);
    inference.inference_threads = 1;
    NodeConfig {
        cores: Some(1),
        http: Some(http),
        client: Some(client),
        inference,
        inference_pool: teseladb_server::inference_pool::PoolOpts {
            threads: 1,
            ..teseladb_server::inference_pool::PoolOpts::default()
        },
        join_deadline: Duration::from_secs(30),
        ..base
    }
}

#[cfg(target_os = "linux")]
fn send(addr: SocketAddr, req: Request) -> Response {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    s.write_all(&req.header("Host", "h").encode().unwrap()).unwrap();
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

/// `POST target` of `body` with `key` as the Bearer credential (none without it).
#[cfg(target_os = "linux")]
fn post(addr: SocketAddr, key: Option<&str>, target: &str, body: &str) -> Response {
    let req = Request::new("POST", target)
        .header("Content-Type", "application/json")
        .body(body.as_bytes().to_vec());
    let req = match key {
        Some(k) => req.header("Authorization", &format!("Bearer {k}")),
        None => req,
    };
    send(addr, req)
}

#[cfg(target_os = "linux")]
fn json(r: &Response) -> Document {
    extjson::parse(std::str::from_utf8(&r.body).unwrap()).unwrap_or_default()
}

/// `POST /v1/embeddings` of `body`: its status and body.
#[cfg(target_os = "linux")]
fn embeddings(addr: SocketAddr, key: &str, body: &str) -> (u16, Document) {
    let r = post(addr, Some(key), PATH, body);
    (r.status, json(&r))
}

/// The vectors of the answer `d`, in the order of its `index`.
#[cfg(target_os = "linux")]
fn vectors(d: &Document) -> Vec<Vec<f64>> {
    let Some(Value::Array(items)) = d.get("data") else { panic!("{d:?}") };
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let Value::Document(item) = item else { panic!("{item:?}") };
            assert_eq!(item.get("index"), Some(&Value::Int32(i as i32)), "{d:?}");
            let Some(Value::Array(xs)) = item.get("embedding") else { panic!("{item:?}") };
            xs.iter()
                .map(|x| match x {
                    Value::Double(f) => *f,
                    Value::Int32(n) => f64::from(*n),
                    other => panic!("{other:?}"),
                })
                .collect()
        })
        .collect()
}

/// The vector `embed()` of the SQL gives for `text` with `model` in `mode`.
#[cfg(target_os = "linux")]
fn sql_vector(c: &mut Client, model: &str, text: &str, mode: &str) -> Vec<f64> {
    let q = format!("SELECT embed('{model}', '{text}', '{mode}') AS v");
    let r = c.run("db", Document::new().with("sql", q.as_str()));
    let row = match common::batch(&r, "firstBatch").first() {
        Some(Value::Document(row)) => row.clone(),
        other => panic!("{other:?} in {r:?}"),
    };
    // A BSON vector of float32 (subtype 9): its kind, its padding, then the little-endian floats.
    let Some(Value::Binary { subtype: 9, bytes }) = row.get("v") else { panic!("{row:?}") };
    assert_eq!(bytes[0], 0x27, "a vector of float32: {row:?}");
    bytes[2..].as_chunks::<4>().0.iter().map(|b| f64::from(f32::from_le_bytes(*b))).collect()
}

/// `usage.prompt_tokens` of the answer `d`, checked equal to its `total_tokens`.
#[cfg(target_os = "linux")]
fn prompt_tokens(d: &Document) -> i32 {
    let usage = d.get("usage").and_then(Value::as_document).expect("usage");
    assert_eq!(usage.get("prompt_tokens"), usage.get("total_tokens"), "{usage:?}");
    match usage.get("prompt_tokens") {
        Some(Value::Int32(t)) => *t,
        other => panic!("{other:?}"),
    }
}

/// `code` of a problem.
#[cfg(target_os = "linux")]
fn code(d: &Document) -> Option<i32> {
    match d.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

/// A user `name` of `roles` and an API key of it from the root key: the key.
#[cfg(target_os = "linux")]
fn user_key(c: &mut Client, addr: SocketAddr, root: &str, name: &str, roles: Value) -> String {
    let create = Document::new()
        .with("createUser", name)
        .with("pwd", PASSWORD)
        .with("roles", roles)
        .with("mechanisms", Value::Array(vec![Value::from("SCRAM-SHA-256")]));
    let r = c.run("admin", create);
    assert!(ok(&r), "{r:?}");
    let ask = format!(r#"{{"user":"{name}","db":"admin"}}"#);
    let r = post(addr, Some(root), "/v1/apiKeys", &ask);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    match json(&r).get("key") {
        Some(Value::String(k)) => k.clone(),
        other => panic!("{other:?}"),
    }
}

/// Loads the model file `file` of `name` by portions with the memory its descriptor declares, and waits until it is
/// `READY`.
#[cfg(target_os = "linux")]
fn load_declared(c: &mut Client, name: &str, file: &[u8]) {
    use teseladb_wire::commands::embedding_models::{LOAD_EMBEDDING_MODEL, MODELS_DB};
    let parsed = teseladb_embed::weights::model_file::ModelFile::parse(file).expect("a model file");
    let memory = parsed
        .descriptor()
        .parameter(teseladb_embed::executor::PARAM_MEMORY_BYTES)
        .and_then(teseladb_embed::weights::descriptor::ParamValue::as_uint)
        .expect("declared");
    let sha = file[file.len() - 32..].to_vec();
    for (i, portion) in file.chunks(4096).enumerate() {
        let r = c.run(
            MODELS_DB,
            Document::new()
                .with(LOAD_EMBEDDING_MODEL, name)
                .with("offset", Value::Int64((i * 4096) as i64))
                .with("totalBytes", Value::Int64(file.len() as i64))
                .with("sha256", Value::Binary { subtype: 0, bytes: sha.clone() })
                .with("memoryBytes", Value::Int64(memory as i64))
                .with("data", Value::Binary { subtype: 0, bytes: portion.to_vec() }),
        );
        assert!(ok(&r), "{r:?}");
    }
    embed::settle("the cross encoder READY", || embed::model_ready_of(c, name));
}

/// The lines of the audit log at `path`.
#[cfg(target_os = "linux")]
fn audit_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_owned).collect()
}

#[cfg(target_os = "linux")]
fn start(audit: &std::path::Path) -> NodeProc {
    let param = format!("audit={}", audit.display());
    let n = start_self("rest", &[], None, &[param.as_str()]);
    assert!(n.wait_ready(common::READY));
    n
}

#[cfg(target_os = "linux")]
fn the_route_embeds_with_the_catalog_under_the_keys_and_limits_of_019() {
    let dir = common::DataDir::new("rest-embeddings");
    std::fs::create_dir_all(&dir.0).unwrap();
    let audit = dir.0.join("audit.json");
    let n = start(&audit);
    let at = n.http_addrs()[0];
    let mut c = Client::new(&n);
    assert!(ok(&login(&mut c, "root", ROOT_PASSWORD)));
    embed::load(&mut c, &embed::static_file());
    load_declared(&mut c, CROSS, &graph_model::cross_file(CROSS));
    load_declared(&mut c, ENCODER, &graph_model::graph_file(ENCODER));
    let root = admin_out(&n, &["apikey", "create", "--user", "root", "--db", "admin"]);
    let root = root.trim().to_owned();
    until("the key taken", || {
        (post(at, Some(&root), "/v1/databases/admin/command", r#"{"ping":1}"#).status == 200)
            .then_some(())
    });

    // One text: the vector `embed()` gives in the document mode, the default, with the usage of its tokens.
    let one = format!(r#"{{"model":"{}","input":"gato negro"}}"#, embed::MODEL);
    let (st, d) = embeddings(at, &root, &one);
    assert_eq!(st, 200, "{d:?}");
    assert_eq!(d.get("object"), Some(&Value::from("list")));
    assert_eq!(d.get("model"), Some(&Value::from(embed::MODEL)));
    assert_eq!(vectors(&d), [sql_vector(&mut c, embed::MODEL, "gato negro", "document")]);
    // The static model's tokenizer cuts «gato negro» into two tokens (the providers' estimate would say four).
    assert_eq!(prompt_tokens(&d), 2, "{d:?}");
    // Several, in the query mode and in the model's Matryoshka dimension of two.
    let several = format!(
        r#"{{"model":"{}","input":["gato","perro","blanco"],"input_type":"query"}}"#,
        embed::MODEL
    );
    let (st, d) = embeddings(at, &root, &several);
    assert_eq!(st, 200, "{d:?}");
    let want: Vec<Vec<f64>> = ["gato", "perro", "blanco"]
        .iter()
        .map(|t| sql_vector(&mut c, embed::MODEL, t, "query"))
        .collect();
    assert_eq!(vectors(&d), want);
    let short = format!(r#"{{"model":"{}","input":["gato"],"dimensions":2}}"#, embed::MODEL);
    let (st, d) = embeddings(at, &root, &short);
    assert_eq!(st, 200, "{d:?}");
    assert_eq!(vectors(&d)[0].len(), 2, "{d:?}");

    // A model of level 2: the node's inference thread embeds the texts as `embed()` does, and the usage counts the
    // tokens of the model's own tokenizer, start and end tokens included: «gato negro» is [CLS] g ##a ##t ##o n ##e
    // ##g ##r ##o [SEP], eleven, and «ab» is [CLS] a ##b [SEP], four.
    let encoder = format!(r#"{{"model":"{ENCODER}","input":["gato negro","ab"]}}"#);
    let (st, d) = embeddings(at, &root, &encoder);
    assert_eq!(st, 200, "{d:?}");
    let want: Vec<Vec<f64>> =
        ["gato negro", "ab"].iter().map(|t| sql_vector(&mut c, ENCODER, t, "document")).collect();
    assert_eq!(vectors(&d), want);
    assert_eq!(prompt_tokens(&d), 15, "{d:?}");

    // The node's refusals.
    let missing = r#"{"model":"acme/none","input":"gato"}"#;
    let (st, d) = embeddings(at, &root, missing);
    assert_eq!(st, 404, "{d:?}");
    assert!(matches!(d.get("errmsg"), Some(Value::String(m)) if m.contains("acme/none")), "{d:?}");
    let (st, d) = embeddings(at, &root, &format!(r#"{{"model":"{CROSS}","input":"gato"}}"#));
    assert_eq!(st, 400, "a cross encoder: {d:?}");
    let three = format!(r#"{{"model":"{}","input":"gato","dimensions":3}}"#, embed::MODEL);
    let (st, d) = embeddings(at, &root, &three);
    assert_eq!(st, 400, "{d:?}");
    let many: Vec<String> = (0..257).map(|i| format!("\"t{i}\"")).collect();
    let too_many = format!(r#"{{"model":"{}","input":[{}]}}"#, embed::MODEL, many.join(","));
    assert_eq!(embeddings(at, &root, &too_many).0, 413);

    // Without a credential 401; a key that reads no database 403; a key that reads one embeds.
    assert_eq!(post(at, None, PATH, &one).status, 401);
    let nobody = user_key(&mut c, at, &root, "nobody", Value::Array(Vec::new()));
    let (st, d) = embeddings(at, &nobody, &one);
    assert_eq!((st, code(&d)), (403, Some(13)), "{d:?}");
    let reads =
        Value::Array(vec![Value::Document(Document::new().with("role", "read").with("db", "app"))]);
    let ann = user_key(&mut c, at, &root, "ann", reads);
    assert_eq!(embeddings(at, &ann, &one).0, 200);

    // A user of tenant `acme`, past its `embedTokensPerSecond`: 429 with `Retry-After`.
    admin_out(&n, &["tenant", "create", "acme"]);
    let create = Document::new()
        .with("createUser", "tom")
        .with("pwd", PASSWORD)
        .with("roles", Value::Array(vec![Value::from("readAnyDatabase")]))
        .with("mechanisms", Value::Array(vec![Value::from("SCRAM-SHA-256")]))
        .with("$tenant", "acme");
    let r = c.run("admin", create);
    assert!(ok(&r), "{r:?}");
    let r = c.run(
        "admin",
        Document::new().with("createApiKey", "tom").with("db", "admin").with("$tenant", "acme"),
    );
    let Some(Value::String(tom)) = r.get("key").cloned() else { panic!("{r:?}") };
    admin_out(&n, &["tenant", "limits", "acme", "--embed-tokens-per-second", "1"]);
    let words = format!(r#"{{"model":"{}","input":"{}"}}"#, embed::MODEL, "gato perro ".repeat(20));
    let refused = until("a request past the tokens", || {
        let r = post(at, Some(&tom), PATH, &words);
        assert!(matches!(r.status, 200 | 429), "{}", String::from_utf8_lossy(&r.body));
        (r.status == 429).then_some(r)
    });
    let retry = refused.header("retry-after").map(str::to_owned);
    assert!(retry.as_deref().is_some_and(|s| s.parse::<u64>().is_ok_and(|s| s >= 1)), "{retry:?}");
    assert_eq!(code(&json(&refused)), Some(EMBEDDING_QUOTA_EXCEEDED.code));

    // Each call left its line with the model and the number of texts, never a text.
    let lines = until("the audit lines", || {
        let l = audit_lines(&audit);
        (l.iter().filter(|l| l.contains("/v1/embeddings") && l.contains("\"texts\"")).count() >= 4)
            .then_some(l)
    });
    let used: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("embeddingModelUse") && l.contains("\"texts\""))
        .collect();
    let three =
        |l: &&String| l.contains(embed::MODEL) && l.replace(' ', "").contains("\"texts\":3");
    assert!(used.iter().any(three), "{used:?}");
    for l in &lines {
        assert!(!l.contains("gato negro") && !l.contains("blanco"), "a text in the audit: {l}");
    }
    assert!(n.stop().success());
}

/// The `result` of the MCP request `method` with `params`, sent with `key` to node `at`.
#[cfg(target_os = "linux")]
fn mcp(at: SocketAddr, key: &str, method: &str, params: &str) -> Document {
    const META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}"#;
    let params = match params {
        "{}" => format!("{{{META}}}"),
        _ => params.replacen('{', &format!("{{{META},"), 1),
    };
    let body = format!(r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{params}}}"#);
    let req = Request::new("POST", "/mcp")
        .header("Authorization", &format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .body(body.into_bytes());
    let r = send(at, req);
    let text = String::from_utf8_lossy(&r.body).into_owned();
    assert_eq!(r.status, 200, "{text}");
    // A stream answers with one `data:` line.
    let json = text.lines().find_map(|l| l.strip_prefix("data:")).unwrap_or(&text).trim();
    let reply = extjson::parse(json).unwrap_or_else(|e| panic!("{e:?}: {json}"));
    reply.get("result").and_then(Value::as_document).cloned().unwrap_or_else(|| panic!("{reply:?}"))
}

/// The `_id` and score of each document of the MCP tool `tool` called with `args`.
#[cfg(target_os = "linux")]
fn tool_rows(at: SocketAddr, key: &str, tool: &str, args: &str) -> Vec<(i64, f64)> {
    let params = format!(r#"{{"name":"{tool}","arguments":{args}}}"#);
    let result = mcp(at, key, "tools/call", &params);
    assert_ne!(result.get("isError"), Some(&Value::Boolean(true)), "{result:?}");
    let content = result.get("structuredContent").and_then(Value::as_document).expect("structured");
    let Some(Value::Array(docs)) = content.get("documents") else { panic!("{content:?}") };
    docs.iter().map(|d| id_score(d.as_document().expect("a document"))).collect()
}

/// The `_id` and `score` of the row or document `d`.
#[cfg(target_os = "linux")]
fn id_score(d: &Document) -> (i64, f64) {
    let number = |v: Option<&Value>| match v {
        Some(Value::Int32(n)) => f64::from(*n),
        Some(Value::Int64(n)) => *n as f64,
        Some(Value::Double(x)) => *x,
        other => panic!("{other:?} in {d:?}"),
    };
    (number(d.get("_id")) as i64, number(d.get("score")))
}

/// The `_id` and score of each row of the statement `sql` on database `db`.
#[cfg(target_os = "linux")]
fn sql_rows(c: &mut Client, sql: &str) -> Vec<(i64, f64)> {
    let r = c.run("db", Document::new().with("sql", sql));
    assert!(ok(&r), "{sql}: {r:?}");
    common::batch(&r, "firstBatch")
        .iter()
        .map(|row| id_score(row.as_document().expect("a row")))
        .collect()
}

#[cfg(target_os = "linux")]
fn same(a: &[(i64, f64)], b: &[(i64, f64)]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.0 == y.0 && (x.1 - y.1).abs() < 1e-9)
}

/// 026 T356 (FR-100, FR-107, DV-127) with T354: beside `POST /v1/embeddings`, the MCP server lists `semantic-search`
/// and `hybrid-search` as read-only, and their documents are those `vector_search()` and `hybrid_search()` give with
/// the same arguments, in the same order and with the same scores; a key that cannot read the collection is refused.
#[cfg(target_os = "linux")]
fn the_mcp_tools_search_as_the_table_functions_beside_the_route() {
    let dir = common::DataDir::new("rest-embeddings-mcp");
    std::fs::create_dir_all(&dir.0).unwrap();
    let n = start(&dir.0.join("audit.json"));
    let at = n.http_addrs()[0];
    let mut c = Client::new(&n);
    assert!(ok(&login(&mut c, "root", ROOT_PASSWORD)));
    embed::load(&mut c, &embed::static_file());
    embed::insert(&mut c, embed::texts());
    embed::create_with(&mut c, "vi", None);
    let mappings = Document::new().with("mappings", Document::new().with("dynamic", true));
    let text_index = Document::new().with("name", "ti").with("definition", mappings);
    let r = c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(text_index)])),
    );
    assert!(ok(&r), "{r:?}");
    let root = admin_out(&n, &["apikey", "create", "--user", "root", "--db", "admin"]);
    let root = root.trim().to_owned();
    until("the key taken", || {
        (post(at, Some(&root), "/v1/databases/admin/command", r#"{"ping":1}"#).status == 200)
            .then_some(())
    });
    embed::settle("both indexes READY", || {
        embed::index_ready(&mut c, "vi") && embed::index_ready(&mut c, "ti")
    });
    embed::settle("the texts embedded", || embed::found(&mut c, "vi", "gato").len() >= 4);

    // The route and the two tools, read-only.
    let one = format!(r#"{{"model":"{}","input":"gato"}}"#, embed::MODEL);
    assert_eq!(embeddings(at, &root, &one).0, 200);
    let listed = mcp(at, &root, "tools/list", "{}");
    let Some(Value::Array(tools)) = listed.get("tools") else { panic!("{listed:?}") };
    for name in ["semantic-search", "hybrid-search"] {
        let tool = tools
            .iter()
            .filter_map(Value::as_document)
            .find(|t| t.get("name") == Some(&Value::from(name)))
            .unwrap_or_else(|| panic!("{name} listed"));
        let hints = tool.get("annotations").and_then(Value::as_document).expect("annotations");
        assert_eq!(hints.get("readOnlyHint"), Some(&Value::Boolean(true)), "{name}");
    }
    let connect = mcp(
        at,
        &root,
        "tools/call",
        r#"{"name":"connect","arguments":{"connectionString":"teseladb://local"}}"#,
    );
    let content =
        connect.get("structuredContent").and_then(Value::as_document).expect("structured");
    let Some(Value::String(conn)) = content.get("connectionId").cloned() else {
        panic!("{connect:?}")
    };

    // The documents of the functions, with the same arguments.
    let base = format!(
        r#""connectionId":"{conn}","database":"db","collection":"c","query":"gato","limit":3"#
    );
    let semantic = tool_rows(at, &root, "semantic-search", &format!(r#"{{{base},"index":"vi"}}"#));
    let want = sql_rows(&mut c, "SELECT _id, score FROM vector_search('c', 'vi', 'gato', 3)");
    assert_eq!(semantic.len(), 3, "{semantic:?}");
    assert!(same(&semantic, &want), "{semantic:?} {want:?}");
    let exact = tool_rows(
        at,
        &root,
        "semantic-search",
        &format!(r#"{{{base},"index":"vi","exact":true}}"#),
    );
    let want = sql_rows(
        &mut c,
        "SELECT _id, score FROM vector_search('c', 'vi', 'gato', 3, NULL, NULL, true)",
    );
    assert!(same(&exact, &want), "{exact:?} {want:?}");
    for (method, sql) in [
        ("", "SELECT _id, score FROM hybrid_search('c', 'vi', 'ti', 'gato', 3)"),
        (
            r#","method":"score""#,
            "SELECT _id, score FROM hybrid_search('c', 'vi', 'ti', 'gato', 3, 'score')",
        ),
    ] {
        let args = format!(r#"{{{base},"vectorIndex":"vi","textIndex":"ti"{method}}}"#);
        let hybrid = tool_rows(at, &root, "hybrid-search", &args);
        let want = sql_rows(&mut c, sql);
        assert!(!hybrid.is_empty(), "{method}");
        assert!(same(&hybrid, &want), "{method}: {hybrid:?} {want:?}");
    }

    // A key whose user reads another database is refused on this collection (FR-107).
    let reads =
        Value::Array(vec![Value::Document(Document::new().with("role", "read").with("db", "app"))]);
    let ann = user_key(&mut c, at, &root, "ann", reads);
    let params = format!(r#"{{"name":"semantic-search","arguments":{{{base},"index":"vi"}}}}"#);
    let refused = mcp(at, &ann, "tools/call", &params);
    assert_eq!(refused.get("isError"), Some(&Value::Boolean(true)), "{refused:?}");
    assert!(format!("{refused:?}").contains("not authorized"), "{refused:?}");
    assert!(n.stop().success());
}
