//! Merging segments (FR-012): a size-tiered policy picks which segments to merge, and a merge
//! writes one segment with every document of its inputs except those deleted at or below the GC
//! threshold, which no read can see any more.
//!
//! Tiers grow by [`TIER_FACTOR`] from [`TIER_FLOOR`] bytes; a tier with [`MERGE_WIDTH`] segments
//! merges its smallest ones. The indexer runs the merge within its I/O budget; deletions above the
//! threshold move to the new segment's deletion map with the new document numbers.
//!
//! A merge never joins the vectors of two models (026 FR-017, FR-035): the policy picks the
//! segments of one model only, so the segments of an index built again with another model stay
//! apart until the old ones go, and [`merge`] refuses inputs whose pins differ.

use std::collections::BTreeMap;

use teseladb_keys::Hlc;

use crate::segment::data::{FieldData, Passage, SegmentData, VectorData};
use crate::segment::manifest::ModelPin;

/// Why segments do not merge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeError {
    /// The input at this position holds the vectors of another model than the first input.
    Models(usize),
}

/// Size of the smallest tier: smaller segments count as this size.
pub const TIER_FLOOR: u64 = 1 << 20;
/// Size ratio between tiers.
pub const TIER_FACTOR: u64 = 4;
/// Segments of one tier merged at once.
pub const MERGE_WIDTH: usize = 8;

fn tier(bytes: u64) -> u32 {
    let mut t = 0;
    let mut top = TIER_FLOOR;
    while bytes >= top.saturating_mul(TIER_FACTOR) && top < u64::MAX / TIER_FACTOR {
        top *= TIER_FACTOR;
        t += 1;
    }
    t
}

/// The segments to merge among `(number, bytes, model)` of one range and index: the
/// [`MERGE_WIDTH`] smallest of the lowest tier that has that many segments of one model, or
/// `None`.
pub fn pick(segments: &[(u64, u64, Option<&ModelPin>)]) -> Option<Vec<u64>> {
    let mut tiers: BTreeMap<(u32, Option<&ModelPin>), Vec<(u64, u64)>> = BTreeMap::new();
    for &(number, bytes, model) in segments {
        tiers.entry((tier(bytes), model)).or_default().push((bytes, number));
    }
    let (_, mut members) = tiers.into_iter().find(|(_, m)| m.len() >= MERGE_WIDTH)?;
    members.sort_unstable();
    Some(members.into_iter().take(MERGE_WIDTH).map(|(_, n)| n).collect())
}

/// What [`merge`] gives: the segment, its deletion map and the model of its vectors.
pub type Merged = (SegmentData, BTreeMap<u32, Hlc>, Option<ModelPin>);

/// Merges `inputs` (each with its deletion map and the model of its vectors), in order, into one
/// segment with its deletion map and that model. Documents deleted at or below `gc_threshold`
/// go. Inputs of different models are refused.
pub fn merge(
    inputs: &[(SegmentData, BTreeMap<u32, Hlc>, Option<ModelPin>)],
    gc_threshold: Hlc,
) -> Result<Merged, MergeError> {
    let (first, _, model) = inputs.first().expect("a merge has inputs");
    if let Some(other) = inputs.iter().position(|(_, _, m)| m != model) {
        return Err(MergeError::Models(other));
    }
    assert!(
        inputs.iter().all(|(s, _, _)| s.range == first.range
            && s.index == first.index
            && s.analyzer_version == first.analyzer_version),
        "merged segments share range, index and analyzer version"
    );
    let mut out = SegmentData::new(first.range, &first.index, first.analyzer_version);
    out.applied_index = inputs.iter().map(|(s, _, _)| s.applied_index).max().unwrap_or(0);
    // The fields whose vectors are by passage in some input are by passage in the merged segment.
    let by_passage: Vec<&String> = {
        let mut names: Vec<&String> =
            inputs.iter().flat_map(|(s, _, _)| s.passages.keys()).collect();
        names.sort_unstable();
        names.dedup();
        names
    };
    let mut deletes = BTreeMap::new();
    for (seg, dels, _) in inputs {
        // New number of each kept document.
        let base = out.docs.len();
        let mut renumber = vec![None; seg.docs.len()];
        for (old, doc) in seg.docs.iter().enumerate() {
            let del = dels.get(&(old as u32));
            if del.is_some_and(|ts| *ts <= gc_threshold) {
                continue;
            }
            let new = out.docs.len() as u32;
            renumber[old] = Some(new);
            out.docs.push(doc.clone());
            out.stored.push(seg.stored[old].clone());
            if let Some(ts) = del {
                deletes.insert(new, *ts);
            }
        }
        let kept: Vec<usize> = (0..seg.docs.len()).filter(|&d| renumber[d].is_some()).collect();
        let added = out.docs.len() - base;
        for (name, field) in &seg.fields {
            let f = out
                .fields
                .entry(name.clone())
                .or_insert_with(|| FieldData { lengths: vec![0; base], ..FieldData::default() });
            f.lengths.extend(kept.iter().map(|&d| field.lengths[d]));
            for (term, list) in &field.terms {
                let target = f.terms.entry(term.clone()).or_default();
                for p in list {
                    if let Some(doc) = renumber[p.doc as usize] {
                        let mut p = p.clone();
                        p.doc = doc;
                        target.push(p);
                    }
                }
            }
        }
        for (name, col) in &seg.columns {
            let c = out.columns.entry(name.clone()).or_insert_with(|| vec![None; base]);
            c.extend(kept.iter().map(|&d| col[d].clone()));
        }
        for (name, cells) in &seg.geo {
            let g = out.geo.entry(name.clone()).or_insert_with(|| vec![Vec::new(); base]);
            g.extend(kept.iter().map(|&d| cells[d].clone()));
        }
        for (name, v) in seg.vectors.iter().filter(|(n, _)| by_passage.contains(n)) {
            let o = out.vectors.entry(name.clone()).or_insert_with(|| VectorData {
                dims: v.dims,
                similarity: v.similarity,
                quantization: v.quantization,
                values: Vec::new(),
            });
            let rows = out.passages.entry(name.clone()).or_default();
            for (row, vector) in passages_of(seg, name, v) {
                if let Some(doc) = renumber[row.doc as usize] {
                    rows.push(Passage { doc, ..row });
                    o.values.push(vector.clone());
                }
            }
        }
        for (name, v) in seg.vectors.iter().filter(|(n, _)| !by_passage.contains(n)) {
            let o = out.vectors.entry(name.clone()).or_insert_with(|| VectorData {
                dims: v.dims,
                similarity: v.similarity,
                quantization: v.quantization,
                values: vec![None; base],
            });
            o.values.extend(kept.iter().map(|&d| v.values[d].clone()));
        }
        // Fields, columns, cells and vectors this segment lacks.
        let total = base + added;
        for f in out.fields.values_mut() {
            f.lengths.resize(total, 0);
        }
        for c in out.columns.values_mut() {
            c.resize(total, None);
        }
        for g in out.geo.values_mut() {
            g.resize(total, Vec::new());
        }
        for (name, v) in out.vectors.iter_mut() {
            if !by_passage.contains(&name) {
                v.values.resize(total, None);
            }
        }
    }
    for f in out.fields.values_mut() {
        f.terms.retain(|_, list| !list.is_empty());
    }
    Ok((out, deletes, model.clone()))
}

/// The passages of field `name` of `seg` with their vectors `v`: its `passages` section, or, in
/// a segment without one, a passage for each document with a vector, as a version 1 segment reads
/// (026 FR-035), with no offsets.
fn passages_of<'a>(
    seg: &'a SegmentData,
    name: &str,
    v: &'a VectorData,
) -> Vec<(Passage, &'a Option<Vec<f32>>)> {
    match seg.passages.get(name) {
        Some(rows) => rows.iter().copied().zip(&v.values).collect(),
        None => (0..)
            .zip(&v.values)
            .filter(|(_, vector)| vector.is_some())
            .map(|(doc, vector)| (Passage { doc, ..Passage::default() }, vector))
            .collect(),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::segment::data::{DocEntry, Occurrence, PostingEntry};
    use crate::segment::file::{Segment, build};
    use crate::segment::manifest::ModelPin;
    use teseladb_types::GroupId;

    fn ts(p: u64) -> Hlc {
        Hlc { physical: p, logical: 0 }
    }

    /// A segment of `docs` documents named `prefix-i`, each with term `t` once and `only` on even
    /// documents, a column only in this segment, and cells.
    fn seg(prefix: &str, docs: u32, column: &str) -> SegmentData {
        let mut s = SegmentData::new(GroupId(1), "i", 2);
        s.applied_index = u64::from(docs);
        let occ = vec![Occurrence { position: 0, start: 0, end: 1 }];
        let mut f = FieldData::default();
        for d in 0..docs {
            s.docs
                .push(DocEntry { key: format!("{prefix}-{d}").into_bytes(), ts: ts(u64::from(d)) });
            s.stored.push(Some(vec![d as u8]));
            f.lengths.push(d + 1);
            f.terms
                .entry(b"t".to_vec())
                .or_default()
                .push(PostingEntry { doc: d, occurrences: occ.clone() });
            if d % 2 == 0 {
                f.terms
                    .entry(prefix.as_bytes().to_vec())
                    .or_default()
                    .push(PostingEntry { doc: d, occurrences: occ.clone() });
            }
        }
        s.fields.insert(prefix.to_owned(), f);
        s.columns.insert(column.to_owned(), (0..docs).map(|d| Some(vec![d as u8])).collect());
        s.geo.insert("g".to_owned(), (0..docs).map(|d| vec![u64::from(d)]).collect());
        s
    }

    fn pin(version: u64) -> ModelPin {
        let name = teseladb_names::MODEL_STATIC_MULTILINGUAL_1.to_owned();
        ModelPin { name, version, sha256: Some([version as u8; 32]) }
    }

    /// 026 FR-017, FR-035 (T097): a merge never joins the vectors of two models. Segments of one
    /// model merge and keep its pin; segments of two models, or one with a model and one
    /// without, are refused and stay as they are.
    #[test]
    fn segments_of_two_models_never_merge() {
        let one = |p: Option<ModelPin>| (seg("a", 2, "c"), BTreeMap::new(), p);
        let merged = merge(&[one(Some(pin(1))), one(Some(pin(1)))], ts(0)).expect("one model");
        assert_eq!((merged.0.docs.len(), merged.2), (4, Some(pin(1))));
        assert_eq!(merge(&[one(None), one(None)], ts(0)).map(|m| m.2), Ok(None));
        let two = merge(&[one(Some(pin(1))), one(Some(pin(2)))], ts(0));
        assert_eq!(two.err(), Some(MergeError::Models(1)));
        let unpinned = merge(&[one(None), one(Some(pin(2)))], ts(0));
        assert_eq!(unpinned.err(), Some(MergeError::Models(1)));
        // Another version of the same model is another model.
        let mut other_sha = pin(1);
        other_sha.sha256 = Some([9; 32]);
        let differ = merge(&[one(Some(pin(1))), one(Some(other_sha))], ts(0));
        assert_eq!(differ.err(), Some(MergeError::Models(1)));
    }

    /// 026 FR-017 (T097): the policy picks the segments of one model only; a tier full only
    /// with both models together merges nothing.
    #[test]
    fn the_policy_keeps_the_segments_of_each_model_apart() {
        let (a, b) = (pin(1), pin(2));
        let mixed: Vec<(u64, u64, Option<&ModelPin>)> =
            (0..8).map(|n| (n, 1000 + n, Some(if n % 2 == 0 { &a } else { &b }))).collect();
        assert_eq!(pick(&mixed), None);
        let mut more = mixed.clone();
        more.extend((8..12).map(|n| (n, 1000 + n, Some(&b))));
        assert_eq!(pick(&more), Some(vec![1, 3, 5, 7, 8, 9, 10, 11]));
        let unpinned: Vec<(u64, u64, Option<&ModelPin>)> =
            (20..28).map(|n| (n, 10, None)).collect();
        assert_eq!(pick(&unpinned), Some((20..28).collect()));
    }

    #[test]
    fn merge_drops_collected_deletions_and_renumbers_the_rest() {
        let a = seg("a", 4, "ca");
        let b = seg("b", 3, "cb");
        // a-1 deleted below the threshold goes; a-2 deleted above it stays with its deletion.
        let dels_a = BTreeMap::from([(1, ts(10)), (2, ts(50))]);
        let dels_b = BTreeMap::from([(0, ts(20))]);
        let (m, dels, _) =
            merge(&[(a, dels_a, None), (b, dels_b, None)], ts(20)).expect("one model");
        let keys: Vec<_> =
            m.docs.iter().map(|d| String::from_utf8(d.key.clone()).unwrap()).collect();
        assert_eq!(keys, ["a-0", "a-2", "a-3", "b-1", "b-2"]);
        assert_eq!(dels, BTreeMap::from([(1, ts(50))]));
        assert_eq!(m.applied_index, 4);
        assert_eq!(m.fields["a"].lengths, [1, 3, 4, 0, 0]);
        assert_eq!(m.fields["b"].lengths, [0, 0, 0, 2, 3]);
        let docs =
            |f: &str, t: &[u8]| m.fields[f].terms[t].iter().map(|p| p.doc).collect::<Vec<_>>();
        assert_eq!(docs("a", b"t"), [0, 1, 2]);
        assert_eq!(docs("a", b"a"), [0, 1]);
        assert_eq!(docs("b", b"b"), [4]);
        assert_eq!(m.columns["ca"], [Some(vec![0]), Some(vec![2]), Some(vec![3]), None, None]);
        assert_eq!(m.columns["cb"], [None, None, None, Some(vec![1]), Some(vec![2])]);
        assert_eq!(m.geo["g"], [vec![0], vec![2], vec![3], vec![1], vec![2]]);
        assert_eq!(m.stored.len(), 5);
        // The merged data writes a valid segment that reads back the same.
        let bytes = build(&m);
        assert_eq!(Segment::open(&bytes).expect("valid").to_data(), Ok(m));
    }

    /// `seg` with the passages of field `e`: two of each document, each with its vector.
    fn with_passages(prefix: &str, docs: u32) -> SegmentData {
        let mut s = seg(prefix, docs, "c");
        let rows: Vec<Passage> = (0..docs)
            .flat_map(|doc| {
                (0..2).map(move |ordinal| Passage { doc, ordinal, start: ordinal, end: 9 })
            })
            .collect();
        let values = rows.iter().map(|p| Some(vec![p.doc as f32, p.ordinal as f32])).collect();
        let (similarity, quantization) =
            (crate::vector::Similarity::Euclidean, crate::vector::Quantization::None);
        s.vectors.insert("e".into(), VectorData { dims: 2, similarity, quantization, values });
        s.passages.insert("e".into(), rows);
        s
    }

    /// 026 FR-035 (T098): a merge keeps the passages of the documents it keeps, renumbered, with
    /// their vectors and without embedding again; a segment without passages for the field gives
    /// one per document with a vector.
    #[test]
    fn merge_keeps_the_passages_of_the_kept_documents() {
        let a = with_passages("a", 3);
        let b = with_passages("b", 2);
        let dels_a = BTreeMap::from([(1, ts(1))]);
        let (m, _, _) =
            merge(&[(a, dels_a, None), (b, BTreeMap::new(), None)], ts(5)).expect("merged");
        let got: Vec<(u32, u32)> = m.passages["e"].iter().map(|p| (p.doc, p.ordinal)).collect();
        assert_eq!(got, [(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1), (3, 0), (3, 1)]);
        let firsts: Vec<f32> =
            m.vectors["e"].values.iter().map(|v| v.as_ref().unwrap()[0]).collect();
        assert_eq!(firsts, [0.0, 0.0, 2.0, 2.0, 0.0, 0.0, 1.0, 1.0]);
        assert_eq!(Segment::open(&build(&m)).expect("valid").to_data(), Ok(m));
        // With a segment of a vector per document for the field.
        let mut old = seg("o", 3, "c");
        let values = vec![Some(vec![7.0, 7.0]), None, Some(vec![8.0, 8.0])];
        let (similarity, quantization) =
            (crate::vector::Similarity::Euclidean, crate::vector::Quantization::None);
        old.vectors.insert("e".into(), VectorData { dims: 2, similarity, quantization, values });
        let inputs = [(old, BTreeMap::new(), None), (with_passages("b", 1), BTreeMap::new(), None)];
        let (m, _, _) = merge(&inputs, ts(0)).expect("merged");
        let got: Vec<(u32, u32)> = m.passages["e"].iter().map(|p| (p.doc, p.ordinal)).collect();
        assert_eq!(got, [(0, 0), (2, 0), (3, 0), (3, 1)]);
        assert_eq!(m.vectors["e"].values.len(), 4);
        assert_eq!(Segment::open(&build(&m)).expect("valid").to_data(), Ok(m));
    }

    #[test]
    fn terms_left_without_documents_go() {
        let a = seg("a", 1, "c");
        let (m, _, _) = merge(&[(a, BTreeMap::from([(0, ts(1))]), None)], ts(5)).expect("merged");
        assert!(m.docs.is_empty());
        assert!(m.fields["a"].terms.is_empty());
    }

    #[test]
    #[should_panic(expected = "share range")]
    fn segments_of_different_indexes_do_not_merge() {
        let a = seg("a", 1, "c");
        let mut b = seg("b", 1, "c");
        b.index = "other".into();
        let _ = merge(&[(a, BTreeMap::new(), None), (b, BTreeMap::new(), None)], ts(0));
    }

    #[test]
    fn policy_merges_the_smallest_of_the_lowest_full_tier() {
        assert_eq!(tier(0), 0);
        assert_eq!(tier(TIER_FLOOR * TIER_FACTOR - 1), 0);
        assert_eq!(tier(TIER_FLOOR * TIER_FACTOR), 1);
        assert_eq!(tier(u64::MAX), 21); // 2^20 · 4^21 = 2^62
        let small: Vec<(u64, u64, Option<&ModelPin>)> =
            (0..7).map(|n| (n, 1000 + n, None)).collect();
        assert_eq!(pick(&small), None);
        let mut segs = small.clone();
        segs.push((7, 500, None));
        segs.push((8, 900_000, None));
        let big: Vec<(u64, u64, Option<&ModelPin>)> =
            (100..110).map(|n| (n, TIER_FLOOR * 5, None)).collect();
        segs.extend(big);
        assert_eq!(pick(&segs), Some(vec![7, 0, 1, 2, 3, 4, 5, 6]));
        let only_big: Vec<(u64, u64, Option<&ModelPin>)> =
            (100..110).map(|n| (n, TIER_FLOOR * 5 + n, None)).collect();
        assert_eq!(pick(&only_big), Some((100..108).collect()));
    }
}
