//! 025 T147: the `archive` rule of `collMod` (FR-056, FR-060, FR-079, contract `archive.md`):
//! refused while some node lacks `--archive-url`, the `timeField` of a time series, no other
//! field while the manifest has entries, refused on views and capped collections, `release`
//! incompatible with a TTL index and with unique indexes besides `_id`, the tenant's
//! `archiveEnabled` switch, the downgrade it blocks, and the rule shown by `listCollections`
//! and `collStats`.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};
use teseladb_hlc::Hlc;
use teseladb_meta::archive::ManifestEntry;
use teseladb_meta::catalog::{CatalogCommand, Namespace};
use teseladb_wire::commands::Backend;

const INVALID_OPTIONS: i32 = 72;
const NOT_READY: &str = "the archive needs --archive-url on every node of the cluster";
const OTHER_FIELD: &str =
    "the archive rule cannot take another field while its manifest has entries";

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn run(m: &mut Mem, cmd: &str) -> Document {
    m.run("db", json(cmd))
}

fn node() -> Mem {
    let mut m = Mem::new();
    m.archive_ready = true;
    m
}

fn ok(m: &mut Mem, cmd: &str) {
    let r = run(m, cmd);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd}: {r:?}");
}

fn refused(m: &mut Mem, cmd: &str, code: i32, msg: &str) {
    let r = run(m, cmd);
    assert_eq!(field(&r, "code"), &Value::Int32(code), "{cmd}: {r:?}");
    assert_eq!(field(&r, "errmsg"), &Value::from(msg), "{cmd}: {r:?}");
}

fn id_of(m: &Mem, coll: &str) -> u32 {
    let ns = Namespace { db: "db".into(), coll: coll.into() };
    m.catalog.get(&ns).expect("collection").id
}

/// The `archive` of collection `coll` in `listCollections`.
fn listed(m: &mut Mem, coll: &str) -> Value {
    let filter = doc(&[("name", Value::from(coll))]);
    let cmd = doc(&[("listCollections", Value::Int32(1)), ("filter", Value::Document(filter))]);
    let r = m.run("db", cmd);
    match field(&r, "cursor.firstBatch.0.options") {
        Value::Document(o) => o.get("archive").cloned().unwrap_or(Value::Null),
        other => panic!("{other:?}"),
    }
}

/// What the listings show: the rule `(field, afterSeconds, release)` if set, then the files, rows
/// and bytes of the manifest.
fn shown(rule: Option<(&str, i64, bool)>, files: i64, rows: i64, bytes: i64) -> Value {
    let mut d = Document::new();
    if let Some((f, after, release)) = rule {
        d = d.with("field", f).with("afterSeconds", after).with("release", release);
    }
    Value::Document(d.with("files", files).with("rows", rows).with("bytes", bytes))
}

fn add_entry(m: &mut Mem, collection: u32, bytes: u64, released: bool) {
    let entry = ManifestEntry {
        object: format!("p/c/{collection}/{bytes}.parquet"),
        window: (0, 1_000),
        mark: Hlc { physical: 5, logical: 0 },
        rows: 4,
        bytes,
        released,
        ..ManifestEntry::default()
    };
    // The store holds the object: a read of a released window takes its rows (025 T157).
    m.archive_files.insert(entry.object.clone(), Vec::new());
    let cmd = CatalogCommand::ArchiveManifestAdd { collection, entry: Box::new(entry) };
    m.catalog_write(cmd).expect("entry added");
}

#[test]
fn a_rule_waits_for_an_archive_url_on_every_node() {
    let mut m = Mem::new();
    ok(&mut m, r#"{"create":"events"}"#);
    let set = r#"{"collMod":"events","archive":{"field":"createdAt","afterSeconds":86400}}"#;
    refused(&mut m, set, INVALID_OPTIONS, NOT_READY);
    m.archive_ready = true;
    ok(&mut m, set);
    assert_eq!(listed(&mut m, "events"), shown(Some(("createdAt", 86_400, false)), 0, 0, 0));
}

/// Decision of 30-11-2026 (025 FR-066): on a node that encrypts at rest in a cluster without a
/// PKI (`--insecure`), no other node could take the key its objects would be sealed with, so a
/// rule is refused naming why; taking a rule away still works, and a node that does not encrypt
/// archives in clear.
#[test]
fn a_rule_is_refused_where_the_archive_key_could_not_be_shared() {
    let mut m = node();
    ok(&mut m, r#"{"create":"events"}"#);
    let why = "the archive's objects would be encrypted at rest, and without a PKI (--insecure) \
               the cluster has no way to share their key with its other nodes";
    m.archive_unshared = Some(why.to_owned());
    let set = r#"{"collMod":"events","archive":{"field":"createdAt","afterSeconds":86400}}"#;
    refused(&mut m, set, INVALID_OPTIONS, why);
    let release = r#"{"collMod":"events","archive":{"field":"createdAt","afterSeconds":86400,"release":true}}"#;
    refused(&mut m, release, INVALID_OPTIONS, why);
    ok(&mut m, r#"{"collMod":"events","archive":null}"#);
    m.archive_unshared = None;
    ok(&mut m, set);
}

#[test]
fn listings_and_stats_show_the_files_rows_and_bytes_of_the_archive() {
    let mut m = node();
    ok(&mut m, r#"{"create":"events"}"#);
    ok(&mut m, r#"{"collMod":"events","archive":{"field":"at","afterSeconds":60,"release":true}}"#);
    let id = id_of(&m, "events");
    add_entry(&mut m, id, 300, true);
    add_entry(&mut m, id, 200, true);
    let want = shown(Some(("at", 60, true)), 2, 8, 500);
    assert_eq!(listed(&mut m, "events"), want);
    let stats = run(&mut m, r#"{"collStats":"events"}"#);
    assert_eq!(field(&stats, "archive"), &want);
    // A collection without archive shows none.
    ok(&mut m, r#"{"create":"plain"}"#);
    assert_eq!(listed(&mut m, "plain"), Value::Null);
    let stats = run(&mut m, r#"{"collStats":"plain"}"#);
    assert!(stats.get("archive").is_none(), "{stats:?}");
}

#[test]
fn a_time_series_archives_by_its_time_field() {
    let mut m = node();
    ok(&mut m, r#"{"create":"ts","timeseries":{"timeField":"t","metaField":"m"}}"#);
    ok(&mut m, r#"{"collMod":"ts","archive":{"afterSeconds":3600}}"#);
    let shown = Document::new().with("a", listed(&mut m, "ts"));
    assert_eq!(field(&shown, "a.field"), &Value::from("t"));
    ok(&mut m, r#"{"collMod":"ts","archive":{"field":"t","afterSeconds":3600}}"#);
    refused(
        &mut m,
        r#"{"collMod":"ts","archive":{"field":"other","afterSeconds":3600}}"#,
        INVALID_OPTIONS,
        "the archive rule of a time-series collection reads its timeField 't'",
    );
    // Any other collection names its field.
    ok(&mut m, r#"{"create":"plain"}"#);
    refused(
        &mut m,
        r#"{"collMod":"plain","archive":{"afterSeconds":3600}}"#,
        40414,
        "BSON field 'collMod.archive.field' is missing but a required field",
    );
}

#[test]
fn the_field_stays_while_the_manifest_has_entries() {
    let mut m = node();
    ok(&mut m, r#"{"create":"events"}"#);
    ok(&mut m, r#"{"collMod":"events","archive":{"field":"a","afterSeconds":60}}"#);
    ok(&mut m, r#"{"collMod":"events","archive":{"field":"b","afterSeconds":60}}"#);
    let id = id_of(&m, "events");
    add_entry(&mut m, id, 10, false);
    let other = r#"{"collMod":"events","archive":{"field":"a","afterSeconds":60}}"#;
    refused(&mut m, other, INVALID_OPTIONS, OTHER_FIELD);
    ok(&mut m, r#"{"collMod":"events","archive":{"field":"b","afterSeconds":120}}"#);
    // Taking the rule away keeps the manifest, and the field with it.
    ok(&mut m, r#"{"collMod":"events","archive":null}"#);
    assert_eq!(listed(&mut m, "events"), shown(None, 1, 4, 10));
    refused(&mut m, other, INVALID_OPTIONS, OTHER_FIELD);
}

#[test]
fn views_and_capped_collections_take_no_rule() {
    let mut m = node();
    ok(&mut m, r#"{"create":"src"}"#);
    ok(&mut m, r#"{"create":"v","viewOn":"src","pipeline":[]}"#);
    ok(&mut m, r#"{"create":"cap","capped":true,"size":4096}"#);
    let rule =
        |c: &str| format!(r#"{{"collMod":"{c}","archive":{{"field":"t","afterSeconds":1}}}}"#);
    refused(&mut m, &rule("v"), INVALID_OPTIONS, "option not supported on a view: archive");
    refused(
        &mut m,
        &rule("cap"),
        INVALID_OPTIONS,
        "the archive rule is not supported on a capped collection",
    );
}

#[test]
fn release_refuses_ttl_and_unique_indexes_and_an_older_feature_version() {
    let mut m = node();
    ok(&mut m, r#"{"create":"events"}"#);
    let release = r#"{"collMod":"events","archive":{"field":"t","afterSeconds":1,"release":true}}"#;
    ok(
        &mut m,
        r#"{"createIndexes":"events","indexes":[{"key":{"t":1},"name":"ttl","expireAfterSeconds":60}]}"#,
    );
    refused(
        &mut m,
        release,
        INVALID_OPTIONS,
        "an archive rule with release is not supported on a collection with a TTL index",
    );
    ok(&mut m, r#"{"dropIndexes":"events","index":"ttl"}"#);
    ok(
        &mut m,
        r#"{"createIndexes":"events","indexes":[{"key":{"u":1},"name":"u","unique":true}]}"#,
    );
    refused(
        &mut m,
        release,
        INVALID_OPTIONS,
        "an archive rule with release needs a collection without unique indexes besides _id",
    );
    ok(&mut m, r#"{"dropIndexes":"events","index":"u"}"#);
    let r = m.run("admin", json(r#"{"setFeatureCompatibilityVersion":"8.0","confirm":true}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    refused(
        &mut m,
        release,
        INVALID_OPTIONS,
        "an archive rule with release needs the latest featureCompatibilityVersion",
    );
    // A copy without release takes an older version, a TTL index and unique indexes.
    ok(
        &mut m,
        r#"{"createIndexes":"events","indexes":[{"key":{"u":1},"name":"u","unique":true}]}"#,
    );
    ok(&mut m, r#"{"collMod":"events","archive":{"field":"t","afterSeconds":1}}"#);
}

#[test]
fn a_tenant_sets_a_rule_only_with_its_archive_switch() {
    use teseladb_wire::commands::{NodeSessions, Timeouts};
    use teseladb_wire::connection::{Connection, Request};
    use teseladb_wire::dispatch::{Action, ClusterTime, NodeInfo, Topology, dispatch_with};
    use teseladb_wire::msg::OpMsg;
    fn send(m: &mut Mem, cmd: &str) -> Document {
        let cmd = json(cmd).with("$tenant", "acme").with("$db", "db");
        let bytes = OpMsg::encode(1, 0, 0, &cmd.to_bytes().unwrap());
        let mut c = Connection::new(1);
        c.receive(&bytes);
        let req: Request = c.next_request().unwrap().unwrap();
        let info = NodeInfo {
            topology: Topology { process_id: [1; 12], counter: 0 },
            cluster_time: ClusterTime { time: 1, increment: 1 },
            now_ms: 0,
            keys: None,
            replica_set: None,
        };
        let shared = std::mem::take(&mut m.shared);
        let a = dispatch_with(&mut c, &req, &info, Some((m, &shared)));
        m.shared = shared;
        match a {
            Action::Reply(d) => d,
            other => panic!("{other:?}"),
        }
    }
    let mut m = node();
    m.shared = std::sync::Mutex::new(NodeSessions::new(Timeouts::default()));
    m.tenants = vec![(1, "acme".to_owned())];
    send(&mut m, r#"{"create":"events"}"#);
    let set = r#"{"collMod":"events","archive":{"field":"t","afterSeconds":1}}"#;
    let r = send(&mut m, set);
    assert_eq!(field(&r, "code"), &Value::Int32(13), "{r:?}");
    assert_eq!(field(&r, "errmsg"), &Value::from("the archive is not enabled for this tenant"));
    m.archive_tenants = vec![1];
    let r = send(&mut m, set);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
}

#[test]
fn a_collection_that_releases_refuses_ttl_and_unique_indexes() {
    let mut m = node();
    ok(&mut m, r#"{"create":"events"}"#);
    ok(&mut m, r#"{"collMod":"events","archive":{"field":"t","afterSeconds":1,"release":true}}"#);
    let msg = "a TTL or unique index is not supported on a collection whose archive rule releases";
    refused(
        &mut m,
        r#"{"createIndexes":"events","indexes":[{"key":{"t":1},"name":"ttl","expireAfterSeconds":60}]}"#,
        INVALID_OPTIONS,
        msg,
    );
    refused(
        &mut m,
        r#"{"createIndexes":"events","indexes":[{"key":{"u":1},"name":"u","unique":true}]}"#,
        INVALID_OPTIONS,
        msg,
    );
    ok(&mut m, r#"{"createIndexes":"events","indexes":[{"key":{"u":1},"name":"u"}]}"#);
}

#[test]
fn the_rule_is_checked_before_it_is_written() {
    let mut m = node();
    ok(&mut m, r#"{"create":"events"}"#);
    refused(
        &mut m,
        r#"{"collMod":"events","archive":5}"#,
        14,
        "BSON field 'collMod.archive' is the wrong type 'int', expected type 'object'",
    );
    refused(
        &mut m,
        r#"{"collMod":"events","archive":{"field":"t","afterSeconds":1,"x":1}}"#,
        40415,
        "BSON field 'collMod.archive.x' is an unknown field.",
    );
    refused(
        &mut m,
        r#"{"collMod":"events","archive":{"field":"t","afterSeconds":-1}}"#,
        2,
        "BSON field 'collMod.archive.afterSeconds' value must be >= 0, actual value '-1'",
    );
    refused(
        &mut m,
        r#"{"collMod":"events","archive":{"field":"t"}}"#,
        40414,
        "BSON field 'collMod.archive.afterSeconds' is missing but a required field",
    );
    refused(
        &mut m,
        r#"{"collMod":"events","archive":{"field":"t","afterSeconds":1,"purge":true}}"#,
        INVALID_OPTIONS,
        "purge only applies when the archive rule is taken away: {purge: true} alone",
    );
    refused(
        &mut m,
        r#"{"collMod":"events","archive":{"field":"t","afterSeconds":1},"validationLevel":"off"}"#,
        INVALID_OPTIONS,
        "Cannot combine the archive option with other modification options in a single collMod command",
    );
    assert!(m.catalog.archive.is_empty(), "nothing written");
}

#[test]
fn purge_deletes_copies_and_never_released_entries() {
    let mut m = node();
    ok(&mut m, r#"{"create":"copies"}"#);
    ok(&mut m, r#"{"collMod":"copies","archive":{"field":"t","afterSeconds":1}}"#);
    let copies = id_of(&m, "copies");
    add_entry(&mut m, copies, 10, false);
    ok(&mut m, r#"{"collMod":"copies","archive":{"purge":true}}"#);
    assert!(m.catalog.archive_of(copies).is_none());
    assert_eq!(m.catalog.archive_dropped.get(&copies).map(|s| s.files()), Some(1));
    ok(&mut m, r#"{"create":"released"}"#);
    ok(&mut m, r#"{"collMod":"released","archive":{"field":"t","afterSeconds":1,"release":true}}"#);
    let released = id_of(&m, "released");
    add_entry(&mut m, released, 10, true);
    refused(
        &mut m,
        r#"{"collMod":"released","archive":{"purge":true}}"#,
        INVALID_OPTIONS,
        "released archive entries cannot be taken back: drop the collection to delete them",
    );
    assert_eq!(m.catalog.archive_of(released).map(|s| s.files()), Some(1));
}

#[test]
fn a_rule_blocks_the_downgrade_of_the_feature_version() {
    let mut m = node();
    ok(&mut m, r#"{"create":"events"}"#);
    ok(&mut m, r#"{"collMod":"events","archive":{"field":"t","afterSeconds":1}}"#);
    let ns = Namespace { db: "db".into(), coll: "events".into() };
    let uuid = teseladb_wire::commands::uuid_text(&m.catalog.get(&ns).unwrap().uuid);
    let r = m.run("admin", json(r#"{"setFeatureCompatibilityVersion":"8.0","confirm":true}"#));
    assert_eq!(field(&r, "codeName"), &Value::from("CannotDowngrade"), "{r:?}");
    let msg = format!(
        "Cannot downgrade the cluster when there are collections with an archive rule. Please unset the option or drop the collection(s) before downgrading. First detected collection with an archive rule: db.events (UUID: {uuid})."
    );
    assert_eq!(field(&r, "errmsg"), &Value::from(msg.as_str()));
    ok(&mut m, r#"{"collMod":"events","archive":null}"#);
    let r = m.run("admin", json(r#"{"setFeatureCompatibilityVersion":"8.0","confirm":true}"#));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
}

/// The reference dump tool lists a collection's options from `listCollections`, `archive` among
/// them, and the reference restore tool gives them all to `create` (025 FR-068): the restored
/// collection gets the same rule and none of the dumped manifest, a manifest without rule sets
/// nothing, and a cluster that cannot take the rule creates nothing.
#[test]
fn create_takes_the_archive_rule_a_dump_listed() {
    let mut m = node();
    ok(&mut m, r#"{"create":"events"}"#);
    ok(&mut m, r#"{"collMod":"events","archive":{"field":"t","afterSeconds":60,"release":true}}"#);
    let events = id_of(&m, "events");
    add_entry(&mut m, events, 10, true);
    let dumped = listed(&mut m, "events");
    assert_eq!(dumped, shown(Some(("t", 60, true)), 1, 4, 10));
    let create = |coll: &str, archive: &Value| {
        doc(&[("create", Value::from(coll)), ("archive", archive.clone())])
    };
    let r = m.run("db", create("copy", &dumped));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(listed(&mut m, "copy"), shown(Some(("t", 60, true)), 0, 0, 0));

    // A manifest kept after its rule was taken away: nothing to set.
    let r = m.run("db", create("no_rule", &shown(None, 3, 12, 30)));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(listed(&mut m, "no_rule"), Value::Null);

    // `purge` and any other field are not a listed rule.
    let purge = Value::Document(Document::new().with("purge", true));
    let r = m.run("db", create("purged", &purge));
    assert_eq!(field(&r, "codeName"), &Value::from("IDLUnknownField"), "{r:?}");

    // A cluster without the archive url refuses it and creates nothing.
    let mut bare = Mem::new();
    let r = bare.run("db", create("events", &dumped));
    assert_eq!(field(&r, "code"), &Value::Int32(INVALID_OPTIONS), "{r:?}");
    assert_eq!(field(&r, "errmsg"), &Value::from(NOT_READY), "{r:?}");
    assert!(bare.catalog.collections.is_empty(), "nothing created");
}

/// 025 lane R47: `create` with an archive rule that `collMod` would refuse on what it creates (a
/// view, a capped collection, a negative age, a time series' other field) refuses it before it
/// creates anything, rather than leaving a collection without the rule it failed to set.
#[test]
fn create_with_a_rule_collmod_would_refuse_creates_nothing() {
    let mut m = node();
    ok(&mut m, r#"{"create":"base"}"#);
    let before = m.catalog.collections.len();
    let cases = [
        r#"{"create":"v","viewOn":"base","pipeline":[],"archive":{"field":"t","afterSeconds":60}}"#,
        r#"{"create":"cap","capped":true,"size":4096,"archive":{"field":"t","afterSeconds":60}}"#,
        r#"{"create":"neg","archive":{"field":"t","afterSeconds":-1}}"#,
        r#"{"create":"nofield","archive":{"afterSeconds":60}}"#,
        r#"{"create":"ts","timeseries":{"timeField":"at"},"archive":{"field":"t","afterSeconds":60}}"#,
    ];
    for cmd in cases {
        let r = run(&mut m, cmd);
        assert_ne!(field(&r, "ok"), &Value::Double(1.0), "{cmd}: {r:?}");
        assert_eq!(m.catalog.collections.len(), before, "{cmd} created nothing");
    }
    // A time series with its own timeField takes the rule.
    ok(&mut m, r#"{"create":"ts","timeseries":{"timeField":"at"},"archive":{"afterSeconds":60}}"#);
}
