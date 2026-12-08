//! The HNSW graph against exact search (FR-005, FR-017): recall@10, the prefilter, the
//! quantizations, the encoding and the checks of a malformed section.

use teseladb_search::segment::hnsw::{DEFAULT_M, GraphParams, Hnsw};
use teseladb_search::vector::{Quantization, Similarity, exact};

/// Deterministic pseudo-random vectors (SplitMix64) with components in [-1, 1).
fn vectors(n: usize, dims: usize, seed: u64) -> Vec<Option<Vec<f32>>> {
    let mut s = seed;
    let mut next = move || {
        s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 23) as f32 * 2.0 - 1.0
    };
    (0..n).map(|_| Some((0..dims).map(|_| next()).collect())).collect()
}

/// The mean recall@10 of the graph over `queries`, with `num_candidates` = 10 × limit.
fn recall(g: &Hnsw, queries: &[Option<Vec<f32>>], keep: impl Fn(u32) -> bool + Copy) -> f64 {
    let mut hits = 0;
    let mut total = 0;
    for q in queries.iter().flatten() {
        let want: Vec<u32> =
            exact(g.vectors(), q, g.similarity(), 10, keep).iter().map(|s| s.doc).collect();
        let got: Vec<u32> = g.search(q, 100, 10, keep).iter().map(|s| s.doc).collect();
        hits += want.iter().filter(|d| got.contains(d)).count();
        total += want.len();
    }
    hits as f64 / total as f64
}

#[test]
fn recall_at_10_reaches_95_percent() {
    let data = vectors(5_000, 32, 1);
    let queries = vectors(100, 32, 2);
    for similarity in [Similarity::Euclidean, Similarity::Cosine, Similarity::DotProduct] {
        let g = Hnsw::build(32, similarity, Quantization::None, DEFAULT_M, data.clone());
        let r = recall(&g, &queries, |_| true);
        assert!(r >= 0.95, "{similarity:?}: recall {r}");
    }
}

#[test]
fn prefilter_and_quantizations() {
    let data = vectors(3_000, 16, 3);
    let queries = vectors(50, 16, 4);
    for q in [Quantization::None, Quantization::Scalar, Quantization::Binary] {
        let g = Hnsw::build(16, Similarity::Cosine, q, DEFAULT_M, data.clone());
        let r = recall(&g, &queries, |d| d % 3 == 0);
        assert!(r >= 0.9, "{q:?}: recall {r}");
        for s in g.search(queries[0].as_deref().unwrap_or(&[]), 50, 10, |d| d % 3 == 0) {
            assert_eq!(s.doc % 3, 0);
        }
    }
}

#[test]
fn scores_are_the_exact_ones_and_best_first() {
    let data = vectors(500, 8, 5);
    let g = Hnsw::build(8, Similarity::Euclidean, Quantization::None, DEFAULT_M, data.clone());
    let q = vectors(1, 8, 6).remove(0).unwrap_or_default();
    let got = g.search(&q, 500, 20, |_| true);
    let want = exact(&data, &q, Similarity::Euclidean, 20, |_| true);
    assert_eq!(got, want);
}

#[test]
fn documents_without_vectors_and_wrong_dimensions() {
    let mut data = vectors(50, 4, 7);
    data[3] = None;
    data[4] = Some(vec![1.0, 2.0]);
    data[5] = Some(vec![f32::NAN, 0.0, 0.0, 0.0]);
    let g = Hnsw::build(4, Similarity::Euclidean, Quantization::None, DEFAULT_M, data);
    let all = g.search(&[0.0; 4], 100, 100, |_| true);
    assert_eq!(all.len(), 47);
    assert!(all.iter().all(|s| ![3, 4, 5].contains(&s.doc)));
    // A query of other dimensions finds nothing.
    assert!(g.search(&[0.0; 3], 10, 10, |_| true).is_empty());
    // An empty graph.
    let empty = Hnsw::build(4, Similarity::Cosine, Quantization::None, DEFAULT_M, vec![None]);
    assert!(empty.search(&[0.0; 4], 10, 10, |_| true).is_empty());
}

#[test]
fn encoding_round_trips_and_rejects_damage() {
    let mut data = vectors(300, 6, 8);
    data[7] = None;
    let g = Hnsw::build(6, Similarity::DotProduct, Quantization::Scalar, 8, data);
    let bytes = g.encode();
    let back = Hnsw::decode(&bytes).expect("decode");
    assert_eq!(back.encode(), bytes);
    assert_eq!(
        (back.dims(), back.similarity(), back.quantization()),
        (6, Similarity::DotProduct, Quantization::Scalar)
    );
    let q = [0.5; 6];
    assert_eq!(back.search(&q, 50, 5, |_| true), g.search(&q, 50, 5, |_| true));
    for cut in [0, 5, 20, bytes.len() - 1] {
        assert!(Hnsw::decode(&bytes[..cut]).is_err(), "cut {cut}");
    }
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(Hnsw::decode(&longer).is_err());
    let mut bad = bytes.clone();
    bad[4] = 9;
    assert!(Hnsw::decode(&bad).is_err());
}

/// 011 `segment-format.md`, 026 FR-093: the section of a graph that compares the first components of its vectors
/// (`candidateDimensions`) keeps their number, and the graph read back compares the same ones, with every
/// quantization; a section of a graph of every component is written as before, without it.
#[test]
fn the_section_keeps_the_candidate_dimensions() {
    let data = vectors(300, 8, 31);
    let params = GraphParams::default();
    for q in [Quantization::None, Quantization::Scalar, Quantization::Binary, Quantization::Rabitq]
    {
        let space = (Similarity::Euclidean, q);
        let g = Hnsw::build_prefixed(8, space, params, Some(3), data.clone());
        let bytes = g.encode();
        let back = Hnsw::decode(&bytes).expect("decodes");
        assert_eq!(back.candidate_dims(), Some(3), "{q:?}");
        assert_eq!(back.encode(), bytes, "{q:?}");
        let query = [0.25; 8];
        assert_eq!(back.search(&query, 50, 5, |_| true), g.search(&query, 50, 5, |_| true));
        let whole = Hnsw::build_prefixed(8, space, params, None, data.clone());
        let plain = Hnsw::build_with(8, space, params, data.clone());
        assert_eq!(whole.encode(), plain.encode(), "{q:?}: no candidate dimensions");
        assert_eq!(Hnsw::decode(&whole.encode()).expect("decodes").candidate_dims(), None);
        // The count is past the flags: a section cut there is damaged.
        assert!(Hnsw::decode(&bytes[..bytes.len() - 1]).is_err(), "{q:?}");
    }
}

/// 026 FR-035: a graph numbered again keeps every node with its vector and its links, and a search finds the same
/// documents under their new numbers; a list that does not name every node once gives none.
#[test]
fn a_graph_numbered_again_finds_the_same_documents() {
    let mut data = vectors(400, 8, 21);
    data[9] = None;
    for q in [Quantization::None, Quantization::Scalar, Quantization::Binary, Quantization::Rabitq]
    {
        let g = Hnsw::build(8, Similarity::Euclidean, q, DEFAULT_M, data.clone());
        // Old node `order[new]` becomes `new`: the odd nodes first, then the even ones, backwards.
        let order: Vec<u32> =
            (0..400u32).filter(|n| n % 2 == 1).chain((0..400).step_by(2).rev()).collect();
        let r = g.renumbered(&order).expect("every node once");
        assert_eq!(r.vectors().len(), 400);
        for (new, &old) in order.iter().enumerate() {
            assert_eq!(r.vectors()[new], g.vectors()[old as usize], "{q:?}");
        }
        let back = Hnsw::decode(&r.encode()).expect("decodes");
        assert_eq!(back.encode(), r.encode());
        for query in vectors(5, 8, 22).iter().flatten() {
            let found = |h: &Hnsw, rename: &dyn Fn(u32) -> u32| -> Vec<u32> {
                h.search(query, 80, 10, |_| true).iter().map(|s| rename(s.doc)).collect()
            };
            assert_eq!(found(&back, &|d| order[d as usize]), found(&g, &|d| d), "{q:?}");
        }
        let short: Vec<u32> = order[1..].to_vec();
        assert!(g.renumbered(&short).is_none());
        let mut twice = order.clone();
        twice[0] = twice[1];
        assert!(g.renumbered(&twice).is_none());
        let mut outside = order.clone();
        outside[0] = 400;
        assert!(g.renumbered(&outside).is_none());
    }
}

/// 026 FR-028, FR-035: a graph compacted over some of its nodes keeps them, numbered as the list says, links nothing
/// again and finds the nearest of them as a graph built over them alone does: the nodes next to a dropped one take its
/// neighbours. Its entry point, when dropped, is a node of the highest level kept.
#[test]
fn a_compacted_graph_finds_what_a_graph_of_its_nodes_finds() {
    let data = vectors(3_000, 16, 41);
    let g = Hnsw::build(16, Similarity::Euclidean, Quantization::None, DEFAULT_M, data.clone());
    // A fifth of the nodes dropped, a run of them among them; the others backwards.
    let order: Vec<u32> =
        (0..3_000u32).rev().filter(|n| n % 5 != 2 && !(1_000..1_200).contains(n)).collect();
    let c = g.compacted(&order).expect("each node once");
    assert_eq!(c.insertions(), g.insertions(), "nothing linked again");
    // Each node next to a dropped one compares at most the neighbours of the dropped ones: with more than a quarter of
    // the nodes dropped, a tenth of what building compared (243,456 against 2,467,827).
    let compacting = c.compared() - g.compared();
    assert!(8 * compacting <= g.compared(), "compacting {compacting}, building {}", g.compared());
    for (new, &old) in order.iter().enumerate() {
        assert_eq!(c.vectors()[new], data[old as usize]);
    }
    let back = Hnsw::decode(&c.encode()).expect("decodes");
    assert_eq!(back.encode(), c.encode());
    let queries = vectors(100, 16, 42);
    let (r, alone) = (recall(&c, &queries, |_| true), {
        let kept = order.iter().map(|&o| data[o as usize].clone()).collect();
        let own = Hnsw::build(16, Similarity::Euclidean, Quantization::None, DEFAULT_M, kept);
        recall(&own, &queries, |_| true)
    });
    assert!(
        r >= 0.95 && r >= alone - 0.02,
        "recall {r}, of a graph built over the kept nodes {alone}"
    );
    // One node kept: it is the entry point, whether it was or not.
    for k in [0u32, 1] {
        let one = g.compacted(&[k]).expect("one node");
        let q = data[k as usize].clone().unwrap_or_default();
        assert_eq!(one.search(&q, 10, 10, |_| true).iter().map(|s| s.doc).collect::<Vec<_>>(), [0]);
    }
    // A list that names a node twice or one the graph does not have gives none.
    assert!(g.compacted(&[1, 2, 1]).is_none());
    assert!(g.compacted(&[3_000]).is_none());
    assert_eq!(g.compacted(&[]).map(|e| e.vectors().len()), Some(0));
}

/// Pushing the documents one by one builds the graph [`Hnsw::build`] builds, one link each.
#[test]
fn pushing_builds_the_same_graph() {
    let mut data = vectors(400, 8, 9);
    data[10] = None;
    data[11] = Some(vec![1.0]);
    let whole = Hnsw::build(8, Similarity::Cosine, Quantization::None, DEFAULT_M, data.clone());
    let mut g = Hnsw::new(8, Similarity::Cosine, Quantization::None, DEFAULT_M);
    for (i, v) in data.into_iter().enumerate() {
        assert_eq!(g.push(v), i as u32);
    }
    // Equal but for the range of the scalar quantization (bytes 8 to 16), which this graph does
    // not use.
    let (a, b) = (g.encode(), whole.encode());
    assert_eq!((&a[..8], &a[16..]), (&b[..8], &b[16..]));
    assert_eq!((g.insertions(), whole.insertions()), (398, 398));
}

/// With the scalar quantization a vector outside the range seen so far widens it at least
/// twofold and links the graph again: vectors that keep growing link each document a few times.
#[test]
fn the_scalar_range_widens_a_few_times() {
    let n = 1_000;
    let data: Vec<Option<Vec<f32>>> = vectors(n, 8, 10)
        .into_iter()
        .enumerate()
        .map(|(i, v)| v.map(|v| v.iter().map(|x| x * (1.0 + i as f32 / 10.0)).collect()))
        .collect();
    let mut g = Hnsw::new(8, Similarity::Euclidean, Quantization::Scalar, DEFAULT_M);
    g.push(None);
    for v in &data {
        g.push(v.clone());
    }
    assert!(g.insertions() <= 4 * n as u64, "{}", g.insertions());
    let queries = vectors(30, 8, 11);
    let r = recall(&g, &queries, |_| true);
    assert!(r >= 0.9, "recall {r}");
    // The range travels with the graph.
    let bytes = g.encode();
    let back = Hnsw::decode(&bytes).expect("decode");
    assert_eq!(back.encode(), bytes);
    let q = [0.5; 8];
    assert_eq!(back.search(&q, 50, 5, |_| true), g.search(&q, 50, 5, |_| true));
    // A range whose lowest component passes its highest is damage.
    let mut bad = bytes.clone();
    bad[8..12].copy_from_slice(&1e30f32.to_le_bytes());
    assert!(Hnsw::decode(&bad).is_err());
    bad[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(Hnsw::decode(&bad).is_err());
    let mut bad = bytes.clone();
    bad[12..16].copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(Hnsw::decode(&bad).is_err());
    // One vector, or copies of it: a range without width.
    let mut flat = Hnsw::new(2, Similarity::Euclidean, Quantization::Scalar, DEFAULT_M);
    flat.push(Some(vec![0.5, 0.5]));
    flat.push(Some(vec![0.5, 0.5]));
    assert_eq!(flat.search(&[0.5, 0.5], 10, 10, |_| true).len(), 2);
}

/// Documents linked in [`linking_a_repeated_vector_compares_a_bounded_number_of_nodes`].
const COPIES: usize = 20_000;

/// The nodes each of `vectors` compared as it was pushed into an empty graph of `params`.
fn compared_per_push(params: GraphParams, vectors: Vec<Option<Vec<f32>>>) -> (Hnsw, Vec<u64>) {
    let mut g = Hnsw::build_with(8, (Similarity::Cosine, Quantization::None), params, Vec::new());
    let mut took = Vec::with_capacity(vectors.len());
    for v in vectors {
        let before = g.compared();
        g.push(v);
        took.push(g.compared() - before);
    }
    (g, took)
}

/// The mean of the last tenth of `took`.
fn late_mean(took: &[u64]) -> u64 {
    let late = &took[took.len() * 9 / 10..];
    late.iter().sum::<u64>() / late.len() as u64
}

/// 026 FR-028: linking a copy of a vector the graph holds many times compares a bounded number of nodes, which the
/// size of the graph does not raise past the walk's bound, and at most three times what a distinct vector compares in
/// a graph as large. The walk ordered nodes as near as its worst candidate by number and took every copy numbered below
/// it as a better candidate: at 20,000 copies it compared 3,071 nodes a copy against 888 for a distinct vector (now
/// 2,344), and left 3,336 of 6,000 copies out of the graph's reach (now 1,260). It takes a node only when strictly
/// nearer, as algorithm 2 does. The work is counted, not timed: the insertions of 40 to 73 ms in the stall reports of a
/// build of equal passages were the host's (the same 20,000 insertions here took 1.5 ms at most in one run and 150 ms in
/// another on a loaded machine), not the walk's.
#[test]
fn linking_a_repeated_vector_compares_a_bounded_number_of_nodes() {
    let params = GraphParams::default();
    let (g, took) = compared_per_push(params, vec![Some(vec![0.25; 8]); COPIES]);
    let (_, distinct) = compared_per_push(params, vectors(COPIES, 8, 31));
    // A level walked with `ef` candidates expands at most them and its entry points, as many; each expansion
    // compares at most the width of level 0.
    let per_level = (2 * params.num_edge_candidates * 2 * params.max_edges) as u64;
    let levels = g.top_level() as u64 + 1;
    let most = took.iter().copied().max().unwrap_or(0);
    let (late, other) = (late_mean(&took), late_mean(&distinct));
    let shown = format!(
        "nodes compared by a copy: {late} at the end, {most} at most; by a distinct vector {other}"
    );
    assert!(most <= levels * per_level, "{shown}");
    assert!(late <= 3 * other, "{shown}");
    assert_eq!(g.search(&[0.25; 8], 100, 10, |_| true).len(), 10);
}

/// The vectors of the functional tests' collection (finding F008): `k % 7`, 1, `k % 3 - 1`, 0.5 for 30,000 documents,
/// 21 distinct vectors, then 2,000 more on `[1, 0, 0, k % 5]`, as the updates of the test add them.
fn clustered() -> Vec<Option<Vec<f32>>> {
    let first = (0..30_000).map(|k| vec![(k % 7) as f32, 1.0, (k % 3) as f32 - 1.0, 0.5]);
    let later = (0..2_000).map(|k| vec![1.0, 0.0, 0.0, (k % 5) as f32]);
    first.chain(later).map(Some).collect()
}

/// A graph of many copies of few vectors still leads to each of them: a search for one of the vectors with as many
/// candidates as results finds only its copies. Before, a node whose candidates held a copy of itself took no other
/// neighbour (every other one was as near to the copy as to the node), and a copy linked once its vector had more
/// copies than the walk's candidates saw no other vector: each vector's copies were an island. `$vectorSearch` with
/// `numCandidates: 20` for `[1, 0, 0, 0]` gave five documents of `[1, 1, 0, 0.5]` at score 0.444 and none of the 400
/// documents at score 1.
#[test]
fn a_search_reaches_the_copies_of_a_vector_held_many_times() {
    let data = clustered();
    let mut g = Hnsw::new(4, Similarity::Euclidean, Quantization::None, DEFAULT_M);
    for v in data.clone() {
        g.push(v);
    }
    let mut distinct: Vec<Vec<f32>> = data.iter().flatten().cloned().collect();
    distinct.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    distinct.dedup();
    let mut missed = Vec::new();
    for q in &distinct {
        let found = g.search(q, 5, 5, |_| true);
        let exact = found.iter().filter(|s| data[s.doc as usize].as_ref() == Some(q)).count();
        if exact < 5 {
            missed.push((q.clone(), exact, found.first().map(|s| s.score)));
        }
    }
    assert!(missed.is_empty(), "{} of {} vectors missed: {missed:?}", missed.len(), distinct.len());
}

/// Copies of one vector are all reachable: each node takes the copies equally near it in its own
/// order (before, every copy preferred the first ones and the later copies were never found).
#[test]
fn every_copy_of_a_repeated_vector_is_found() {
    let mut data = vectors(300, 8, 12);
    data.extend((0..60).map(|_| Some(vec![5.0; 8])));
    let g = Hnsw::build(8, Similarity::Euclidean, Quantization::None, DEFAULT_M, data);
    let found: Vec<u32> = g.search(&[5.0; 8], 360, 60, |_| true).iter().map(|s| s.doc).collect();
    assert_eq!(found, (300..360).collect::<Vec<u32>>());
}
