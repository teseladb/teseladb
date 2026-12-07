//! The opening of a range whose embedder has no disk at hand (007): its reads of the local keys
//! go on between attempts from where the last one missed a block, on one view of the LSM.
//!
//! [`RangeSm::try_open`] read every key again at each attempt. A range with more local keys than
//! the block cache keeps at once while other reads run (the derived writes waiting for their
//! order, 026 FR-069) lost its first blocks before it read its last ones, and never opened: a
//! node rebuilt after a crash reopened only its first range, and the others kept one live
//! replica (026 T375, seeds 599, 40 and 1323).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_lsm::{Lookup, Lsm, LsmError, View};
use teseladb_types::GroupId;

use super::derived::DerivedLoad;
use super::{LOCAL, NEWEST, RangeSm, read_state};

/// An opening in progress: see the module.
pub struct RangeOpening {
    range: GroupId,
    start: Vec<u8>,
    end: Vec<u8>,
    lsm: Rc<RefCell<Lsm>>,
    view: View,
    /// The local keys of the range's state read so far, in the order `read_state` asks for them.
    state: Vec<Option<Vec<u8>>>,
    derived: DerivedLoad,
}

impl std::fmt::Debug for RangeOpening {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RangeOpening")
            .field("range", &self.range)
            .field("state", &self.state.len())
            .finish_non_exhaustive()
    }
}

impl RangeOpening {
    /// Starts opening range `range` of bounds `[start, end)` from what `lsm` keeps of it.
    ///
    /// # Panics
    /// If the bounds are not those of a data range.
    #[must_use]
    pub fn new(range: GroupId, start: Vec<u8>, end: Vec<u8>, lsm: Rc<RefCell<Lsm>>) -> Self {
        assert!(start.first().is_some_and(|b| *b > LOCAL) && start < end, "bounds of a data range");
        let view = lsm.borrow().view();
        let derived = DerivedLoad::new(&view, range);
        RangeOpening { range, start, end, lsm, view, state: Vec::new(), derived }
    }

    /// The range whose opening this is.
    #[must_use]
    pub fn range(&self) -> GroupId {
        self.range
    }

    /// Goes on reading: the range once every local key it needs was read, `Ok(None)` while a
    /// block is missing (the read is queued; once the LSM's I/O ran, call again).
    ///
    /// # Errors
    /// The LSM's failure.
    pub fn poll(&mut self) -> Result<Option<RangeSm>, LsmError> {
        let (view, lsm, kept) = (&self.view, &self.lsm, &mut self.state);
        let mut asked = 0;
        let state = read_state(self.range, |key| {
            asked += 1;
            if let Some(v) = kept.get(asked - 1) {
                return Ok(Some(v.clone()));
            }
            let found = match view.get(&mut lsm.borrow_mut(), key, NEWEST) {
                Lookup::Hit(f) => Some(f.value.to_vec()),
                Lookup::NotFound => None,
                Lookup::Failed(e) => return Err(e),
                Lookup::Miss(_) => return Ok(None),
            };
            kept.push(found.clone());
            Ok(Some(found))
        })?;
        let Some(state) = state else { return Ok(None) };
        let Some(derived) = self.derived.poll(&self.lsm)? else { return Ok(None) };
        let (start, end) = (self.start.clone(), self.end.clone());
        let mut sm = RangeSm::with_state(self.range, start, end, self.lsm.clone(), state);
        sm.derived = derived;
        Ok(Some(sm))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
