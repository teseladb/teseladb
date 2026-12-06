//! The HNSW graph with RaBitQ (026 FR-094, T343): recall@10 against exact search with and without the prefilter,
//! every similarity, the scores of the second pass, and the encoding of its centroid.

use teseladb_search::segment::hnsw::{DEFAULT_M, Hnsw, Rerank};
use teseladb_search::vector::{Quantization, Similarity, exact};

/// Deterministic pseudo-random vectors (SplitMix64) with components in [-1, 1) around `offset`.
fn vectors(n: usize, dims: usize, seed: u64, offset: f32) -> Vec<Option<Vec<f32>>> {
    let mut s = seed;
    let mut next = move || {
        s = s.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = s;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 23) as f32 * 2.0 - 1.0 + offset
    };
    (0..n).map(|_| Some((0..dims).map(|_| next()).collect())).collect()
}

/// The mean recall@10 of the graph over `queries`, with `num_candidates` = 10 × limit.
fn recall(g: &Hnsw, queries: &[Option<Vec<f32>>], keep: impl Fn(u32) -> bool + Copy) -> f64 {
    let (mut hits, mut total) = (0, 0);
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
fn search_with_rabitq_finds_the_exact_nearest_for_every_similarity() {
    let data = vectors(3_000, 48, 21, 0.3);
    let queries = vectors(40, 48, 22, 0.3);
    for similarity in [Similarity::Euclidean, Similarity::Cosine, Similarity::DotProduct] {
        let g = Hnsw::build(48, similarity, Quantization::Rabitq, DEFAULT_M, data.clone());
        assert_eq!(g.quantization(), Quantization::Rabitq);
        let r = recall(&g, &queries, |_| true);
        assert!(r >= 0.95, "{similarity:?}: recall {r}");
        let r = recall(&g, &queries, |d| d % 3 == 0);
        assert!(r >= 0.9, "{similarity:?} with the prefilter: recall {r}");
        for s in g.search(queries[0].as_deref().unwrap_or(&[]), 50, 10, |d| d % 3 == 0) {
            assert_eq!(s.doc % 3, 0);
        }
    }
}

#[test]
fn rabitq_ranks_at_least_as_well_as_the_sign_bits() {
    let data = vectors(3_000, 64, 23, 0.2);
    let queries = vectors(40, 64, 24, 0.2);
    let rabitq =
        Hnsw::build(64, Similarity::Euclidean, Quantization::Rabitq, DEFAULT_M, data.clone());
    let binary = Hnsw::build(64, Similarity::Euclidean, Quantization::Binary, DEFAULT_M, data);
    // One pass, no oversampling: the graph's own ranking decides.
    let one = Rerank { oversampling: 1, rescore: true };
    let ranked = |g: &Hnsw| {
        let (mut hits, mut total) = (0, 0);
        for q in queries.iter().flatten() {
            let want: Vec<u32> =
                exact(g.vectors(), q, g.similarity(), 10, |_| true).iter().map(|s| s.doc).collect();
            let got = g.candidates_with(q, 10, |_| true, one);
            hits += want.iter().filter(|d| got.iter().any(|s| s.doc == **d)).count();
            total += want.len();
        }
        hits as f64 / total as f64
    };
    let (r, b) = (ranked(&rabitq), ranked(&binary));
    assert!(r >= b, "RaBitQ {r} against the sign bits {b}");
}

#[test]
fn rescored_scores_are_exact_and_estimated_scores_come_without_rescore() {
    let data = vectors(500, 16, 25, 0.0);
    let g = Hnsw::build(16, Similarity::Euclidean, Quantization::Rabitq, DEFAULT_M, data.clone());
    let q = vectors(1, 16, 26, 0.0).remove(0).unwrap_or_default();
    let got = g.search(&q, 500, 10, |_| true);
    let want = exact(&data, &q, Similarity::Euclidean, 10, |_| true);
    assert_eq!(got, want);
    let estimated = g.candidates_with(&q, 10, |_| true, Rerank { oversampling: 1, rescore: false });
    assert!(!estimated.is_empty());
    for s in &estimated {
        let exact_score =
            Similarity::Euclidean.score(data[s.doc as usize].as_deref().unwrap_or(&[]), &q);
        assert!(s.score > 0.0 && s.score <= 1.0);
        assert!((s.score - exact_score).abs() < 0.5, "estimate {} against {exact_score}", s.score);
    }
}

#[test]
fn the_rabitq_section_round_trips_with_its_centroid() {
    let mut data = vectors(300, 12, 27, 1.0);
    data[7] = None;
    data[8] = Some(vec![1.0, 2.0]);
    let g = Hnsw::build(12, Similarity::Cosine, Quantization::Rabitq, 8, data);
    let bytes = g.encode();
    let back = Hnsw::decode(&bytes).expect("decode");
    assert_eq!(back.encode(), bytes);
    assert_eq!(back.quantization(), Quantization::Rabitq);
    let q = [0.5; 12];
    assert_eq!(back.search(&q, 50, 5, |_| true), g.search(&q, 50, 5, |_| true));
    let estimate = Rerank { oversampling: 1, rescore: false };
    assert_eq!(
        back.candidates_with(&q, 20, |_| true, estimate),
        g.candidates_with(&q, 20, |_| true, estimate)
    );
    // The centroid follows the range: a cut inside it, or a length past the end, is damage.
    for cut in [20, 24, 30, 60] {
        assert!(Hnsw::decode(&bytes[..cut]).is_err(), "cut {cut}");
    }
    let mut longer = bytes.clone();
    longer[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(Hnsw::decode(&longer).is_err());
}

#[test]
fn pushing_with_rabitq_links_every_document() {
    let data = vectors(200, 8, 28, 0.0);
    let mut g = Hnsw::new(8, Similarity::Euclidean, Quantization::Rabitq, DEFAULT_M);
    for v in &data {
        g.push(v.clone());
    }
    let all = g.search(&[0.0; 8], 200, 200, |_| true);
    assert_eq!(all.len(), 200);
}
