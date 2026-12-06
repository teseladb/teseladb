// Origin: 75cf34a4ecae6d4f729d32d3ba1a20e19c053eb863e7b170d83380acbbc5e1f6
// Origin: b47728faa27ad057847734c73689fba1925174d80f575cb05fb45ace88212b6b
//! The helpers of the original's optimizer and graph utilities that the fusions of a Reshape and of a Gather read
//! and the encoder fusions do not (026 FR-126): shapes compared dimension by dimension. The others they share are in
//! [`crate::optimize::extended::utils`].

use crate::optimize::graph_edit::Editor;
use crate::tensor::Dim;

/// The dimensions of a value, when its shape is known.
pub(super) fn dims(graph: &Editor, value: Option<u32>) -> Option<&[Dim]> {
    Some(graph.value(value?)?.ty.as_ref()?.shape.as_ref()?.dims())
}

/// The number of elements of a value, when every dimension of its shape is known, as the original's
/// `TensorShape::Size` that is not -1.
pub(super) fn known_size(graph: &Editor, value: Option<u32>) -> Option<usize> {
    dims(graph, value)?.iter().try_fold(1usize, |acc, d| match d {
        Dim::Value(v) => acc.checked_mul(*v),
        _ => None,
    })
}

/// Whether a value has `rank` dimensions, all of a known size, as the original's `IsShapeKnownOnAllDims`.
pub(super) fn is_shape_known_on_all_dims(graph: &Editor, value: Option<u32>, rank: usize) -> bool {
    dims(graph, value)
        .is_some_and(|d| d.len() == rank && d.iter().all(|x| matches!(x, Dim::Value(_))))
}

/// Whether two shapes have the same rank, at least one dimension and the same known size on each, as the original's
/// `CompareShape`.
pub(super) fn compare_shape(a: &[Dim], b: &[Dim]) -> bool {
    !a.is_empty()
        && a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| matches!((x, y), (Dim::Value(p), Dim::Value(q)) if p == q))
}

/// Whether two dimensions are the same known size or the same name.
pub(super) fn same_dim(a: &Dim, b: &Dim) -> bool {
    match (a, b) {
        (Dim::Value(p), Dim::Value(q)) => p == q,
        (Dim::Param(p), Dim::Param(q)) => p == q,
        _ => false,
    }
}
