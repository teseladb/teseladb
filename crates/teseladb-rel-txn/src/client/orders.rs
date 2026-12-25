//! The orders of the writes of a transaction and its savepoints (033 FR-009, FR-010, `spec/tla/Savepoints.tla`). Every
//! batch of writes has its own order and none is given twice, also after going back: what was undone is told apart from
//! what came later by its number.

use teseladb_range::rows::{Undone, is_undone};

/// Where a transaction is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Orders {
    /// The order of the next batch.
    next: u32,
    /// The first order that is not its own.
    end: u32,
    /// The command in course sees what is below this.
    seen: u32,
    /// What was undone, joined and ascending.
    undone: Undone,
    /// The order each open savepoint began at.
    savepoints: Vec<u32>,
}

impl Default for Orders {
    fn default() -> Orders {
        Orders { next: 1, end: u32::MAX, seen: 1, undone: Undone::new(), savepoints: Vec::new() }
    }
}

/// The orders of a transaction ran out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exhausted;

impl Orders {
    /// Those of who reads what another transaction wrote below an order, without what it undid.
    pub fn up_to(order: u32, undone: Undone) -> Orders {
        Orders { next: order, seen: order, undone, ..Orders::default() }
    }

    /// Those of who writes for another transaction from an order until another one.
    pub fn between((next, end): (u32, u32), undone: Undone) -> Orders {
        Orders { next, end, seen: next, undone, savepoints: Vec::new() }
    }

    /// The command in course sees what the transaction wrote below this order.
    pub fn seen(&self) -> u32 {
        self.seen
    }

    /// What was undone.
    pub fn undone(&self) -> &Undone {
        &self.undone
    }

    /// The order of a new batch.
    ///
    /// # Errors
    ///
    /// There are no more orders.
    pub fn take(&mut self) -> Result<u32, Exhausted> {
        let order = self.next;
        if order >= self.end {
            return Err(Exhausted);
        }
        self.next = order + 1;
        Ok(order)
    }

    /// Goes on to the next command, which sees what was written so far.
    pub fn advance(&mut self) {
        self.seen = self.next;
    }

    /// Opens a savepoint: what is written from now on is undone with it.
    pub fn open(&mut self) {
        self.savepoints.push(self.next);
    }

    /// Joins the last savepoint to the one that holds it.
    pub fn release(&mut self) {
        self.savepoints.pop();
    }

    /// Undoes the last savepoint and gives the orders that go, `None` when it wrote nothing.
    pub fn undo(&mut self) -> Option<(u32, u32)> {
        let from = self.savepoints.pop()?;
        self.undo_from(from)
    }

    /// Undoes what was written with an order and after it.
    pub fn undo_from(&mut self, from: u32) -> Option<(u32, u32)> {
        if from >= self.next {
            return None;
        }
        let span = (from, self.next);
        // The intervals undone before inside this one are part of it.
        self.undone.retain(|(start, _)| *start < from);
        match self.undone.last_mut() {
            Some(last) if last.1 >= from => last.1 = span.1,
            _ => self.undone.push(span),
        }
        Some(span)
    }

    /// Undoes what was done with one order, whatever came after.
    pub fn strike(&mut self, order: u32) {
        let at = self.undone.partition_point(|(start, _)| *start < order);
        self.undone.insert(at, (order, order + 1));
        let mut joined = Undone::with_capacity(self.undone.len());
        for (start, end) in std::mem::take(&mut self.undone) {
            match joined.last_mut() {
                Some(last) if last.1 >= start => last.1 = last.1.max(end),
                _ => joined.push((start, end)),
            }
        }
        self.undone = joined;
    }

    /// The order of the last batch.
    pub fn last(&self) -> u32 {
        self.next - 1
    }

    /// How many savepoints are open.
    pub fn depth(&self) -> usize {
        self.savepoints.len()
    }

    /// The orders at which something may still read what was there: the savepoints, the command in course and the
    /// snapshots open.
    pub fn keep(&self, snapshots: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let own = self.savepoints.iter().copied().chain([self.seen]);
        let mut keep: Vec<u32> = own.chain(snapshots).collect();
        keep.sort_unstable();
        keep.dedup();
        keep
    }

    /// Whether what was written with an order is still there.
    pub fn stands(&self, order: u32) -> bool {
        !is_undone(&self.undone, order)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_order_goes_on_its_own() {
        let mut o = Orders::default();
        (1..=5).for_each(|n| assert_eq!(o.take(), Ok(n)));
        [4, 2, 2].into_iter().for_each(|n| o.strike(n));
        assert_eq!((o.undone(), o.last()), (&vec![(2, 3), (4, 5)], 5));
        o.strike(3);
        assert_eq!(o.undone(), &[(2, 5)]);
        assert!(o.stands(1) && !o.stands(3) && o.stands(5));
    }

    #[test]
    fn going_back_never_gives_an_order_twice() {
        let mut o = Orders::default();
        let first = o.take().unwrap();
        o.open();
        let second = o.take().unwrap();
        o.open();
        let third = o.take().unwrap();
        assert_eq!((first, second, third, o.depth()), (1, 2, 3, 2));
        assert_eq!(o.undo(), Some((3, 4)));
        assert!(o.stands(second) && !o.stands(third));
        o.open();
        let fourth = o.take().unwrap();
        o.release();
        assert!(o.stands(fourth));
        // The outer one takes what the inner ones undid and what they joined to it.
        assert_eq!(o.undo(), Some((second, 5)));
        assert_eq!(*o.undone(), [(second, 5)]);
        assert!(o.stands(first) && !o.stands(fourth));
        let last = o.take().unwrap();
        assert!(o.stands(last));
        assert_eq!(o.undo(), None);
    }

    #[test]
    fn a_savepoint_without_writes_undoes_nothing_and_neighbours_join() {
        let mut o = Orders::default();
        o.open();
        assert_eq!(o.undo(), None);
        for _ in 0..3 {
            o.open();
            o.take().unwrap();
            o.undo();
        }
        assert_eq!(*o.undone(), [(1, 4)]);
    }

    #[test]
    fn a_command_sees_those_before_it() {
        let mut o = Orders::default();
        let first = o.take().unwrap();
        assert!(first >= o.seen());
        o.advance();
        assert!(first < o.seen() && o.take().unwrap() >= o.seen());
        o.open();
        assert_eq!(o.keep([7, 2]), [2, 3, 7]);
    }

    #[test]
    fn the_orders_end() {
        let mut o = Orders { next: u32::MAX, ..Orders::default() };
        assert_eq!(o.take(), Err(Exhausted));
    }
}
