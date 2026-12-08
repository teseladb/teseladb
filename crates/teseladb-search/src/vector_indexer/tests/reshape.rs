//! A split or a merge of the ranges reshapes the segments of a `vectorSearch` index without building any again (026
//! FR-028, FR-035): a split keeps the nodes of each half and repairs the links the cut leaves, a merge links the
//! documents of the smaller segment into the larger one, and both stop after each node so that the core runs its other
//! work between two of them.

use std::cell::Cell;

use super::super::*;
use super::{ids, near, numbered, random_vectors, wide_definition};

/// Documents of the index.
const DOCS: usize = 3_000;
/// Queries of the recall.
const QUERIES: usize = 100;

fn key(id: usize) -> Vec<u8> {
    (id as u32).to_be_bytes().to_vec()
}

/// The ranges cut at the keys of `cuts`.
fn bounds(cuts: &[usize]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut edges: Vec<Vec<u8>> = vec![Vec::new()];
    edges.extend(cuts.iter().map(|&c| key(c)));
    edges.push(Vec::new());
    edges.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect()
}

/// The index of `data` over the ranges cut at `cuts`, each document linked as it came, in key order.
fn indexed(data: &[Vec<f64>], cuts: &[usize]) -> VectorIndexer {
    let mut ix = VectorIndexer::new(wide_definition());
    ix.reshape(&bounds(cuts));
    ix.apply(data.iter().enumerate().map(|(i, v)| numbered(i, v)));
    ix
}

/// What the graphs of `ix` compared and linked so far.
fn work(ix: &VectorIndexer) -> (u64, u64) {
    let graphs = ix.segments.iter().flat_map(|s| &s.graphs);
    graphs.fold((0, 0), |(c, l), g| (c + g.hnsw.compared(), l + g.hnsw.insertions()))
}

/// The share of the exact ten nearest that the graphs find, over [`QUERIES`] queries.
fn recall(ix: &VectorIndexer, queries: &[Vec<f64>]) -> f64 {
    let (mut hits, mut total) = (0, 0);
    for q in queries {
        let want = ids(ix, &near(q, 10, true));
        let got = ids(ix, &near(q, 10, false));
        hits += want.iter().filter(|d| got.contains(d)).count();
        total += want.len();
    }
    hits as f64 / total as f64
}

/// Each segment numbers its documents as it holds them: a node per live document, no tombstone.
fn whole(ix: &VectorIndexer) {
    for s in &ix.segments {
        assert_eq!((s.dead, s.nodes.len()), (0, s.docs.len()));
        assert!(!s.stale && s.carried.is_empty());
        let owners = s.graphs[0].owners.len();
        assert_eq!((owners, s.graphs[0].hnsw.vectors().len()), (s.docs.len(), s.docs.len()));
        for stored in s.docs.values() {
            let (first, count) = stored.spans[0];
            assert_eq!(count, 1);
            assert_eq!(s.graphs[0].owners[first as usize].node, stored.node);
        }
    }
}

/// 026 FR-028: a split keeps the graph's nodes of each half, numbered in key order, and fills the links the cut leaves
/// with the nearest neighbours of the nodes on the other side, as the compaction of the tombstones does: it links no
/// document and compares fewer nodes than half of what building the documents again compares, and each half finds the
/// nearest documents as a graph built over its documents alone does. Before, both halves were built again whole, on
/// the core, while the index applied the next window of changes.
#[test]
fn a_split_keeps_the_nodes_of_each_half_and_links_nothing_again() {
    let data = random_vectors(DOCS, super::DIMS, 51);
    let queries = random_vectors(QUERIES, super::DIMS, 52);
    let mut ix = indexed(&data, &[]);
    let (compared, linked) = work(&ix);
    ix.reshape(&bounds(&[DOCS / 2]));
    assert_eq!((ix.segments(), ix.len()), (2, DOCS));
    whole(&ix);
    let (after_compared, after_linked) = work(&ix);
    // Each half keeps the count of the links of the graph it comes from.
    assert_eq!(after_linked, 2 * linked, "no document linked again");
    let splitting = after_compared - 2 * compared;
    let alone = indexed(&data, &[DOCS / 2]);
    let building = work(&alone).0;
    assert!(2 * splitting <= building, "splitting {splitting}, building the halves {building}");
    let (r, own) = (recall(&ix, &queries), recall(&alone, &queries));
    assert!(r >= 0.95 && r >= own - 0.02, "recall {r}, of the halves built alone {own}");
}

/// Documents of the larger segment of [`a_merge_links_the_smaller_segment_into_the_larger`] given a new vector before
/// the merge: tombstones below the share that drops them.
const REPLACED: usize = 100;

/// 026 FR-028: a merge takes the larger segment's graph, without its tombstones, and links into it the documents of the
/// smaller one: it links those alone, compares fewer nodes than half of what building the joined range compares, and
/// finds the nearest documents as a graph built over the joined range does. Before, the joined segment was built again
/// whole.
#[test]
fn a_merge_links_the_smaller_segment_into_the_larger() {
    let mut data = random_vectors(DOCS, super::DIMS, 53);
    let queries = random_vectors(QUERIES, super::DIMS, 54);
    let small = DOCS / 4;
    let mut ix = indexed(&data, &[small]);
    let replaced = random_vectors(REPLACED, super::DIMS, 56);
    for (k, v) in replaced.into_iter().enumerate() {
        data[DOCS - 1 - 7 * k] = v;
    }
    ix.apply((0..REPLACED).map(|k| DOCS - 1 - 7 * k).map(|i| numbered(i, &data[i])));
    assert_eq!(ix.segments[1].dead, REPLACED);
    let larger = &ix.segments[1].graphs[0].hnsw;
    let (larger_compared, larger_linked) = (larger.compared(), larger.insertions());
    ix.reshape(&bounds(&[]));
    assert_eq!((ix.segments(), ix.len()), (1, DOCS));
    whole(&ix);
    let (after_compared, after_linked) = work(&ix);
    let linked = larger_linked + small as u64;
    assert_eq!(after_linked, linked, "the smaller segment's documents linked, once each");
    let alone = indexed(&data, &[]);
    let building = work(&alone).0;
    let merging = after_compared - larger_compared;
    assert!(2 * merging <= building, "merging {merging}, building the joined range {building}");
    let (r, own) = (recall(&ix, &queries), recall(&alone, &queries));
    assert!(r >= 0.95 && r >= own - 0.02, "recall {r}, of the range built alone {own}");
}

/// 026 FR-028: a reshape stops after each node it compacts or links, so that the core answers its other commands
/// between two of them; when a stop fails (the operation was killed, its time ran out) the segments stay as they were.
#[test]
fn a_reshape_stops_between_its_nodes_and_a_failed_stop_leaves_the_segments() {
    let data = random_vectors(600, super::DIMS, 55);
    let mut ix = indexed(&data, &[]);
    ix.apply((0..600).step_by(9).map(|i| (key(i), None)));
    let q = near(&data[17], 10, true);
    let before = ids(&ix, &q);
    let graph = ix.segments[0].graphs[0].hnsw.encode();
    // A stop that fails after a hundred nodes.
    let stops = Cell::new(0usize);
    let failed = ix.reshape_stepped(&bounds(&[300]), &mut || {
        stops.set(stops.get() + 1);
        if stops.get() > 100 { Err("killed") } else { Ok(()) }
    });
    assert_eq!(failed, Err("killed"));
    assert_eq!(ix.segments(), 1);
    assert_eq!(ix.segments[0].graphs[0].hnsw.encode(), graph, "the segment as it was");
    assert_eq!(ids(&ix, &q), before);
    // Then a split that goes through: at least a stop for each live document.
    stops.set(0);
    let done = ix.reshape_stepped(&bounds(&[300]), &mut || {
        stops.set(stops.get() + 1);
        Ok::<(), ()>(())
    });
    assert_eq!(done, Ok(()));
    assert!(stops.get() >= ix.len(), "{} stops for {} documents", stops.get(), ix.len());
    whole(&ix);
    // The merge back links the smaller half, a stop for each of its documents.
    let smaller = ix.segments.iter().map(|s| s.docs.len()).min().unwrap_or(0);
    stops.set(0);
    let done = ix.reshape_stepped(&bounds(&[]), &mut || {
        stops.set(stops.get() + 1);
        Ok::<(), ()>(())
    });
    assert_eq!(done, Ok(()));
    assert!(stops.get() >= smaller, "{} stops for {smaller} documents", stops.get());
    whole(&ix);
    assert_eq!(ids(&ix, &q), before);
}
