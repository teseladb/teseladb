// Origin: 02f81d82bde51a3d01f7f6023e989cbe7c495db54e34acf6db2ea52fe9a3a2cb
//! The helpers of the original's transpose optimizer for permutations, axes and the reading of constant inputs.

use super::api::Api;
use crate::onnx::normalize_domain;

/// Whether a domain is the standard one.
#[must_use]
pub fn is_onnx_domain(domain: &str) -> bool {
    normalize_domain(domain) == normalize_domain("")
}

/// Whether a shape is a scalar or a tensor of one element and rank 1.
#[must_use]
pub fn is_scalar_or_1_element_1d(shape: &[i64]) -> bool {
    shape.is_empty() || (shape.len() == 1 && shape[0] == 1)
}

pub(super) fn to_usize(i: i64) -> usize {
    usize::try_from(i).unwrap_or(usize::MAX)
}

pub(super) fn to_i64(i: usize) -> i64 {
    i64::try_from(i).unwrap_or(i64::MAX)
}

/// Whether `perm` is a permutation of `0..perm.len()` of rank at least 1.
#[must_use]
pub fn is_valid_perm(perm: &[i64]) -> bool {
    let rank = perm.len();
    if rank == 0 {
        return false;
    }
    let mut used = vec![false; rank];
    for &x in perm {
        let Ok(i) = usize::try_from(x) else { return false };
        if i >= rank || used[i] {
            return false;
        }
        used[i] = true;
    }
    true
}

/// The `perm` of a node when it has one that is a valid permutation and the node reads an input: a malformed
/// transpose of no input moves nothing.
#[must_use]
pub fn perm_attr_if_valid(api: &Api<'_, '_, '_>, node: usize) -> Option<Vec<i64>> {
    api.input(node, 0).and(api.attr_ints(node, "perm")).filter(|p| is_valid_perm(p))
}

/// Adds `rank` to a negative axis; whether it is then within `[0, rank)`.
pub fn normalize_and_validate_axis(axis: &mut i64, rank: usize) -> bool {
    let rank = to_i64(rank);
    if *axis < 0 {
        *axis += rank;
    }
    *axis >= 0 && *axis < rank
}

/// Adds `rank` to negative axes; whether they are then unique and within `[0, rank)`.
pub fn normalize_and_validate_axes(axes: &mut [i64], rank: usize) -> bool {
    let rank_i = to_i64(rank);
    let mut used = vec![false; rank];
    for a in axes.iter_mut() {
        if *a < 0 {
            *a += rank_i;
        }
        if *a < 0 || *a >= rank_i || used[to_usize(*a)] {
            return false;
        }
        used[to_usize(*a)] = true;
    }
    true
}

/// The 64-bit integers of the constant input `index` of a node; `None` for a constant of another element type.
#[must_use]
pub fn read_int64s_from_input(
    api: &Api<'_, '_, '_>,
    node: usize,
    index: usize,
) -> Option<Vec<i64>> {
    let input = api.inputs(node).get(index).copied().flatten()?;
    api.get_constant(Some(input))?.data_i64()
}

/// The integers of attribute `attr` before opset `opset_with_input` of the node's domain, and of the constant input
/// `index` from it.
#[must_use]
pub fn read_from_attr_or_input(
    api: &Api<'_, '_, '_>,
    node: usize,
    attr: &str,
    index: usize,
    opset_with_input: i64,
) -> Option<Vec<i64>> {
    let opset = api.opset(api.domain(node))?;
    if opset < opset_with_input {
        api.attr_ints(node, attr)
    } else {
        read_int64s_from_input(api, node, index)
    }
}

/// The inverse of a permutation.
#[must_use]
pub fn invert_perm(perm: &[i64]) -> Vec<i64> {
    let mut inv = vec![0; perm.len()];
    for (i, &p) in perm.iter().enumerate() {
        inv[to_usize(p)] = to_i64(i);
    }
    inv
}

/// `perm2` applied after `perm1`.
#[must_use]
pub fn compose_perm(perm1: &[i64], perm2: &[i64]) -> Vec<i64> {
    perm2.iter().map(|&p| perm1[to_usize(p)]).collect()
}

/// Whether `perm[i] == i` everywhere.
#[must_use]
pub fn is_identity_perm(perm: &[i64]) -> bool {
    perm.iter().enumerate().all(|(i, &p)| p == to_i64(i))
}

/// The permutation from channel last to channel first of a rank; empty below rank 2.
#[must_use]
pub fn channel_last_to_first_perm(rank: usize) -> Vec<i64> {
    if rank < 2 {
        return Vec::new();
    }
    let mut p = vec![0; rank];
    p[1] = to_i64(rank - 1);
    for (i, x) in p.iter_mut().enumerate().skip(2) {
        *x = to_i64(i - 1);
    }
    p
}

/// The permutation from channel first to channel last of a rank.
#[must_use]
pub fn channel_first_to_last_perm(rank: usize) -> Vec<i64> {
    invert_perm(&channel_last_to_first_perm(rank))
}

/// `shape` with dimensions of 1 at `axes`, positive and unique.
#[must_use]
pub fn unsqueeze_shape(shape: &[i64], axes: &[i64]) -> Vec<i64> {
    let new_rank = shape.len() + axes.len();
    let mut new_shape = vec![0; new_rank];
    for &a in axes {
        new_shape[to_usize(a)] = 1;
    }
    let mut j = 0;
    for d in &mut new_shape {
        if *d != 1 {
            *d = shape[j];
            j += 1;
        }
    }
    new_shape
}

/// `shape` without the dimensions of 1 at `axes`, or without every dimension of 1 when `axes` is empty.
#[must_use]
pub fn squeeze_shape(shape: &[i64], axes: &[i64]) -> Vec<i64> {
    let rank = to_i64(shape.len());
    let mut pos: Vec<i64> = axes.iter().map(|&a| if a < 0 { a + rank } else { a }).collect();
    pos.sort_unstable();
    pos.dedup();
    let mut new_shape = Vec::new();
    let mut j = 0;
    for (i, &d) in shape.iter().enumerate() {
        if pos.is_empty() && d == 1 {
            continue;
        }
        if j < pos.len() && to_i64(i) == pos[j] {
            j += 1;
            continue;
        }
        new_shape.push(d);
    }
    new_shape
}

/// The permutation of the unsqueezed tensor: the added dimensions stay, the others move as `perm` moves them.
#[must_use]
pub fn unsqueeze_perm(axes: &[i64], perm: &[i64]) -> Vec<i64> {
    let new_rank = perm.len() + axes.len();
    let mut added = vec![false; new_rank];
    for &a in axes {
        added[to_usize(a)] = true;
    }
    let axes_map: Vec<i64> = (0..new_rank).filter(|&i| !added[i]).map(to_i64).collect();
    let mut j = 0;
    (0..new_rank)
        .map(|i| {
            if added[i] {
                to_i64(i)
            } else {
                let axis = axes_map[to_usize(perm[j])];
                j += 1;
                axis
            }
        })
        .collect()
}

/// The permutation of the squeezed tensor: the dimensions left, in the order of `perm`.
#[must_use]
pub fn squeeze_perm(axes: &[i64], perm: &[i64]) -> Vec<i64> {
    let mut removed = vec![false; perm.len()];
    for &a in axes {
        removed[to_usize(a)] = true;
    }
    let mut axes_map = vec![0; perm.len()];
    let mut j = 0;
    for (i, m) in axes_map.iter_mut().enumerate() {
        if !removed[i] {
            *m = j;
            j += 1;
        }
    }
    perm.iter().filter(|&&p| !removed[to_usize(p)]).map(|&p| axes_map[to_usize(p)]).collect()
}

/// The axes of an input transposed by `perm` that `axes` become.
#[must_use]
pub fn axes_for_transposed_input(axes: &[i64], perm: &[i64]) -> Vec<i64> {
    axes.iter().map(|&a| perm[to_usize(a)]).collect()
}

/// [`axes_for_transposed_input`], sorted.
#[must_use]
pub fn sorted_axes_for_transposed_input(axes: &[i64], perm: &[i64]) -> Vec<i64> {
    let mut include = vec![false; perm.len()];
    for &a in axes {
        include[to_usize(perm[to_usize(a)])] = true;
    }
    (0..perm.len()).filter(|&a| include[a]).map(to_i64).collect()
}

/// The axis of the unsqueezed tensor that axis `axis` becomes.
#[must_use]
pub fn unsqueeze_axis(positive_unsqueeze_axes: &[i64], axis: i64) -> i64 {
    let mut sorted = positive_unsqueeze_axes.to_vec();
    sorted.sort_unstable();
    let mut new_axis = axis;
    for a in sorted {
        if a <= new_axis {
            new_axis += 1;
        }
    }
    new_axis
}
