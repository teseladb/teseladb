//! 007 T050 (FR-031, FR-036, SC-009): the storage quota of a tenant on three nodes. Its writes fail
//! with 14031 `OutOfDiskSpace` and the words of the contract once its data reaches
//! `storageBytes`; reads, deletes, `drop` and an `update` that only `$unset`s go on; deleting
//! frees it at the next read of its data; the default tenant is never held; and `maxCollections`,
//! `maxDatabases` and `maxSearchIndexes` refuse what goes past them, also a collection created by
//! writing to it. 026 T136 (FR-071): past `embedTokensPerSecond` the embedding of the tenant's documents is held
//! back without failing its writes and the embedding of its queries answers `EmbeddingQuotaExceeded`, and past
//! `maxPassagesPerIndex` the passages of an index are not indexed and count in its metric.

#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
mod secured;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, batch, docs, ok, until};
#[cfg(target_os = "linux")]
use secured::{PASSWORD, ROOT_PASSWORD, admin_out as admin, login, secured as start};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::procs::NodeProc;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "writes_stop_at_the_storage_quota_and_deleting_frees_it",
                writes_stop_at_the_storage_quota_and_deleting_frees_it,
            ),
            (
                "collections_databases_and_search_indexes_stop_at_their_limits",
                collections_databases_and_search_indexes_stop_at_their_limits,
            ),
            (
                "the_objects_of_the_archive_count_in_the_storage_quota",
                the_objects_of_the_archive_count_in_the_storage_quota,
            ),
            (
                "embedding_holds_back_and_drops_at_the_tenant_limits",
                embedding_holds_back_and_drops_at_the_tenant_limits,
            ),
            (
                "every_document_is_embedded_under_the_token_limit_without_queries",
                every_document_is_embedded_under_the_token_limit_without_queries,
            ),
            (
                "one_long_write_is_embedded_at_the_tenants_pace",
                one_long_write_is_embedded_at_the_tenants_pace,
            ),
        ],
        &[
            ("secured", |a| secured::config(a.join.clone())),
            ("archived", archived_config),
            ("embedding", embedding_config),
        ],
    );
}

/// The recipe `embedding`: `secured` with memory for the test's embedding model (026 FR-014).
#[cfg(target_os = "linux")]
fn embedding_config(a: &teseladb_server::procs::NodeArgs) -> teseladb_server::node::NodeConfig {
    teseladb_server::node::NodeConfig {
        inference: teseladb_server::node_versions::inference(&[], embed::MEMORY),
        ..secured::config(a.join.clone())
    }
}

/// A node process of the recipe `embedding`, ready.
#[cfg(target_os = "linux")]
fn start_embedding(join: Vec<String>) -> NodeProc {
    let node = teseladb_server::procs::start_self("embedding", &join, None, &[]);
    assert!(node.wait_ready(common::READY));
    node
}

/// `EmbeddingQuotaExceeded` (026 `contracts/options-metrics.md`).
#[cfg(target_os = "linux")]
const EMBEDDING_QUOTA_EXCEEDED: i32 = 1_000_000_008;

/// The sum of the series of `name` of index `index` in the `/metrics` of node `n`.
#[cfg(target_os = "linux")]
fn index_metric(n: &NodeProc, name: &str, index: &str) -> u64 {
    let text = metrics(n);
    let label = format!("index=\"{index}\"");
    text.lines()
        .filter(|l| l.starts_with(&format!("{name}{{")) && l.contains(&label))
        .filter_map(|l| l.rsplit_once(' ')?.1.parse::<u64>().ok())
        .sum()
}

/// `teseladb_tenant_throttled_seconds_total` of tenant `acme` on node `n`.
#[cfg(target_os = "linux")]
fn throttled_seconds(n: &NodeProc) -> f64 {
    let prefix = "teseladb_tenant_throttled_seconds_total{tenant=\"acme\"} ";
    metrics(n).lines().find_map(|l| l.strip_prefix(prefix)?.parse().ok()).unwrap_or(0.0)
}

/// The `/metrics` of node `n`.
#[cfg(target_os = "linux")]
fn metrics(n: &NodeProc) -> String {
    let at = n.admin_addr().expect("an administration port").to_string();
    let (status, body) = teseladb_server::admin_http::request(
        &at,
        teseladb_server::admin_http::Method::Get,
        "/metrics",
        b"",
    )
    .expect("/metrics");
    assert_eq!(status, 200);
    String::from_utf8(body).expect("text")
}

/// 026 T136 (FR-071): `embedTokensPerSecond` holds back the embedding of the tenant's documents without failing a
/// write and refuses the embedding of its queries with `EmbeddingQuotaExceeded`; `maxPassagesPerIndex` leaves the
/// passages past it out of the index and counts them in `teseladb_embed_passages_dropped_total`.
#[cfg(target_os = "linux")]
fn embedding_holds_back_and_drops_at_the_tenant_limits() {
    let (nodes, mut root) = cluster_of(start_embedding);
    // Each node announces its memory of models before a model may be loaded on all of them.
    embed::settle("three nodes announced", || {
        let r = root.run(
            teseladb_wire::commands::embedding_models::MODELS_DB,
            Document::new()
                .with(teseladb_wire::commands::embedding_models::LIST_EMBEDDING_MODELS, 1),
        );
        matches!(r.get("nodes"), Some(Value::Array(a)) if a.len() == 3)
    });
    embed::load(&mut root, &embed::static_file());
    let set = ["tenant", "limits", "acme", "--embed-tokens-per-second", "20"];
    admin(&nodes[0], &[&set[..], &["--max-passages-per-index", "3"]].concat());
    let shown = admin(&nodes[0], &["tenant", "limits", "acme"]);
    assert!(shown.contains("embedTokensPerSecond\t20"), "{shown}");
    assert!(shown.contains("maxPassagesPerIndex\t3"), "{shown}");
    let mut c = ann(&nodes[0]);
    assert!(ok(&c.run("db", Document::new().with("create", "c"))));
    embed::create(&mut c, "v", 4);
    // Four texts with a vector: the fourth passage is past the limit of the index. The writes never fail.
    embed::insert(&mut c, embed::texts());
    // Each node builds the index once it holds a replica of the collection, which node 0 may not yet, and a built
    // index takes later writes when a query on its node brings it up to date: one goes to each node. No node holds
    // more passages than the limit, and one that applied the four texts dropped the fourth.
    let mut on_each: Vec<Client> = nodes.iter().map(ann).collect();
    let per_node =
        |name: &str| -> Vec<u64> { nodes.iter().map(|n| index_metric(n, name, "v")).collect() };
    let end = std::time::Instant::now() + embed::SETTLE;
    loop {
        let indexed = per_node("teseladb_embed_passages_indexed");
        let dropped = per_node("teseladb_embed_passages_dropped_total");
        assert!(indexed.iter().all(|n| *n <= 3), "past the limit: {indexed:?}");
        if indexed.iter().zip(&dropped).any(|(i, d)| *i == 3 && *d >= 1) {
            break;
        }
        assert!(
            std::time::Instant::now() < end,
            "three passages and one dropped: indexed {indexed:?}, dropped {dropped:?}"
        );
        for client in &mut on_each {
            embed::search(client, "v", "gato");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // Without the limit of passages, 640 tokens at 20 a second are embedded a second's worth per batch, each batch
    // after the tokens the last one left owed: each node's index runs about half a minute behind.
    admin(&nodes[0], &["tenant", "limits", "acme", "--max-passages-per-index", "0"]);
    embed::settle("the limit taken away", || {
        admin(&nodes[0], &["tenant", "limits", "acme"]).contains("maxPassagesPerIndex\t0")
    });
    let more: Vec<Document> = (10..30)
        .map(|i| Document::new().with("_id", i).with("t", "gato negro perro blanco ".repeat(8)))
        .collect();
    embed::insert(&mut c, more);
    // A query brings the segments of the node it runs on up to date, so one goes to each node. A node that applied
    // the new documents before it heard that the limit was taken away left their passages out; they wait in its
    // segments and go in at its next update, so every node that serves the index ends with more than 3.
    let caught_up = |indexed: &[u64]| {
        indexed.iter().any(|n| *n > 3) && indexed.iter().all(|n| *n == 0 || *n > 3)
    };
    let end = std::time::Instant::now() + embed::SETTLE;
    let mut last = Document::new();
    while !caught_up(&per_node("teseladb_embed_passages_indexed")) {
        assert!(
            std::time::Instant::now() < end,
            "the tokens embedded: indexed {:?}, dropped {:?}, last answer {last:?}",
            per_node("teseladb_embed_passages_indexed"),
            per_node("teseladb_embed_passages_dropped_total"),
        );
        for client in &mut on_each {
            last = embed::search(client, "v", "gato");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // A query whose text the tokens left no room for answers the limit's error on a node that owes them: each node
    // keeps its own bucket of the tenant's tokens. Each text is new, so that no core's cache of embedded queries
    // answers it.
    let mut refused = None;
    let mut asked = 0;
    embed::settle("a query past the tokens", || {
        // At most 64 tokens, the test model's longest input.
        asked = asked % 40 + 1;
        let words = format!("{}{}", "gato perro ".repeat(10), "negro ".repeat(asked));
        refused = on_each.iter_mut().enumerate().find_map(|(i, client)| {
            let r = embed::search(client, "v", &words);
            (code(&r) == Some(EMBEDDING_QUOTA_EXCEEDED)).then_some((i, r))
        });
        refused.is_some()
    });
    let (owing, refused) = refused.expect("refused");
    assert!(errmsg(&refused).contains("embedTokensPerSecond"), "{refused:?}");
    // `embed()` in SQL counts against the same tokens (026 FR-071, T157): on the node that owes them it answers the
    // limit's error too.
    let sql = format!("SELECT embed('{}', '{}') AS v", embed::MODEL, "gato perro ".repeat(10));
    let end = std::time::Instant::now() + embed::SETTLE;
    let mut last = on_each[owing].run("db", Document::new().with("sql", sql.as_str()));
    while code(&last) != Some(EMBEDDING_QUOTA_EXCEEDED) {
        assert!(std::time::Instant::now() < end, "embed() past the tokens: {last:?}");
        std::thread::sleep(Duration::from_millis(20));
        last = on_each[owing].run("db", Document::new().with("sql", sql.as_str()));
    }
    assert!(errmsg(&last).contains("embedTokensPerSecond"), "{last:?}");
    // A write goes in at once; its vector waits behind the documents that wait for the tenant's tokens, and the wait
    // counts as held back.
    let written = std::time::Instant::now();
    embed::insert(&mut c, vec![Document::new().with("_id", 40).with("t", "gato")]);
    // On whichever node serves the index already.
    embed::settle("the new document found", || {
        on_each.iter_mut().any(|client| {
            let r = embed::search(client, "v", "gato");
            ok(&r) && embed::ids(&r).contains(&40)
        })
    });
    let waited = written.elapsed();
    assert!(waited >= Duration::from_secs(2), "the embedding was not held back: {waited:?}");
    assert!(nodes.iter().map(throttled_seconds).sum::<f64>() > 0.0);
    stop(nodes);
}

/// Documents written after the build of [`every_document_is_embedded_under_the_token_limit_without_queries`].
#[cfg(target_os = "linux")]
const UNDER_LIMIT: i32 = 120;
/// Their writes.
#[cfg(target_os = "linux")]
const UNDER_LIMIT_BATCH: i32 = 20;
/// How long their embedding may take: 1,920 tokens at 100 a second are about 19 s.
#[cfg(target_os = "linux")]
const UNDER_LIMIT_WITHIN: Duration = Duration::from_secs(120);

/// 026 FR-031, FR-045, FR-071: under a small `embedTokensPerSecond`, the documents written after the build are all
/// embedded with no query reading the index, each batch after the wait for the tokens the tenant owes; then the
/// index shows no lag in `$listSearchIndexes`, neither in time nor in documents.
#[cfg(target_os = "linux")]
fn every_document_is_embedded_under_the_token_limit_without_queries() {
    let (nodes, mut root) = nodes_of(start_embedding, 1);
    embed::load(&mut root, &embed::static_file());
    admin(&nodes[0], &["tenant", "limits", "acme", "--embed-tokens-per-second", "100"]);
    embed::settle("the limit set", || {
        admin(&nodes[0], &["tenant", "limits", "acme"]).contains("embedTokensPerSecond\t100")
    });
    let mut c = ann(&nodes[0]);
    assert!(ok(&c.run("db", Document::new().with("create", "c"))));
    embed::create(&mut c, "v", 4);
    embed::settle("the index READY", || embed::index_ready(&mut c, "v"));
    // Sixteen tokens a document, 320 a batch: each batch is written once the one before is embedded, so that it
    // waits for the 2.2 s of tokens that one left owed. Only the metrics are read: nothing queries the index.
    let text = "gato negro perro blanco ".repeat(4);
    let end = std::time::Instant::now() + UNDER_LIMIT_WITHIN;
    for start in (0..UNDER_LIMIT).step_by(UNDER_LIMIT_BATCH as usize) {
        let docs = (start..start + UNDER_LIMIT_BATCH)
            .map(|i| Document::new().with("_id", 100 + i).with("t", text.as_str()))
            .collect();
        embed::insert(&mut c, docs);
        let want = u64::try_from(start + UNDER_LIMIT_BATCH).expect("positive");
        loop {
            let embedded = embed::passages_embedded(&nodes[0], "v");
            if embedded == want {
                break;
            }
            assert!(std::time::Instant::now() < end, "documents embedded: {embedded} of {want}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    assert!(throttled_seconds(&nodes[0]) > 0.0, "the embedding waited for the tokens");
    // Everything embedded: `$listSearchIndexes` shows no lag, neither in time nor in documents (026 FR-045).
    let lag = until("no lag", || {
        let lag = embed::embedding(&embed::listed(&mut c, "v"))
            .map(|e| (embed::long(&e, "lagMillis"), embed::long(&e, "lagDocuments")));
        (lag == Some((0, 0))).then_some(lag)
    });
    assert_eq!(lag, Some((0, 0)));
    stop(nodes);
}

/// Documents of the one write of [`one_long_write_is_embedded_at_the_tenants_pace`]: sixteen tokens each.
#[cfg(target_os = "linux")]
const LONG_WRITE: i64 = 60;
/// Its `embedTokensPerSecond`: its 960 tokens take about 8.6 s past the second the bucket holds.
#[cfg(target_os = "linux")]
const LONG_WRITE_RATE: &str = "100";
/// The least it may take to embed them all: well under the 8.6 s, well over what a batch takes without the limit.
#[cfg(target_os = "linux")]
const LONG_WRITE_AT_LEAST: Duration = Duration::from_secs(5);

/// 026 FR-045, FR-071: the documents of one long write, which the index reads in one batch, are embedded at the
/// tenant's `embedTokensPerSecond` and not all at once: while they are, `$listSearchIndexes` shows documents behind,
/// and once all are embedded, no lag.
#[cfg(target_os = "linux")]
fn one_long_write_is_embedded_at_the_tenants_pace() {
    let (nodes, mut root) = nodes_of(start_embedding, 1);
    embed::load(&mut root, &embed::static_file());
    admin(&nodes[0], &["tenant", "limits", "acme", "--embed-tokens-per-second", LONG_WRITE_RATE]);
    embed::settle("the limit set", || {
        let want = format!("embedTokensPerSecond\t{LONG_WRITE_RATE}");
        admin(&nodes[0], &["tenant", "limits", "acme"]).contains(&want)
    });
    let mut c = ann(&nodes[0]);
    assert!(ok(&c.run("db", Document::new().with("create", "c"))));
    embed::create(&mut c, "v", 4);
    embed::settle("the index READY", || embed::index_ready(&mut c, "v"));
    let text = "gato negro perro blanco ".repeat(4);
    let docs = (0..LONG_WRITE).map(|i| Document::new().with("_id", i).with("t", text.as_str()));
    let written = std::time::Instant::now();
    embed::insert(&mut c, docs.collect());
    let want = u64::try_from(LONG_WRITE).expect("positive");
    let mut seen_behind = false;
    loop {
        let embedded = embed::passages_embedded(&nodes[0], "v");
        if embedded == want {
            break;
        }
        let behind = embed::embedding(&embed::listed(&mut c, "v"))
            .map(|e| embed::long(&e, "lagDocuments"))
            .unwrap_or_default();
        seen_behind |= behind > 0;
        assert!(written.elapsed() < UNDER_LIMIT_WITHIN, "documents embedded: {embedded} of {want}");
        std::thread::sleep(Duration::from_millis(200));
    }
    let took = written.elapsed();
    assert!(
        took >= LONG_WRITE_AT_LEAST,
        "embedded in {took:?}: past the tenant's tokens per second"
    );
    assert!(seen_behind, "the index never showed documents behind");
    let lag = until("no lag", || {
        let lag = embed::embedding(&embed::listed(&mut c, "v"))
            .map(|e| (embed::long(&e, "lagMillis"), embed::long(&e, "lagDocuments")));
        (lag == Some((0, 0))).then_some(lag)
    });
    assert_eq!(lag, Some((0, 0)));
    stop(nodes);
}

/// The cold tier of the nodes of the test process `test`: one folder for its three node processes.
#[cfg(target_os = "linux")]
fn archive_dir(test: u32) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("teseladb-quota-archive-{test}"))
}

/// The recipe `archived`: `secured` with a cold tier on the folder of the test that started the node, a pass every
/// 100 ms (025 FR-060).
#[cfg(target_os = "linux")]
fn archived_config(a: &teseladb_server::procs::NodeArgs) -> teseladb_server::node::NodeConfig {
    let mut cfg = secured::config(a.join.clone());
    if let Some(c) = cfg.client.as_mut() {
        let dir = archive_dir(std::os::unix::process::parent_id());
        c.archive = Some(teseladb_server::archive_job::ArchiveConfig {
            url: format!("file://{}", dir.display()),
            every: Duration::from_millis(100),
            ..teseladb_server::archive_job::ArchiveConfig::default()
        });
    }
    cfg
}

/// A node process of the recipe `archived`, ready.
#[cfg(target_os = "linux")]
fn start_archived(join: Vec<String>) -> NodeProc {
    let node = teseladb_server::procs::start_self("archived", &join, None, &[]);
    assert!(node.wait_ready(common::READY));
    node
}

#[cfg(target_os = "linux")]
const OUT_OF_DISK_SPACE: i32 = 14031;

#[cfg(target_os = "linux")]
fn code(r: &Document) -> Option<i32> {
    match r.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

/// Whether `r` carries the `RetryableError` label.
#[cfg(target_os = "linux")]
fn retryable(r: &Document) -> bool {
    matches!(r.get("errorLabels"), Some(Value::Array(labels))
        if labels.iter().any(|l| l == &Value::from("RetryableError")))
}

#[cfg(target_os = "linux")]
fn errmsg(r: &Document) -> String {
    match r.get("errmsg") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

#[cfg(target_os = "linux")]
fn cluster() -> (Vec<NodeProc>, Client) {
    cluster_of(start)
}

/// Three nodes started with `start`, the tenant `acme` and its user Ann.
#[cfg(target_os = "linux")]
fn cluster_of(start: fn(Vec<String>) -> NodeProc) -> (Vec<NodeProc>, Client) {
    nodes_of(start, 3)
}

/// `count` nodes started with `start`, the tenant `acme` and its user Ann.
#[cfg(target_os = "linux")]
fn nodes_of(start: fn(Vec<String>) -> NodeProc, count: usize) -> (Vec<NodeProc>, Client) {
    let first = start(Vec::new());
    let seed = vec![first.peer_addr().to_string()];
    let mut nodes = vec![first];
    nodes.extend((1..count).map(|_| start(seed.clone())));
    admin(&nodes[0], &["tenant", "create", "acme"]);
    let mut root = Client::new(&nodes[0]);
    assert!(ok(&login(&mut root, "root", ROOT_PASSWORD)));
    let create = Document::new()
        .with("createUser", "ann")
        .with("pwd", PASSWORD)
        .with(
            "roles",
            Value::Array(vec![
                Value::from("readWriteAnyDatabase"),
                Value::from("dbAdminAnyDatabase"),
            ]),
        )
        .with("mechanisms", Value::Array(vec![Value::from("SCRAM-SHA-256")]))
        .with("$tenant", "acme");
    assert!(ok(&root.run("admin", create)));
    (nodes, root)
}

#[cfg(target_os = "linux")]
fn ann(node: &NodeProc) -> Client {
    until("Ann signs in", || {
        let mut c = Client::new(node);
        ok(&login(&mut c, "ann", PASSWORD)).then_some(c)
    })
}

#[cfg(target_os = "linux")]
fn big(from: i32, n: i32) -> Document {
    let docs: Vec<Value> = (from..from + n)
        .map(|i| Value::Document(Document::new().with("_id", i).with("f", "x".repeat(4_000))))
        .collect();
    Document::new().with("insert", "c").with("documents", Value::Array(docs))
}

#[cfg(target_os = "linux")]
fn stop(nodes: Vec<NodeProc>) {
    for n in nodes.into_iter().rev() {
        n.stop();
    }
}

#[cfg(target_os = "linux")]
fn writes_stop_at_the_storage_quota_and_deleting_frees_it() {
    let (nodes, mut root) = cluster();
    let mut c = ann(&nodes[1]);
    assert!(ok(&c.run("app", big(0, 5))));
    // A limit below what it uses holds every write that makes it grow, at the next read of it.
    admin(&nodes[0], &["tenant", "limits", "acme", "--storage-bytes", "1000"]);
    let refused = until("the quota", || {
        let r = c.run("app", big(100, 1));
        let first = match r.get("writeErrors") {
            Some(Value::Array(e)) => match &e[0] {
                Value::Document(d) => Some(d.clone()),
                _ => None,
            },
            _ if !ok(&r) => Some(r),
            _ => None,
        };
        first
            .filter(|e| errmsg(e).ends_with(" of 1000 bytes") && errmsg(e).contains(": 2"))
            .or_else(|| {
                std::thread::sleep(Duration::from_millis(200));
                None
            })
    });
    assert_eq!(code(&refused), Some(OUT_OF_DISK_SPACE), "{refused:?}");
    assert!(errmsg(&refused).starts_with("tenant acme is over its storage quota: "), "{refused:?}");
    // Reads go on, an update that only `$unset`s too, and one that sets does not.
    let r = c.run("app", Document::new().with("find", "c").with("batchSize", 1));
    assert_eq!(batch(&r, "firstBatch").len(), 1, "{r:?}");
    let unset = Document::new()
        .with("q", Document::new())
        .with("u", Document::new().with("$unset", Document::new().with("f", 1)))
        .with("multi", true);
    assert!(ok(&c.run(
        "app",
        Document::new()
            .with("update", "c")
            .with("updates", Value::Array(vec![Value::Document(unset)]))
    )));
    let set = Document::new()
        .with("q", Document::new())
        .with("u", Document::new().with("$set", Document::new().with("g", 1)));
    let r = c.run(
        "app",
        Document::new()
            .with("update", "c")
            .with("updates", Value::Array(vec![Value::Document(set)])),
    );
    assert_eq!(code(&r), Some(OUT_OF_DISK_SPACE), "{r:?}");
    // The default tenant is never held.
    assert!(ok(
        &root.run("app", Document::new().with("insert", "root").with("documents", docs(0..3)))
    ));
    // Dropping frees the data, and writes come back at the next read of it on every node.
    assert!(ok(&c.run("app", Document::new().with("drop", "c"))));
    for (i, node) in (0_i32..).zip(&nodes) {
        let mut w = ann(node);
        until("the freed quota", || {
            let r =
                w.run("app", Document::new().with("insert", "d").with("documents", docs(i..i + 1)));
            (ok(&r) && r.get("writeErrors").is_none()).then_some(())
        });
    }
    stop(nodes);
}

/// The value of `field` in the output of `tenant usage`.
#[cfg(target_os = "linux")]
fn usage(node: &NodeProc, field: &str) -> u64 {
    let out = admin(node, &["tenant", "usage", "acme"]);
    out.lines()
        .find_map(|l| l.strip_prefix(&format!("{field}\t")))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// 025 T148 (FR-068, FR-079): the objects the archive job writes for a tenant's collection count in its
/// `storageBytes` with its local data, so a quota above the local data but below both holds its writes.
#[cfg(target_os = "linux")]
fn the_objects_of_the_archive_count_in_the_storage_quota() {
    const JAN_2020_MS: i64 = 1_577_836_800_000;
    let dir = archive_dir(std::process::id());
    drop(std::fs::remove_dir_all(&dir));
    std::fs::create_dir_all(&dir).expect("the cold tier's folder");
    let (nodes, _root) = cluster_of(start_archived);
    let mut c = ann(&nodes[1]);
    let dated: Vec<Value> = (0..5)
        .map(|i| {
            Value::Document(
                Document::new()
                    .with("_id", i)
                    .with("t", Value::DateTime(JAN_2020_MS + i64::from(i) * 86_400_000))
                    .with("f", "x".repeat(4_000)),
            )
        })
        .collect();
    assert!(ok(
        &c.run("app", Document::new().with("insert", "ev").with("documents", Value::Array(dated)))
    ));
    let local = until("the local data in the usage", || {
        let n = usage(&nodes[0], "storageBytes");
        (n > 0).then_some(n)
    });
    // The tenant's switch of the cold tier is off by default (FR-061, FR-079).
    admin(&nodes[0], &["tenant", "limits", "acme", "--archive", "on"]);
    // A copy without release: the documents stay local and their objects are written too.
    let rule =
        Document::new().with("field", "t").with("afterSeconds", 0_i64).with("release", false);
    let mut last = Document::new();
    let set = (0..600).any(|_| {
        last = c.run("app", Document::new().with("collMod", "ev").with("archive", rule.clone()));
        ok(&last) || {
            std::thread::sleep(Duration::from_millis(50));
            false
        }
    });
    assert!(set, "the rule was refused for 30 s: {last:?}");
    let archived = until("the archive of the five documents", || {
        let r = c.run("app", Document::new().with("collStats", "ev"));
        let Some(Value::Document(a)) = r.get("archive") else { return None };
        let n = |name: &str| match a.get(name) {
            Some(Value::Int64(n)) => *n,
            Some(Value::Int32(n)) => i64::from(*n),
            _ => 0,
        };
        (n("rows") == 5).then(|| u64::try_from(n("bytes")).unwrap_or(0))
    });
    assert!(archived > 0, "the objects have bytes");
    let total = until("the objects in the usage", || {
        let n = usage(&nodes[0], "storageBytes");
        (n >= local + archived).then_some(n)
    });
    // Above the local data, below the local data and the objects: the writes stop.
    let quota = (total - archived / 2).to_string();
    admin(&nodes[0], &["tenant", "limits", "acme", "--storage-bytes", &quota]);
    let refused = until("the quota with the objects", || {
        let r = c.run("app", big(100, 1));
        let first = match r.get("writeErrors") {
            Some(Value::Array(e)) => match &e[0] {
                Value::Document(d) => Some(d.clone()),
                _ => None,
            },
            // A retryable error (the node has not read the tenant's new limits yet) is tried again.
            _ if !ok(&r) && !retryable(&r) => Some(r),
            _ => None,
        };
        first.or_else(|| {
            std::thread::sleep(Duration::from_millis(200));
            None
        })
    });
    assert_eq!(code(&refused), Some(OUT_OF_DISK_SPACE), "{refused:?}");
    stop(nodes);
    drop(std::fs::remove_dir_all(&dir));
}

#[cfg(target_os = "linux")]
fn collections_databases_and_search_indexes_stop_at_their_limits() {
    let (nodes, _root) = cluster();
    admin(
        &nodes[0],
        &[
            "tenant",
            "limits",
            "acme",
            "--max-collections",
            "2",
            "--max-databases",
            "1",
            "--max-search-indexes",
            "1",
        ],
    );
    let mut c = ann(&nodes[2]);
    // Before the limits reach this node the third collection is created; it goes again, or creating it once more,
    // which a collection that exists answers with ok, would never be refused.
    let r = until("the limits on the node", || {
        assert!(ok(&c.run("app", Document::new().with("create", "a"))));
        assert!(ok(&c.run("app", Document::new().with("create", "b"))));
        let r = c.run("app", Document::new().with("create", "x"));
        if ok(&r) {
            assert!(ok(&c.run("app", Document::new().with("drop", "x"))));
            return None;
        }
        Some(r)
    });
    assert_eq!(code(&r), Some(OUT_OF_DISK_SPACE), "{r:?}");
    assert_eq!(errmsg(&r), "tenant acme is over its collection quota: 2 of 2");
    // Writing to a new collection creates it, and is refused the same.
    let r = c.run("app", Document::new().with("insert", "implicit").with("documents", docs(0..1)));
    let text = format!("{r:?}");
    assert!(text.contains("14031") && text.contains("collection quota"), "{r:?}");
    // Another database, past `maxDatabases`.
    assert!(ok(&c.run("app", Document::new().with("drop", "b"))));
    let r = c.run("other", Document::new().with("create", "c"));
    assert_eq!(errmsg(&r), "tenant acme is over its database quota: 1 of 1", "{r:?}");
    // A second search index.
    let index = |name: &str| {
        Value::Document(Document::new().with("name", name).with(
            "definition",
            Document::new().with("mappings", Document::new().with("dynamic", true)),
        ))
    };
    let create = |name: &str| {
        Document::new()
            .with("createSearchIndexes", "a")
            .with("indexes", Value::Array(vec![index(name)]))
    };
    let r = c.run("app", create("one"));
    assert!(ok(&r), "{r:?}");
    let r = c.run("app", create("two"));
    assert_eq!(code(&r), Some(OUT_OF_DISK_SPACE), "{r:?}");
    assert_eq!(errmsg(&r), "tenant acme is over its search index quota: 1 of 1");
    stop(nodes);
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
