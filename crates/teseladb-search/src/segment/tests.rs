//! 026 T130 (FR-023, FR-035): the passages table of a segment through its life: a document with
//! several passages, the deletion of a version with its passages, a merge, a split at a key with
//! passages on each side, the version a new segment is written with and a version 1 segment, without
//! a `passages` section, read with one passage per document.

use std::collections::BTreeMap;

use teseladb_keys::Hlc;
use teseladb_types::GroupId;

use super::data::{DocEntry, Passage, SegmentData, VectorData};
use super::file::{self, OLDEST_VERSION, Segment, VERSION};
use super::merge::merge;
use super::passages;
use crate::vector::{Quantization, Similarity};

fn ts(n: u64) -> Hlc {
    Hlc { physical: n, logical: 0 }
}

/// The vector of passage `ordinal` of document number `doc`.
fn vector(doc: u32, ordinal: u32) -> Option<Vec<f32>> {
    Some(vec![doc as f32, ordinal as f32, 1.0])
}

fn vectors(values: Vec<Option<Vec<f32>>>) -> VectorData {
    VectorData { dims: 3, similarity: Similarity::Cosine, quantization: Quantization::None, values }
}

/// A segment of the documents `docs` (key, passages of field `e`), each passage 10 bytes long.
fn segment(docs: &[(&str, u32)]) -> SegmentData {
    let mut data = SegmentData::new(GroupId(7), "ix", 1);
    let mut rows = Vec::new();
    let mut values = Vec::new();
    for (n, (key, count)) in docs.iter().enumerate() {
        data.docs.push(DocEntry { key: key.as_bytes().to_vec(), ts: ts(n as u64 + 1) });
        data.stored.push(Some(key.as_bytes().to_vec()));
        for ordinal in 0..*count {
            let (doc, start) = (n as u32, ordinal * 10);
            rows.push(Passage { doc, ordinal, start, end: start + 10 });
            values.push(vector(doc, ordinal));
        }
    }
    data.vectors.insert("e".to_owned(), vectors(values));
    data.passages.insert("e".to_owned(), rows);
    data
}

/// The (document, ordinal) of each row.
fn places(rows: &[Passage]) -> Vec<(u32, u32)> {
    rows.iter().map(|p| (p.doc, p.ordinal)).collect()
}

#[test]
fn a_document_with_several_passages_keeps_each_with_its_vector() {
    let data = segment(&[("a", 3), ("b", 1), ("c", 0)]);
    let bytes = file::build(&data);
    let seg = Segment::open(&bytes).expect("valid");
    let rows = seg.passages("e").expect("a passages section");
    assert_eq!(places(rows), [(0, 0), (0, 1), (0, 2), (1, 0)]);
    assert_eq!((rows[2].start, rows[2].end), (20, 30));
    assert_eq!(seg.vectors("e").map(|g| g.vectors().len()), Some(4));
    let back = seg.to_data().expect("reads");
    let got: Vec<(u32, u32, Option<Vec<f32>>)> = passages::rows_of(&back, "e")
        .into_iter()
        .map(|(p, v)| (p.doc, p.ordinal, v.clone()))
        .collect();
    let want: Vec<(u32, u32, Option<Vec<f32>>)> =
        [(0, 0), (0, 1), (0, 2), (1, 0)].iter().map(|&(d, o)| (d, o, vector(d, o))).collect();
    assert_eq!(got, want);
}

#[test]
fn deleting_a_version_takes_its_passages_with_it() {
    let data = segment(&[("a", 3), ("b", 2)]);
    let deletes = BTreeMap::from([(0_u32, ts(5))]);
    // Read at or after the deletion, none of the passages of the deleted version is live.
    let rows = &data.passages["e"];
    assert_eq!(places(&passages::live(rows, &deletes, ts(5))), [(1, 0), (1, 1)]);
    assert_eq!(places(&passages::live(rows, &deletes, ts(4))).len(), 5);
    // A merge past the GC threshold drops them and their vectors.
    let (merged, left, _) =
        merge(&[(data.clone(), deletes.clone(), None)], ts(5)).expect("one model");
    assert_eq!(places(&merged.passages["e"]), [(0, 0), (0, 1)]);
    assert_eq!(merged.vectors["e"].values, [vector(1, 0), vector(1, 1)]);
    assert!(left.is_empty());
    // Below the threshold the version stays, deleted, with its passages.
    let (kept, left, _) = merge(&[(data, deletes, None)], ts(4)).expect("one model");
    assert_eq!(kept.passages["e"].len(), 5);
    assert_eq!(left, BTreeMap::from([(0, ts(5))]));
}

#[test]
fn a_merge_joins_the_passages_of_its_inputs() {
    let a = segment(&[("a", 2), ("b", 1)]);
    let b = segment(&[("c", 1), ("d", 3)]);
    let (m, _, _) =
        merge(&[(a, BTreeMap::new(), None), (b, BTreeMap::new(), None)], ts(0)).expect("merges");
    let want = [(0, 0), (0, 1), (1, 0), (2, 0), (3, 0), (3, 1), (3, 2)];
    assert_eq!(places(&m.passages["e"]), want);
    // Each vector stays with its passage: the second input's documents 0 and 1 are now 2 and 3.
    let olds = [(0, 0), (0, 1), (1, 0), (0, 0), (1, 0), (1, 1), (1, 2)];
    let values: Vec<_> = olds.iter().map(|&(d, o)| vector(d, o)).collect();
    assert_eq!(m.vectors["e"].values, values);
    let bytes = file::build(&m);
    assert_eq!(Segment::open(&bytes).expect("valid").to_data(), Ok(m));
}

#[test]
fn a_split_at_a_key_gives_each_half_its_passages() {
    let data = segment(&[("a", 2), ("b", 1), ("c", 3)]);
    let (left, right) = passages::split(&data, b"b");
    let keys = |s: &SegmentData| s.docs.iter().map(|d| d.key.clone()).collect::<Vec<_>>();
    assert_eq!(keys(&left), [b"a".to_vec()]);
    assert_eq!(keys(&right), [b"b".to_vec(), b"c".to_vec()]);
    assert_eq!(places(&left.passages["e"]), [(0, 0), (0, 1)]);
    assert_eq!(places(&right.passages["e"]), [(0, 0), (1, 0), (1, 1), (1, 2)]);
    assert_eq!(left.vectors["e"].values, [vector(0, 0), vector(0, 1)]);
    let want: Vec<_> =
        [(1, 0), (2, 0), (2, 1), (2, 2)].iter().map(|&(d, o)| vector(d, o)).collect();
    assert_eq!(right.vectors["e"].values, want);
    assert_eq!(right.stored, [Some(b"b".to_vec()), Some(b"c".to_vec())]);
    for half in [left, right] {
        let bytes = file::build(&half);
        assert_eq!(Segment::open(&bytes).expect("valid").to_data(), Ok(half));
    }
    // A key past every document leaves the right half empty, with no passages.
    let (all, none) = passages::split(&data, b"z");
    assert_eq!((all.docs.len(), none.docs.len()), (3, 0));
    assert!(none.passages.get("e").is_none_or(Vec::is_empty));
}

#[test]
fn a_new_segment_is_written_with_version_2() {
    let bytes = file::build(&segment(&[("a", 1)]));
    assert_eq!(VERSION, 2);
    assert_eq!(Segment::open(&bytes).expect("valid").version, VERSION);
}

#[test]
fn a_version_1_segment_reads_one_passage_per_document() {
    let mut data = SegmentData::new(GroupId(7), "ix", 1);
    for (n, key) in ["a", "b", "c"].iter().enumerate() {
        data.docs.push(DocEntry { key: key.as_bytes().to_vec(), ts: ts(n as u64 + 1) });
        data.stored.push(None);
    }
    data.vectors.insert("e".to_owned(), vectors(vec![vector(0, 0), None, vector(2, 0)]));
    let bytes = file::build_version_1(&data);
    let seg = Segment::open(&bytes).expect("version 1 reads");
    assert_eq!(seg.version, OLDEST_VERSION);
    assert_eq!(seg.passages("e"), None);
    let rows = seg.passage_rows("e").expect("vectors of e");
    assert_eq!(places(&rows), [(0, 0), (2, 0)]);
    assert_eq!(seg.passage_rows("body"), None);
    let back = seg.to_data().expect("reads");
    let got: Vec<_> = passages::rows_of(&back, "e").into_iter().map(|(p, _)| p).collect();
    assert_eq!(got, rows);
    // Merged with a version 2 segment, it keeps one passage per document.
    let new = segment(&[("d", 2)]);
    let (m, _, _) = merge(&[(back, BTreeMap::new(), None), (new, BTreeMap::new(), None)], ts(0))
        .expect("merges");
    assert_eq!(places(&m.passages["e"]), [(0, 0), (2, 0), (3, 0), (3, 1)]);
}
