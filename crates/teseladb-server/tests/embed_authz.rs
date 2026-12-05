//! A vector inherits the permissions of its collection or its view (026 FR-107, T107): whoever
//! cannot read the collection or the view cannot search by its vectors nor read them by `find`,
//! with every built-in role and with custom roles, on a node started by `teseladb start`.
//!
//! The authorization of `aggregate` is decided before the command runs, so before a search stage
//! reads its query: a query text is refused there before any embedding. A reader's query text
//! reaches the search, which answers for it (here, over a `vector` field, with the search
//! server's own error). The query of an allowed reader over an `autoEmbed` field waits for 026
//! T102, which gives the node its catalog of models (to create such an index) and embeds the
//! query; the decision it passes first is the one tested here.
#![cfg(target_os = "linux")]

mod started;

use std::time::Instant;

use started::{READY_WAIT, dir, login, ok, root_client, start_with};
use teseladb_auth::roles::{ADMIN_DB, ADMIN_ROLES, DATABASE_ROLES};
use teseladb_bson::{Document, Value};
use teseladb_server::pki::CA_CERT;
use teseladb_x509::Certificate;

const DB: &str = "test";
const COLLECTION: &str = "c";
const VIEW: &str = "vw";
const INDEX: &str = "vs";
const PASSWORD: &str = "embed-authz-pw-0123456789";
/// `Unauthorized`.
const UNAUTHORIZED: i32 = 13;
/// The search server's query error.
const QUERY_ERROR: i32 = 8;
/// The built-in roles whose privileges give `find` on every collection of `test` (013
/// `contracts/privileges.md`): the readers of the collection and of the view.
const READERS: [&str; 10] = [
    "read",
    "readWrite",
    "dbOwner",
    "readAnyDatabase",
    "readWriteAnyDatabase",
    "backup",
    "root",
    "__system",
    "__queryableBackup",
    "searchCoordinator",
];
/// A custom role that reads the collection only.
const READS_COLLECTION: &str = "readsCollection";
/// A custom role that reads the view only.
const READS_VIEW: &str = "readsView";
/// A custom role that writes the collection and reads nothing.
const WRITES_ONLY: &str = "writesOnly";

fn arr(items: Vec<Document>) -> Value {
    Value::Array(items.into_iter().map(Value::Document).collect())
}

fn floats(xs: &[f64]) -> Value {
    Value::Array(xs.iter().map(|x| Value::Double(*x)).collect())
}

fn code(r: &Document) -> Option<i32> {
    match r.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

/// `aggregate` on `coll` with a `$vectorSearch` of `query` (`queryVector` or `query` text).
fn vector_search(coll: &str, query: (&str, Value)) -> Document {
    let spec = Document::new()
        .with("index", INDEX)
        .with("path", "v")
        .with(query.0, query.1)
        .with("numCandidates", 10)
        .with("limit", 5);
    Document::new()
        .with("aggregate", coll)
        .with("pipeline", arr(vec![Document::new().with("$vectorSearch", spec)]))
        .with("cursor", Document::new())
}

fn by_vector(coll: &str) -> Document {
    vector_search(coll, ("queryVector", floats(&[1.0, 0.0, 0.0])))
}

fn by_text(coll: &str) -> Document {
    vector_search(coll, ("query", Value::Document(Document::new().with("text", "gato negro"))))
}

fn find(coll: &str) -> Document {
    Document::new().with("find", coll).with("filter", Document::new())
}

fn first_batch(r: &Document) -> Vec<Value> {
    match r.get("cursor") {
        Some(Value::Document(c)) => match c.get("firstBatch") {
            Some(Value::Array(b)) => b.clone(),
            _ => panic!("{r:?}"),
        },
        _ => panic!("{r:?}"),
    }
}

/// A custom role on `admin` with `actions` on `test.<coll>`.
fn custom_role(name: &str, coll: &str, actions: &[&str]) -> Document {
    let resource = Document::new().with("db", DB).with("collection", coll);
    let actions = Value::Array(actions.iter().map(|a| Value::from(*a)).collect());
    let privilege = Document::new().with("resource", resource).with("actions", actions);
    Document::new()
        .with("createRole", name)
        .with("privileges", arr(vec![privilege]))
        .with("roles", Value::Array(Vec::new()))
}

/// What a user with role `role` (of `db`) may read: the collection, the view.
struct Case {
    user: String,
    role: String,
    db: &'static str,
    reads_collection: bool,
    reads_view: bool,
}

fn cases() -> Vec<Case> {
    let builtin = |role: &str, db: &'static str| {
        let reads = READERS.contains(&role);
        Case {
            user: format!("u-{role}"),
            role: role.to_owned(),
            db,
            reads_collection: reads,
            reads_view: reads,
        }
    };
    let custom = |role: &str, reads_collection: bool, reads_view: bool| Case {
        user: format!("u-{role}"),
        role: role.to_owned(),
        db: ADMIN_DB,
        reads_collection,
        reads_view,
    };
    DATABASE_ROLES
        .iter()
        .map(|r| builtin(r, DB))
        .chain(ADMIN_ROLES.iter().map(|r| builtin(r, ADMIN_DB)))
        .chain([
            custom(READS_COLLECTION, true, false),
            custom(READS_VIEW, false, true),
            custom(WRITES_ONLY, false, false),
        ])
        .collect()
}

#[test]
fn whoever_cannot_read_the_collection_or_the_view_cannot_search_or_read_its_vectors() {
    let d = dir("embed-authz");
    let data = d.0.join("data");
    let log = d.0.join("node.log");
    let node = start_with(&data, &log, &[]);
    let ca = Certificate::from_pem_all(&std::fs::read_to_string(data.join(CA_CERT)).unwrap())
        .unwrap()
        .remove(0);
    let mut root = root_client(node.port, &ca, &data);
    // A document with its vector, a view over the collection and a vector index of it.
    let one = Document::new().with("_id", 1).with("t", "gato").with("v", floats(&[1.0, 0.0, 0.0]));
    let r = root
        .command(DB, Document::new().with("insert", COLLECTION).with("documents", arr(vec![one])));
    assert!(ok(&r), "{r:?}");
    let view = Document::new()
        .with("create", VIEW)
        .with("viewOn", COLLECTION)
        .with("pipeline", Value::Array(Vec::new()));
    let r = root.command(DB, view);
    assert!(ok(&r), "{r:?}");
    let field = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", 3)
        .with("similarity", "euclidean");
    let index = Document::new()
        .with("name", INDEX)
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", arr(vec![field])));
    let r = root.command(
        DB,
        Document::new().with("createSearchIndexes", COLLECTION).with("indexes", arr(vec![index])),
    );
    assert!(ok(&r), "{r:?}");
    // The index answers once built.
    let until = Instant::now() + READY_WAIT;
    loop {
        let r = root.command(DB, by_vector(COLLECTION));
        if ok(&r) && first_batch(&r).len() == 1 {
            break;
        }
        assert!(Instant::now() < until, "the index never answered: {r:?}");
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    for (name, coll, actions) in [
        (READS_COLLECTION, COLLECTION, &["find"][..]),
        (READS_VIEW, VIEW, &["find"][..]),
        (WRITES_ONLY, COLLECTION, &["insert", "update", "remove"][..]),
    ] {
        let r = root.command(ADMIN_DB, custom_role(name, coll, actions));
        assert!(ok(&r), "{name}: {r:?}");
    }
    for case in cases() {
        let roles = arr(vec![Document::new().with("role", case.role.as_str()).with("db", case.db)]);
        let user = Document::new()
            .with("createUser", case.user.as_str())
            .with("pwd", PASSWORD)
            .with("roles", roles);
        let r = root.command(ADMIN_DB, user);
        assert!(ok(&r), "{}: {r:?}", case.role);
        let mut c = started::Client::new(node.port, &ca);
        let r = login(&mut c, &case.user, PASSWORD);
        assert!(ok(&r), "{}: {r:?}", case.role);
        for (coll, reads) in [(COLLECTION, case.reads_collection), (VIEW, case.reads_view)] {
            let what = format!("{} on {coll}", case.role);
            let searched = c.command(DB, by_vector(coll));
            let text = c.command(DB, by_text(coll));
            let found = c.command(DB, find(coll));
            if reads {
                assert!(ok(&searched), "{what}: {searched:?}");
                assert_eq!(first_batch(&searched).len(), 1, "{what}: {searched:?}");
                // The query text passed the authorization and reached the search.
                assert_eq!(code(&text), Some(QUERY_ERROR), "{what}: {text:?}");
                assert!(ok(&found), "{what}: {found:?}");
                assert_eq!(first_batch(&found).len(), 1, "{what}: {found:?}");
            } else {
                for r in [&searched, &text, &found] {
                    assert_eq!(code(r), Some(UNAUTHORIZED), "{what}: {r:?}");
                }
            }
        }
    }
    drop((root, node));
}
