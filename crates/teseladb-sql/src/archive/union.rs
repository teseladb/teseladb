//! A read of a range with released windows as a statement's scan takes it (025 FR-064, T152-T154): the local
//! documents, then the rows of the files the read takes ([`ArchiveScan`]), a key in both once, the local one
//! (contracts/archive.md, «Lecturas»).
//!
//! The local side hides by itself the local copies of the documents the files hold (a document of a released window
//! is the same as the file's, frozen since the window was frozen) and notes, as it reads, the keys of the local
//! documents it gives that a file's keys may hold: a document written again over a released one after its window was
//! released. Once the local side ends, the files are read without those keys, and their row groups that may hold one
//! are never answered from their statistics.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_columns::account::{Charge, MemoryError};
use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::error;
use teseladb_sqlexec::operator::{Inputs, Operator, StatementEnv, Step};

use super::ArchiveScan;

/// The keys a local side noted, shared with the [`ReleasedUnion`] that reads after it.
pub type LocalKeys = Rc<RefCell<Vec<Vec<u8>>>>;

/// What one noted key costs besides its bytes: the vector that holds them.
const KEY_OVERHEAD: usize = std::mem::size_of::<Vec<u8>>();

/// The local side of a read of a range, then its released files without the keys the local side gave.
///
/// The keys the local side notes are every local document's inside the files' keys (a released window's keys are
/// its range's, so new documents of the range are noted too): they are held until the files are read, and charged
/// to the statement's account as they grow, which ends the statement with 146 past its limit instead of letting a
/// range of many local documents hold memory nothing counts (security review R54).
#[derive(Debug)]
pub struct ReleasedUnion {
    local: Box<dyn Operator>,
    keys: LocalKeys,
    archive: ArchiveScan,
    local_done: bool,
    /// The keys noted so far that [`Self::held`] counts.
    weighed: usize,
    /// The bytes of the keys noted so far.
    bytes: usize,
    /// Their charge to the statement's account, given back when the union drops.
    held: Charge,
}

impl ReleasedUnion {
    /// The read of `local`, which notes in `keys` the keys of the local documents it gives that a file may hold, then
    /// of `archive`, whose output must have `local`'s schema.
    #[must_use]
    pub fn new(local: Box<dyn Operator>, keys: LocalKeys, archive: ArchiveScan) -> Self {
        Self {
            local,
            keys,
            archive,
            local_done: false,
            weighed: 0,
            bytes: 0,
            held: Charge::default(),
        }
    }

    /// What the scan of the files left out, answered and read so far.
    #[must_use]
    pub fn archive_stats(&self) -> super::ArchiveScanStats {
        self.archive.stats()
    }

    /// Charges the keys noted since the last call to the statement's account; an error once it is past its limit.
    fn charge_keys(&mut self, env: &StatementEnv) -> teseladb_sqlplan::common::Result<()> {
        {
            let keys = self.keys.borrow();
            let new = keys.get(self.weighed..).unwrap_or_default();
            self.bytes += new.iter().map(|key| key.capacity() + KEY_OVERHEAD).sum::<usize>();
            self.weighed = keys.len();
        }
        self.held.hold(&env.memory, self.bytes);
        if let Err(error @ MemoryError::StatementLimit { .. }) = env.memory.check() {
            return Err(error::from_memory(&error));
        }
        Ok(())
    }
}

impl Operator for ReleasedUnion {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        if !self.local_done {
            let step = self.local.step(budget, input, env);
            if let Err(error) = self.charge_keys(env) {
                return Step::Failed(error);
            }
            match step {
                Step::Done => {
                    let keys = std::mem::take(&mut *self.keys.borrow_mut());
                    self.archive.set_local_keys(keys);
                    self.local_done = true;
                    return Step::Yield;
                }
                other => return other,
            }
        }
        self.archive.step(budget, input, env)
    }

    fn schema(&self) -> SchemaRef {
        self.local.schema()
    }

    fn inputs(&self) -> usize {
        0
    }

    fn name(&self) -> &'static str {
        "RangeScan"
    }

    fn blocks_pruned(&self) -> u64 {
        self.local.blocks_pruned()
    }
}
