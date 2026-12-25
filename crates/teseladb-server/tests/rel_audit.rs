//! What the relational SQL leaves in the audit of a node (036 FR-014, 013 `contracts/audit-log.md`): who comes in or cannot,
//! each statement with its values taken out and its error, and who leaves, by the port of the SQL and by that of HTTP.
#![cfg(target_os = "linux")]

mod common;
#[path = "common/rel_client.rs"]
mod rel_client;
#[path = "common/statements.rs"]
mod statements;

use std::net::SocketAddr;

use common::{DataDir, READY, config, until};
use rel_client::{Client, state};
use statements::{OWNER, ROOT, Statements, Who};
use teseladb_auth::audit::{Destination, Format};
use teseladb_http::server::Settings;
use teseladb_io::engine::disk::DiskPlace;
use teseladb_names::rel::PRODUCT_LOWER;
use teseladb_server::audit_log::{AuditLog, AuditOpts};
use teseladb_server::http_listener::HttpPortConfig;
use teseladb_server::node::{Node, NodeConfig};
use teseladb_server::rel::{Access, RelPortConfig};
use teseladb_server::service_config::ServiceConfig;

struct Started {
    node: Node,
    path: String,
    _dir: DataDir,
}

fn start(name: &str, access: Access) -> Started {
    let dir = DataDir::new(name);
    std::fs::create_dir_all(&dir.0).unwrap();
    let path = dir.0.join("audit.json").to_str().unwrap().to_owned();
    let opts = AuditOpts {
        destination: Some(Destination::File.name().to_owned()),
        format: Some(Format::Json.name().to_owned()),
        path: Some(path.clone()),
        ..AuditOpts::default()
    };
    let audit = AuditLog::open(&opts).unwrap();
    let local = SocketAddr::from(([127, 0, 0, 1], 0));
    let base = config(Vec::new());
    let auth = !access.insecure;
    let service = ServiceConfig { auth, audit, ..ServiceConfig::default() };
    let http = HttpPortConfig { addrs: vec![local], tls: None, settings: Settings::default() };
    let rel = RelPortConfig { addrs: vec![local], tls: None, access };
    let config = NodeConfig { service, http: Some(http), rel: Some(rel), ..base };
    let node = Node::start(config, DiskPlace::Memory, None).unwrap();
    assert!(node.wait_ready(READY));
    Started { node, path, _dir: dir }
}

impl Started {
    /// The lines of a type that have a text, once there is one.
    fn lines(&self, kind: &str, with: &str) -> Vec<String> {
        self.first_lines(kind, with, 1)
    }

    /// The same, once there are some: the node writes them after it answers.
    fn first_lines(&self, kind: &str, with: &str, count: usize) -> Vec<String> {
        let mark = format!(r#""atype" : "{kind}""#);
        until(&format!("a line {kind} with {with}"), || {
            let all = std::fs::read_to_string(&self.path).unwrap_or_default();
            let found: Vec<String> = all
                .lines()
                .filter(|l| l.contains(&mark) && l.contains(with))
                .map(str::to_owned)
                .collect();
            (found.len() >= count).then_some(found)
        })
    }
}

#[test]
fn the_statements_of_a_connection_are_in_the_audit_without_their_values() {
    let on = start("rel-audit", Access { insecure: true, ..Access::default() });
    let mut c = Client::new(on.node.rel_addrs()[0]);
    assert_eq!(state(&c.query("select 'secretword', 41")), None);
    assert_eq!(
        state(&c.query("select nothing from pg_class where relname = 'secretword'")).as_deref(),
        Some("42703")
    );
    let user = format!(r#"{{ "user" : "{PRODUCT_LOWER}", "db" : "admin" }}"#);
    let mechanism = format!(r#""user" : "{PRODUCT_LOWER}", "db" : "admin", "mechanism" : "trust""#);
    assert_eq!(on.lines("authenticate", &mechanism).len(), 1);
    let good = on.lines("sqlStatement", "?, ?");
    assert!(
        good.len() == 1 && good[0].contains(&user) && good[0].contains(r#""result" : 0"#),
        "{good:?}"
    );
    let bad = on.lines("sqlStatement", r#""sqlState" : "42703""#);
    assert!(bad.len() == 1 && bad[0].contains("relname = ?"), "{bad:?}");
    drop(c);
    on.lines("logout", &user);
    let all = std::fs::read_to_string(&on.path).unwrap();
    assert!(!all.contains("secretword"), "{all}");
    on.node.stop();
}

#[test]
fn a_role_that_asks_by_http_has_its_name_in_the_audit() {
    let on = start("rel-audit-http", Access { password: Some(OWNER.into()), ..Access::default() });
    let asks = Statements { at: on.node.http_addrs()[0], node: on.node.node_id().0 };
    asks.wait_made();
    asks.rows(ROOT, "create role ana login password 'hers'", "");
    asks.rows(Who("ana", "hers"), "select 1", "");
    assert_eq!(asks.sql(Who("ana", "his"), "select 1", "").0, 401);
    let ana = r#"{ "user" : "ana", "db" : "admin" }"#;
    let asked = on.lines("httpRequest", ana);
    assert!(asked.len() == 1 && asked[0].contains(r#""route" : "/v1/sql""#), "{asked:?}");
    let password = r#""user" : "ana", "db" : "admin", "mechanism" : "password""#;
    let proved = on.first_lines("authenticate", password, 2);
    let results: Vec<bool> = proved.iter().map(|l| l.contains(r#""result" : 0"#)).collect();
    assert_eq!(results, [true, false], "{proved:?}");
    assert!(!std::fs::read_to_string(&on.path).unwrap().contains("hers"));
    on.node.stop();
}
