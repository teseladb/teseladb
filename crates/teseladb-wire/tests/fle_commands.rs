//! Queryable Encryption through the dispatch (017 FR-002 to FR-006): `create` with
//! `encryptedFields` and its conflicts, the writes with insert payloads, each statement in a
//! transaction of the node with its ESC position, ECOC entry and `__safeContent__` tag, the
//! queries with find payloads, the updates that keep `__safeContent__` to the live tags, and
//! compaction and cleanup; with the client's payloads built here as a driver builds them.

mod common;

use std::sync::Mutex;

use common::{Mem, doc, field};
use teseladb_bson::types as t;
use teseladb_bson::{Document, Value};
use teseladb_fle::cipher;
use teseladb_fle::subtype::BlobSubtype;
use teseladb_fle::tokens::Token;
use teseladb_wire::commands::txn::resolve_queued;
use teseladb_wire::commands::{NodeSessions, Timeouts};
use teseladb_wire::connection::{Connection, Request};
use teseladb_wire::dispatch::{Action, ClusterTime, NodeInfo, Topology, dispatch_with};
use teseladb_wire::msg::OpMsg;

const DB: &str = "t";
const KEY: [u8; 16] = [1; 16];
/// The client's ECOC token of field `ssn`.
const ECOC: Token = Token([0xec; 32]);
const ESC: &str = "enxcol_.c.esc";
const ECOC_COLL: &str = "enxcol_.c.ecoc";

fn info() -> NodeInfo {
    NodeInfo {
        topology: Topology { process_id: [1; 12], counter: 0 },
        cluster_time: ClusterTime { time: 1, increment: 1 },
        now_ms: 0,
        keys: None,
        replica_set: None,
    }
}

/// `cmd` on `db` through the dispatch, as a client sends it.
fn run(m: &mut Mem, db: &str, cmd: Document) -> Document {
    let bytes = OpMsg::encode(1, 0, 0, &cmd.with("$db", db).to_bytes().unwrap());
    let mut conn = Connection::new(9);
    conn.receive(&bytes);
    let req: Request = conn.next_request().unwrap().unwrap();
    let shared = std::mem::take(&mut m.shared);
    let r = dispatch_with(&mut conn, &req, &info(), Some((&mut *m, &shared)));
    resolve_queued(m, &shared);
    m.shared = shared;
    match r {
        Action::Reply(d) => d,
        other => panic!("{other:?}"),
    }
}

fn bin(subtype: u8, bytes: &[u8]) -> Value {
    Value::Binary { subtype, bytes: bytes.to_vec() }
}

fn ok(r: &Document) -> bool {
    field(r, "ok") == &Value::Double(1.0)
}

fn code(r: &Document) -> i32 {
    match r.get("code") {
        Some(Value::Int32(c)) => *c,
        _ => panic!("no code: {r:?}"),
    }
}

fn errmsg(r: &Document) -> &str {
    match r.get("errmsg") {
        Some(Value::String(s)) => s,
        _ => panic!("no errmsg: {r:?}"),
    }
}

/// The `encryptedFields` of `c`: `ssn`, a string queried by equality without contention.
fn encrypted_fields() -> Document {
    let eq = Document::new().with("queryType", "equality").with("contention", Value::Int64(0));
    let ssn = Document::new()
        .with("keyId", bin(t::BINARY_UUID, &KEY))
        .with("path", "ssn")
        .with("bsonType", "string")
        .with("queries", eq);
    Document::new().with("fields", vec![Value::Document(ssn)])
}

/// A node with collection `c` of encrypted fields.
fn node() -> Mem {
    let mut m = Mem::new();
    m.shared = Mutex::new(NodeSessions::new(Timeouts::default()));
    let create = Document::new().with("create", "c").with("encryptedFields", encrypted_fields());
    let r = run(&mut m, DB, create);
    assert!(ok(&r), "{r:?}");
    m
}

/// The client's tokens of one plaintext value.
struct Plain {
    edc: Token,
    esc: Token,
}

fn plain(seed: u8) -> Plain {
    Plain { edc: Token([seed; 32]), esc: Token([seed + 1; 32]) }
}

/// The insert payload of `v` with key `key`, as a driver sends it (contention factor 0).
fn payload(v: &Plain, key: [u8; 16]) -> Value {
    let (edc, esc) = (v.edc.derive_u64(0), v.esc.derive_u64(0));
    let mut entry = esc.0.to_vec();
    entry.push(0);
    let doc = Document::new()
        .with("d", bin(t::BINARY_GENERIC, &edc.0))
        .with("s", bin(t::BINARY_GENERIC, &esc.0))
        .with("l", bin(t::BINARY_GENERIC, &[0x5e; 32]))
        .with("p", bin(t::BINARY_GENERIC, &cipher::encrypt(&ECOC, [3; 16], &entry)))
        .with("u", bin(t::BINARY_UUID, &key))
        .with("t", Value::Int32(i32::from(t::STRING)))
        .with("v", bin(t::BINARY_GENERIC, b"key id and client ciphertext"))
        .with("e", bin(t::BINARY_GENERIC, &[0x5d; 32]))
        .with("k", Value::Int64(0));
    encrypted(BlobSubtype::Fle2InsertUpdate, &doc)
}

fn encrypted(subtype: BlobSubtype, doc: &Document) -> Value {
    let mut bytes = vec![subtype as u8];
    bytes.extend(doc.to_bytes().unwrap());
    bin(t::BINARY_ENCRYPTED, &bytes)
}

/// The find payload of an equality on `v`.
fn equality(v: &Plain) -> Value {
    let doc = Document::new()
        .with("d", bin(t::BINARY_GENERIC, &v.edc.0))
        .with("s", bin(t::BINARY_GENERIC, &v.esc.0))
        .with("l", bin(t::BINARY_GENERIC, &[0x5e; 32]))
        .with("cm", Value::Int64(0));
    encrypted(BlobSubtype::Fle2FindEquality, &doc)
}

/// `encryptionInformation` as a driver sends it.
fn information() -> Document {
    Document::new().with("type", 1).with("schema", Document::new().with("t.c", encrypted_fields()))
}

fn with_information(cmd: Document) -> Document {
    cmd.with("encryptionInformation", information())
}

fn doc_with_ssn(id: i32, v: &Plain) -> Value {
    Value::Document(Document::new().with("_id", id).with("ssn", payload(v, KEY)))
}

/// The documents of `coll`, read without encryption.
fn all(m: &mut Mem, coll: &str) -> Vec<Document> {
    let r =
        run(m, DB, Document::new().with("find", coll).with("sort", Document::new().with("_id", 1)));
    assert!(ok(&r), "{r:?}");
    teseladb_wire::commands::fle::first_batch(&r)
}

fn tags(d: &Document) -> usize {
    match d.get("__safeContent__") {
        Some(Value::Array(a)) => a.len(),
        _ => 0,
    }
}

fn insert(m: &mut Mem, docs: Vec<Value>) -> Document {
    run(m, DB, with_information(Document::new().with("insert", "c").with("documents", docs)))
}

fn int(r: &Document, k: &str) -> i32 {
    match r.get(k) {
        Some(Value::Int32(n)) => *n,
        other => panic!("{k}: {other:?} in {r:?}"),
    }
}

/// FR-003: each document of an insert becomes an indexed value with one ESC position, one ECOC
/// entry and one tag, each statement in its own transaction of the node; a statement with a write
/// error leaves it at its own index, and a payload of another key fails the command after the
/// statements before it committed.
#[test]
fn an_insert_keeps_one_esc_position_one_ecoc_entry_and_one_tag_per_value() {
    let mut m = node();
    let (a, b) = (plain(10), plain(20));
    let r = insert(&mut m, vec![doc_with_ssn(1, &a), doc_with_ssn(2, &a)]);
    assert!(ok(&r), "{r:?}");
    assert_eq!(int(&r, "n"), 2);
    let docs = all(&mut m, "c");
    assert_eq!(docs.iter().map(tags).collect::<Vec<_>>(), [1, 1]);
    assert!(matches!(docs[0].get("ssn"), Some(Value::Binary { subtype: t::BINARY_ENCRYPTED, .. })));
    assert_eq!((all(&mut m, ESC).len(), all(&mut m, ECOC_COLL).len()), (2, 2));
    // A duplicate `_id`: a write error at its own index, and the ordered insert stops there.
    let r = insert(&mut m, vec![doc_with_ssn(3, &b), doc_with_ssn(1, &b), doc_with_ssn(5, &b)]);
    assert_eq!(int(&r, "n"), 1, "{r:?}");
    let Some(Value::Array(errors)) = r.get("writeErrors") else { panic!("{r:?}") };
    let first = errors[0].as_document().unwrap();
    assert_eq!(first.get("index"), Some(&Value::Int32(1)));
    assert_eq!(first.get("code"), Some(&Value::Int32(11000)));
    assert_eq!(all(&mut m, "c").len(), 3, "the ordered insert stopped at its error");
    // Unordered: the statement after the error runs.
    let r = run(
        &mut m,
        DB,
        with_information(
            Document::new()
                .with("insert", "c")
                .with("documents", vec![doc_with_ssn(1, &b), doc_with_ssn(7, &b)])
                .with("ordered", false),
        ),
    );
    assert_eq!(int(&r, "n"), 1, "{r:?}");
    assert_eq!(all(&mut m, "c").len(), 4);
    // Another key fails the command; the statement before it is committed.
    let wrong = Value::Document(Document::new().with("_id", 4).with("ssn", payload(&b, [9; 16])));
    let r = insert(&mut m, vec![doc_with_ssn(8, &b), wrong]);
    assert_eq!(code(&r), 6_726_301, "{r:?}");
    assert_eq!(
        errmsg(&r),
        "Mismatched keyId for field 'ssn' expected 01010101-0101-0101-0101-010101010101, found \
         09090909-0909-0909-0909-090909090909"
    );
    assert_eq!(all(&mut m, "c").len(), 5);
}

/// FR-004: a query's find payload becomes the tags of every position of its value, in `find`,
/// `count` and the `$match` of `aggregate`; a delete finds its documents the same way. `distinct`
/// takes no `encryptionInformation` (its fields in the reference's IDL).
#[test]
fn queries_and_deletes_find_the_documents_of_an_encrypted_value() {
    let mut m = node();
    let (a, b) = (plain(10), plain(20));
    let r = insert(&mut m, vec![doc_with_ssn(1, &a), doc_with_ssn(2, &a), doc_with_ssn(3, &b)]);
    assert_eq!(int(&r, "n"), 3, "{r:?}");
    let filter = Document::new().with("ssn", equality(&a));
    let find = with_information(Document::new().with("find", "c").with("filter", filter.clone()));
    let r = run(&mut m, DB, find);
    assert_eq!(teseladb_wire::commands::fle::first_batch(&r).len(), 2, "{r:?}");
    let count = with_information(Document::new().with("count", "c").with("query", filter.clone()));
    assert_eq!(int(&run(&mut m, DB, count), "n"), 2);
    let distinct = with_information(
        Document::new().with("distinct", "c").with("key", "_id").with("query", filter.clone()),
    );
    let r = run(&mut m, DB, distinct);
    assert_eq!(
        (code(&r), errmsg(&r)),
        (40415, "BSON field 'distinct.encryptionInformation' is an unknown field.")
    );
    // The argument check refuses it before the encryption step reads the filter: a malformed find
    // payload gets the same refusal.
    let malformed = Document::new()
        .with("ssn", encrypted(BlobSubtype::Fle2FindEquality, &Document::new().with("x", 1)));
    let distinct = with_information(
        Document::new().with("distinct", "c").with("key", "_id").with("query", malformed),
    );
    let r = run(&mut m, DB, distinct);
    assert_eq!(
        (code(&r), errmsg(&r)),
        (40415, "BSON field 'distinct.encryptionInformation' is an unknown field.")
    );
    let pipeline = vec![
        Value::Document(Document::new().with("$match", filter.clone())),
        Value::Document(Document::new().with("$count", "n")),
        Value::Int32(1),
    ];
    let aggregate = with_information(
        Document::new()
            .with("aggregate", "c")
            .with("pipeline", pipeline[..2].to_vec())
            .with("cursor", Document::new()),
    );
    let r = run(&mut m, DB, aggregate);
    let counted = teseladb_wire::commands::fle::first_batch(&r);
    assert_eq!(counted[0].get("n"), Some(&Value::Int32(2)), "{r:?}");
    // A stage that is no document is kept as it is, and gets the command's own error.
    let odd = with_information(
        Document::new()
            .with("aggregate", "c")
            .with("pipeline", pipeline)
            .with("cursor", Document::new()),
    );
    assert!(!ok(&run(&mut m, DB, odd)));
    let deletes =
        vec![Value::Document(Document::new().with("q", filter).with("limit", 0)), Value::Int32(1)];
    let delete = with_information(
        Document::new().with("delete", "c").with("deletes", deletes[..1].to_vec()),
    );
    let r = run(&mut m, DB, delete);
    assert_eq!(int(&r, "n"), 2, "{r:?}");
    assert_eq!(all(&mut m, "c").len(), 1);
    // A statement that is no document is kept, and gets the command's own error.
    let odd = with_information(Document::new().with("delete", "c").with("deletes", deletes));
    assert!(!ok(&run(&mut m, DB, odd)));
}

/// FR-003: an update's payloads become indexed values and `__safeContent__` keeps only the tags
/// of the values the document still has; the updates the reference refuses with encryption.
#[test]
fn an_update_keeps_the_tags_of_the_values_the_document_still_has() {
    let mut m = node();
    let (a, b) = (plain(10), plain(20));
    assert_eq!(int(&insert(&mut m, vec![doc_with_ssn(1, &a), doc_with_ssn(2, &a)]), "n"), 2);
    let update = |statements: Vec<Value>| {
        with_information(Document::new().with("update", "c").with("updates", statements))
    };
    let statement = |id: i32, u: Document| {
        Value::Document(Document::new().with("q", Document::new().with("_id", id)).with("u", u))
    };
    let set = Document::new().with("$set", Document::new().with("ssn", payload(&b, KEY)));
    let r = run(&mut m, DB, update(vec![statement(1, set)]));
    assert_eq!((int(&r, "n"), int(&r, "nModified")), (1, 1), "{r:?}");
    let docs = all(&mut m, "c");
    assert_eq!(tags(&docs[0]), 1, "the old value's tag was pulled: {:?}", docs[0]);
    // A replacement keeps its own payload's tag.
    let replacement = Document::new().with("ssn", payload(&a, KEY)).with("x", 1);
    let r = run(&mut m, DB, update(vec![statement(2, replacement)]));
    assert_eq!(int(&r, "nModified"), 1, "{r:?}");
    assert_eq!(tags(&all(&mut m, "c")[1]), 1);
    // An upsert reports its document.
    let upsert = Value::Document(
        Document::new()
            .with("q", Document::new().with("_id", 9))
            .with("u", Document::new().with("$set", Document::new().with("y", 1)))
            .with("upsert", true),
    );
    let r = run(&mut m, DB, update(vec![upsert]));
    assert!(r.get("upserted").is_some(), "{r:?}");
    // `__safeContent__` is the node's: a write error, and the next statement does not run.
    let touch = Document::new().with("$set", Document::new().with("__safeContent__", 1));
    let r = run(
        &mut m,
        DB,
        update(vec![
            statement(1, touch),
            statement(2, Document::new().with("$set", Document::new().with("z", 1))),
        ]),
    );
    let Some(Value::Array(errors)) = r.get("writeErrors") else { panic!("{r:?}") };
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].as_document().unwrap().get("code"), Some(&Value::Int32(6_666_200)));
    let multi = Value::Document(
        Document::new()
            .with("q", Document::new())
            .with("u", Document::new().with("$set", Document::new().with("y", 2)))
            .with("multi", true),
    );
    let r = run(&mut m, DB, update(vec![multi]));
    assert_eq!((code(&r), errmsg(&r)), (6_371_503, "FLE only supports single document updates"));
    let pipeline = Value::Document(Document::new().with("q", Document::new()).with(
        "u",
        vec![Value::Document(Document::new().with("$set", Document::new().with("y", 3)))],
    ));
    let r = run(&mut m, DB, update(vec![pipeline]));
    assert_eq!(
        (code(&r), errmsg(&r)),
        (6_371_517, "FLE only supports modifier and replacement style updates")
    );
    // A statement without a filter document gets the command's own error.
    let bare = Value::Document(Document::new().with("u", Document::new()));
    assert!(!ok(&run(&mut m, DB, update(vec![bare]))));
}

/// FR-003: `findAndModify` with encryption answers the document before the change and keeps its
/// tags to its values; `new: true` and a change of `__safeContent__` are refused.
#[test]
fn find_and_modify_answers_the_document_before_and_keeps_its_tags() {
    let mut m = node();
    let (a, b) = (plain(10), plain(20));
    assert_eq!(int(&insert(&mut m, vec![doc_with_ssn(1, &a)]), "n"), 1);
    let fam = |update: Document, new: bool| {
        with_information(
            Document::new()
                .with("findAndModify", "c")
                .with("query", Document::new().with("_id", 1))
                .with("update", update)
                .with("new", new),
        )
    };
    let set = Document::new().with("$set", Document::new().with("ssn", payload(&b, KEY)));
    let r = run(&mut m, DB, fam(set.clone(), false));
    assert!(ok(&r), "{r:?}");
    let Some(Value::Document(before)) = r.get("value") else { panic!("{r:?}") };
    assert_eq!(before.get("_id"), Some(&Value::Int32(1)));
    assert_eq!(tags(&all(&mut m, "c")[0]), 1, "only the new value's tag");
    let r = run(&mut m, DB, fam(set, true));
    assert_eq!(
        (code(&r), errmsg(&r)),
        (6_371_402, "findAndModify with encryption only supports new: false")
    );
    let touch = Document::new().with("$set", Document::new().with("__safeContent__.0", 1));
    let r = run(&mut m, DB, fam(touch, false));
    assert_eq!(
        (code(&r), errmsg(&r)),
        (6_666_200, "Cannot modify __safeContent__ field in document.")
    );
    // A removal has no update to process.
    let remove = with_information(
        Document::new()
            .with("findAndModify", "c")
            .with("query", Document::new().with("_id", 1))
            .with("remove", true),
    );
    assert!(ok(&run(&mut m, DB, remove)));
    assert!(all(&mut m, "c").is_empty());
}

/// FR-005: compaction anchors the positions of the ESC and removes the ECOC entries it read, and
/// cleanup leaves the null anchor; their argument errors as the reference answers them.
#[test]
fn compaction_and_cleanup_fold_the_esc_and_empty_the_ecoc() {
    let mut m = node();
    let a = plain(10);
    assert_eq!(int(&insert(&mut m, vec![doc_with_ssn(1, &a), doc_with_ssn(2, &a)]), "n"), 2);
    let tokens = Document::new().with("ssn", bin(t::BINARY_GENERIC, &ECOC.0));
    let compact = Document::new()
        .with("compactStructuredEncryptionData", "c")
        .with("compactionTokens", tokens.clone());
    let r = run(&mut m, DB, compact.clone());
    assert!(ok(&r), "{r:?}");
    let Some(Value::Document(stats)) = r.get("stats") else { panic!("{r:?}") };
    let ecoc = stats.get("ecoc").and_then(Value::as_document).unwrap();
    assert_eq!(ecoc.get("read"), Some(&Value::Int64(2)));
    assert!(all(&mut m, ECOC_COLL).is_empty(), "the entries read are removed");
    // The queries still find both documents through the anchor.
    let find = with_information(
        Document::new().with("find", "c").with("filter", Document::new().with("ssn", equality(&a))),
    );
    assert_eq!(teseladb_wire::commands::fle::first_batch(&run(&mut m, DB, find.clone())).len(), 2);
    assert_eq!(int(&insert(&mut m, vec![doc_with_ssn(3, &a)]), "n"), 1);
    let cleanup = Document::new()
        .with("cleanupStructuredEncryptionData", "c")
        .with("cleanupTokens", tokens.clone());
    let r = run(&mut m, DB, cleanup);
    assert!(ok(&r), "{r:?}");
    assert_eq!(teseladb_wire::commands::fle::first_batch(&run(&mut m, DB, find)).len(), 3);
    let with_padding = compact.clone().with("anchorPaddingFactor", 0.5);
    assert!(ok(&run(&mut m, DB, with_padding)));
    // The argument errors.
    let r = run(&mut m, DB, compact.clone().with("extra", 1));
    assert_eq!(
        (code(&r), errmsg(&r)),
        (40415, "BSON field 'compactStructuredEncryptionData.extra' is an unknown field.")
    );
    let r = run(&mut m, DB, compact.clone().with("anchorPaddingFactor", 1));
    assert_eq!(code(&r), 14, "{r:?}");
    let missing = Document::new().with("compactStructuredEncryptionData", "c");
    let r = run(&mut m, DB, missing);
    assert_eq!(
        (code(&r), errmsg(&r)),
        (
            40414,
            "BSON field 'compactStructuredEncryptionData.compactionTokens' is missing but a required field"
        )
    );
    let wrong =
        Document::new().with("compactStructuredEncryptionData", "c").with("compactionTokens", 1);
    assert_eq!(code(&run(&mut m, DB, wrong)), 14);
    let bad_token = Document::new()
        .with("compactStructuredEncryptionData", "c")
        .with("compactionTokens", Document::new().with("ssn", bin(t::BINARY_GENERIC, &[1, 2])));
    assert!(!ok(&run(&mut m, DB, bad_token)));
    let not_named = Document::new()
        .with("compactStructuredEncryptionData", 1)
        .with("compactionTokens", tokens.clone());
    assert_eq!(code(&run(&mut m, DB, not_named)), 14);
    assert!(ok(&run(&mut m, DB, Document::new().with("create", "plain"))));
    let plain_coll = Document::new()
        .with("compactStructuredEncryptionData", "plain")
        .with("compactionTokens", tokens);
    let r = run(&mut m, DB, plain_coll);
    assert_eq!(
        (code(&r), errmsg(&r)),
        (2, "Target namespace t.plain is not an encrypted collection")
    );
}

/// FR-006: `encryptionInformation` is read with the reference's IDL rules.
#[test]
fn encryption_information_is_read_with_its_idl_rules() {
    let mut m = node();
    let find = |information: Value| {
        Document::new().with("find", "c").with("encryptionInformation", information)
    };
    let r = run(&mut m, DB, find(Value::Int32(1)));
    assert_eq!(code(&r), 14, "{r:?}");
    let r = run(&mut m, DB, find(Value::Document(Document::new().with("x", 1))));
    assert_eq!(
        (code(&r), errmsg(&r)),
        (40415, "BSON field 'find.encryptionInformation.x' is an unknown field.")
    );
    let r = run(&mut m, DB, find(Value::Document(Document::new().with("type", 1))));
    assert_eq!(
        (code(&r), errmsg(&r)),
        (40414, "BSON field 'find.encryptionInformation.schema' is missing but a required field")
    );
    // A command that is neither a query nor a write has no step: its own fields refuse it. One on
    // a collection without encrypted fields, or that names none, runs as it is.
    let list =
        Document::new().with("listIndexes", "c").with("encryptionInformation", information());
    let r = run(&mut m, DB, list);
    assert_eq!(
        (code(&r), errmsg(&r)),
        (40415, "BSON field 'listIndexes.encryptionInformation' is an unknown field.")
    );
    // Created by the module's command alone, outside the dispatch.
    assert!(ok(&m.run(DB, doc(&[("create", Value::from("plain"))]))));
    let plain_find = with_information(Document::new().with("find", "plain"));
    assert!(ok(&run(&mut m, DB, plain_find)));
    let plain_insert = with_information(
        Document::new()
            .with("insert", "plain")
            .with("documents", vec![Value::Document(Document::new().with("_id", 1))]),
    );
    assert!(ok(&run(&mut m, DB, plain_insert)));
    let unnamed = with_information(Document::new().with("find", 1));
    assert!(!ok(&run(&mut m, DB, unnamed)));
    // An insert with an empty list gets the command's own error, in the node's transaction.
    let empty = with_information(
        Document::new().with("insert", "c").with("documents", Vec::<Value>::new()),
    );
    assert!(!ok(&run(&mut m, DB, empty)));
    // A plain insert into the encrypted collection must not bring `__safeContent__`.
    let safe = Document::new().with("insert", "c").with(
        "documents",
        vec![Value::Document(Document::new().with("_id", 5).with("__safeContent__", 1))],
    );
    let r = run(&mut m, DB, safe);
    assert!(r.get("writeErrors").is_some(), "{r:?}");
}

/// FR-002: `create` with `encryptedFields` refuses what the reference refuses with it.
#[test]
fn create_with_encrypted_fields_refuses_capped_views_time_series_and_encrypt_keywords() {
    let mut m = node();
    let create = |name: &str| {
        Document::new().with("create", name).with("encryptedFields", encrypted_fields())
    };
    let r = run(&mut m, DB, Document::new().with("create", "x").with("encryptedFields", 1));
    assert_eq!(code(&r), 14, "{r:?}");
    let r = run(&mut m, DB, create("x").with("capped", true).with("size", 4096));
    assert_eq!(errmsg(&r), "Encrypted fields cannot be used with capped collections");
    let r = run(&mut m, DB, create("x").with("timeseries", Document::new().with("timeField", "t")));
    assert_eq!(errmsg(&r), "Encrypted fields cannot be used with views or timeseries collections");
    let schema = Document::new().with(
        "$jsonSchema",
        Document::new().with(
            "properties",
            Document::new().with(
                "a",
                Document::new().with(
                    "anyOf",
                    vec![Value::Document(Document::new().with("encrypt", Document::new()))],
                ),
            ),
        ),
    );
    let r = run(&mut m, DB, create("x").with("validator", schema));
    assert_eq!(errmsg(&r), "Encryption-related validator keywords are not allowed in this context");
    let plain_validator = Document::new()
        .with("$jsonSchema", Document::new().with("required", vec![Value::from("a")]));
    assert!(ok(&run(&mut m, DB, create("y").with("validator", plain_validator))));
}
