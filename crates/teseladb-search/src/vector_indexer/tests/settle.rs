//! A segment whose tombstones pass a quarter of its nodes drops them from its graphs (026 FR-028): the nodes next to a
//! dropped one take its neighbours and no document is linked again, so the change that crosses the share holds the
//! core for the nodes it compares, not for a build of the whole segment.

use std::collections::BTreeMap;

use teseladb_bson::{Document, Value};

use super::super::*;
use super::floats;

/// Dimensions of the vectors of these tests.
const DIMS: usize = 16;
/// Documents of the index before the changes.
const DOCS: u32 = 3_000;
/// Rounds of changes, each past a quarter of the nodes in tombstones.
const ROUNDS: u32 = 3;
/// One live document in this many is deleted in each round, and one in twice as many given a new vector: the
/// tombstones are 3/11 of the nodes, past a quarter.
const DELETED_ONE_IN: usize = 5;
/// Queries of the recall.
const QUERIES: u64 = 100;

fn definition() -> VectorDefinition {
    let vector = Document::new()
        .with("type", "vector")
        .with("path", "v")
        .with("numDimensions", DIMS as i32)
        .with("similarity", "euclidean");
    let fields = vec![Value::Document(vector)];
    VectorDefinition::parse(&Document::new().with("fields", Value::Array(fields))).expect("valid")
}

/// SplitMix64 of `x`.
fn mix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The vector number `seed` gives, components in `[0, 1)`.
fn vector(seed: u64) -> Vec<f64> {
    (0..DIMS as u64).map(|k| (mix(seed * 64 + k) >> 11) as f64 / (1u64 << 53) as f64).collect()
}

fn doc(id: u32, seed: u64) -> Document {
    Document::new().with("_id", id as i32).with("v", floats(&vector(seed)))
}

fn key(id: u32) -> Vec<u8> {
    id.to_be_bytes().to_vec()
}

/// The `_id`s of the ten documents nearest to `q`, searched with the graph or exactly.
fn nearest(ix: &VectorIndexer, q: &[f64], exact: bool) -> Vec<Value> {
    let mut d = Document::new()
        .with("index", "ve")
        .with("path", "v")
        .with("queryVector", floats(q))
        .with("limit", 10);
    match exact {
        true => d.push("exact", true),
        false => d.push("numCandidates", 40),
    }
    let q = VectorQuery::parse(&d).expect("valid");
    ix.search(&q).expect("runs").into_iter().filter_map(|f| f.doc.get("_id").cloned()).collect()
}

/// The share of the exact ten nearest that the graph finds, over [`QUERIES`] queries.
fn recall(ix: &VectorIndexer) -> f64 {
    let (mut hit, mut all) = (0usize, 0usize);
    for s in 0..QUERIES {
        let q = vector(1_000_000 + s);
        let found = nearest(ix, &q, false);
        let exact = nearest(ix, &q, true);
        hit += exact.iter().filter(|id| found.contains(id)).count();
        all += exact.len();
    }
    hit as f64 / all as f64
}

/// 026 FR-028: the batch of changes that leaves more than a quarter of a segment's nodes as tombstones drops them from
/// the graph without linking any document again: the graph has a node per live document and the batch compares fewer
/// nodes than a fourth of what a build of the live documents compares. Round after round it finds
/// the nearest documents as a graph built over the live documents alone does. Before, the segment was built again
/// whole, on the core, while the changes were applied.
#[test]
fn settling_drops_the_tombstones_without_linking_the_segment_again() {
    let mut ix = VectorIndexer::new(definition());
    let mut live: BTreeMap<u32, Document> = (0..DOCS).map(|i| (i, doc(i, u64::from(i)))).collect();
    ix.apply(live.iter().map(|(&i, d)| (key(i), Some(d.clone()))));
    let mut next_id = DOCS;
    for round in 0..ROUNDS {
        let ids: Vec<u32> = live.keys().copied().collect();
        let (deleting, replacing) = (ids.len() / DELETED_ONE_IN, ids.len() / (2 * DELETED_ONE_IN));
        let picked: Vec<u32> = ids.iter().copied().step_by(3).collect();
        let (deleted, replaced) = picked.split_at(deleting);
        let replaced = &replaced[..replacing];
        // The new versions first, below the share; then the deletions, which pass it.
        let mut versions: Vec<(Vec<u8>, Option<Document>)> = Vec::new();
        for &id in replaced {
            next_id += 1;
            let d = doc(id, 10_000_000 + u64::from(next_id));
            live.insert(id, d.clone());
            versions.push((key(id), Some(d)));
        }
        ix.apply(versions);
        assert_eq!(ix.segments[0].dead, replacing, "round {round}: below the share");
        for &id in deleted {
            live.remove(&id);
        }
        let before = &ix.segments[0].graphs[0].hnsw;
        let (insertions, compared) = (before.insertions(), before.compared());
        ix.apply(deleted.iter().map(|&id| (key(id), None)));
        let s = &ix.segments[0];
        let g = &s.graphs[0].hnsw;
        assert_eq!(s.dead, 0, "round {round}: the tombstones passed a quarter of the nodes");
        assert_eq!(g.vectors().len(), live.len(), "round {round}: a node per live document");
        assert_eq!(g.insertions(), insertions, "round {round}: no document linked again");
        let mut alone = VectorIndexer::new(definition());
        alone.apply(live.iter().map(|(&i, d)| (key(i), Some(d.clone()))));
        let building = alone.segments[0].graphs[0].hnsw.compared();
        // Each node next to a dropped one compares at most the neighbours of the dropped ones: about a sixth of what
        // building the live documents compares.
        let settling = g.compared().saturating_sub(compared);
        assert!(
            4 * settling <= building,
            "round {round}: settling {settling}, building {building}"
        );
        let (r, own) = (recall(&ix), recall(&alone));
        assert!(
            r >= 0.95 && r >= own - 0.02,
            "round {round}: recall {r}, built over the live {own}"
        );
        assert_eq!(ix.len(), live.len());
    }
}

/// 026 FR-028, FR-035: an index read from its files takes the graph each file holds for an automatic embedding field
/// instead of linking every passage again on the core, and finds what the index that wrote them finds.
#[test]
fn a_loaded_segment_takes_the_graph_of_its_file() {
    use super::{auto_definition, body, run, text_query};
    use crate::embed_source::testing::FakeSource;
    let mut ix = VectorIndexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    for i in (0..80).rev() {
        ix.apply_with([body(i, format!("texto {i} palabra{}", i % 7))], &mut source);
    }
    ix.apply_with([(vec![7], None)], &mut source);
    ix.apply_with([body(9, "texto nuevo nueve")], &mut source);
    let files = ix.dump(teseladb_keys::Hlc { physical: 3, logical: 1 });
    let loaded = VectorIndexer::load(auto_definition(), &files).expect("loaded");
    // The index also has a `vector` field, which the documents lack: its graph is linked from them.
    let g = &loaded.segments[0].graphs[0].hnsw;
    assert_eq!(g.insertions(), 0, "no passage linked again");
    assert_eq!(g.vectors().len(), 79);
    assert_eq!((loaded.len(), loaded.passages_indexed()), (79, 79));
    for text in ["texto 33 palabra5", "texto nuevo nueve", "texto 8 palabra1"] {
        assert_eq!(run(&loaded, &text_query(text)), run(&ix, &text_query(text)), "{text}");
    }
}
