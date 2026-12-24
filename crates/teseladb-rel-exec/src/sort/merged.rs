//! Several sources whose rows are in order, with all their rows in that order. Translated from the use of
//! lib/binaryheap.c in executor/nodeMergeAppend.c and executor/nodeGatherMerge.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, SqlResult};

use super::{Heap, SortKeys};
use crate::state::Slot;

/// The next row of each source, with the number of the source.
pub(crate) struct Merged {
    keys: SortKeys,
    heads: Option<Heap<(usize, Slot)>>,
}

impl Merged {
    pub fn new(keys: SortKeys) -> Merged {
        Merged { keys, heads: None }
    }

    /// Whether it asked for the first rows.
    pub fn is_started(&self) -> bool {
        self.heads.is_some()
    }

    pub fn restart(&mut self) {
        self.heads = None;
    }

    /// The next row. `sources` are the ones to ask the first time, and `next` gives the next row of one.
    pub fn next(
        &mut self,
        s: &mut Session,
        sources: impl Iterator<Item = usize>,
        mut next: impl FnMut(&mut Session, usize) -> SqlResult<Option<Slot>>,
    ) -> SqlResult<Option<Slot>> {
        let Merged { keys, heads } = self;
        if let Some(heads) = heads {
            if let Some(at) = heads.first().map(|(at, _)| *at) {
                let row = next(s, at)?;
                let mut order =
                    |a: &(usize, Slot), b: &(usize, Slot)| keys.compare(s, &a.1.row, &b.1.row);
                match (row, heads.first_mut()) {
                    (Some(row), Some(first)) => {
                        first.1 = row;
                        heads.moved_first(&mut order)?;
                    }
                    _ => {
                        heads.pop(&mut order)?;
                    }
                }
            }
        } else {
            let mut rows = Vec::new();
            for at in sources {
                if let Some(row) = next(s, at)? {
                    rows.push((at, row));
                }
            }
            let mut order =
                |a: &(usize, Slot), b: &(usize, Slot)| keys.compare(s, &a.1.row, &b.1.row);
            *heads = Some(Heap::new(rows, &mut order)?);
        }
        Ok(heads.as_ref().and_then(|h| h.first()).map(|(_, row)| row.clone()))
    }
}
