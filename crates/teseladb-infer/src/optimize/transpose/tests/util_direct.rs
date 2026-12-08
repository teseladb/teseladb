//! Direct cases of the transpose optimizer's helpers of permutations, axes and shapes (026 T374): the values its
//! handlers never pass them after the inference of shapes checked the graph.

use crate::optimize::transpose::util::{
    channel_first_to_last_perm, channel_last_to_first_perm, is_valid_perm,
    normalize_and_validate_axes, normalize_and_validate_axis, squeeze_shape, unsqueeze_axis,
};

#[test]
fn permutations_are_valid_only_over_their_rank_once_each() {
    assert!(is_valid_perm(&[1, 0, 2]));
    for perm in [&[][..], &[-1, 0], &[0, 2], &[0, 0]] {
        assert!(!is_valid_perm(perm), "{perm:?}");
    }
}

#[test]
fn axes_are_normalized_and_checked_against_the_rank() {
    for (axis, rank, ok, normalized) in
        [(-1, 2, true, 1), (-3, 2, false, -1), (2, 2, false, 2), (0, 2, true, 0)]
    {
        let mut a = axis;
        assert_eq!(normalize_and_validate_axis(&mut a, rank), ok, "{axis} {rank}");
        assert_eq!(a, normalized, "{axis} {rank}");
    }
    for (axes, ok) in [(&[-1, 0][..], true), (&[-3], false), (&[2], false), (&[0, -2], false)] {
        let mut a = axes.to_vec();
        assert_eq!(normalize_and_validate_axes(&mut a, 2), ok, "{axes:?}");
    }
}

#[test]
fn channel_permutations_of_each_rank() {
    assert!(channel_last_to_first_perm(1).is_empty());
    assert_eq!(channel_last_to_first_perm(4), [0, 3, 1, 2]);
    assert_eq!(channel_first_to_last_perm(4), [0, 2, 3, 1]);
}

#[test]
fn squeezed_shapes_with_and_without_axes() {
    assert_eq!(squeeze_shape(&[1, 2, 1], &[]), [2]);
    assert_eq!(squeeze_shape(&[1, 2, 1], &[-1]), [1, 2]);
    assert_eq!(squeeze_shape(&[2, 1, 3], &[1, 1]), [2, 3]);
}

#[test]
fn unsqueezed_axes_move_past_the_added_ones_before_them() {
    assert_eq!(unsqueeze_axis(&[3, 0], 1), 2);
    assert_eq!(unsqueeze_axis(&[2], 0), 0);
}
