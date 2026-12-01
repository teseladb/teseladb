//! 007 T063 (FR-036, SC-011): a tenant's switches of the HTTP port, its cap of API keys and its
//! `maxTimeMS`. With `httpEnabled` off the REST API answers `401` to the tenant's users, and with
//! `mcpEnabled` off `/mcp` does; `createApiKey` refuses with 13 the key past `maxApiKeys`, whoever
//! asks for it, and any key when both parts are off; the service user is held by neither. A
//! command of the tenant's users runs for at most the tenant's `maxTimeMS`, the `getMore` of a
//! plain cursor too, save the `getMore` of a change stream or a tailable cursor and the end of a
//! transaction. 025 T191 (FR-079): the tenant's `sqlEnabled` holds every port of the SQL and Flight SQL obeys
//! `httpEnabled`; a statement counts in the tenant's commands per second by the drivers', BI, HTTP, MCP and Flight SQL
//! ports; the connections of the BI port and of Flight SQL count in the tenant's `maxConnections` and in `--maxConns`.
#![cfg(target_os = "linux")]

#[path = "common/bi_client.rs"]
mod bi_client;
mod common;
#[path = "common/flight_client.rs"]
mod flight_client;

use bi_client::{Bi, signed_in, sqlstate};

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};
use teseladb_io::engine::disk::DiskPlace;

use common::{Client, READY, batch, config, docs, ok, until};
use teseladb_auth::scram::{ClientSession, Mechanism};
use teseladb_bson::{Document, Value};
use teseladb_http::http1::{Limits, Request, Response, ResponseReader};
use teseladb_http::server::Settings;
use teseladb_server::http_listener::HttpPortConfig;
use teseladb_server::node::{Node, NodeConfig};

const ROOT_PASSWORD: &str = "root-pw-31";
const PASSWORD: &str = "acme-pw-123";
const TENANT: &str = "acme";
/// The `maxTimeMS` of the tenant in the test of the cap.
const TENANT_MAX_TIME_MS: i64 = 150;
/// The turns of the loop the `$where` of the test of the cap runs for each document: the
/// interpreter's clock stands still within a call, so the time is spent in turns.
const TURNS: i64 = 1_000_000;
/// The documents of the test of the cap.
const SLOW_DOCS: i32 = 20;
/// A `maxTimeMS` a command gives, far past the tenant's.
const LARGE_MAX_TIME_MS: i64 = 600_000;
const UNAUTHORIZED: i32 = 13;
const MAX_TIME_MS_EXPIRED: i32 = 50;

/// The `root` user of a credentials file, as a first start creates it (013 FR-004).
fn root_user() -> Vec<u8> {
    let thread = format!("{:?}", std::thread::current().id())
        .replace(|c: char| !c.is_ascii_alphanumeric(), "");
    let dir =
        std::env::temp_dir().join(format!("teseladb-switches-{}-{thread}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(teseladb_server::pki::ROOT_CREDENTIALS);
    std::fs::write(&file, format!("user=root\npassword={ROOT_PASSWORD}\n")).unwrap();
    let mut random = |b: &mut [u8]| {
        b.fill(7);
        Ok(())
    };
    let doc = teseladb_server::pki::root_user(&dir, &mut random).unwrap().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    doc
}

/// [`start`] with at most `max` connections on the clients' port and the ports of the SQL (`--maxConns`).
fn start_with(max: Option<usize>) -> Node {
    let base = config(Vec::new());
    let drivers = base.client.clone().unwrap();
    let client = teseladb_server::client_listener::ClientConfig {
        auth: true,
        max_connections: max.unwrap_or(drivers.max_connections),
        ..drivers
    };
    let sql = teseladb_server::sql::listener::SqlPortConfig {
        addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        tls: None,
    };
    let http = HttpPortConfig {
        addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        tls: None,
        settings: Settings::default(),
    };
    let flight = teseladb_server::sql::flight::FlightPortConfig {
        addrs: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        tls: None,
        settings: Settings::default(),
    };
    let cfg = NodeConfig {
        http: Some(http),
        sql: Some(sql),
        flight: Some(flight),
        client: Some(client),
        admin_listen: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        root_user: Some(root_user()),
        ..base
    };
    let node = Node::start(cfg, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    // A secured node answers `serverStatus` to a signed-in client only: its own handle says when the SQL gates open.
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    node
}

fn admin(node: &Node, args: &[&str]) -> String {
    let at = node.admin_addr().unwrap().to_string();
    let argv: Vec<String> =
        ["admin", "--node", &at].iter().chain(args).map(|s| (*s).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = teseladb_server::run(&argv, &mut out, &mut err, &|| true);
    assert_eq!(code, 0, "{args:?}: {}", String::from_utf8_lossy(&err));
    String::from_utf8(out).unwrap()
}

/// `tenant limits acme` with `opts`.
fn limits(node: &Node, opts: &[&str]) {
    let args: Vec<&str> = ["tenant", "limits", TENANT].iter().chain(opts).copied().collect();
    admin(node, &args);
}

/// Logs `c` in as `user` of `admin` with SCRAM-SHA-256: the last answer.
fn login(c: &mut Client, user: &str, password: &str) -> Document {
    let mech = Mechanism::ScramSha256;
    let prepared = mech.prepare_password(user, password, false).unwrap();
    let (mut s, first) = ClientSession::start(mech, user, &prepared, "switch-nonce-0123");
    let bin = |b: Vec<u8>| Value::Binary { subtype: 0, bytes: b };
    let start = Document::new()
        .with("saslStart", 1)
        .with("mechanism", mech.name())
        .with("payload", bin(first))
        .with("options", Document::new().with("skipEmptyExchange", true));
    let r = c.run("admin", start);
    if !ok(&r) {
        return r;
    }
    let Some(Value::Binary { bytes, .. }) = r.get("payload") else { panic!("{r:?}") };
    let fin = s.respond(bytes).unwrap();
    let next =
        Document::new().with("saslContinue", 1).with("conversationId", 1).with("payload", bin(fin));
    c.run("admin", next)
}

fn code(r: &Document) -> Option<i32> {
    match r.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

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

/// The status of `GET /v1/databases` with `key`.
fn rest(at: SocketAddr, key: &str) -> u16 {
    let req =
        Request::new("GET", "/v1/databases").header("Authorization", &format!("Bearer {key}"));
    send(at, req).status
}

/// The status of a `tools/list` of `/mcp` with `key`; a `401` says how to authenticate.
fn mcp(at: SocketAddr, key: &str) -> u16 {
    let list = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#;
    let req = Request::new("POST", "/mcp")
        .header("Authorization", &format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .body(list.as_bytes().to_vec());
    let r = send(at, req);
    if r.status == 401 {
        assert!(r.header("www-authenticate").is_some(), "{r:?}");
    }
    r.status
}

/// `createApiKey` of `user`, run by `c`; with `tenant`, in the tenant with `$tenant`.
fn create_key(c: &mut Client, user: &str, tenant: bool) -> Document {
    let mut cmd = Document::new().with("createApiKey", user).with("db", "admin");
    if tenant {
        cmd.push("$tenant", TENANT);
    }
    c.run("admin", cmd)
}

fn key_of(r: &Document) -> String {
    match r.get("key") {
        Some(Value::String(k)) => k.clone(),
        _ => panic!("no key in {r:?}"),
    }
}

fn create_user(root: &mut Client, user: &str) {
    let create = Document::new()
        .with("createUser", user)
        .with("pwd", PASSWORD)
        .with("roles", Value::Array(vec![Value::from("root")]))
        .with("mechanisms", Value::Array(vec![Value::from("SCRAM-SHA-256")]))
        .with("$tenant", TENANT);
    let r = root.run("admin", create);
    assert!(ok(&r), "{r:?}");
}

/// `want` from `f` within [`READY`]: the limits apply on the node when Group 0 publishes them.
fn becomes<T: PartialEq>(what: &str, want: &T, mut f: impl FnMut() -> T) {
    until(what, || (f() == *want).then_some(()));
}

/// A node with tenant `acme`, its users `ann` and `svc`, and `root` signed in.
fn tenant_node() -> (Node, Client) {
    tenant_node_with(None)
}

/// [`tenant_node`] on [`start_with`] `max`.
fn tenant_node_with(max: Option<usize>) -> (Node, Client) {
    let node = start_with(max);
    admin(&node, &["tenant", "create", TENANT]);
    let mut root = Client::new(&node);
    assert!(ok(&login(&mut root, "root", ROOT_PASSWORD)));
    create_user(&mut root, "ann");
    create_user(&mut root, "svc");
    (node, root)
}

#[test]
fn the_switches_close_each_part_of_the_http_port_and_the_service_user_passes() {
    let (node, mut root) = tenant_node();
    let at = node.http_addrs()[0];
    limits(&node, &["--service-user", "svc"]);
    let ann = key_of(&create_key(&mut root, "ann", true));
    let svc = key_of(&create_key(&mut root, "svc", true));
    becomes("ann's key on REST", &200, || rest(at, &ann));
    assert_eq!(mcp(at, &ann), 200);
    // REST off: 401 on `/v1` to Ann, `/mcp` still takes her; the service user passes both.
    limits(&node, &["--http", "off"]);
    becomes("REST off", &401, || rest(at, &ann));
    assert_eq!(mcp(at, &ann), 200);
    assert_eq!((rest(at, &svc), mcp(at, &svc)), (200, 200));
    // MCP off as well: no part takes her, and she gets no new key; the service user does.
    limits(&node, &["--mcp", "off"]);
    becomes("MCP off", &401, || mcp(at, &ann));
    assert_eq!(rest(at, &ann), 401);
    assert_eq!((rest(at, &svc), mcp(at, &svc)), (200, 200));
    let mut c = Client::new(&node);
    assert!(ok(&login(&mut c, "ann", PASSWORD)));
    assert_eq!(code(&create_key(&mut c, "ann", false)), Some(UNAUTHORIZED));
    assert_eq!(code(&create_key(&mut root, "ann", true)), Some(UNAUTHORIZED));
    assert!(ok(&create_key(&mut root, "svc", true)));
    // Back on, only `/v1`: REST takes her again and MCP still refuses her.
    limits(&node, &["--http", "on"]);
    becomes("REST on", &200, || rest(at, &ann));
    assert_eq!(mcp(at, &ann), 401);
    // The default tenant is held by no switch of a tenant.
    let own = key_of(&create_key(&mut root, "root", false));
    assert_eq!((rest(at, &own), mcp(at, &own)), (200, 200));
    node.stop();
}

/// The status and the `code` of the problem of `POST /v1/sql` of `SELECT 1` with `key`.
fn sql_over_http(at: SocketAddr, key: &str) -> (u16, Option<i32>) {
    let req = Request::new("POST", "/v1/sql")
        .header("Authorization", &format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .body(br#"{"sql":"SELECT 1 AS one"}"#.to_vec());
    let r = send(at, req);
    let body = teseladb_bson::extjson::parse(&String::from_utf8_lossy(&r.body)).ok();
    (r.status, body.as_ref().and_then(code))
}

/// The status of gRPC of a `GetFlightInfo` of `SELECT 1` with `key`.
fn sql_over_flight(at: SocketAddr, key: &str) -> i32 {
    flight_call(&mut flight_client::H2::connect(at), key)
}

/// The status of gRPC of a `GetFlightInfo` of `SELECT 1` with `key` on the connection `h2`.
fn flight_call(h2: &mut flight_client::H2, key: &str) -> i32 {
    use teseladb_sqlwire::flight::messages::{Command, FlightDescriptor};
    let query = Command::StatementQuery { query: "SELECT 1 AS one".into() };
    let auth = format!("Bearer {key}");
    h2.call(
        "GetFlightInfo",
        &[FlightDescriptor::of_command(&query).encode()],
        &[("authorization", auth.as_str())],
    )
    .status
}

/// The body of the answer of the MCP tool `sql` of `SELECT 1` with `key`, on the stateless connection of node `node`
/// (the tool requires its `connectionId`).
fn sql_over_mcp(at: SocketAddr, node: u64, key: &str) -> String {
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"sql","arguments":{{"connectionId":"{node}.stateless","database":"app","sql":"SELECT 1 AS one"}},"_meta":{{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}}}}"#
    );
    let req = Request::new("POST", "/mcp")
        .header("Authorization", &format!("Bearer {key}"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .body(call.as_bytes().to_vec());
    text(&send(at, req))
}

/// 025 FR-079, T191: the tenant's `sqlEnabled` holds its users' statements by every port (the drivers', HTTP and
/// Flight SQL answer as with the node's switch off), and Flight SQL, which takes the credentials of the HTTP port,
/// obeys `httpEnabled` too; the service user is held by neither.
#[test]
fn the_sql_switch_holds_every_port_and_flight_follows_the_http_switch() {
    let (node, mut root) = tenant_node();
    let (http, flight) = (node.http_addrs()[0], node.flight_addrs()[0]);
    limits(&node, &["--service-user", "svc"]);
    let ann = key_of(&create_key(&mut root, "ann", true));
    let svc = key_of(&create_key(&mut root, "svc", true));
    becomes("ann's statement over HTTP", &200, || sql_over_http(http, &ann).0);
    assert_eq!(sql_over_flight(flight, &ann), 0);
    let mut c = Client::new(&node);
    assert!(ok(&login(&mut c, "ann", PASSWORD)));
    assert!(ok(&c.run("admin", Document::new().with("sql", "SELECT 1 AS one"))));
    // SQL off for the tenant: every port answers as the node's switch does (59; Flight's UNIMPLEMENTED).
    limits(&node, &["--sql", "off"]);
    becomes("SQL off over HTTP", &Some(COMMAND_NOT_FOUND), || sql_over_http(http, &ann).1);
    assert_eq!(
        code(&c.run("admin", Document::new().with("sql", "SELECT 1"))),
        Some(COMMAND_NOT_FOUND)
    );
    assert_eq!(sql_over_flight(flight, &ann), 12, "UNIMPLEMENTED");
    limits(&node, &["--sql", "on"]);
    becomes("SQL on over HTTP", &200, || sql_over_http(http, &ann).0);
    // HTTP off: Flight SQL refuses her as the REST API does; the service user passes.
    limits(&node, &["--http", "off"]);
    becomes("Flight SQL off", &16, || sql_over_flight(flight, &ann));
    assert_eq!(sql_over_flight(flight, &svc), 0);
    node.stop();
}

const COMMAND_NOT_FOUND: i32 = 59;
/// The command error of a tenant past a limit, `IngressRequestRateLimitExceeded`.
const RATE_LIMITED: i32 = 462;
/// The SQLSTATE of the BI port for a tenant past a limit (`contracts/sql-command.md`) and for a connection past the
/// tenant's or the node's (`contracts/bi-wire.md`).
const OVER_THE_LIMIT: &str = teseladb_sqlwire::errors::sqlstate::TOO_MANY_CONNECTIONS;
/// The status of gRPC `RESOURCE_EXHAUSTED`.
const RESOURCE_EXHAUSTED: i32 = 8;
/// The error the MCP tool gives for a tenant past its commands per second.
const OVER_THE_RATE: &str = "over its limit of commands per second";
/// The commands per second of the tenant in the test of the rate.
const RATE: &str = "5";
/// The statements of a burst: far more than [`RATE`] a second plus what a command may wait.
const BURST: usize = 40;

/// Whether one of [`BURST`] calls of `refused` in a row says it was refused.
fn refused_in_burst(mut refused: impl FnMut() -> bool) -> bool {
    (0..BURST).any(|_| refused())
}

/// Whether a connection to `at` stays open for a moment: a port past `--maxConns` closes it at once.
fn stays_open(at: SocketAddr) -> bool {
    let Ok(mut s) = TcpStream::connect(at) else { return false };
    s.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    let mut b = [0u8; 1];
    matches!(
        s.read(&mut b),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
    )
}

/// 025 FR-079, T191: a statement counts in its tenant's commands per second by every port, as any command does: past
/// the limit the drivers' port answers 462, the BI port 53300, `POST /v1/sql` a problem with 462, the MCP tool its
/// error and Flight SQL `RESOURCE_EXHAUSTED`; the service user is held by none.
#[test]
fn a_statement_by_any_port_counts_in_the_tenants_commands_per_second() {
    let (node, mut root) = tenant_node();
    let (http, flight, bi) = (node.http_addrs()[0], node.flight_addrs()[0], node.sql_addrs()[0]);
    limits(&node, &["--service-user", "svc"]);
    let ann = key_of(&create_key(&mut root, "ann", true));
    let svc = key_of(&create_key(&mut root, "svc", true));
    becomes("ann's statement over HTTP", &200, || sql_over_http(http, &ann).0);
    let mut c = Client::new(&node);
    assert!(ok(&login(&mut c, "ann", PASSWORD)));
    let mut b = Bi::connect(bi);
    let started = b.login("ann", PASSWORD, "app");
    assert!(signed_in(&started), "{started:?}");
    limits(&node, &["--ops-per-second", RATE]);
    // The node applies the limit a moment after Group 0 publishes it; from then on a burst meets it on every port.
    let statement = || Document::new().with("sql", "SELECT 1 AS one");
    until("the rate on the drivers' port", || {
        refused_in_burst(|| code(&c.run("admin", statement())) == Some(RATE_LIMITED)).then_some(())
    });
    assert!(
        refused_in_burst(
            || sqlstate(&b.query("SELECT 1 AS one")).as_deref() == Some(OVER_THE_LIMIT)
        ),
        "the BI port"
    );
    assert!(refused_in_burst(|| sql_over_http(http, &ann).1 == Some(RATE_LIMITED)), "POST /v1/sql");
    let id = node.node_id().0;
    assert!(
        refused_in_burst(|| sql_over_mcp(http, id, &ann).contains(OVER_THE_RATE)),
        "the MCP tool"
    );
    assert!(refused_in_burst(|| sql_over_flight(flight, &ann) == RESOURCE_EXHAUSTED), "Flight SQL");
    assert!(
        !refused_in_burst(|| sql_over_http(http, &svc).1 == Some(RATE_LIMITED)),
        "the service user is held by no limit"
    );
    node.stop();
}

/// 025 FR-079, T191: the connections of the BI port and of Flight SQL count in the tenant's `maxConnections` with
/// each other's, from the moment their user signs in: past it the BI port ends the start with 53300 and
/// Flight SQL's call answers `RESOURCE_EXHAUSTED`; a place frees when the connection closes.
#[test]
fn bi_and_flight_connections_count_in_the_tenants_max_connections() {
    let (node, mut root) = tenant_node();
    let (flight, bi) = (node.flight_addrs()[0], node.sql_addrs()[0]);
    let ann = key_of(&create_key(&mut root, "ann", true));
    becomes("ann's key on Flight SQL", &0, || sql_over_flight(flight, &ann));
    limits(&node, &["--max-connections", "1"]);
    // One BI connection holds the only place once the node applies the limit; the next one is refused as it signs in.
    let first = until("the limit on the BI port", || {
        let mut first = Bi::connect(bi);
        if !signed_in(&first.login("ann", PASSWORD, "app")) {
            return None;
        }
        let refused = Bi::connect(bi).login("ann", PASSWORD, "app");
        (sqlstate(&refused).as_deref() == Some(OVER_THE_LIMIT)).then_some(first)
    });
    // So is Flight SQL's first call that signs in.
    assert_eq!(sql_over_flight(flight, &ann), RESOURCE_EXHAUSTED);
    drop(first);
    // Once it closed, a connection of Flight SQL takes the place, and the BI port refuses the next one.
    let held = until("the place free for Flight SQL", || {
        let mut h2 = flight_client::H2::connect(flight);
        (flight_call(&mut h2, &ann) == 0).then_some(h2)
    });
    let refused = Bi::connect(bi).login("ann", PASSWORD, "app");
    assert_eq!(sqlstate(&refused).as_deref(), Some(OVER_THE_LIMIT), "{refused:?}");
    drop(held);
    until("the place free for the BI port", || {
        signed_in(&Bi::connect(bi).login("ann", PASSWORD, "app")).then_some(())
    });
    node.stop();
}

/// 025 FR-079, T191: a connection of Flight SQL counts among `--maxConns` (`net.maxIncomingConnections`) with those of
/// the clients' port and of the BI port; past it, a new connection on either SQL port is closed at once.
#[test]
fn flight_connections_count_in_max_conns_with_the_clients_and_the_bi_ports() {
    // Root's connection, one of Flight SQL and one of the BI port fill the three places.
    let (node, mut root) = tenant_node_with(Some(3));
    let (flight, bi) = (node.flight_addrs()[0], node.sql_addrs()[0]);
    let ann = key_of(&create_key(&mut root, "ann", true));
    let mut held = flight_client::H2::connect(flight);
    becomes("ann's key on Flight SQL", &0, || flight_call(&mut held, &ann));
    let mut b = Bi::connect(bi);
    assert!(signed_in(&b.login("ann", PASSWORD, "app")));
    assert!(!stays_open(flight), "Flight SQL past --maxConns");
    assert!(!stays_open(bi), "the BI port past --maxConns");
    drop(held);
    until("a place again on Flight SQL", || stays_open(flight).then_some(()));
    drop(b);
    node.stop();
}

/// The body of `r` as text.
fn text(r: &Response) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

/// A cursor of a tenant's user through REST (019 contract `rest-api.md`): its `next` link gives the next batch, by the
/// names the tenant gives its databases, and closing it works the same.
#[test]
fn a_tenant_users_rest_cursor_follows_its_next_link() {
    let (node, mut root) = tenant_node();
    let at = node.http_addrs()[0];
    let docs =
        Value::Array((0..5).map(|i| Value::Document(Document::new().with("_id", i))).collect());
    let insert =
        Document::new().with("insert", "items").with("documents", docs).with("$tenant", TENANT);
    assert!(ok(&root.run("shop", insert)));
    let key = key_of(&create_key(&mut root, "ann", true));
    let bearer = format!("Bearer {key}");
    let find = Request::new("POST", "/v1/databases/shop/collections/items/find")
        .header("Authorization", &bearer)
        .header("Content-Type", "application/json")
        .body(br#"{"filter":{},"sort":{"_id":1},"batchSize":2}"#.to_vec());
    let first = send(at, find);
    assert_eq!(first.status, 200, "{}", text(&first));
    let body = text(&first);
    let next =
        body.split("\"next\":\"").nth(1).and_then(|r| r.split('"').next()).unwrap().to_owned();
    let more = send(at, Request::new("GET", &next).header("Authorization", &bearer));
    assert_eq!(more.status, 200, "{}", text(&more));
    assert!(text(&more).contains("\"nextBatch\":[{\"_id\":2},{\"_id\":3}]"), "{}", text(&more));
    let cursor = next.split('?').next().unwrap().to_owned();
    let closed = send(at, Request::new("DELETE", &cursor).header("Authorization", &bearer));
    assert_eq!(closed.status, 200, "{}", text(&closed));
    node.stop();
}

#[test]
fn the_key_past_max_api_keys_is_refused_whoever_asks_and_the_service_user_has_no_cap() {
    let (node, mut root) = tenant_node();
    limits(&node, &["--max-api-keys", "2", "--service-user", "svc"]);
    let mut ann = Client::new(&node);
    assert!(ok(&login(&mut ann, "ann", PASSWORD)));
    // Once the node has the cap, the third key is refused.
    becomes("the cap", &Some(UNAUTHORIZED), || code(&create_key(&mut ann, "ann", false)));
    let listed = ann.run("admin", Document::new().with("listApiKeys", 1));
    let Some(Value::Array(keys)) = listed.get("keys") else { panic!("{listed:?}") };
    assert_eq!(keys.len(), 2, "{listed:?}");
    // The default tenant with `$tenant` is refused as well.
    assert_eq!(code(&create_key(&mut root, "ann", true)), Some(UNAUTHORIZED));
    // The service user's keys count for no cap, and take no place of Ann's.
    for _ in 0..3 {
        assert!(ok(&create_key(&mut root, "svc", true)));
    }
    assert_eq!(code(&create_key(&mut root, "ann", true)), Some(UNAUTHORIZED));
    // A higher cap lets one more through.
    limits(&node, &["--max-api-keys", "3"]);
    becomes("the higher cap", &true, || ok(&create_key(&mut ann, "ann", false)));
    assert_eq!(code(&create_key(&mut ann, "ann", false)), Some(UNAUTHORIZED));
    node.stop();
}

/// The `$where` that runs [`TURNS`] turns for each document.
fn slow_filter() -> String {
    format!("function() {{ for (var i = 0; i < {TURNS}; i++) {{}} return true; }}")
}

/// A `find` of `c` whose filter runs [`TURNS`] turns for each document.
fn slow(c: &mut Client, max: Option<i64>) -> Document {
    let mut find = Document::new()
        .with("find", "c")
        .with("filter", Document::new().with("$where", slow_filter()));
    if let Some(m) = max {
        find.push("maxTimeMS", m);
    }
    c.run("app", find)
}

fn ms(n: i64) -> Duration {
    Duration::from_millis(u64::try_from(n).unwrap())
}

#[test]
fn the_tenant_max_time_ms_caps_its_commands_but_not_a_change_stream_or_a_commit() {
    let (node, mut root) = tenant_node();
    let mut ann = Client::new(&node);
    assert!(ok(&login(&mut ann, "ann", PASSWORD)));
    let insert = Document::new().with("insert", "c").with("documents", docs(0..SLOW_DOCS));
    assert!(ok(&ann.run("app", insert)));
    // Without a cap the slow command ends, well past the cap.
    let at = Instant::now();
    let r = slow(&mut ann, None);
    let uncapped = at.elapsed();
    assert!(ok(&r), "{r:?}");
    // A plain cursor opened before the cap, with one document of its slow filter read.
    let one = Document::new()
        .with("find", "c")
        .with("filter", Document::new().with("$where", slow_filter()))
        .with("batchSize", 1);
    let r = ann.run("app", one);
    let Some(Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
    let Some(Value::Int64(plain)) = cursor.get("id") else { panic!("{cursor:?}") };
    let plain = *plain;
    let cap = TENANT_MAX_TIME_MS.to_string();
    limits(&node, &["--max-time-ms", &cap]);
    // A command that gives none receives the tenant's, and a larger one is cut to it.
    becomes("the cap", &Some(MAX_TIME_MS_EXPIRED), || code(&slow(&mut ann, None)));
    let at = Instant::now();
    assert_eq!(code(&slow(&mut ann, Some(LARGE_MAX_TIME_MS))), Some(MAX_TIME_MS_EXPIRED));
    assert!(at.elapsed() < uncapped, "{:?} against {uncapped:?}", at.elapsed());
    // The `getMore` of a cursor that does not wait for data is held by the cap too.
    let more = Document::new().with("getMore", plain).with("collection", "c");
    assert_eq!(code(&ann.run("app", more)), Some(MAX_TIME_MS_EXPIRED));
    // The default tenant is held by none.
    assert!(ok(&slow(&mut root, None)));
    // The `getMore` of a change stream waits for its own `maxTimeMS`, past the cap.
    let stage = Document::new().with("$changeStream", Document::new());
    let open = Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(vec![Value::Document(stage)]))
        .with("cursor", Document::new());
    let r = ann.run("app", open);
    assert!(ok(&r), "{r:?}");
    let Some(Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
    let Some(Value::Int64(id)) = cursor.get("id") else { panic!("{cursor:?}") };
    assert!(batch(&r, "firstBatch").is_empty(), "{r:?}");
    let wait = TENANT_MAX_TIME_MS * 4;
    let more = Document::new().with("getMore", *id).with("collection", "c").with("maxTimeMS", wait);
    let at = Instant::now();
    let r = ann.run("app", more);
    assert!(ok(&r), "{r:?}");
    assert!(at.elapsed() >= ms(wait / 2), "{:?}", at.elapsed());
    // Nor the `getMore` of a tailable cursor that waits for data.
    let capped = Document::new().with("create", "log").with("capped", true).with("size", 4096);
    assert!(ok(&ann.run("app", capped)));
    let insert = Document::new().with("insert", "log").with("documents", docs(0..1));
    assert!(ok(&ann.run("app", insert)));
    let tail = Document::new()
        .with("find", "log")
        .with("tailable", true)
        .with("awaitData", true)
        .with("batchSize", 1);
    let r = ann.run("app", tail);
    let Some(Value::Document(cursor)) = r.get("cursor") else { panic!("{r:?}") };
    let Some(Value::Int64(id)) = cursor.get("id") else { panic!("{cursor:?}") };
    let more =
        Document::new().with("getMore", *id).with("collection", "log").with("maxTimeMS", wait);
    let at = Instant::now();
    let r = ann.run("app", more);
    assert!(ok(&r), "{r:?}");
    assert!(at.elapsed() >= ms(wait / 2), "{:?}", at.elapsed());
    // Committing a transaction is held by no cap either. Its write is: on a busy machine it may
    // pass the cap, which ends the transaction with a write error, and the transaction starts
    // again with the next number, as a driver does.
    let lsid = Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![3; 16] });
    let txn = |cmd: Document, number: i64| {
        cmd.with("lsid", lsid.clone())
            .with("txnNumber", Value::Int64(number))
            .with("autocommit", false)
    };
    let mut number = 0;
    let number = until("a transaction whose write fits in the cap", || {
        number += 1;
        let insert = Document::new().with("insert", "c").with("documents", docs(100..101));
        let r = ann.run("app", txn(insert, number).with("startTransaction", true));
        assert!(ok(&r), "{r:?}");
        r.get("writeErrors").is_none().then_some(number)
    });
    let commit = txn(Document::new().with("commitTransaction", 1), number)
        .with("maxTimeMS", LARGE_MAX_TIME_MS);
    let r = ann.run("admin", commit);
    assert!(ok(&r), "{r:?}");
    node.stop();
}
