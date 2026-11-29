//! The depth of nesting the analyser accepts, and the stack that depth takes.
//!
//! The analyser descends one level for each thing a statement nests: a parenthesis, a subquery, a function call, a
//! type inside a type. It counts the levels and refuses a statement that passes [`MAX_DEPTH`] with
//! [`ParserError::RecursionLimitExceeded`], so the stack it uses is bounded: at most [`STACK_PER_LEVEL`] bytes
//! for each level. Who runs the analyser gives it a stack of [`STACK_BYTES`], and no statement overflows it.

use alloc::rc::Rc;
use core::cell::Cell;

use crate::parser::ParserError;

/// The levels of nesting a statement may have.
pub const MAX_DEPTH: usize = 128;

/// The stack one level takes at most. The deepest frames are those of a subquery in `FROM`: 22.9 KiB a level
/// measured in the development profile and 20.4 KiB in the release one, on a 64-bit machine. The rest is margin.
pub const STACK_PER_LEVEL: usize = 40 * 1024;

/// The stack of an analysis before its first level.
const STACK_BASE: usize = 128 * 1024;

/// The stack an analysis may take, whatever the statement.
pub const STACK_BYTES: usize = STACK_BASE + MAX_DEPTH * STACK_PER_LEVEL;

/// The levels left to an analysis. A level is taken with [`RecursionCounter::try_decrease`] and given back when
/// its guard is dropped.
pub(crate) struct RecursionCounter {
    remaining_depth: Rc<Cell<usize>>,
}

impl RecursionCounter {
    /// A counter with `limit` levels, or with [`MAX_DEPTH`] when `limit` is larger: no caller raises the limit.
    pub(crate) fn new(limit: usize) -> Self {
        Self { remaining_depth: Rc::new(Cell::new(limit.min(MAX_DEPTH))) }
    }

    /// Takes one level, or says that there is none left.
    pub(crate) fn try_decrease(&self) -> Result<DepthGuard, ParserError> {
        let remaining = self.remaining_depth.get();
        if remaining == 0 {
            return Err(ParserError::RecursionLimitExceeded);
        }
        self.remaining_depth.set(remaining - 1);
        Ok(DepthGuard { remaining_depth: Rc::clone(&self.remaining_depth) })
    }
}

/// A level taken, which goes back to its counter when this is dropped.
pub(crate) struct DepthGuard {
    remaining_depth: Rc<Cell<usize>>,
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        self.remaining_depth.set(self.remaining_depth.get().saturating_add(1));
    }
}

#[cfg(test)]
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
}
