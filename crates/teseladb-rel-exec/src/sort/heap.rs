//! A heap with the first of its entries at hand. Translated from common/binaryheap.c of the reference (see NOTICE); the
//! entries that are equal come out in the same order as there.

use std::cmp::Ordering;

use teseladb_rel_core::SqlResult;

/// Entries of which the first in an order is known. The order is given in each call, since it may need the session.
#[derive(Debug, Default)]
pub(crate) struct Heap<T> {
    entries: Vec<T>,
}

impl<T> Heap<T> {
    /// A heap of some entries.
    pub fn new(
        entries: Vec<T>,
        order: &mut impl FnMut(&T, &T) -> SqlResult<Ordering>,
    ) -> SqlResult<Heap<T>> {
        let mut heap = Heap { entries };
        for at in (0..heap.entries.len() / 2).rev() {
            heap.sift_down(at, order)?;
        }
        Ok(heap)
    }

    pub fn first(&self) -> Option<&T> {
        self.entries.first()
    }

    pub fn first_mut(&mut self) -> Option<&mut T> {
        self.entries.first_mut()
    }

    /// Adds an entry.
    pub fn push(
        &mut self,
        entry: T,
        order: &mut impl FnMut(&T, &T) -> SqlResult<Ordering>,
    ) -> SqlResult<()> {
        let mut at = self.entries.len();
        self.entries.push(entry);
        while at > 0 {
            let parent = (at - 1) / 2;
            if order(&self.entries[at], &self.entries[parent])?.is_ge() {
                break;
            }
            self.entries.swap(at, parent);
            at = parent;
        }
        Ok(())
    }

    /// Puts the first one, which changed, in its place.
    pub fn moved_first(
        &mut self,
        order: &mut impl FnMut(&T, &T) -> SqlResult<Ordering>,
    ) -> SqlResult<()> {
        if self.entries.len() > 1 { self.sift_down(0, order) } else { Ok(()) }
    }

    /// Takes the first one out.
    pub fn pop(
        &mut self,
        order: &mut impl FnMut(&T, &T) -> SqlResult<Ordering>,
    ) -> SqlResult<Option<T>> {
        if self.entries.is_empty() {
            return Ok(None);
        }
        let first = self.entries.swap_remove(0);
        self.moved_first(order)?;
        Ok(Some(first))
    }

    fn sift_down(
        &mut self,
        mut at: usize,
        order: &mut impl FnMut(&T, &T) -> SqlResult<Ordering>,
    ) -> SqlResult<()> {
        loop {
            let (left, right) = (2 * at + 1, 2 * at + 2);
            let mut child = left;
            if right < self.entries.len()
                && order(&self.entries[right], &self.entries[left])?.is_lt()
            {
                child = right;
            }
            if left >= self.entries.len() || order(&self.entries[at], &self.entries[child])?.is_le()
            {
                return Ok(());
            }
            self.entries.swap(at, child);
            at = child;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_entries_come_out_in_order() {
        let mut order = |a: &i32, b: &i32| Ok(a.cmp(b));
        let mut heap = Heap::new(vec![5, 1, 4, 1, 9, 2, 6], &mut order).unwrap();
        assert_eq!(heap.first(), Some(&1));
        *heap.first_mut().unwrap() = 7;
        heap.moved_first(&mut order).unwrap();
        heap.push(3, &mut order).unwrap();
        let mut out = Vec::new();
        while let Some(n) = heap.pop(&mut order).unwrap() {
            out.push(n);
        }
        assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 9]);
    }
}
