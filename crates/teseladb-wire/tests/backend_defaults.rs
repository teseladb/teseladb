//! What a [`Backend`] answers when it implements only what it must: no LDAP, keytab, identity
//! provider or STS (013 FR-025), no leases of other nodes to kill, no user or privileges outside
//! an operation, and the default STS of AWS.

use std::collections::BTreeMap;

use teseladb_auth::users::{User, UserName};
use teseladb_bson::{Document, Value};
use teseladb_meta::catalog::{CatalogCommand, CollectionEntry, Namespace};
use teseladb_meta::command::SettingChange;
use teseladb_meta::indexes::{IndexCommand, IndexEntry};
use teseladb_meta::security::{Principal, SecurityError, SecurityOp};
use teseladb_range::ack::WriteConcern;
use teseladb_range::read::ReadConcern;
use teseladb_wire::commands::config_settings::SettingsWrite;
use teseladb_wire::commands::diagnostics::ProcessFacts;
use teseladb_wire::commands::session::KillScope;
use teseladb_wire::commands::write_block::WriteGate;
use teseladb_wire::commands::{Backend, LdapLogin, Shared, Versions, WriteOp};
use teseladb_wire::error::{
    AUTHENTICATION_FAILED, CommandError, ILLEGAL_OPERATION, INTERNAL_ERROR, OPERATION_FAILED,
};
use teseladb_wire::ops::{Guarded, Op, op_type};

const NOW_MS: u64 = 1_700_000_000_000;

/// A node with only the required methods; the stored user, when set, is that document, and the
/// reads find `rows` (each value of type [`VALUE_TYPE`]).
#[derive(Default)]
struct Bare {
    stored_user: Option<Vec<u8>>,
    rows: BTreeMap<Vec<u8>, Vec<u8>>,
}

/// The value type of every row of [`Bare`]: not a document's, so that reads give it as stored.
const VALUE_TYPE: u8 = 9;

fn none() -> CommandError {
    CommandError::new(INTERNAL_ERROR, "not in this test")
}

impl Bare {
    /// At most `limit` rows of `[start, end)` in key order (an empty `end`: to the last key).
    fn rows_in(&self, start: &[u8], end: &[u8], limit: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.rows
            .iter()
            .filter(|(k, _)| k.as_slice() >= start && (end.is_empty() || k.as_slice() < end))
            .take(limit)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

impl Backend for Bare {
    fn collection(&mut self, _ns: &Namespace) -> Result<Option<CollectionEntry>, CommandError> {
        Ok(None)
    }
    fn collections(&mut self) -> Result<Vec<(Namespace, CollectionEntry)>, CommandError> {
        Ok(Vec::new())
    }
    fn databases(&mut self) -> Result<Vec<String>, CommandError> {
        Ok(Vec::new())
    }
    fn database_mark(&mut self, _db: &str) -> Result<Option<teseladb_hlc::Hlc>, CommandError> {
        Ok(None)
    }
    fn catalog_write(
        &mut self,
        _cmd: CatalogCommand,
    ) -> Result<Option<CollectionEntry>, CommandError> {
        Err(none())
    }
    fn indexes(&mut self, _collection: u32) -> Result<Vec<IndexEntry>, CommandError> {
        Ok(Vec::new())
    }

    fn search_indexes(
        &mut self,
        _collection: u32,
    ) -> Result<Vec<teseladb_meta::indexes::SearchIndexEntry>, CommandError> {
        Ok(Vec::new())
    }
    fn index_write(&mut self, _cmd: IndexCommand) -> Result<(), CommandError> {
        Err(none())
    }
    fn write(&mut self, _op: WriteOp) -> Result<Vec<u8>, CommandError> {
        Err(none())
    }
    fn write_unchanged(&mut self, _op: &WriteOp) -> Option<Vec<u8>> {
        None
    }
    fn begin_statements(&mut self) -> bool {
        false
    }
    fn statement_barrier(&mut self, _wc: WriteConcern) -> Result<(), CommandError> {
        Err(none())
    }
    fn read_versions(&mut self, keys: &[Vec<u8>]) -> Result<Versions, CommandError> {
        let found = keys.iter().map(|k| self.rows.get(k).map(|v| (VALUE_TYPE, v.clone())));
        Ok((teseladb_hlc::Hlc { physical: NOW_MS, logical: 0 }, found.collect()))
    }
    fn transact(
        &mut self,
        _read_ts: teseladb_hlc::Hlc,
        _writes: Vec<(Vec<u8>, teseladb_range::intents::IntentOp)>,
        _txn: Option<teseladb_range::intents::TxnId>,
    ) -> Result<teseladb_hlc::Hlc, CommandError> {
        Err(none())
    }
    fn voters(&mut self, _start: &[u8], _end: &[u8]) -> Result<usize, CommandError> {
        Ok(1)
    }
    fn note_plan(&mut self, _: teseladb_bson::Document) {}

    fn note_plan_lazy(&mut self, _: teseladb_wire::ops::PendingPlan) {}

    fn not_examined(&mut self, _docs: u64) {}
    fn op_reads(&mut self) -> teseladb_wire::ops::OpReads {
        teseladb_wire::ops::OpReads::default()
    }

    fn op_client(&mut self) -> Option<teseladb_bson::Document> {
        None
    }

    fn op_plan(&mut self) -> Option<teseladb_bson::Document> {
        None
    }

    fn end_operation(&mut self) {}
    fn fence(
        &mut self,
        _start: &[u8],
        _end: &[u8],
        _on: bool,
    ) -> Result<teseladb_hlc::Hlc, CommandError> {
        Err(none())
    }
    fn changes(
        &mut self,
        _start: &[u8],
        _end: &[u8],
        _from: teseladb_hlc::Hlc,
    ) -> Result<teseladb_wire::commands::ChangeBatch, CommandError> {
        Err(none())
    }
    fn catalog_changes(
        &mut self,
        _from: teseladb_hlc::Hlc,
    ) -> Result<teseladb_wire::commands::DdlBatch, CommandError> {
        Err(none())
    }
    fn txn_pause(&mut self) -> bool {
        false
    }
    fn txn_wait_clock(&mut self, _until_ms: u64) -> bool {
        false
    }

    fn txn_route(&self, _key: &[u8]) -> Option<teseladb_types::GroupId> {
        None
    }
    fn set_read_mark(&mut self, _at: Option<teseladb_txn::causal::ReadMark>) {}
    fn read_mark(&self) -> Option<teseladb_txn::causal::ReadMark> {
        None
    }
    fn cluster_mark(&self) -> teseladb_hlc::Hlc {
        teseladb_hlc::Hlc { physical: self.now_ms(), logical: 0 }
    }
    fn txn_memory_budget(&self) -> usize {
        teseladb_txn::coordinator::MEMORY_BUDGET
    }
    fn txn_send(
        &mut self,
        _g: teseladb_types::GroupId,
        _op: teseladb_range::host::TxnOp,
    ) -> Result<teseladb_range::host::Reply, teseladb_range::host::RangeError> {
        Err(teseladb_range::host::RangeError::Unavailable)
    }
    fn txn_get(
        &mut self,
        key: &[u8],
        _at: teseladb_hlc::Hlc,
        _view: &teseladb_range::push::TxnView,
        _uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Option<(u8, Vec<u8>)>, CommandError> {
        Ok(self.rows.get(key).map(|v| (VALUE_TYPE, v.clone())))
    }
    fn txn_scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        _at: teseladb_hlc::Hlc,
        _view: &teseladb_range::push::TxnView,
        _uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        Ok(self.rows_in(start, end, limit))
    }
    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        _concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        Ok(self.rows_in(start, end, limit))
    }
    fn cluster_parameters(&mut self) -> Result<BTreeMap<String, Vec<u8>>, CommandError> {
        Ok(BTreeMap::new())
    }
    fn set_cluster_parameter(&mut self, _name: &str, _value: Vec<u8>) -> Result<(), CommandError> {
        Err(none())
    }
    fn now_ms(&self) -> u64 {
        NOW_MS
    }
    fn wall_ms(&self) -> u64 {
        NOW_MS
    }
    fn random(&mut self) -> u64 {
        4
    }
    fn node(&self) -> u64 {
        1
    }
    fn principal(
        &mut self,
        _kind: Principal,
        _db: &str,
        _name: &str,
    ) -> Result<Option<Vec<u8>>, CommandError> {
        Ok(self.stored_user.clone())
    }
    fn principals(
        &mut self,
        _kind: Principal,
        _db: Option<&str>,
    ) -> Result<Vec<Vec<u8>>, CommandError> {
        Ok(self.stored_user.iter().cloned().collect())
    }
    fn security_write(
        &mut self,
        _ops: Vec<SecurityOp>,
    ) -> Result<Result<(), SecurityError>, CommandError> {
        Err(none())
    }
    fn secure_random(&mut self, out: &mut [u8]) -> Result<(), CommandError> {
        out.fill(4);
        Ok(())
    }
    fn authorization_lease(&self) -> bool {
        true
    }
    fn log_warning(&mut self, _id: i32, _msg: &str, _attr: &Document) {}

    fn log_slow_query(&mut self, _attr: &Document) {}
    fn host_port(&mut self) -> String {
        ":0".to_owned()
    }
    fn rotate_certificates(&mut self, _message: Option<&str>) -> Result<(), CommandError> {
        Ok(())
    }
}

#[test]
fn a_bare_backend_has_no_external_identities() {
    let mut b = Bare::default();
    assert_eq!(b.ldap_login("alice", b"pw").unwrap(), LdapLogin::Refused);
    assert!(b.kerberos_keys().is_empty());
    assert!(b.oidc_providers().0.is_empty());
    assert_eq!(b.oidc_keys("https://idp.test", false).unwrap_err().code, OPERATION_FAILED);
    assert_eq!(b.aws_sts_url(), teseladb_auth::aws::DEFAULT_STS_URL);
    let req = teseladb_auth::aws::StsRequest { headers: Vec::new(), body: "" };
    assert_eq!(b.aws_sts(&req).unwrap_err().code, AUTHENTICATION_FAILED);
    assert_eq!(b.authenticated_roles(), None);
    b.invalidate_user_cache();
}

#[test]
fn a_bare_backend_knows_nothing_outside_an_operation() {
    let mut b = Bare::default();
    assert_eq!(b.authenticated_user(), None);
    assert_eq!(b.privileges(), None);
    assert_eq!(b.now_micros(), NOW_MS * 1000);
    assert!(b.kill_everywhere(&KillScope::All).is_ok());
    b.set_deadline(Some(NOW_MS));
    assert_eq!(b.process(), ProcessFacts::default());
    assert_eq!(b.stored_bytes(b"a", b"b").unwrap(), 0);
}

#[test]
fn a_stored_user_is_read_as_the_reference_reads_it() {
    let name = UserName::new("alice", "admin");
    let mut b = Bare::default();
    assert_eq!(b.user(&name).unwrap(), None);
    // Without a string `user` it names no user; without credentials the reference server does not
    // use it (measured: UnsupportedFormat).
    b.stored_user = Some(Document::new().with("x", 1).to_bytes().unwrap());
    assert_eq!(b.user(&name).unwrap(), None);
    let good = User::new(UserName::new("alice", "$external"));
    let mut bare = good.to_document();
    bare.remove("credentials");
    b.stored_user = Some(bare.to_bytes().unwrap());
    let e = b.user(&name).unwrap_err();
    assert_eq!((e.code.code, e.code.name), (12, "UnsupportedFormat"));
    b.stored_user = Some(good.to_document().to_bytes().unwrap());
    assert_eq!(b.user(&name).unwrap(), Some(good));
}

#[test]
fn a_bare_backend_is_a_node_alone() {
    let mut b = Bare::default();
    // The pause of an `awaitData` cursor is the one of a transaction.
    assert!(!b.pause());
    assert!(b.route_entries().unwrap().is_empty());
    let hint = teseladb_meta::command::Group0Command::SetLeaderHint {
        group: teseladb_types::GroupId(1),
        node: teseladb_types::NodeId(1),
        term: 0,
    };
    assert_eq!(b.range_order(hint).unwrap_err().code, ILLEGAL_OPERATION);
    assert!(b.other_operations().unwrap().is_empty());
    assert!(b.config_documents("chunks").unwrap().is_empty());
    let write = SettingsWrite { id: Value::from("balancer"), read: None, now: None };
    assert_eq!(b.config_settings_write(vec![write]).unwrap_err().code, ILLEGAL_OPERATION);
    let change = SettingChange { key: b"k".to_vec(), expect: None, value: None };
    assert_eq!(b.group0_settings_write(vec![change]).unwrap_err().code, ILLEGAL_OPERATION);
    assert_eq!(b.tenant_named("acme").unwrap(), None);
    assert!(b.gate_everywhere(WriteGate::default()).unwrap());
    assert_eq!(b.fcv_limit().unwrap(), None);
    assert_eq!(b.ldap_groups("alice").unwrap(), None);
}

#[test]
fn a_principal_is_found_by_the_key_of_its_id() {
    let mut b = Bare::default();
    let id = teseladb_meta::security::string_id("k1");
    assert_eq!(b.principal_by_id(Principal::ApiKey, &id).unwrap(), None);
    // A document without `_id` has no key and matches nothing.
    b.stored_user = Some(Document::new().with("x", 1).to_bytes().unwrap());
    assert_eq!(b.principal_by_id(Principal::ApiKey, &id).unwrap(), None);
    let doc = Document::new().with("_id", "k1").to_bytes().unwrap();
    b.stored_user = Some(doc.clone());
    assert_eq!(b.principal_by_id(Principal::ApiKey, &id).unwrap(), Some(doc));
    let other = teseladb_meta::security::string_id("k2");
    assert_eq!(b.principal_by_id(Principal::ApiKey, &other).unwrap(), None);
}

/// An operation of `tenant` over the node's table of `shared`, killed or not.
fn operation(shared: &Shared, tenant: u32, killed: bool) -> u32 {
    let op = Op {
        conn: 1,
        client: None,
        metadata: None,
        app_name: None,
        op: op_type("find"),
        ns: "db.c".to_owned(),
        command: Document::new(),
        started_ms: 0,
        deadline_ms: None,
        killed,
        interrupt: None,
        user: None,
        tenant,
        privileges: None,
        roles: None,
        desc: None,
        progress: None,
        metrics: None,
    };
    teseladb_wire::commands::hot::of(shared).ops.begin(op)
}

/// A bare node holding `a`, `b` and `c`.
fn holding_three() -> Bare {
    let mut b = Bare::default();
    for k in [b"a", b"b", b"c"] {
        b.rows.insert(k.to_vec(), [k.as_slice(), b"-v"].concat());
    }
    b
}

const AT: teseladb_hlc::Hlc = teseladb_hlc::Hlc { physical: NOW_MS, logical: 0 };

/// The reads of a transaction through an operation reach a node that reads key by key with the
/// trait's defaults: backward, several keys, points, and the values of keys without their types.
#[test]
fn an_operation_reads_a_transaction_through_the_defaults_of_a_bare_node() {
    let mut b = holding_three();
    let shared = Shared::default();
    let id = operation(&shared, 0, false);
    let mut g = Guarded::new(&mut b, &shared, id);
    let view = teseladb_range::push::TxnView::default();
    assert_eq!(g.txn_get(b"b", AT, &view, None).unwrap(), Some((VALUE_TYPE, b"b-v".to_vec())));
    let back = g.txn_scan_back(b"a", b"", 2, AT, &view, None).unwrap();
    assert_eq!(back.iter().map(|(k, _)| k.as_slice()).collect::<Vec<_>>(), [b"c", b"b"]);
    let keys = [b"a".to_vec(), b"x".to_vec()];
    let gets = g.txn_gets(&keys, AT, &view, None).unwrap();
    assert_eq!(gets, [Some((VALUE_TYPE, b"a-v".to_vec())), None]);
    assert_eq!(g.txn_points(&keys, AT, &view, None).unwrap(), [Some(b"a-v".to_vec()), None]);
    assert_eq!(g.read_values(&keys).unwrap(), [Some(b"a-v".to_vec()), None]);
    assert!(g.txn_ranges().is_empty(), "a bare node knows no ranges");
    assert!(g.interrupted().is_ok());
}

/// A read of a bare node through an operation: backward, by spans in both directions, and the
/// live bytes of a range weighed from its stored bytes.
#[test]
fn an_operation_reads_a_bare_node_backward_and_by_spans() {
    use teseladb_wire::commands::Span;
    let mut b = holding_three();
    let shared = Shared::default();
    let id = operation(&shared, 0, false);
    let mut g = Guarded::new(&mut b, &shared, id);
    let back = g.scan_back(b"a", b"c", 5, ReadConcern::Local).unwrap();
    assert_eq!(back.iter().map(|(k, _)| k.as_slice()).collect::<Vec<_>>(), [b"b", b"a"]);
    let span = |backward| Span { start: b"a".to_vec(), end: Vec::new(), limit: 1, backward };
    let rows = g.scan_spans(&[span(false), span(true)], ReadConcern::Local).unwrap();
    assert_eq!((rows[0][0].0.as_slice(), rows[1][0].0.as_slice()), (&b"a"[..], &b"c"[..]));
    let entry = teseladb_router::table::RouteEntry {
        group: teseladb_types::GroupId(1),
        start: b"a".to_vec(),
        end: b"c".to_vec(),
        core: 0,
        voters: vec![teseladb_types::NodeId(1)],
        generation: 1,
        replica_epoch: 1,
        leader_hint: None,
        moved_ms: 0,
    };
    // `a`, `a-v`, `b` and `b-v`.
    assert_eq!(g.range_live_bytes(&entry).unwrap(), 8);
    assert!(g.holds_data_in(b"a", b""), "a node without ranges holds every key");
    assert_eq!(g.data_nodes_in(b"a", b""), [1], "and is the only node that serves them");
    g.set_linearizable_on_chosen(true);
    assert!(g.catalog_barrier().is_ok());
    assert_eq!((g.new_partitions(), g.partitions_at(0, 1)), (1, None));
    assert!(!g.folds_runs());
    assert!(g.group0_settings(b"").unwrap().is_empty());
    assert_eq!(g.field_numbers(1).map(|_| ()), None);
    assert!(g.range_changes(b"a", b"b", AT, None).is_err(), "the changes of a bare node fail");
}

/// The writes of a killed operation all answer its interruption, and a live one's reach a bare
/// node one after the other.
#[test]
fn the_writes_of_an_operation_go_one_by_one_and_stop_with_its_kill() {
    use teseladb_wire::commands::WriteOp;
    let write = || WriteOp {
        keys: vec![b"k".to_vec()],
        mutation: Vec::new(),
        dedup: None,
        wc: WriteConcern { w: teseladb_range::ack::W::Majority, j: false },
    };
    let mut b = Bare::default();
    let shared = Shared::default();
    let id = operation(&shared, 0, false);
    let all = Guarded::new(&mut b, &shared, id).write_all(vec![write(), write()]);
    assert_eq!(
        all.iter().map(|r| r.as_ref().unwrap_err().code).collect::<Vec<_>>(),
        [INTERNAL_ERROR, INTERNAL_ERROR]
    );
    let killed = operation(&shared, 0, true);
    let all = Guarded::new(&mut b, &shared, killed).write_all(vec![write(), write()]);
    assert_eq!(
        all.iter().map(|r| r.as_ref().unwrap_err().code.code).collect::<Vec<_>>(),
        [11601, 11601]
    );
}

/// A bare node through an operation has no tenants, no embedding service, no catalog of models
/// and no providers' keys: each call answers as the trait's default.
#[test]
fn an_operation_over_a_bare_node_finds_no_tenant_and_no_embedding_service() {
    use teseladb_search::definition::{AutoEmbedField, AutoEmbedForm};
    use teseladb_search::query::vector_search::QueryText;
    use teseladb_wire::commands::QueryToEmbed;
    use teseladb_wire::error::{EMBEDDING_INFERENCE_UNAVAILABLE, INVALID_OPTIONS, UNKNOWN_ERROR};
    let mut b = Bare::default();
    let shared = Shared::default();
    let id = operation(&shared, 7, false);
    let mut g = Guarded::new(&mut b, &shared, id);
    let alice = UserName::new("alice", "admin");
    assert_eq!(g.tenant_begin(7, &alice, 10, true).unwrap(), None);
    g.tenant_end(7);
    assert_eq!((g.tenant_name(7), g.tenant_state(7)), (None, None));
    assert_eq!(g.passage_cap(7), None);
    assert!(!g.embed_catalog(7).unwrap().provider_configured);
    let field = AutoEmbedField {
        form: AutoEmbedForm::VectorAutoEmbed,
        source: "t".to_owned(),
        model: "m".to_owned(),
        modality: None,
        dimensions: None,
        similarity: None,
        quantization: None,
        chunking: None,
        graph: Default::default(),
    };
    let text = QueryText { text: "gato".to_owned(), model: None };
    let ask = QueryToEmbed { tenant: 0, pins: &[], field: &field, text: &text };
    assert_eq!(g.embed_query(&ask).unwrap_err().code, UNKNOWN_ERROR);
    assert_eq!(g.sparse_query(&ask).unwrap_err().code, UNKNOWN_ERROR);
    let rerank = teseladb_exec::pipeline::rerank::RerankAsk { model: "r", query: "q", texts: &[] };
    let e = g.rerank(0, &rerank).unwrap_err();
    assert_eq!(e.code, EMBEDDING_INFERENCE_UNAVAILABLE);
    assert_eq!(e.errmsg, "rerank model r needs inference threads, which this node does not run");
    assert_eq!(g.rerank_provider(0, "r"), None);
    let mut seen = Vec::new();
    g.embed_documents(7, &[], &mut |e| {
        seen.push(e.is_some());
        Ok(())
    })
    .unwrap();
    assert_eq!(seen, [false], "a bare node gives no embedder");
    assert!(g.derived_vectors((b"a", b"b"), 1, &[]).unwrap().is_empty());
    assert!(g.derived_terms((b"a", b"b"), 1, &[]).unwrap().is_empty());
    let e = g.embed_models().unwrap_err();
    assert_eq!(
        (e.code, e.errmsg.as_str()),
        (ILLEGAL_OPERATION, "this node has no catalog of embedding models")
    );
    let hint = teseladb_meta::command::Group0Command::SetLeaderHint {
        group: teseladb_types::GroupId(1),
        node: teseladb_types::NodeId(1),
        term: 0,
    };
    assert_eq!(g.embed_model_change(hint.clone()).unwrap_err().code, ILLEGAL_OPERATION);
    let e = g.embed_provider_change(hint).unwrap_err();
    assert_eq!(
        (e.code, e.errmsg.as_str()),
        (ILLEGAL_OPERATION, "this node keeps no embedding providers")
    );
    let key = teseladb_meta::embedding_providers::KeyUse::Query;
    assert_eq!(g.seal_provider_key(7, "p", key, b"secret").unwrap_err().code, INVALID_OPTIONS);
    let sha = [7u8; 32];
    assert!(g.embed_copy_put(&sha, 0, b"x").is_ok());
    assert_eq!(
        g.embed_copy_check(&sha, 1).unwrap().unwrap_err(),
        "this node does not check model files"
    );
}

/// A bare node through an operation has no cluster: no archive, no votes to change, no SQL
/// queue or status, no column blocks, no identities outside, and nothing to compact.
#[test]
fn an_operation_over_a_bare_node_finds_no_cluster_archive_or_sql_queue() {
    use teseladb_wire::commands::server_params::SqlParams;
    let mut b = Bare::default();
    let shared = Shared::default();
    let id = operation(&shared, 0, false);
    let mut g = Guarded::new(&mut b, &shared, id);
    assert!(g.wait_column_pieces_rewritten().is_ok());
    assert!(!g.ordered_ids().unwrap(), "a new collection keeps the hash bucket");
    assert_eq!((g.archive_state(1), g.archive_status(), g.sql_schema(1)), (None, None, None));
    assert!(g.sql_frames() && g.sql_ready(), "a node alone speaks the SQL frames");
    assert!(g.sql_place(&SqlParams::default()).unwrap().is_none());
    assert_eq!(g.sql_status(), None);
    g.sql_shares_changed(&SqlParams::default());
    let want: std::sync::Arc<[String]> = std::sync::Arc::from(vec!["a".to_owned()]);
    let mut keep = |_: &[&[u8]]| 0u64;
    let any = |_: &dyn teseladb_keys::zone::Zones| true;
    let part = g.scan_columns((b"a", b"b"), 10, ReadConcern::Local, (&mut keep, &any), &want);
    assert!(part.unwrap().is_none(), "a bare node gives no column blocks");
    assert_eq!(
        (g.archive_bytes(0), g.archive_ready(), g.archive_keys_unshared()),
        (0, false, None)
    );
    assert_eq!(g.archive_rotate_key().unwrap_err().code, ILLEGAL_OPERATION);
    assert!(g.non_voting_hosts().unwrap().is_empty());
    let e = g.set_host_voting("h:1", false).unwrap_err();
    assert_eq!(e.errmsg, "this node has no cluster whose votes could change");
    assert_eq!((g.compact().unwrap(), g.compact_estimate().unwrap()), (0, 0));
    assert_eq!(g.ldap_groups("alice").unwrap(), None);
    assert!(g.kerberos_keys().is_empty());
    assert!(g.oidc_providers().0.is_empty());
    assert_eq!(g.oidc_keys("https://idp.test", true).unwrap_err().code, OPERATION_FAILED);
    assert_eq!(g.aws_sts_url(), teseladb_auth::aws::DEFAULT_STS_URL);
    g.audit_event(teseladb_auth::audit::AuditType::Authenticate, Document::new());
    g.observe_mark(AT);
    assert_eq!(g.last_commit(), None);
}
