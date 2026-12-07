//! Vector similarity of `$vectorSearch` (FR-005, FR-017): the three similarities of a
//! `vectorSearch` index, the scores `{$meta: "vectorSearchScore"}` gives for them, and the
//! quantizations of the index definition.
//!
//! The scores, measured on the reference search server 1.70.6 with and without `exact`, are `1 / (1 + d²)` for
//! `euclidean`, where `d` is the euclidean distance, `(1 + cos) / 2` for `cosine` (the cosine divided by the root of the norms' product in
//! double precision) and
//! `(1 + dot) / 2` for `dotProduct` (which may pass 1 for vectors longer than 1), as `f32`. A higher
//! score is a nearer vector.
//!
//! The distances come from `teseladb-embed` (026 FR-051), the ones SQL's vector functions compute with too.

use teseladb_embed::distance::cosine;
pub use teseladb_embed::distance::{dot, squared_distance};

pub mod bits;
pub mod rabitq;

/// The similarity of a `vector` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Similarity {
    /// `euclidean`.
    Euclidean,
    /// `cosine`.
    Cosine,
    /// `dotProduct`.
    DotProduct,
}

/// The names of the similarities in index definitions.
pub const SIMILARITIES: &[(Similarity, &str)] = &[
    (Similarity::Euclidean, "euclidean"),
    (Similarity::Cosine, "cosine"),
    (Similarity::DotProduct, "dotProduct"),
];

impl Similarity {
    /// The similarity called `name`.
    pub fn by_name(name: &str) -> Option<Similarity> {
        SIMILARITIES.iter().find(|(_, n)| *n == name).map(|(s, _)| *s)
    }

    /// The name in index definitions.
    pub fn name(self) -> &'static str {
        SIMILARITIES.iter().find(|(s, _)| *s == self).map_or("", |(_, n)| n)
    }

    /// The score of `a` against `b`.
    pub fn score(self, a: &[f32], b: &[f32]) -> f32 {
        match self {
            Similarity::Euclidean => 1.0 / (1.0 + squared_distance(a, b)),
            Similarity::Cosine => (1.0 + cosine(a, b)) / 2.0,
            Similarity::DotProduct => (1.0 + dot(a, b)) / 2.0,
        }
    }
}

/// The quantization of a `vector` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quantization {
    /// `none`: the graph compares full vectors.
    None,
    /// `scalar`: each component as a byte between the field's lowest and highest component.
    Scalar,
    /// `binary`: each component as its sign bit; candidates are scored again on full vectors.
    Binary,
    /// RaBitQ (026 FR-094, [`rabitq`]): one bit per dimension of the rotated vector with its scalars of
    /// correction. No definition names it: a build with the `rabitq` feature gives it to the fields with
    /// `quantization: "binary"` ([`BINARY_BUILDS`]), so that the campaign of 026 T352 compares both.
    Rabitq,
}

/// The quantizations by name; the position is the byte of a segment's vector section.
pub const QUANTIZATIONS: &[(Quantization, &str)] = &[
    (Quantization::None, "none"),
    (Quantization::Scalar, "scalar"),
    (Quantization::Binary, "binary"),
    (Quantization::Rabitq, "rabitq"),
];

/// What a field with `quantization: "binary"` builds: RaBitQ with the `rabitq` feature, the switch the campaign
/// of 026 T352 builds its two servers with, and the sign bits without it.
pub const BINARY_BUILDS: Quantization =
    if cfg!(feature = "rabitq") { Quantization::Rabitq } else { Quantization::Binary };

impl Quantization {
    /// The quantization called `name`.
    pub fn by_name(name: &str) -> Option<Quantization> {
        QUANTIZATIONS.iter().find(|(_, n)| *n == name).map(|(q, _)| *q)
    }

    /// The name in index definitions.
    pub fn name(self) -> &'static str {
        QUANTIZATIONS.iter().find(|(q, _)| *q == self).map_or("", |(_, n)| n)
    }
}

/// A scored candidate: its score and the document number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scored {
    /// The score (higher is nearer).
    pub score: f32,
    /// The document number in its segment.
    pub doc: u32,
}

/// Sorts candidates best first; equal scores keep the lower document number first.
pub fn sort_best_first(c: &mut [Scored]) {
    c.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.doc.cmp(&b.doc)));
}

/// `exact: true`: the `limit` best of `vectors` against `query`, among the documents `keep`
/// accepts (the prefilter).
pub fn exact(
    vectors: &[Option<Vec<f32>>],
    query: &[f32],
    similarity: Similarity,
    limit: usize,
    keep: impl Fn(u32) -> bool,
) -> Vec<Scored> {
    let mut all: Vec<Scored> = vectors
        .iter()
        .enumerate()
        .filter_map(|(doc, v)| {
            let doc = doc as u32;
            let v = v.as_ref().filter(|v| v.len() == query.len() && keep(doc))?;
            Some(Scored { score: similarity.score(v, query), doc })
        })
        .collect();
    sort_best_first(&mut all);
    all.truncate(limit);
    all
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn scores_like_the_reference() {
        let (a, b) = ([1.0, 0.0], [0.0, 1.0]);
        assert_eq!(Similarity::Euclidean.score(&a, &b), 1.0 / 3.0);
        assert_eq!(Similarity::Cosine.score(&a, &b), 0.5);
        assert_eq!(Similarity::Cosine.score(&a, &a), 1.0);
        assert_eq!(Similarity::Cosine.score(&a, &[0.0, 0.0]), 0.5);
        assert_eq!(Similarity::DotProduct.score(&a, &a), 1.0);
        for (s, n) in SIMILARITIES {
            assert_eq!(Similarity::by_name(n), Some(*s));
            assert_eq!(s.name(), *n);
        }
        for (q, n) in QUANTIZATIONS {
            assert_eq!(Quantization::by_name(n), Some(*q));
            assert_eq!(q.name(), *n);
        }
        assert_eq!(Similarity::by_name("manhattan"), None);
        assert_eq!(Quantization::by_name("pq"), None);
    }

    #[test]
    fn exact_search_with_prefilter() {
        let vectors = vec![Some(vec![0.0, 0.0]), None, Some(vec![1.0, 1.0]), Some(vec![3.0])];
        let top = exact(&vectors, &[1.0, 1.0], Similarity::Euclidean, 5, |_| true);
        assert_eq!(top.iter().map(|s| s.doc).collect::<Vec<_>>(), [2, 0]);
        let top = exact(&vectors, &[1.0, 1.0], Similarity::Euclidean, 5, |d| d != 2);
        assert_eq!(top.iter().map(|s| s.doc).collect::<Vec<_>>(), [0]);
        assert_eq!(exact(&vectors, &[1.0, 1.0], Similarity::Euclidean, 1, |_| true).len(), 1);
    }
}
