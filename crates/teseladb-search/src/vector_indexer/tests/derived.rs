//! 026 T171 (FR-044, FR-065, FR-068, `contracts/derived-writes.md`): an index of levels 2 and 3
//! takes the vectors of each version from the range's derived writes, with their version, and
//! keeps the vectors of a replaced version visible until the vectors of the version that replaces
//! it arrive.

use teseladb_bson::{Document, Value};
use teseladb_keys::Hlc;

use super::{AUTO_DIMS, auto_definition, run, text_query};
use crate::embed_source::testing::fake_vector;
use crate::vector_indexer::{DerivedContent, DerivedVectors, PassageVector, VectorIndexer};

fn v(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

/// Version `at` of document `id` with `body`.
fn body_at(id: u8, at: Hlc, body: impl Into<Value>) -> (Vec<u8>, Hlc, Option<Document>) {
    (vec![id], at, Some(Document::new().with("_id", i32::from(id)).with("body", body)))
}

/// The vectors of version `at` of document `id`: one passage with the vector of `text`.
fn vectors_of(id: u8, at: Hlc, text: &str) -> DerivedVectors {
    let end = text.len() as u32;
    let vector = fake_vector(text, AUTO_DIMS as usize);
    let passages = vec![PassageVector { ordinal: 0, start: 0, end, vector }];
    DerivedVectors { key: vec![id], version: at, content: DerivedContent::Passages(passages) }
}

/// Whether an exact query with the vector of `text` finds document `id` with an equal vector.
fn finds(ix: &VectorIndexer, id: i32, text: &str) -> bool {
    run(ix, &text_query(text)).iter().any(|(found, score)| *found == id && *score == 1.0)
}

#[test]
fn a_version_is_searchable_once_its_vectors_arrive() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(1, v(10), "gato")]);
    assert!(!finds(&ix, 1, "gato"), "no vector before its derived write");
    ix.apply_derived([vectors_of(1, v(10), "gato")]);
    assert!(finds(&ix, 1, "gato"));
    assert_eq!(ix.passages_indexed(), 1);
}

#[test]
fn a_replaced_version_stays_visible_until_the_vectors_of_the_next_arrive() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(1, v(10), "gato")]);
    ix.apply_derived([vectors_of(1, v(10), "gato")]);
    ix.apply_versions([body_at(1, v(20), "perro")]);
    assert!(finds(&ix, 1, "gato"), "the old version's vectors stay until the new ones arrive");
    assert!(!finds(&ix, 1, "perro"));
    ix.apply_derived([vectors_of(1, v(20), "perro")]);
    assert!(finds(&ix, 1, "perro"));
    assert!(!finds(&ix, 1, "gato"));
    assert_eq!(ix.passages_indexed(), 1);
}

#[test]
fn a_copy_takes_the_vectors_of_its_origin() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(1, v(10), "gato")]);
    ix.apply_derived([vectors_of(1, v(10), "gato")]);
    ix.apply_versions([body_at(1, v(20), "gato")]);
    let copy =
        DerivedVectors { key: vec![1], version: v(20), content: DerivedContent::Copy(v(10)) };
    ix.apply_derived([copy]);
    assert!(finds(&ix, 1, "gato"));
    assert_eq!(ix.passages(&[1], "body").len(), 1);
}

#[test]
fn vectors_that_arrive_before_their_version_wait_for_it() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_derived([vectors_of(2, v(40), "raton")]);
    assert!(!finds(&ix, 2, "raton"));
    ix.apply_versions([body_at(2, v(40), "raton")]);
    assert!(finds(&ix, 2, "raton"));
}

#[test]
fn the_vectors_of_a_version_already_replaced_do_not_hide_the_newest() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(3, v(50), "uno"), body_at(3, v(60), "dos")]);
    ix.apply_derived([vectors_of(3, v(50), "uno")]);
    ix.apply_derived([vectors_of(3, v(60), "dos")]);
    assert!(finds(&ix, 3, "dos"));
    assert!(!finds(&ix, 3, "uno"));
    // An order of an older version that comes late changes nothing.
    ix.apply_derived([vectors_of(3, v(50), "uno")]);
    assert!(finds(&ix, 3, "dos"));
}

#[test]
fn no_vector_deletions_and_versions_without_text_take_no_passage() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(4, v(70), "z")]);
    let none = DerivedVectors { key: vec![4], version: v(70), content: DerivedContent::NoVector };
    ix.apply_derived([none]);
    assert_eq!((ix.len(), ix.passages_indexed()), (1, 0));
    // A version without text needs no derived write: it is linked at once.
    ix.apply_versions([body_at(5, v(71), 7)]);
    assert_eq!(ix.len(), 2);
    // A deletion retires the document's vectors at once.
    ix.apply_versions([body_at(6, v(72), "gato")]);
    ix.apply_derived([vectors_of(6, v(72), "gato")]);
    ix.apply_versions([(vec![6], v(73), None)]);
    assert!(!finds(&ix, 6, "gato"));
    assert_eq!(ix.len(), 2);
}
