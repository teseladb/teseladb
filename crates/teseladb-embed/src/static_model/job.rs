//! The embedding job of the static model (026 T076, FR-028, FR-049): tokenize and sum one text at a time, in steps of
//! a token budget, with the shape of `EmbedJob` of `teseladb-search::embed_source`, which the server's source wraps
//! (T093).
//!
//! [`StaticJob::start`] begins a text; [`StaticJob::step`] reads at most its budget of tokens from where the last step
//! stopped; [`StaticJob::finish`] writes the vector or says there is none. Between steps the job keeps the
//! tokenizer's [`Place`] and its [`Scratch`] (the word in progress), the ids the tokenizer gave past the last step's
//! budget, a batch of ids not yet summed and the integer accumulators: nothing of the text behind, and nothing that
//! grows with the text. A step never reads the text again from its start: it resumes the tokenizer at its place, so
//! the caller hands the same string to every step of one text.
//!
//! The ids go to the accumulators in batches of [`BATCH`] with the kernel the job was given; integer sums do not
//! depend on the order or the grouping, so the vector is the one of [`super::embed`] over the whole text's ids with
//! any budget and any kernel. A text is cut at the tokenizer's cap (the count of cut texts, FR-021) and at
//! [`MAX_TOKENS`], the most the accumulators take without overflowing (the models of the list without a cap give every
//! id; `contracts/model-catalog.md` caps level 1 at 16,384 tokens).

use super::kernels::{BATCH, RowSums};
use super::pool::Pool;
use super::{MAX_TOKENS, StaticModelError, StaticTableView, finish};
use crate::tokenizer::stream::{Place, Progress, Scratch, Tokenizer};

/// Bytes the tokenizer reads between two checks of a step's token budget.
pub const STEP_BYTES: usize = 64;

/// Whether a job has more of its text to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobProgress {
    /// Call [`StaticJob::step`] again.
    More,
    /// Call [`StaticJob::finish`].
    Done,
}

/// Where the job is in its text.
#[derive(Clone, Copy, Debug)]
enum Phase {
    /// A text was started and no step has read it yet.
    Fresh,
    /// The tokenizer stands at a place of the text.
    Reading(Place),
    /// The tokenizer gave every id of the text; the carried ids may remain.
    Drained,
    /// Nothing more is read of this text.
    Done,
}

/// The embedding of one text at a time with a static model, in steps.
#[derive(Debug)]
pub struct StaticJob<'m> {
    tokenizer: Tokenizer<'m>,
    table: StaticTableView<'m>,
    kernel: RowSums,
    scratch: Scratch,
    phase: Phase,
    /// Ids the tokenizer gave that the steps have not taken yet, from `carried_from` on.
    carried: Vec<u32>,
    carried_from: usize,
    /// Ids taken and not yet summed.
    batch: Vec<u32>,
    pool: Pool,
    tokens: usize,
    truncated: bool,
    capped: bool,
    /// The most tokens of a text it sums: [`MAX_TOKENS`].
    cap: usize,
    error: Option<StaticModelError>,
}

impl<'m> StaticJob<'m> {
    /// A job of `tokenizer` and `table`, summing rows with `kernel` (the one the node chose at start).
    #[must_use]
    pub fn new(tokenizer: Tokenizer<'m>, table: StaticTableView<'m>, kernel: RowSums) -> Self {
        StaticJob {
            tokenizer,
            table,
            kernel,
            scratch: Scratch::new(),
            phase: Phase::Done,
            carried: Vec::new(),
            carried_from: 0,
            batch: Vec::with_capacity(BATCH),
            pool: Pool::new(table.dimensions()),
            tokens: 0,
            truncated: false,
            capped: false,
            cap: MAX_TOKENS,
            error: None,
        }
    }

    /// The job with a lower cap than [`MAX_TOKENS`], so that the tests under Miri cut a text of a few hundred tokens
    /// where a native run cuts one of [`MAX_TOKENS`].
    #[cfg(test)]
    pub(crate) fn with_cap(mut self, cap: usize) -> Self {
        self.cap = cap.min(MAX_TOKENS);
        self
    }

    /// Starts a new text, forgetting the last one and keeping its memory.
    pub fn start(&mut self) {
        self.phase = Phase::Fresh;
        self.carried.clear();
        self.carried_from = 0;
        self.batch.clear();
        self.pool.reset();
        self.tokens = 0;
        self.truncated = false;
        self.capped = false;
        self.error = None;
    }

    /// Reads at most `budget` tokens of `text` (0 reads as 1) from where the last step stopped. `text` is the same
    /// string on every step of one text.
    pub fn step(&mut self, text: &str, budget: u32) -> JobProgress {
        let budget = usize::try_from(budget.max(1)).unwrap_or(usize::MAX);
        if let Phase::Fresh = self.phase {
            self.phase = Phase::Reading(self.tokenizer.start(text, &mut self.scratch));
        }
        let mut taken = 0;
        loop {
            while taken < budget && !matches!(self.phase, Phase::Done) {
                let Some(id) = self.next_carried() else { break };
                self.take(id);
                taken += 1;
            }
            match self.phase {
                Phase::Done => return JobProgress::Done,
                Phase::Drained if self.carried_from == self.carried.len() => {
                    self.phase = Phase::Done;
                    return JobProgress::Done;
                }
                _ if taken == budget => return JobProgress::More,
                Phase::Reading(place) => self.read(text, place),
                Phase::Fresh | Phase::Drained => {}
            }
        }
    }

    /// Writes the vector of the text read into `out`, which it clears first. False, with `out` empty, when the text
    /// gives none: no tokens, a sum of norm zero, or a token outside the table.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> bool {
        self.flush();
        if self.error.is_some() {
            out.clear();
            return false;
        }
        finish::finish_into(&self.pool, &self.table, out)
    }

    /// The tokens it read of the last text.
    #[must_use]
    pub fn tokens(&self) -> u64 {
        self.tokens as u64
    }

    /// Whether it cut the last text at its model's longest input.
    #[must_use]
    pub fn clipped(&self) -> bool {
        self.truncated || self.capped
    }

    /// Why the last text gave no vector, when a token was outside the table.
    #[must_use]
    pub fn error(&self) -> Option<&StaticModelError> {
        self.error.as_ref()
    }

    /// Ids the job has room for between steps: the carried ones and the batch. It depends on the tokenizer's longest
    /// word and on [`STEP_BYTES`], not on the text.
    #[must_use]
    pub fn held_ids(&self) -> usize {
        self.carried.capacity() + self.batch.capacity()
    }

    /// Reads about [`STEP_BYTES`] more of the text, carrying the ids that come out.
    fn read(&mut self, text: &str, place: Place) {
        if self.carried_from == self.carried.len() {
            self.carried.clear();
            self.carried_from = 0;
        }
        let carried = &mut self.carried;
        let mut stream = self.tokenizer.resume(text, place, &mut self.scratch);
        let progress = stream.step(&self.tokenizer, STEP_BYTES, &mut |id| carried.push(id));
        self.phase = match progress {
            Progress::Pending => Phase::Reading(stream.park()),
            Progress::Done(summary) => {
                self.truncated = summary.truncated;
                Phase::Drained
            }
        };
    }

    fn next_carried(&mut self) -> Option<u32> {
        let id = *self.carried.get(self.carried_from)?;
        self.carried_from += 1;
        Some(id)
    }

    /// Takes one id into the batch, or ends the text at its cap, [`MAX_TOKENS`].
    fn take(&mut self, id: u32) {
        if self.tokens == self.cap {
            self.capped = true;
            self.phase = Phase::Done;
            return;
        }
        self.batch.push(id);
        self.tokens += 1;
        if self.batch.len() == BATCH {
            self.flush();
        }
    }

    /// Sums the batch into the accumulators; a token outside the table ends the text without a vector.
    fn flush(&mut self) {
        if self.batch.is_empty() || self.error.is_some() {
            self.batch.clear();
            return;
        }
        if let Err(e) = self.pool.add_tokens(&self.table, &self.batch, self.kernel) {
            self.error = Some(e);
            self.phase = Phase::Done;
        }
        self.batch.clear();
    }
}

#[cfg(test)]
mod tests;
