//! 025 T156 (FR-065, contracts/archive.md, «el líder limpia las entradas»): the keys of the index
//! entries the cleanup of a released window deletes are those a delete of the document deletes,
//! computed by the delete path itself: one per element of a multikey array, none for a sparse
//! index without the field, none outside a partial filter, and the same keys a write of the
//! document added.

use teseladb_bson::{Document, Value};
use teseladb_keys::KeyBuilder;
use teseladb_wire::commands::index_maintenance::IndexRule;
use teseladb_wire::commands::mutation::{Rules, delete_entry_keys};

const COLL: u32 = 7;
const KEY: &[u8] = b"\x01\x00\x00\x00\x00\x00\x00\x00\x07\x00\x00\x00\x00k";

fn rule(id: u32, spec: Document) -> IndexRule {
    IndexRule { id, spec, buckets: 0, delete_only: false }
}

fn spec(key: Document, name: &str) -> Document {
    Document::new().with("key", key).with("name", name).with("v", 2)
}

fn rules(indexes: Vec<IndexRule>) -> Rules {
    Rules { ns: "app.events".into(), collection: COLL, tenant: 0, indexes, ..Rules::default() }
}

fn doc(d: Document) -> Vec<u8> {
    d.to_bytes().unwrap()
}

#[test]
fn a_multikey_document_gives_one_entry_per_element() {
    let r = rules(vec![rule(1, spec(Document::new().with("a", 1), "a_1"))]);
    let d = doc(Document::new()
        .with("_id", 1)
        .with("a", Value::Array(vec![1.into(), 2.into(), 2.into()])));
    let keys = delete_entry_keys(&r, KEY, &d).unwrap();
    assert_eq!(keys.len(), 2, "{keys:?}");
}

#[test]
fn sparse_and_partial_indexes_give_no_entry_where_a_write_gave_none() {
    let sparse = spec(Document::new().with("b", 1), "b_1").with("sparse", true);
    let partial = spec(Document::new().with("c", 1), "c_1")
        .with("partialFilterExpression", Document::new().with("c", Document::new().with("$gt", 5)));
    let r = rules(vec![rule(1, sparse), rule(2, partial)]);
    let d = doc(Document::new().with("_id", 1).with("c", 3));
    assert!(delete_entry_keys(&r, KEY, &d).unwrap().is_empty());
    let d = doc(Document::new().with("_id", 1).with("b", 1).with("c", 9));
    assert_eq!(delete_entry_keys(&r, KEY, &d).unwrap().len(), 2);
}

#[test]
fn a_compound_multikey_and_a_hashed_index_give_their_keys_in_their_own_spaces() {
    let indexes = vec![
        rule(1, spec(Document::new().with("a", 1).with("b", -1), "a_1_b_-1")),
        rule(2, spec(Document::new().with("h", "hashed"), "h_hashed")),
    ];
    let r = rules(indexes.clone());
    let d = doc(Document::new()
        .with("_id", 4)
        .with("a", Value::Array(vec![1.into(), 3.into()]))
        .with("b", "x")
        .with("h", 9));
    let deleted = delete_entry_keys(&r, KEY, &d).unwrap();
    assert_eq!(deleted.len(), 3, "two of the compound index's array, one hashed");
    // Each key is of its index's space: the collection's prefix, then the index's number.
    let of = |id: u32| {
        let p = KeyBuilder::index_prefix(0, COLL, id).as_bytes().to_vec();
        deleted.iter().filter(|k| k.starts_with(&p)).count()
    };
    assert_eq!((of(1), of(2)), (2, 1));
}

#[test]
fn a_collection_without_secondary_indexes_has_nothing_to_clean() {
    let d = doc(Document::new().with("_id", 1).with("a", 1));
    assert!(delete_entry_keys(&rules(Vec::new()), KEY, &d).unwrap().is_empty());
}
