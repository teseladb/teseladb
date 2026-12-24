//! A set of small integers that are not negative.

use std::fmt;

const BITS: usize = u64::BITS as usize;

/// The set. Two sets with the same members are equal: no word at the end is zero.
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Bitmapset(Vec<u64>);

impl Bitmapset {
    /// The empty set.
    pub fn new() -> Self {
        Bitmapset(Vec::new())
    }

    /// The set of one member.
    pub fn singleton(member: usize) -> Self {
        let mut out = Bitmapset::new();
        out.insert(member);
        out
    }

    fn trimmed(mut self) -> Self {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
        self
    }

    /// Adds a member; whether it was not there.
    pub fn insert(&mut self, member: usize) -> bool {
        let (word, bit) = (member / BITS, 1 << (member % BITS));
        if self.0.len() <= word {
            self.0.resize(word + 1, 0);
        }
        let new = self.0[word] & bit == 0;
        self.0[word] |= bit;
        new
    }

    /// Takes a member out; whether it was there.
    pub fn remove(&mut self, member: usize) -> bool {
        let there = self.contains(member);
        if there {
            self.0[member / BITS] &= !(1 << (member % BITS));
            *self = std::mem::take(self).trimmed();
        }
        there
    }

    /// Whether it has a member.
    pub fn contains(&self, member: usize) -> bool {
        self.0.get(member / BITS).is_some_and(|w| w & (1 << (member % BITS)) != 0)
    }

    /// Whether it has no member.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many members it has.
    pub fn len(&self) -> usize {
        self.0.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// Its members in order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(i, word)| {
            let mut word = *word;
            std::iter::from_fn(move || {
                let bit = word.trailing_zeros() as usize;
                word &= word.wrapping_sub(1);
                (bit < BITS).then_some(i * BITS + bit)
            })
        })
    }

    /// The only member, when there is one and no more.
    pub fn single(&self) -> Option<usize> {
        let mut members = self.iter();
        members.next().filter(|_| members.next().is_none())
    }

    /// The members of either.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let (long, short) =
            if self.0.len() >= other.0.len() { (self, other) } else { (other, self) };
        let mut out = long.clone();
        out.0.iter_mut().zip(&short.0).for_each(|(a, b)| *a |= b);
        out
    }

    /// The members of both.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        Bitmapset(self.0.iter().zip(&other.0).map(|(a, b)| a & b).collect()).trimmed()
    }

    /// The members that `other` does not have.
    #[must_use]
    pub fn difference(&self, other: &Self) -> Self {
        let words =
            self.0.iter().enumerate().map(|(i, a)| a & !other.0.get(i).copied().unwrap_or(0));
        Bitmapset(words.collect()).trimmed()
    }

    /// Whether `other` has every member.
    pub fn is_subset(&self, other: &Self) -> bool {
        self.0.len() <= other.0.len() && self.0.iter().zip(&other.0).all(|(a, b)| a & !b == 0)
    }

    /// Whether they share a member.
    pub fn overlaps(&self, other: &Self) -> bool {
        self.0.iter().zip(&other.0).any(|(a, b)| a & b != 0)
    }
}

impl FromIterator<usize> for Bitmapset {
    fn from_iter<I: IntoIterator<Item = usize>>(members: I) -> Self {
        let mut out = Bitmapset::new();
        members.into_iter().for_each(|m| {
            out.insert(m);
        });
        out
    }
}

impl fmt::Debug for Bitmapset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(members: &[usize]) -> Bitmapset {
        members.iter().copied().collect()
    }

    #[test]
    fn the_operations_are_those_of_sets() {
        let (a, b) = (set(&[1, 5, 130]), set(&[5, 64]));
        assert_eq!(a.union(&b), set(&[1, 5, 64, 130]));
        assert_eq!(b.union(&a), a.union(&b));
        assert_eq!(a.intersect(&b), set(&[5]));
        assert_eq!(a.difference(&b), set(&[1, 130]));
        assert!(
            set(&[5]).is_subset(&a)
                && !a.is_subset(&b)
                && a.overlaps(&b)
                && !set(&[2]).overlaps(&b)
        );
        assert_eq!(a.iter().collect::<Vec<_>>(), [1, 5, 130]);
        assert_eq!((a.len(), a.single(), set(&[70]).single()), (3, None, Some(70)));
    }

    #[test]
    fn taking_the_last_member_out_leaves_the_empty_set() {
        let mut a = set(&[200]);
        assert!(a.remove(200) && !a.remove(200));
        assert_eq!(a, Bitmapset::new());
        assert!(a.is_empty());
    }
}
