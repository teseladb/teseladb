//! Translated from lib/knapsack.c of the reference (see NOTICE): which of some items to take so that they are as many as can
//! be without going over a weight.

use teseladb_rel_nodes::Bitmapset;

/// `DiscreteKnapsack`, when all the items are worth the same.
pub fn fill(capacity: usize, weights: &[usize]) -> Bitmapset {
    // The items taken for each weight; the last of two ways as good is the one that is kept.
    let mut taken = vec![Bitmapset::new(); capacity + 1];
    for (i, weight) in weights.iter().enumerate() {
        for at in (*weight..=capacity).rev() {
            let without = at - weight;
            if taken[at].len() <= taken[without].len() + 1 {
                let mut with = taken[without].clone();
                with.insert(i);
                taken[at] = with;
            }
        }
    }
    taken.pop().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_many_as_fit_are_taken() {
        let of = |items: &[usize]| items.iter().copied().collect::<Bitmapset>();
        assert_eq!(fill(10, &[9, 4, 5]), of(&[1, 2]));
        assert_eq!(fill(3, &[4]), of(&[]));
        assert_eq!(fill(5, &[5, 5]), of(&[1]));
    }

    #[test]
    fn what_weighs_nothing_is_taken_too() {
        assert_eq!(fill(0, &[0, 1]).iter().collect::<Vec<_>>(), [0]);
    }
}
