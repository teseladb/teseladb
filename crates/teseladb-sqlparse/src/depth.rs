//! The depth of nesting the analyser accepts, the height of the tree it gives, and the stack both take.
//!
//! The analyser descends one level for each thing a statement nests: a parenthesis, a subquery, a function call, a
//! type inside a type. It counts the levels and refuses a statement that passes [`MAX_DEPTH`] with
//! [`ParserError::RecursionLimitExceeded`], so the stack it uses is bounded: at most [`STACK_PER_LEVEL`] bytes
//! for each level.
//!
//! A statement also makes a tree deeper without nesting anything: `1 + 1 + 1` is read in a loop, and each operator
//! puts what was read so far under one more node. The analyser takes no stack for such a chain, but whoever walks
//! the tree afterwards does, to show it, copy it, compare it or drop it. So the analyser also counts the height of
//! what it builds, a level for each level of nesting and one for each link of a chain, and refuses with the same
//! error a statement whose tree would pass [`MAX_HEIGHT`]. Who runs the analyser gives it a stack of
//! [`STACK_BYTES`], and no statement overflows it, neither while it is read nor when its tree is walked.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;

use crate::parser::ParserError;

/// The levels of nesting a statement may have.
pub const MAX_DEPTH: usize = 128;

/// The stack one level takes at most. The deepest frames are those of a subquery in `FROM`: 22.9 KiB a level
/// measured in the development profile and 20.4 KiB in the release one, on a 64-bit machine. The rest is margin.
pub const STACK_PER_LEVEL: usize = 40 * 1024;

/// The stack of an analysis before its first level.
const STACK_BASE: usize = 128 * 1024;

/// The levels the tree of a statement may have: those of nesting and one for each link of a chain. A chain of a
/// thousand terms fits, with the levels a statement has above it.
pub const MAX_HEIGHT: usize = 1_024;

/// A run of more operands than these, joined by the same `AND` or by the same `OR`, is kept as a balanced tree:
/// its height grows with the logarithm of its length. A shorter run keeps one level for each operand.
pub const BALANCED_FROM: usize = 32;

/// The stack one link of a chain takes at most in whoever walks the tree. The widest frames are those of copying
/// a chain of set operations: 1.5 KiB a link measured in the development profile. The rest is margin.
pub const STACK_PER_LINK: usize = 2 * 1024;

/// The stack an analysis may take, whatever the statement: the levels of nesting it may have, and the links that
/// fit in the height left over them.
pub const STACK_BYTES: usize =
    STACK_BASE + MAX_DEPTH * STACK_PER_LEVEL + (MAX_HEIGHT - MAX_DEPTH) * STACK_PER_LINK;

/// The levels left to an analysis, and the height of what it builds. A level is taken with
/// [`RecursionCounter::try_decrease`] and given back when its guard is dropped.
pub(crate) struct RecursionCounter {
    /// The levels the analysis may nest.
    limit: usize,
    remaining_depth: Rc<Cell<usize>>,
    /// The height of what the level in course has built so far: the tallest of what it nested, plus its links.
    height: Rc<Cell<usize>>,
}

impl RecursionCounter {
    /// A counter with `limit` levels, or with [`MAX_DEPTH`] when `limit` is larger: no caller raises the limit.
    pub(crate) fn new(limit: usize) -> Self {
        let limit = limit.min(MAX_DEPTH);
        Self { limit, remaining_depth: Rc::new(Cell::new(limit)), height: Rc::new(Cell::new(0)) }
    }

    /// Takes one level, or says that there is none left.
    pub(crate) fn try_decrease(&self) -> Result<DepthGuard, ParserError> {
        let remaining = self.remaining_depth.get();
        if remaining == 0 {
            return Err(ParserError::RecursionLimitExceeded);
        }
        self.remaining_depth.set(remaining - 1);
        Ok(DepthGuard {
            remaining_depth: Rc::clone(&self.remaining_depth),
            height: Rc::clone(&self.height),
            // The level starts with nothing built; what its parent had built waits in the guard.
            beside: self.height.replace(0),
        })
    }

    /// Counts `links` more levels over what the level in course has built: a loop put it under that many nodes.
    /// Says that the tree would be too tall when, with one level for each level of nesting still open, it would
    /// pass [`MAX_HEIGHT`].
    ///
    /// Each open level adds one when it closes, so a tree that fits here fits when the statement ends: the
    /// height of a whole statement never passes the limit.
    pub(crate) fn link(&self, links: usize) -> Result<(), ParserError> {
        let height = self.height.get().saturating_add(links);
        let open = self.limit - self.remaining_depth.get().min(self.limit);
        if height.saturating_add(open) > MAX_HEIGHT {
            return Err(ParserError::RecursionLimitExceeded);
        }
        self.height.set(height);
        Ok(())
    }

    /// The levels of a run of `operands` joined by the same associative operator, as [`balanced`] builds it.
    pub(crate) fn levels_of_a_run(operands: usize) -> usize {
        if operands <= BALANCED_FROM {
            return operands.saturating_sub(1);
        }
        // The smallest number of halvings that leaves one operand.
        (usize::BITS - (operands - 1).leading_zeros()) as usize
    }
}

/// A level taken, which goes back to its counter when this is dropped.
pub(crate) struct DepthGuard {
    remaining_depth: Rc<Cell<usize>>,
    height: Rc<Cell<usize>>,
    /// What the level above had built when this one was taken.
    beside: usize,
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        self.remaining_depth.set(self.remaining_depth.get().saturating_add(1));
        // What this level built is one node of the level above: as tall as it, and one more.
        let built = self.height.get().saturating_add(1);
        self.height.set(built.max(self.beside));
    }
}

/// The operands of a run joined two by two, in their order, by `join`. A run of up to [`BALANCED_FROM`] operands
/// is joined from the left, as the analyser always did; a longer one is joined in rounds, each pair of
/// neighbours first, so that the tree has as few levels as its length allows.
pub(crate) fn balanced<T>(mut operands: Vec<T>, mut join: impl FnMut(T, T) -> T) -> Option<T> {
    if operands.len() <= BALANCED_FROM {
        let mut rest = operands.into_iter();
        let first = rest.next()?;
        return Some(rest.fold(first, join));
    }
    while operands.len() > 1 {
        let mut round = Vec::with_capacity(operands.len().div_ceil(2));
        let mut rest = operands.into_iter();
        while let Some(one) = rest.next() {
            round.push(match rest.next() {
                Some(other) => join(one, other),
                None => one,
            });
        }
        operands = round;
    }
    operands.pop()
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_level_goes_back_when_its_guard_is_dropped() {
        let counter = RecursionCounter::new(1);
        let guard = counter.try_decrease().map_err(|_| "a level was left");
        assert!(guard.is_ok());
        assert!(counter.try_decrease().is_err(), "the only level is taken");
        drop(guard);
        assert!(counter.try_decrease().is_ok());
    }

    #[test]
    fn a_limit_above_the_maximum_is_the_maximum() {
        let counter = RecursionCounter::new(usize::MAX);
        let guards: Vec<_> = (0..MAX_DEPTH).map(|_| counter.try_decrease()).collect();
        assert!(guards.iter().all(Result::is_ok));
        assert!(counter.try_decrease().is_err());
    }

    #[test]
    fn the_height_of_a_level_is_its_tallest_part_and_its_links_and_one_for_itself() {
        let counter = RecursionCounter::new(MAX_DEPTH);
        let outer = counter.try_decrease().map_err(|_| "a level was left");
        {
            let _left = counter.try_decrease().map_err(|_| "a level was left");
            assert!(counter.link(5).is_ok());
        }
        assert_eq!(counter.height.get(), 6, "five links and the level");
        {
            let _right = counter.try_decrease().map_err(|_| "a level was left");
            assert!(counter.link(2).is_ok());
        }
        assert_eq!(counter.height.get(), 6, "the shorter part beside the taller one adds nothing");
        assert!(counter.link(1).is_ok());
        assert_eq!(counter.height.get(), 7, "a link over both");
        drop(outer);
        assert_eq!(counter.height.get(), 8);
    }

    #[test]
    fn a_link_past_the_height_is_refused_counting_the_levels_still_open() {
        let counter = RecursionCounter::new(MAX_DEPTH);
        let _one = counter.try_decrease().map_err(|_| "a level was left");
        let _other = counter.try_decrease().map_err(|_| "a level was left");
        assert!(counter.link(MAX_HEIGHT - 2).is_ok(), "two levels are open");
        assert!(counter.link(1).is_err());
        assert_eq!(counter.height.get(), MAX_HEIGHT - 2, "a refused link is not counted");
    }

    #[test]
    fn a_long_run_is_joined_in_rounds_and_a_short_one_from_the_left() {
        let joined = |operands: usize| {
            let names: Vec<String> = (0..operands).map(|n| n.to_string()).collect();
            balanced(names, |one, other| format!("({one} {other})")).unwrap_or_default()
        };
        assert_eq!(joined(0), "");
        assert_eq!(joined(1), "0");
        assert_eq!(joined(4), "(((0 1) 2) 3)");
        let depth = |text: &str| {
            let mut open = 0usize;
            text.chars().fold(0, |deepest, c| {
                open = match c {
                    '(' => open + 1,
                    ')' => open - 1,
                    _ => open,
                };
                deepest.max(open)
            })
        };
        for operands in [BALANCED_FROM, BALANCED_FROM + 1, 64, 65, 1_000, 100_000] {
            let text = joined(operands);
            assert_eq!(depth(&text), RecursionCounter::levels_of_a_run(operands), "{operands}");
            let order: Vec<usize> = text
                .split(|c: char| !c.is_ascii_digit())
                .filter(|part| !part.is_empty())
                .map(|part| part.parse().unwrap_or(usize::MAX))
                .collect();
            assert!(
                order.iter().copied().eq(0..operands),
                "{operands}: the operands keep their order"
            );
        }
        assert_eq!(RecursionCounter::levels_of_a_run(BALANCED_FROM), BALANCED_FROM - 1);
        assert_eq!(RecursionCounter::levels_of_a_run(BALANCED_FROM + 1), 6);
        assert_eq!(RecursionCounter::levels_of_a_run(100_000), 17);
    }
}
