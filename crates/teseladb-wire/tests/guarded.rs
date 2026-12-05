//! The backend an operation runs over (`ops::Guarded`): each call to the node goes through as it
//! is once the operation is neither killed nor past its time limit, and none goes after that
//! (005 FR-020, 007 FR-025).

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_meta::command::Group0Command;
use teseladb_meta::security::Principal;
use teseladb_range::intents::IntentOp;
use teseladb_types::{GroupId, NodeId};
use teseladb_wire::commands::write_block::WriteGate;
use teseladb_wire::commands::{Backend, Shared};
use teseladb_wire::ops::{Guarded, Op, op_type};

/// `MaxTimeMSExpired`.
const MAX_TIME: i32 = 50;
/// `Interrupted`.
const INTERRUPTED: i32 = 11601;

fn op(deadline_ms: Option<u64>) -> Op {
    Op {
        conn: 1,
        client: None,
        metadata: None,
        app_name: None,
        op: op_type("find"),
        ns: "db.c".to_owned(),
        command: Document::new(),
        started_ms: 0,
        deadline_ms,
        killed: false,
        interrupt: None,
        user: None,
        tenant: 0,
        privileges: None,
        roles: None,
        desc: None,
        progress: None,
        metrics: None,
    }
}

#[test]
fn a_live_operation_reaches_the_node_with_each_call() {
    let mut m = Mem::new();
    m.tenants = vec![(7, "acme".to_owned())];
    m.fcv_limit = Some("8.3".to_owned());
    let shared = Shared::default();
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
    let mut g = Guarded::new(&mut m, &shared, id);
    assert_eq!(g.database_mark("db").unwrap(), None);
    assert_eq!(g.tenant_named("acme").unwrap(), Some(7));
    assert_eq!(g.voters(b"a", b"b").unwrap(), 3);
    let (_, found) = g.read_versions(&[b"k".to_vec()]).unwrap();
    assert_eq!(found, [None]);
    assert!(g.transact(teseladb_hlc::Hlc { physical: 1, logical: 0 }, Vec::new(), None).is_ok());
    assert_eq!(g.write_gate().unwrap(), WriteGate::default());
    assert!(g.gate_everywhere(WriteGate::default()).unwrap());
    assert_eq!(g.fcv_limit().unwrap().as_deref(), Some("8.3"));
    assert!(g.config_documents("settings").unwrap().is_empty());
    assert!(g.config_settings_write(Vec::new()).is_err(), "a node alone keeps no settings");
    let _ = g.process();
    g.log_warning(1, "w", &Document::new());
    g.rotate_certificates(Some("now")).unwrap();
    assert!(g.search_indexes(1).unwrap().is_empty());
    let zero = teseladb_hlc::Hlc { physical: 0, logical: 0 };
    assert!(g.changes(b"a", b"b", zero).is_ok());
    g.set_read_preference(None);
    let refused = g.request_shutdown().unwrap_err();
    assert_eq!(refused.errmsg, "this node cannot be shut down");
    g.log_slow_query(&Document::new().with("ns", "db.c"));
    // A key the node keeps is found and its version read.
    let put = IntentOp::Put { value_type: 3, value: b"v".to_vec() };
    g.transact(zero, vec![(b"k".to_vec(), put)], None).unwrap();
    let (_, found) = g.read_versions(&[b"k".to_vec(), b"none".to_vec()]).unwrap();
    assert_eq!((found[0].is_some(), found[1].is_some()), (true, false));
    assert!(g.fence(b"x", b"y", true).is_ok());
    assert_eq!(g.range_changes(b"a", b"b", zero, None).unwrap().len(), 1);
    assert!(g.route_entries().unwrap().is_empty());
    let hint = Group0Command::SetLeaderHint { group: GroupId(1), node: NodeId(2), term: 0 };
    assert!(g.range_order(hint).is_ok());
    let id = teseladb_meta::security::string_id("absent");
    assert_eq!(g.principal_by_id(Principal::ApiKey, &id).unwrap(), None);
    assert!(g.txn_wait_clock(1));
    drop(g);
    assert_eq!(m.range_orders.len(), 1);
    assert_eq!(m.fences.len(), 1);
    assert_eq!((m.database_marks, m.logged.len(), m.rotations.len()), (1, 2, 1));
    // The operation ended: the node takes the next command.
    let r = m.run("db", doc(&[("find", Value::from("c"))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0));
}

/// 026 FR-030, FR-017: the search index commands of an operation check their definitions against
/// the node's catalog of embedding models for the operation's tenant, not against an empty one.
#[test]
fn an_operation_asks_the_node_for_the_embedding_catalog_of_its_tenant() {
    use teseladb_wire::commands::search_indexes::EmbedCatalog;
    let mut m = Mem::new();
    m.embed_catalog = EmbedCatalog { provider_configured: true, ..EmbedCatalog::default() };
    let shared = Shared::default();
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(Op { tenant: 7, ..op(None) });
    let mut g = Guarded::new(&mut m, &shared, id);
    assert!(g.embed_catalog(7).unwrap().provider_configured, "the node's catalog");
    drop(g);
    assert_eq!(m.embed_catalog_asked, vec![7]);
    // A killed operation does not ask.
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
    assert!(teseladb_wire::commands::hot::of(&shared).ops.kill(id));
    let mut g = Guarded::new(&mut m, &shared, id);
    assert_eq!(g.embed_catalog(0).unwrap_err().code.code, INTERRUPTED);
}

#[test]
fn an_operation_past_its_time_or_killed_stops_before_the_node() {
    let mut m = Mem::new();
    let shared = Shared::default();
    // The time limit ends at the node's clock now.
    let now_ms = m.now_micros() / 1000;
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op(Some(now_ms)));
    let mut g = Guarded::new(&mut m, &shared, id);
    let e = g.voters(b"a", b"b").unwrap_err();
    assert_eq!(e.code.code, MAX_TIME);
    drop(g);
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
    assert!(teseladb_wire::commands::hot::of(&shared).ops.kill(id));
    let mut g = Guarded::new(&mut m, &shared, id);
    assert_eq!(g.tenant_named("x").unwrap_err().code.code, INTERRUPTED);
    assert!(!g.txn_pause());
    assert!(!g.txn_wait_clock(1), "a killed operation waits for no clock");
}

#[test]
fn a_read_of_several_spans_goes_to_the_node_as_one_and_counts_its_documents() {
    use teseladb_keys::space::KeyBuilder;
    use teseladb_range::read::ReadConcern;
    use teseladb_wire::commands::Span;
    let mut m = Mem::new();
    let keys: Vec<Vec<u8>> = [b"a", b"b", b"c"]
        .iter()
        .map(|pk| KeyBuilder::document_of_pk(1, 2, *pk).as_bytes().to_vec())
        .collect();
    for k in &keys {
        m.data.insert(k.clone(), b"doc".to_vec());
    }
    let spans: Vec<Span> = keys
        .iter()
        .map(|k| Span {
            start: k.clone(),
            end: [k.as_slice(), &[0]].concat(),
            limit: 1,
            backward: false,
        })
        .collect();
    let shared = Shared::default();
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
    let mut g = Guarded::new(&mut m, &shared, id);
    let rows = g.scan_spans(&spans, ReadConcern::Local).unwrap();
    drop(g);
    assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), [1, 1, 1]);
    // One trip with the three spans: the node sends them to their ranges together (010 T053).
    assert_eq!((m.span_reads, m.spans_batched), (1, 3));
    assert_eq!(
        teseladb_wire::commands::hot::of(&shared).ops.with(id, |t| t.take_report(id)).docs,
        3
    );
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
    assert!(teseladb_wire::commands::hot::of(&shared).ops.kill(id));
    let mut g = Guarded::new(&mut m, &shared, id);
    let e = g.scan_spans(&spans, ReadConcern::Local).unwrap_err();
    assert_eq!(e.code.code, INTERRUPTED);
    drop(g);
    assert_eq!(m.span_reads, 1, "a killed operation reads nothing");
}

#[test]
fn a_kill_of_an_operation_stops_its_calls_also_after_an_inner_one_on_its_thread_ended() {
    let mut m = Mem::new();
    let shared = Shared::default();
    // Killed before it starts (a refused command): its first call stops.
    let refused =
        teseladb_wire::commands::hot::of(&shared).ops.begin(Op { killed: true, ..op(None) });
    let e = Guarded::new(&mut m, &shared, refused).database_mark("db").unwrap_err();
    assert_eq!(e.code.code, INTERRUPTED);
    teseladb_wire::commands::hot::of(&shared).ops.end(refused);
    let outer = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
    let mut m2 = Mem::new();
    let mut g = Guarded::new(&mut m, &shared, outer);
    assert!(g.database_mark("db").is_ok());
    {
        // An operation inside it, on the same thread: `killOp` of the outer one while it runs.
        let inner = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
        let mut h = Guarded::new(&mut m2, &shared, inner);
        assert!(teseladb_wire::commands::hot::of(&shared).ops.kill(outer));
        assert!(h.database_mark("db").is_ok(), "the inner operation was not killed");
        drop(h);
        teseladb_wire::commands::hot::of(&shared).ops.end(inner);
    }
    let e = g.database_mark("db").unwrap_err();
    assert_eq!(e.code.code, INTERRUPTED);
}

/// An operation's backend hands the node its clock, its last commit and its logins instead of
/// answering them with the trait's defaults, and a time limit set while it runs stops its next
/// call and the node's waits (008 FR-013, 013 FR-025, 006 FR-012).
#[test]
fn an_operation_hands_the_node_its_clock_commits_logins_and_time_limit() {
    use teseladb_hlc::Hlc;
    use teseladb_wire::commands::LdapLogin;
    let mut m = Mem::new();
    m.committed = Some(Hlc { physical: 3, logical: 0 });
    m.ldap = vec![("alice".to_owned(), b"pw".to_vec())];
    m.sts = Some((200, Vec::new()));
    let shared = Shared::default();
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
    let mut g = Guarded::new(&mut m, &shared, id);
    assert_eq!(g.last_commit(), Some(Hlc { physical: 3, logical: 0 }));
    g.observe_mark(Hlc { physical: 9, logical: 0 });
    assert_eq!(g.ldap_login("alice", b"pw").unwrap(), LdapLogin::LoggedIn);
    let req =
        teseladb_auth::aws::StsRequest { headers: Vec::new(), body: teseladb_auth::aws::STS_BODY };
    assert_eq!(g.aws_sts(&req).unwrap().0, 200);
    // The limit ends at the node's clock now.
    let now_ms = g.now_micros() / 1000;
    g.set_deadline(Some(now_ms));
    assert_eq!(g.voters(b"a", b"b").unwrap_err().code.code, MAX_TIME);
    drop(g);
    assert_eq!(m.observed, [Hlc { physical: 9, logical: 0 }]);
    assert_eq!(m.sts_requests.len(), 1);
    assert_eq!(m.last_deadline, Some(now_ms), "the node's waits end then too");
}

/// A statement of `SELECT 1`, with nothing to read.
fn statement() -> teseladb_wire::commands::sql::SqlJob {
    use teseladb_wire::commands::sql::{SqlJob, scan::Snapshot};
    SqlJob {
        statement: teseladb_sql::statement::Analysed::parse_all("SELECT 1").unwrap().remove(0),
        database: "db".to_owned(),
        session: None,
        parameters: Vec::new(),
        tables: Vec::new(),
        now_micros: 0,
        seed: 0,
        params: teseladb_wire::commands::server_params::SqlParams::default(),
        user: None,
        concern: teseladb_range::read::ReadConcern::Local,
        after_cluster_time: None,
        parameter_types: false,
        reader: Box::new(Snapshot::default()),
        explain: None,
        introspection: None,
        interrupt: None,
        searcher: None,
        passages: None,
        embedder: None,
    }
}

/// `killOp` of the operation of a `sql` command reaches its statement (025 FR-025): the statement carries the
/// operation's flag, which the node's driver reads between two steps, and a killed operation runs no statement.
#[test]
fn a_statement_carries_the_flag_kill_op_raises_for_its_operation() {
    let mut m = Mem::new();
    let shared = Shared::default();
    let id = teseladb_wire::commands::hot::of(&shared).ops.begin(op(None));
    let flag = teseladb_wire::commands::hot::of(&shared).ops.cancel(id);
    {
        let mut g = Guarded::new(&mut m, &shared, id);
        assert!(g.sql_run(statement()).is_ok());
        assert!(teseladb_wire::commands::hot::of(&shared).ops.kill(id));
        let e = g.sql_run(statement()).unwrap_err();
        assert_eq!(e.code.code, INTERRUPTED);
    }
    teseladb_wire::commands::hot::of(&shared).ops.end(id);
    assert_eq!(m.sql_interrupts.len(), 1, "a killed operation runs no statement");
    let carried = m.sql_interrupts[0].as_ref().expect("the operation's flag");
    assert!(std::sync::Arc::ptr_eq(carried, &flag.0));
    assert!(carried.load(std::sync::atomic::Ordering::SeqCst), "raised by the kill");
}
