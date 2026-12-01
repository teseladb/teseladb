//! The ways of walking an iterator that the plan takes from no library (025 FR-004).
//!
//! They carry the names the code that came knew them by, so that it reads as it did: a trait every iterator has.

use std::fmt::{Display, Write};

/// What the plan asks of an iterator beyond what the standard library gives.
pub trait Itertools: Iterator {
    /// The items as text, one after another with a separator between them.
    fn join(&mut self, separator: &str) -> String
    where
        Self::Item: Display,
    {
        let mut text = String::new();
        if let Some(first) = self.next() {
            // Writing to a string cannot fail.
            let _ = write!(text, "{first}");
            for item in self {
                text.push_str(separator);
                let _ = write!(text, "{item}");
            }
        }
        text
    }

    /// Every way of taking one item from each of the lists the iterator gives, in the order of the lists, the last
    /// list turning fastest. No list at all has one way, which takes nothing; an empty list among them has none.
    fn multi_cartesian_product<T: Clone>(self) -> std::vec::IntoIter<Vec<T>>
    where
        Self: Sized,
        Self::Item: IntoIterator<Item = T>,
    {
        let mut ways = vec![Vec::new()];
        for list in self {
            let list: Vec<T> = list.into_iter().collect();
            ways = ways
                .into_iter()
                .flat_map(|way| {
                    list.iter().map(move |item| {
                        let mut longer = way.clone();
                        longer.push(item.clone());
                        longer
                    })
                })
                .collect();
        }
        ways.into_iter()
    }
}

impl<I: Iterator> Itertools for I {}

/// Several iterators walked together, with their items in one tuple for each step: as long as the shortest.
macro_rules! izip {
    ($first:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first)
    };
    ($first:expr, $second:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first).zip($second)
    };
    ($first:expr, $second:expr, $third:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first)
            .zip($second)
            .zip($third)
            .map(|((a, b), c)| (a, b, c))
    };
    ($first:expr, $second:expr, $third:expr, $fourth:expr $(,)?) => {
        ::std::iter::IntoIterator::into_iter($first)
            .zip($second)
            .zip($third)
            .zip($fourth)
            .map(|(((a, b), c), d)| (a, b, c, d))
    };
}
pub(crate) use izip;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::Itertools;

    #[test]
    fn items_are_joined_with_a_separator_between_them() {
        assert_eq!([1, 2, 3].iter().join(", "), "1, 2, 3");
        assert_eq!(["only"].iter().join(", "), "only");
        assert_eq!(std::iter::empty::<u8>().join(", "), "");
        assert_eq!(["a", "b"].iter().map(|text| text.to_uppercase()).join(""), "AB");
    }

    #[test]
    fn one_item_of_each_list_is_taken_every_way_and_the_last_list_turns_fastest() {
        let ways: Vec<Vec<u8>> =
            vec![vec![1, 2], vec![3], vec![4, 5]].into_iter().multi_cartesian_product().collect();
        assert_eq!(ways, [[1, 3, 4], [1, 3, 5], [2, 3, 4], [2, 3, 5]]);
        let none: Vec<Vec<u8>> =
            vec![vec![1, 2], vec![]].into_iter().multi_cartesian_product().collect();
        assert!(none.is_empty(), "an empty list leaves no way");
        let nothing: Vec<Vec<u8>> =
            Vec::<Vec<u8>>::new().into_iter().multi_cartesian_product().collect();
        assert_eq!(nothing, [Vec::<u8>::new()], "no list has the one way that takes nothing");
    }

    #[test]
    fn several_iterators_are_walked_together_as_far_as_the_shortest() {
        assert_eq!(izip!([1, 2, 3]).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(izip!([1, 2, 3], ["a", "b"]).collect::<Vec<_>>(), [(1, "a"), (2, "b")]);
        assert_eq!(
            izip!([1, 2], ["a", "b"], [true, false]).collect::<Vec<_>>(),
            [(1, "a", true), (2, "b", false)]
        );
        assert_eq!(izip!([1], ["a"], [true], [0.5]).collect::<Vec<_>>(), [(1, "a", true, 0.5)]);
    }
}
