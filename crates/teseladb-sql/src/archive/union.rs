//! A read of a range with released windows as a statement's scan takes it (025 FR-064, T152-T154): the local
//! documents, then the rows of the files the read takes ([`ArchiveScan`]), a key in both once, the local one
//! (contracts/archive.md, «Lecturas»).
//!
//! The local side hides by itself the local copies of the documents the files hold (a document of a released window
//! is the same as the file's, frozen since the window was frozen). A document written again over a released one after
//! its window was released is both local and in a file: the file's row is left out. The scan of the files finds those
//! keys by merging, in key order, each batch of its rows (their `_key` sorted) with the local side, which it asks
//! ([`LocalProbe`]) for the keys of that batch: no set of the local side's keys is held, whatever the number of local
//! documents (security review R54). Its row groups that may hold such a key are never answered from their statistics.

use teseladb_columns::datatypes::SchemaRef;
use teseladb_sqlexec::budget::Budget;
use teseladb_sqlexec::operator::{Inputs, Operator, StatementEnv, Step};
use teseladb_sqlplan::common::Result;

use super::ArchiveScan;

/// The local side of a read with released windows, as the scan of its files asks it, in key order, which keys it
/// gives: a key it gives is taken from it, not from a file.
pub trait LocalProbe: std::fmt::Debug {
    /// For each of `keys`, ascending and distinct, whether the local side gives a document of that key.
    ///
    /// # Errors
    ///
    /// The local side does not read.
    fn holds(&mut self, keys: &[&[u8]]) -> Result<Vec<bool>>;

    /// Whether the local side gives a document whose key lies in `[low, high]`, both included.
    ///
    /// # Errors
    ///
    /// The local side does not read.
    fn holds_between(&mut self, low: &[u8], high: &[u8]) -> Result<bool>;

    /// The keys of the local side's documents in `[low, high]`, both included, in order, when there are at most
    /// `most` of them; `None` when there are more.
    ///
    /// # Errors
    ///
    /// The local side does not read.
    fn keys_between(
        &mut self,
        low: &[u8],
        high: &[u8],
        most: usize,
    ) -> Result<Option<Vec<Vec<u8>>>>;
}

/// A local side whose keys are known, ascending and distinct: the probe of a local side read whole beforehand (the
/// tests, and a caller that already holds them).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SortedKeys(Vec<Vec<u8>>);

impl SortedKeys {
    /// The probe of `keys`, in any order and possibly repeated.
    #[must_use]
    pub fn new(mut keys: Vec<Vec<u8>>) -> Self {
        keys.sort_unstable();
        keys.dedup();
        Self(keys)
    }
}

impl LocalProbe for SortedKeys {
    fn holds(&mut self, keys: &[&[u8]]) -> Result<Vec<bool>> {
        Ok(keys
            .iter()
            .map(|key| self.0.binary_search_by(|k| k.as_slice().cmp(key)).is_ok())
            .collect())
    }

    fn holds_between(&mut self, low: &[u8], high: &[u8]) -> Result<bool> {
        let first = self.0.partition_point(|k| k.as_slice() < low);
        Ok(self.0.get(first).is_some_and(|k| k.as_slice() <= high))
    }

    fn keys_between(
        &mut self,
        low: &[u8],
        high: &[u8],
        most: usize,
    ) -> Result<Option<Vec<Vec<u8>>>> {
        let first = self.0.partition_point(|k| k.as_slice() < low);
        let found: Vec<Vec<u8>> = self.0[first..]
            .iter()
            .take_while(|k| k.as_slice() <= high)
            .take(most.saturating_add(1))
            .cloned()
            .collect();
        Ok((found.len() <= most).then_some(found))
    }
}

/// The local side of a read of a range, then its released files, whose scan leaves out the keys the local side
/// gives through its [`LocalProbe`] ([`ArchiveScan::with_local_probe`]).
#[derive(Debug)]
pub struct ReleasedUnion {
    local: Box<dyn Operator>,
    archive: ArchiveScan,
    local_done: bool,
}

impl ReleasedUnion {
    /// The read of `local`, then of `archive`, whose output must have `local`'s schema.
    #[must_use]
    pub fn new(local: Box<dyn Operator>, archive: ArchiveScan) -> Self {
        Self { local, archive, local_done: false }
    }

    /// What the scan of the files left out, answered and read so far.
    #[must_use]
    pub fn archive_stats(&self) -> super::ArchiveScanStats {
        self.archive.stats()
    }
}

impl Operator for ReleasedUnion {
    fn step(&mut self, budget: &mut Budget, input: &mut Inputs, env: &StatementEnv) -> Step {
        if !self.local_done {
            match self.local.step(budget, input, env) {
                Step::Done => {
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
