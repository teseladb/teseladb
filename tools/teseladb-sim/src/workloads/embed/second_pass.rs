//! The search indexes of `embed` with a second pass (026 T351, FR-092, FR-093): every answer of a
//! searcher goes again through the graph of the search indexes, built over the passages the
//! search read, with the vectors quantized (scalar and binary) and with the first half of the
//! dimensions as the Matryoshka dimension the graph ranks with (`candidateDimensions`); every
//! passage is a candidate and the second pass scores it with its whole vector. With every passage
//! among the candidates the second pass gives the exact top-k of the whole vectors, which the
//! oracle checks ([`crate::checkers::embed::check_searches`]).

use std::collections::BTreeMap;

use teseladb_embed::derived::Passage;
use teseladb_search::segment::hnsw::{GraphParams, Hnsw, Rerank};
use teseladb_search::vector::{Quantization, Similarity};

use crate::checkers::embed::LIMIT;

/// How the graph of a search index sees the vectors before its second pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    /// Quantized vectors (`quantization`), scored again whole (`rescore: true`).
    Quantized(Quantization),
    /// The first half of each vector's dimensions (`candidateDimensions`), scored again whole.
    Matryoshka,
}

/// The shapes every answer goes through, with the name its search log carries.
pub(super) const SHAPES: [(Shape, &str); 3] = [
    (Shape::Quantized(Quantization::Scalar), "scalar"),
    (Shape::Quantized(Quantization::Binary), "binary"),
    (Shape::Matryoshka, "matryoshka"),
];

/// The documents the graph of `shape` gives `query` over the passages of `docs`, best first, with
/// the bits of their scores: a document scores its best passage, ties go by key.
pub(super) fn search(
    shape: Shape,
    query: &[f32],
    docs: &[(Vec<u8>, Vec<Passage>)],
) -> Vec<(Vec<u8>, u32)> {
    let owners: Vec<usize> =
        docs.iter().enumerate().flat_map(|(i, (_, p))| std::iter::repeat_n(i, p.len())).collect();
    let vectors: Vec<Option<Vec<f32>>> =
        docs.iter().flat_map(|(_, p)| p.iter().map(|x| Some(x.vector.clone()))).collect();
    if vectors.is_empty() {
        return Vec::new();
    }
    let dims = query.len();
    let (quantization, prefix) = match shape {
        Shape::Quantized(q) => (q, None),
        Shape::Matryoshka => (Quantization::None, Some(dims / 2)),
    };
    let space = (Similarity::Cosine, quantization);
    let graph = Hnsw::build_prefixed(dims, space, GraphParams::default(), prefix, vectors);
    let every = Rerank { oversampling: 1, rescore: true };
    let mut best: BTreeMap<usize, f32> = BTreeMap::new();
    for c in graph.candidates_with(query, owners.len(), |_| true, every) {
        let slot = best.entry(owners[c.doc as usize]).or_insert(c.score);
        *slot = slot.max(c.score);
    }
    let mut scored: Vec<(&[u8], f32)> =
        best.into_iter().map(|(i, s)| (docs[i].0.as_slice(), s)).collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    scored.into_iter().take(LIMIT).map(|(k, s)| (k.to_vec(), s.to_bits())).collect()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::checkers::embed::{Model, WORDS, exact_rescored, expected_passages};

    #[test]
    fn every_shape_gives_the_exact_top_k_of_the_whole_vectors() {
        let m = Model::new(1, 8);
        let texts: Vec<String> = (0..8)
            .map(|i| {
                let words: Vec<&str> =
                    (0..20).map(|j| WORDS[(i * 5 + j * 7) % WORDS.len()]).collect();
                format!("w{i} {}", words[..4 + i].join(" "))
            })
            .collect();
        let docs: Vec<(Vec<u8>, Vec<Passage>)> = texts
            .iter()
            .enumerate()
            .map(|(i, t)| (vec![1, i as u8], expected_passages(&m, Some(t))))
            .collect();
        let query = m.oracle("rio lago").expect("a vector");
        let want = exact_rescored(&query, docs.iter().map(|(k, p)| (k.as_slice(), p.as_slice())));
        assert_eq!(want.len(), LIMIT);
        for (shape, name) in SHAPES {
            assert_eq!(search(shape, &query, &docs), want, "{name}");
        }
        assert!(search(Shape::Matryoshka, &query, &[]).is_empty());
    }
}
