//! 025 FR-066 (decision of 30-11-2026): `archiveRotateKey` gives the cluster a new archive key
//! for the objects archived from now on. It runs on `admin`, takes no field of its own, answers
//! the new key's id and is audited with it.

mod common;

use common::{Mem, doc, field};
use teseladb_auth::audit::AuditType;
use teseladb_bson::{Document, Value};

#[test]
fn a_rotation_answers_the_new_key_and_is_audited() {
    let mut m = Mem::new();
    m.archive_ready = true;
    let rotate = || doc(&[("archiveRotateKey", Value::Int32(1))]);
    let r = m.run("admin", rotate());
    assert_eq!(field(&r, "keyId"), &Value::Int32(1), "{r:?}");
    let r = m.run("admin", rotate());
    assert_eq!(field(&r, "keyId"), &Value::Int32(2), "{r:?}");
    let rotations: Vec<&Document> = m
        .audited
        .iter()
        .filter(|(t, _)| *t == AuditType::ArchiveRotateKey)
        .map(|(_, p)| p)
        .collect();
    assert_eq!(rotations.len(), 2);
    assert_eq!(rotations[1].get("keyId"), Some(&Value::Int32(2)));
}

#[test]
fn a_rotation_runs_on_admin_takes_no_field_and_needs_an_archive() {
    let mut m = Mem::new();
    m.archive_ready = true;
    let r = m.run("app", doc(&[("archiveRotateKey", Value::Int32(1))]));
    assert_eq!(field(&r, "code"), &Value::Int32(13), "{r:?}");
    let extra = Document::new().with("archiveRotateKey", 1).with("keyId", 7);
    let r = m.run("admin", extra);
    assert_eq!(field(&r, "code"), &Value::Int32(40415), "{r:?}");
    m.archive_ready = false;
    let r = m.run("admin", doc(&[("archiveRotateKey", Value::Int32(1))]));
    assert_eq!(field(&r, "code"), &Value::Int32(20), "{r:?}");
    assert_eq!(m.archive_key, 0);
}
