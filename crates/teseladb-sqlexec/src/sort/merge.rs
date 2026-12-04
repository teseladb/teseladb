//! The merge of sorted runs by a tree of losers, as the original's merge that keeps the order (025 FR-033, FR-053).
//!
//! Each run is a cursor over sorted batches with their keys: a batch in memory, a file of the temporary store read a
//! chunk at a time, or an input of the operator, whose batches the driver hands over. The tree keeps, at each inner
//! node, the loser of the match below it, so taking the smallest row and replaying its path costs a logarithm of the
//! number of runs. A step takes as many rows as its budget pays for and gives a batch when it has `batch_rows` of
//! them, so the batches do not depend on where a step stopped; it stops when a cursor needs a batch it does not have,
//! and asks for it.

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_columns::compute::interleave_record_batch;
use teseladb_columns::datatypes::SchemaRef;
use teseladb_columns::record_batch::RecordBatch;
use teseladb_columns::row::Rows;
use teseladb_sqlplan::common::Result;

use super::keys::SortKeys;
use crate::budget::Budget;
use crate::error::Invariant;
use crate::operator::{InputId, Inputs, IoRequest, IoResult};
use crate::spill::{ReadStep, SpillCodec, SpillReader};

/// Where the sorted batches of a run come from.
#[derive(Debug)]
pub enum RunSource {
    /// Sorted batches already in memory, with their keys.
    Memory(VecDeque<(RecordBatch, Rows)>),
    /// A file of the temporary store, read a chunk at a time.
    Disk(SpillReader),
    /// An input of the operator, each of whose batches is sorted.
    Input(InputId),
}

#[cfg(test)]
thread_local! {
    /// The most runs a merge of this thread read at once.
    pub(crate) static MOST_RUNS: Cell<usize> = const { Cell::new(0) };
}

/// The bytes of a run's next key the merge keeps beside its tree.
const HEAD_BYTES: usize = 16;

/// The head of a cursor without a next row: one that ended or waits for its next batch. It is the largest, so
/// such a cursor comes after every other; a key may start with the same bytes, and two equal heads say nothing.
const NO_HEAD: u128 = u128::MAX;

/// The first [`HEAD_BYTES`] bytes of the key `row` as a number that orders as they do, a shorter key filled with
/// zeros: two keys whose numbers differ order as their numbers, and two with the same number are compared whole.
#[inline]
pub(super) fn head(row: &[u8]) -> u128 {
    if let Some(first) = row.first_chunk::<HEAD_BYTES>() {
        return u128::from_be_bytes(*first);
    }
    let mut bytes = [0u8; HEAD_BYTES];
    bytes[..row.len()].copy_from_slice(row);
    u128::from_be_bytes(bytes)
}

/// `(yes, no)` when `which` and `(no, yes)` when not, without a jump.
#[inline]
fn in_order(which: bool, yes: usize, no: usize) -> (usize, usize) {
    let differ = (yes ^ no) & usize::from(which).wrapping_neg();
    (no ^ differ, yes ^ differ)
}

#[derive(Debug)]
struct Cursor {
    source: RunSource,
    /// The current batch, its keys, the slot of the batch in the output being built, and the next row.
    current: Option<(RecordBatch, Rows, usize)>,
    position: usize,
    done: bool,
}

impl Cursor {
    fn row(&self) -> Option<teseladb_columns::row::Row<'_>> {
        self.current.as_ref().map(|(_, rows, _)| rows.row(self.position))
    }
}

/// What a merge step gives.
#[derive(Debug)]
pub enum MergeStep {
    /// A batch of the merged order.
    Batch(RecordBatch),
    /// A cursor needs this disk operation.
    Io(IoRequest),
    /// A cursor needs a batch of this input.
    Input(InputId),
    /// The budget is spent.
    Yield,
    /// Every run was merged, or the limit of rows was reached.
    Done,
}

/// A merge of sorted runs.
#[derive(Debug)]
pub struct Merger {
    keys: Rc<SortKeys>,
    codec: Option<Rc<SpillCodec>>,
    schema: SchemaRef,
    cursors: Vec<Cursor>,
    /// The [`head`] of each cursor's next row, [`NO_HEAD`] for one that ended or waits for its next batch: what
    /// the tree compares at each of its nodes, without reading the key from the batch of its run.
    heads: Vec<u128>,
    tree: Vec<usize>,
    built: bool,
    /// The cursor that waits for a disk operation or an input, if any.
    waiting: Option<usize>,
    /// The batches the rows of `indices` are in: the current batch of each cursor at the cursor's own place, and
    /// after them the batches a cursor left with rows still to give.
    slots: Vec<Option<RecordBatch>>,
    /// A batch without rows, in the place of a cursor without a batch when a batch is put together.
    empty: RecordBatch,
    indices: Vec<(usize, usize)>,
    batch_rows: usize,
    fetch: Option<usize>,
    given: usize,
    finished: bool,
    /// The comparisons of two whole keys the tree made ([`Merger::whole_key_compares`]).
    whole: Cell<u64>,
    /// The key of each row taken for the batch being put together, for a merge that keeps them
    /// ([`Merger::keeping_keys`]).
    keys_out: Option<Rows>,
}

impl Merger {
    /// A merge of `sources` by `keys` into batches of `batch_rows` rows of `schema`, stopping after `fetch` rows
    /// if given. `codec` reads the runs on disk.
    pub fn new(
        keys: Rc<SortKeys>,
        codec: Option<Rc<SpillCodec>>,
        schema: SchemaRef,
        sources: Vec<RunSource>,
        batch_rows: usize,
        fetch: Option<usize>,
    ) -> Self {
        let cursors = sources
            .into_iter()
            .map(|source| Cursor { source, current: None, position: 0, done: false })
            .collect::<Vec<_>>();
        #[cfg(test)]
        MOST_RUNS.with(|most| most.set(most.get().max(cursors.len())));
        let tree = vec![usize::MAX; cursors.len()];
        let slots = vec![None; cursors.len()];
        let empty = RecordBatch::new_empty(Rc::clone(&schema));
        Self {
            keys,
            codec,
            schema,
            heads: vec![NO_HEAD; cursors.len()],
            cursors,
            tree,
            built: false,
            waiting: None,
            slots,
            empty,
            indices: Vec::new(),
            batch_rows: batch_rows.max(1),
            fetch,
            given: 0,
            finished: false,
            whole: Cell::new(0),
            keys_out: None,
        }
    }

    /// The same merge, which also keeps the key of each row it gives, in the order it gives them: whoever merges
    /// runs into a run in memory takes them with each batch ([`Merger::take_keys`]) and writes no key again.
    #[must_use]
    pub fn keeping_keys(mut self) -> Self {
        self.keys_out = Some(self.keys.empty_rows(0, 0));
        self
    }

    /// The keys of the rows of the batch the merge just gave, when it keeps them.
    pub fn take_keys(&mut self) -> Option<Rows> {
        let fresh = self.keys.empty_rows(self.batch_rows, 0);
        self.keys_out.as_mut().map(|kept| std::mem::replace(kept, fresh))
    }

    /// The rows given so far.
    pub fn given(&self) -> usize {
        self.given
    }

    /// How many times the tree compared two whole keys, each read from the batch of its run.
    pub fn whole_key_compares(&self) -> u64 {
        self.whole.get()
    }

    /// Loads the next batch of cursor `index`, or says what it needs to.
    fn load(
        &mut self,
        index: usize,
        input: &mut Inputs,
        mut io: Option<IoResult>,
    ) -> Result<Option<MergeStep>> {
        loop {
            let cursor = &mut self.cursors[index];
            let next = match &mut cursor.source {
                RunSource::Memory(runs) => runs.pop_front(),
                RunSource::Input(id) => match input.take(*id) {
                    Some(batch) => {
                        let rows = self.keys.rows(&batch)?;
                        Some((batch, rows))
                    }
                    None if input.is_finished(*id) => None,
                    None => return Ok(Some(MergeStep::Input(*id))),
                },
                RunSource::Disk(reader) => {
                    let codec = self.codec.as_ref().invariant("no spill codec")?;
                    match reader.advance(codec, io.take())? {
                        ReadStep::Io(request) => return Ok(Some(MergeStep::Io(request))),
                        ReadStep::Batch(None) => return self.load(index, input, None),
                        ReadStep::Batch(Some(batch)) => {
                            let rows = self.keys.rows(&batch)?;
                            Some((batch, rows))
                        }
                        ReadStep::Done => None,
                    }
                }
            };
            let cursor = &mut self.cursors[index];
            match next {
                Some((batch, _)) if batch.num_rows() == 0 => continue,
                Some((batch, rows)) => {
                    // The batch the cursor leaves may have rows waiting in `indices`: it goes after the cursors'
                    // places, and those rows follow it there.
                    if let Some(left) = self.slots[index].replace(batch.clone()) {
                        let to = self.slots.len();
                        let mut waiting = false;
                        for (slot, _) in self.indices.iter_mut().filter(|(slot, _)| *slot == index)
                        {
                            *slot = to;
                            waiting = true;
                        }
                        if waiting {
                            self.slots.push(Some(left));
                        }
                    }
                    self.heads[index] = head(rows.row(0).data());
                    cursor.current = Some((batch, rows, index));
                    cursor.position = 0;
                }
                None => {
                    cursor.current = None;
                    cursor.done = true;
                    self.heads[index] = NO_HEAD;
                }
            }
            return Ok(None);
        }
    }

    /// Whether cursor `a` comes after cursor `b`: a cursor that ended comes after every other, and equal keys keep
    /// the order of the runs.
    #[inline]
    fn is_after(&self, a: usize, b: usize) -> bool {
        let (x, y) = (self.heads[a], self.heads[b]);
        if x == y {
            return self.is_after_whole(a, b);
        }
        x > y
    }

    /// [`Self::is_after`] for two cursors whose heads are equal: both without a next row, one without it and
    /// a key that starts as [`NO_HEAD`], or two keys that start alike and are compared whole.
    #[inline(never)]
    fn is_after_whole(&self, a: usize, b: usize) -> bool {
        match (self.cursors[a].row(), self.cursors[b].row()) {
            (None, None) => a > b,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (Some(x), Some(y)) => {
                self.whole.set(self.whole.get() + 1);
                match x.cmp(&y) {
                    Ordering::Less => false,
                    Ordering::Greater => true,
                    Ordering::Equal => a > b,
                }
            }
        }
    }

    fn leaf(&self, index: usize) -> usize {
        (index + self.cursors.len()) / 2
    }

    fn build(&mut self) {
        let k = self.cursors.len();
        self.tree = vec![usize::MAX; k];
        for index in 0..k {
            let mut winner = index;
            let mut node = self.leaf(index);
            while node != 0 && self.tree[node] != usize::MAX {
                let challenger = self.tree[node];
                if self.is_after(winner, challenger) {
                    self.tree[node] = winner;
                    winner = challenger;
                }
                node /= 2;
            }
            self.tree[node] = winner;
        }
        self.built = true;
    }

    /// Takes the winner's next row up the tree. Which of two runs wins a match is as good as the toss of a coin,
    /// and a jump on it is guessed wrong half the times: the replay was 38 % of the CPU of a sort of ten million
    /// rows by three keys and 49 % of one by another three (025 campaign, profiled pass `t1-all`). The winner and
    /// the loser of each match are chosen without a jump.
    fn replay(&mut self) {
        let mut winner = self.tree[0];
        let mut node = self.leaf(winner);
        while node != 0 {
            let challenger = self.tree[node];
            let (up, stays) = in_order(self.is_after(winner, challenger), challenger, winner);
            self.tree[node] = stays;
            winner = up;
            node /= 2;
        }
        self.tree[0] = winner;
    }

    /// The rows taken so far as a batch. The current batch of each cursor stays in its place, so giving a batch
    /// copies none of them: the batches the cursors left go, and so does that of a cursor that ended.
    fn flush(&mut self) -> Result<RecordBatch> {
        let batches: Vec<&RecordBatch> =
            self.slots.iter().map(|slot| slot.as_ref().unwrap_or(&self.empty)).collect();
        let out = interleave_record_batch(&batches, &self.indices)?;
        self.indices.clear();
        self.slots.truncate(self.cursors.len());
        for (slot, cursor) in self.slots.iter_mut().zip(&self.cursors) {
            if cursor.current.is_none() {
                *slot = None;
            }
        }
        Ok(out)
    }

    /// Advances the merge by at most `budget`.
    pub fn step(&mut self, budget: &mut Budget, input: &mut Inputs) -> Result<MergeStep> {
        if self.finished {
            return Ok(MergeStep::Done);
        }
        if self.cursors.is_empty() {
            self.finished = true;
            return Ok(MergeStep::Done);
        }
        let mut io = input.take_io();
        if let Some(index) = self.waiting.take() {
            if let Some(step) = self.load(index, input, io.take())? {
                self.waiting = Some(index);
                return Ok(step);
            }
            if self.built {
                self.replay();
            }
        }
        if !self.built {
            for index in 0..self.cursors.len() {
                if self.cursors[index].current.is_none()
                    && !self.cursors[index].done
                    && let Some(step) = self.load(index, input, io.take())?
                {
                    self.waiting = Some(index);
                    return Ok(step);
                }
            }
            self.build();
        }
        loop {
            let limit_reached =
                self.fetch.is_some_and(|fetch| self.given + self.indices.len() >= fetch);
            let winner = self.tree[0];
            let exhausted = self.cursors[winner].done;
            if (exhausted || limit_reached) && !self.indices.is_empty() {
                let out = self.flush()?;
                self.given += out.num_rows();
                return Ok(MergeStep::Batch(out));
            }
            if exhausted || limit_reached {
                self.finished = true;
                return Ok(MergeStep::Done);
            }
            if self.indices.len() >= self.batch_rows {
                let out = self.flush()?;
                self.given += out.num_rows();
                return Ok(MergeStep::Batch(out));
            }
            if budget.is_exhausted() {
                return Ok(MergeStep::Yield);
            }
            budget.charge(1, 0);
            let cursor = &mut self.cursors[winner];
            let (batch, rows, slot) = cursor.current.as_ref().invariant("no batch")?;
            self.indices.push((*slot, cursor.position));
            if let Some(kept) = &mut self.keys_out {
                kept.push(rows.row(cursor.position));
            }
            cursor.position += 1;
            if cursor.position >= batch.num_rows() {
                cursor.current = None;
                self.heads[winner] = NO_HEAD;
                if let Some(step) = self.load(winner, input, None)? {
                    self.waiting = Some(winner);
                    return Ok(step);
                }
            } else {
                self.heads[winner] = head(rows.row(cursor.position).data());
            }
            self.replay();
        }
    }

    /// The schema of the batches.
    pub fn schema(&self) -> &SchemaRef {
        &self.schema
    }
}
