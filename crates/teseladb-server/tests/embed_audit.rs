//! 026 T191 (FR-078, 013 `contracts/audit-log.md`): on a node with an audit log, the configuration of a provider, the
//! creation, change and drop of an index that sends text out of the cluster, and `embed()` with a provider's model each
//! leave their line, with the model and the number of texts, never a text or a key. The provider is a local fake over
//! TLS with a test authority; no real provider is called.
#![cfg(target_os = "linux")]

#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[path = "common/mod.rs"]
mod common;
#[path = "common/fake_provider.rs"]
mod fake_provider;

use common::{READY, ok, until};
use fake_provider::*;
use teseladb_auth::audit::{Destination, Format};
use teseladb_bson::Document;
use teseladb_server::audit_log::{AuditLog, AuditOpts};

/// The lines of the audit file at `path`.
fn lines(path: &str) -> Vec<String> {
    std::fs::read_to_string(path)
        .map_or_else(|_| Vec::new(), |t| t.lines().map(str::to_owned).collect())
}

/// The lines of action type `atype`.
fn of(path: &str, atype: &str) -> Vec<String> {
    let mark = format!(r#""atype" : "{atype}""#);
    lines(path).into_iter().filter(|l| l.contains(&mark)).collect()
}

#[test]
fn what_sends_text_out_of_the_cluster_leaves_its_audit_lines() {
    let _log = NodeLog;
    let dir = std::env::temp_dir().join(format!("teseladb-embed-audit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("audit.json").to_str().unwrap().to_owned();
    let opts = AuditOpts {
        destination: Some(Destination::File.name().to_owned()),
        format: Some(Format::Json.name().to_owned()),
        path: Some(path.clone()),
        ..AuditOpts::default()
    };
    let audit = AuditLog::open(&opts).unwrap().unwrap();
    let (node, mut c, _asked, _control) = setup_with(move || {
        start_shaped(move |mut cfg| {
            if let Some(client) = cfg.client.as_mut() {
                client.audit = Some(audit);
            }
            cfg
        })
    });
    assert!(node.wait_sql_ready(READY));
    let set = until("the provider's line", || {
        let l = of(&path, "setEmbeddingProvider");
        (!l.is_empty()).then_some(l)
    });
    assert!(set[0].contains(r#""name" : "remote""#), "{set:?}");
    assert!(set[0].contains(r#""changed" : [ "#), "{set:?}");

    // An index of the provider's model: created, changed and dropped.
    let r = c.run(DB, Document::new().with("create", "pets"));
    assert!(ok(&r), "{r:?}");
    create_index(&mut c, "pets", "ae", chunked_definition(64));
    let r = c.run(
        DB,
        Document::new()
            .with("updateSearchIndex", "pets")
            .with("name", "ae")
            .with("definition", chunked_definition(32)),
    );
    assert!(ok(&r), "{r:?}");
    let r = c.run(DB, Document::new().with("dropSearchIndex", "pets").with("name", "ae"));
    assert!(ok(&r), "{r:?}");
    let changes = until("the index's three lines", || {
        let l = of(&path, "embeddingIndexChange");
        (l.len() >= 3).then_some(l)
    });
    for (line, operation) in changes.iter().zip(["create", "update", "drop"]) {
        let want = format!(
            r#""param" : {{ "ns" : "{DB}.pets", "indexName" : "ae", "operation" : "{operation}", "model" : "{MODEL}", "provider" : "remote" }}"#
        );
        assert!(line.contains(&want), "{line}");
    }

    // `embed()` of the SQL with the provider's model: one line with the number of texts, without them.
    let sql = format!("SELECT embed('{MODEL}', 'cat secretword dog') AS v");
    let r = c.run(DB, Document::new().with("sql", sql).with("maxTimeMS", 60_000));
    assert!(ok(&r), "{r:?}");
    let uses = until("the use's line", || {
        let l = of(&path, "embeddingModelUse");
        (!l.is_empty()).then_some(l)
    });
    let want = format!(
        r#""param" : {{ "source" : "embed", "model" : "{MODEL}", "provider" : "remote", "texts" : 1 }}"#
    );
    assert!(uses[0].contains(&want), "{uses:?}");

    let all = lines(&path).join("\n");
    assert!(!all.contains("secretword"), "no text in the audit");
    for salt in [1, 2] {
        assert!(!all.contains(&test_key(salt)), "no key in the audit");
    }
    node.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
