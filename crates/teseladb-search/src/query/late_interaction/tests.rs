use super::*;

/// A number in `[-1, 1)` from `seed` (SplitMix64).
fn uniform(seed: u64) -> f32 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 23) as f32 * 2.0 - 1.0
}

fn vector(dims: usize, seed: u64) -> Vec<f32> {
    (0..dims).map(|d| uniform(seed << 8 | d as u64)).collect()
}

/// The brute-force reference: every pair of a query vector and a passage, summed by query vector after taking
/// the best of each, and every document sorted by its sum.
fn brute_force(
    query: &[Vec<f32>],
    docs: &[(u32, Vec<Vec<f32>>)],
    similarity: Similarity,
) -> Vec<(u32, f32)> {
    let mut out = Vec::new();
    for (d, passages) in docs {
        let mut sum = 0.0;
        for q in query {
            let mut best = f32::NEG_INFINITY;
            for p in passages {
                best = best.max(similarity.score(q, p));
            }
            sum += best;
        }
        out.push((*d, sum));
    }
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

#[test]
fn rerank_gives_the_brute_force_order_and_scores() {
    let dims = 16;
    for similarity in [Similarity::Euclidean, Similarity::Cosine, Similarity::DotProduct] {
        for (round, query_vectors) in [(0u64, 1usize), (1, 3), (2, 8)] {
            let query: Vec<Vec<f32>> =
                (0..query_vectors).map(|i| vector(dims, 10_000 + round * 100 + i as u64)).collect();
            let docs: Vec<(u32, Vec<Vec<f32>>)> = (0..60u32)
                .map(|d| {
                    let n = 1 + (d as usize % 5);
                    (d, (0..n).map(|j| vector(dims, u64::from(d) * 16 + j as u64)).collect())
                })
                .collect();
            let candidates: Vec<(u32, Vec<&[f32]>)> =
                docs.iter().map(|(d, ps)| (*d, ps.iter().map(Vec::as_slice).collect())).collect();
            let want = brute_force(&query, &docs, similarity);
            assert_eq!(rerank(&query, &candidates, similarity, usize::MAX), want);
            assert_eq!(rerank(&query, &candidates, similarity, 7), want[..7]);
        }
    }
}

#[test]
fn a_document_without_a_passage_of_the_query_dimensions_is_left_out() {
    let query = vec![vec![1.0, 0.0]];
    let short: &[f32] = &[1.0];
    let near: &[f32] = &[1.0, 0.0];
    let far: &[f32] = &[0.0, 1.0];
    let candidates =
        vec![(1u32, vec![short]), (2, vec![far, short, near]), (3, vec![]), (4, vec![far])];
    let got = rerank(&query, &candidates, Similarity::Cosine, 10);
    assert_eq!(got, vec![(2, 1.0), (4, 0.5)]);
    assert_eq!(max_sim(&query, &[short], Similarity::Cosine), None);
    // Equal scores keep the order of the documents.
    let tied = vec![(9u32, vec![near]), (5, vec![near])];
    assert_eq!(rerank(&query, &tied, Similarity::Cosine, 10), vec![(5, 1.0), (9, 1.0)]);
}
