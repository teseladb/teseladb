//! The node's own mutation records read back when they are malformed: the rules of a write and
//! the result of one are written by the node, so an unreadable one is an `InternalError`.

use teseladb_bson::{Document, RawDoc, Value};

use super::{Fields, MutationResult, f, read_capped, read_error, read_mark, read_timeseries};
use crate::error::INTERNAL_ERROR;

fn bytes(d: &Document) -> Vec<u8> {
    d.to_bytes().expect("encodes")
}

#[test]
fn malformed_rules_are_internal_errors() {
    let rules = [
        Document::new().with(f::TIMESERIES, 1),
        Document::new().with(f::TIMESERIES, Document::new().with(f::TS_TIME, "t")),
        Document::new().with(f::CAPPED, 1),
    ];
    for d in &rules {
        let b = bytes(d);
        let fields = Fields::of(RawDoc::from_bytes(&b).expect("reads"));
        let e = read_timeseries(&fields).err().or_else(|| read_capped(&fields).err());
        assert_eq!(e.map(|e| e.code), Some(INTERNAL_ERROR), "{d:?}");
    }
}

#[test]
fn a_malformed_result_is_an_internal_error() {
    let lists = Document::new().with(f::ERRORS, vec![Value::Int32(1)]);
    let e = MutationResult::decode(&bytes(&lists)).err().map(|e| e.code);
    assert_eq!(e, Some(INTERNAL_ERROR));
    let no_index = Document::new().with(f::CODE, 11000);
    assert!(read_error(RawDoc::from_bytes(&bytes(&no_index)).expect("reads")).is_none());
    // A result with no lists reads as one with no errors and no warnings.
    let r = MutationResult::decode(&bytes(&Document::new().with(f::N, 2i64))).expect("decodes");
    assert_eq!((r.n, r.errors.len(), r.warnings.len()), (2, 0, 0));
}

#[test]
fn a_malformed_mark_reads_as_none() {
    let half = Document::new().with("p", 1i64);
    let b = bytes(&Document::new().with("m", half));
    let raw = RawDoc::from_bytes(&b).expect("reads");
    assert_eq!(read_mark(raw.get("m")), None);
    assert_eq!(read_mark(None), None);
}

#[test]
fn fields_read_once_answer_as_the_document_does() {
    // H-042: the first field of a name, and none for a missing one, as `RawDoc::get`.
    let b = bytes(&Document::new().with("a", 1).with("b", "x").with("a", 2));
    let raw = RawDoc::from_bytes(&b).expect("reads");
    let fields = Fields::of(raw);
    for k in ["a", "b", "c"] {
        assert_eq!(fields.get(k), raw.get(k), "{k}");
    }
}

/// The purge of a dropped collection (an internal delete of every document, `unlogged`) is the only write a range
/// lets past a release cut and through released windows (`Mutation::purges`, 025 FR-065, FR-068); a client's delete,
/// even of every document, is not one.
#[test]
fn only_the_purge_of_a_dropped_collection_passes_a_release_cut() {
    use teseladb_range::host::Mutation;

    use super::{Bound, DocMutation, Image, Rules};
    let delete = |unlogged: bool, filter: Document| Bound {
        mutation: DocMutation::Delete {
            filter,
            multi: true,
            image: Image::None,
            rules: Rules { unlogged, ..Rules::default() },
        },
        keys: vec![b"k".to_vec()],
    };

    assert!(delete(true, Document::new()).purges(), "drop's purge");
    let erase = Bound {
        mutation: DocMutation::Erase { rules: Rules { unlogged: true, ..Rules::default() } },
        keys: vec![b"k".to_vec()],
    };
    assert!(erase.purges(), "a capped collection's purge");
    assert!(!delete(false, Document::new()).purges(), "a client's delete of every document");
    assert!(!delete(true, Document::new().with("a", 1)).purges(), "a filtered internal delete");
}

/// The purge of a dropped collection goes to its range again when a send's outcome is unknown, as a backfill does:
/// deleting again what is left of a dropped collection leaves the same. Sent once, a `drop` failed with «the range
/// did not answer in time» when the leader of one of the collection's ranges stopped answering, though the range had
/// a new leader within the command's deadline. A client's delete goes again only as a retryable write.
#[test]
fn the_purge_of_a_dropped_collection_goes_again_when_its_send_is_in_doubt() {
    use super::{Bound, DocMutation, Image, Rules};
    let delete = |unlogged: bool, filter: Document| Bound {
        mutation: DocMutation::Delete {
            filter,
            multi: true,
            image: Image::None,
            rules: Rules { unlogged, ..Rules::default() },
        },
        keys: vec![b"k".to_vec()],
    };
    let erase = Bound {
        mutation: DocMutation::Erase { rules: Rules { unlogged: true, ..Rules::default() } },
        keys: vec![b"k".to_vec()],
    };

    assert!(delete(true, Document::new()).sends_again_alike(), "drop's purge");
    assert!(erase.sends_again_alike(), "a capped collection's purge");
    assert!(!delete(false, Document::new()).sends_again_alike(), "a client's delete");
    assert!(!delete(true, Document::new().with("a", 1)).sends_again_alike(), "a filtered delete");
}
