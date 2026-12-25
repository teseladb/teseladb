//! `teseladb mcp` over standard input and output against the HTTP port of a running node (019 FR-020; 039, contract
//! `retire.md`): a role signs in with its password, with and without TLS, and what stops it.
#![cfg(target_os = "linux")]

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;

use common::{DataDir, READY, config, until};
use teseladb_http::server::Settings;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::cli::TlsOpts;
use teseladb_server::http_listener::HttpPortConfig;
use teseladb_server::mcp_stdio::{self, McpOpts, PASSWORD_VAR, USER_VAR};
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::pki::{self, Pki, PkiParams};
use teseladb_server::rel::{Access, RelPortConfig};
use teseladb_server::tls_port::{self, TlsPort};
use teseladb_x509::ext::GeneralName;

/// The password of the initial role.
const OWNER: &str = "of the owner: with a colon";

fn start(tls: Option<TlsPort>) -> (Node, SocketAddr) {
    let local = SocketAddr::from(([127, 0, 0, 1], 0));
    let access = Access { password: Some(OWNER.into()), ..Access::default() };
    let http = HttpPortConfig { addrs: vec![local], tls, settings: Settings::default() };
    let rel = RelPortConfig { addrs: vec![local], tls: None, access };
    let config = NodeConfig { http: Some(http), rel: Some(rel), ..config(Vec::new()) };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    let at = node.http_addrs()[0];
    (node, at)
}

/// The code, the output and the errors of the command as the initial role.
fn run(o: &McpOpts, password: &str, input: &str) -> (i32, String, String) {
    let var = |name: &str| match name {
        USER_VAR => Some(PRODUCT_LOWER.to_owned()),
        PASSWORD_VAR => Some(password.to_owned()),
        _ => None,
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = mcp_stdio::run(o, &mut input.as_bytes(), &mut out, &mut err, var);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// A call of the tool, whose metadata has other fields.
fn call(id: u32, text: &str, meta: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"_meta":{{{meta}}},"name":"sql","arguments":{{"database":"{PRODUCT_LOWER}","sql":"{text}"}}}}}}"#
    ) + "\n"
}

const STATELESS: &str = r#""io.modelcontextprotocol/protocolVersion":"2026-07-28""#;
const OPEN: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    "\n\n",
);

/// Waits for the cluster to be made, which happens after the ports are open.
fn wait_made(o: &McpOpts) {
    until("the cluster", || {
        let (code, out, _) = run(o, OWNER, &call(1, "select 1 as one", STATELESS));
        (code == 0 && out.contains(r#""isError":false"#)).then_some(())
    });
}

/// The rows come back, and those of a session too, which is lost if the command does not keep it.
fn works(o: &McpOpts, warned: &str) {
    wait_made(o);
    let input = call(1, "select current_user as who", STATELESS);
    let (code, out, err) = run(o, OWNER, &input);
    assert_eq!((code, err.as_str()), (0, warned), "{out}");
    let row = format!(r#""rows":[{{"who":"{PRODUCT_LOWER}"}}]"#);
    assert!(out.contains(&row), "{out}");
    let progress = call(2, "select n from generate_series(1, 9) as n", r#""progressToken":"p""#);
    let (code, out, err) = run(o, OWNER, &format!("{OPEN}{progress}"));
    assert_eq!((code, err.as_str()), (0, warned), "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    assert!(lines[0].contains(r#""protocolVersion":"2025-06-18""#), "{out}");
    assert!(lines[1].contains("notifications/progress"), "{out}");
    assert!(lines[2].contains(r#""id":2"#) && lines[2].contains(r#""count":9"#), "{out}");
    let (code, out, err) = run(o, "another", &input);
    let refused = format!("{warned}teseladb mcp: the node refused the credential (401)\n");
    assert_eq!((code, out.as_str(), err), (1, "", refused));
}

#[test]
fn a_role_signs_in_without_encryption_and_is_warned() {
    let (_node, at) = start(None);
    let o = McpOpts { uri: format!("http://{at}"), ca_file: None, certificate_key_file: None };
    works(
        &o,
        "teseladb mcp: the password of TESELADB_PASSWORD travels without encryption over http://\n",
    );
}

/// A CA with a certificate for `localhost`, in `dir`.
fn made_pki(dir: &DataDir) -> Pki {
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let names = vec![GeneralName::Dns("localhost".into())];
    let params = PkiParams { now: i64::try_from(now).unwrap(), node_names: names };
    pki::load_or_create(&dir.0, &params, &mut |b| teseladb_sys::fill_random(b)).unwrap()
}

#[test]
fn a_role_signs_in_over_tls_to_a_node_of_its_authority() {
    let dir = DataDir::new("mcp-stdio");
    let pki = made_pki(&dir);
    let file = |name: &str, text: &str| -> Option<PathBuf> {
        let path = dir.0.join(name);
        std::fs::write(&path, text).unwrap();
        Some(path)
    };
    let (_node, at) = start(Some(tls_port::build(&TlsOpts::default(), &pki).unwrap()));
    let uri = format!("https://localhost:{}", at.port());
    let ca_file = file("authority.pem", &pki.ca.to_pem());
    let o = McpOpts { uri, ca_file, certificate_key_file: None };
    works(&o, "");

    let other = DataDir::new("mcp-stdio-other");
    let other = file("other.pem", &made_pki(&other).ca.to_pem());
    for (ca_file, said) in [
        (None, "needs --tlsCAFile"),
        (Some(dir.0.join("nope.pem")), "--tlsCAFile"),
        (file("text.pem", "not a certificate"), "no certificate in the file"),
        (other, "localhost:"),
    ] {
        let (code, out, err) = run(&McpOpts { ca_file, ..o.clone() }, OWNER, OPEN);
        assert!(code == 1 && out.is_empty() && err.contains(said), "{said}: {err}");
    }
    let (code, _, err) = run(&McpOpts { uri: "ftp://h".into(), ..o }, OWNER, OPEN);
    assert!(code == 1 && err.contains("https:// or http://"), "{err}");
}
