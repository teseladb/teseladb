//! The chunker run in steps (026 T128, FR-024): [`Chunker::step`] reads about a byte budget of the text and gives
//! the passages it closes as they come.
//!
//! Between steps it keeps where it is, the end of the block and sentence it is in, the units of a sentence or block
//! that may still fit a window (at most `maxTokens + 1` of them with a token) and the atoms of the window: none of it
//! grows with the document. Each unit is counted once with the model's tokenizer. Past
//! [`MAX_PASSAGES_PER_DOCUMENT`] the passages are not emitted and are counted in [`Chunker::dropped`].

use super::fixed::{Atom, Packer, Span, unit_end};
use super::{ChunkConfig, MAX_PASSAGES_PER_DOCUMENT, Passage, Strategy, TokenCounter};

/// The passages of a text and those left out past the cap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chunked {
    /// The passages kept.
    pub passages: Vec<Passage>,
    /// Passages past [`MAX_PASSAGES_PER_DOCUMENT`].
    pub dropped: usize,
}

/// Where a step left the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkProgress {
    /// There is more to read.
    Pending,
    /// The text is done.
    Done,
}

/// A text being chunked in steps.
#[derive(Debug)]
pub struct Chunker<'t> {
    text: &'t str,
    strategy: Strategy,
    pos: usize,
    packer: Packer,
    emitted: usize,
    dropped: usize,
    done: bool,
}

impl<'t> Chunker<'t> {
    /// A chunker over `text` with `config`.
    pub fn new(text: &'t str, config: &ChunkConfig) -> Self {
        Self {
            text,
            strategy: config.strategy,
            pos: 0,
            packer: Packer::new(config.max_tokens, config.overlap_tokens),
            emitted: 0,
            dropped: 0,
            done: false,
        }
    }

    /// Passages emitted so far.
    pub fn emitted(&self) -> usize {
        self.emitted
    }

    /// Passages past the cap so far.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// Units and atoms held between steps.
    pub fn held(&self) -> usize {
        self.packer.held()
    }

    /// Reads about `budget` bytes (at least one unit) with `counter` and gives the passages it closes to `emit`.
    pub fn step(
        &mut self,
        counter: &mut impl TokenCounter,
        budget: usize,
        emit: &mut impl FnMut(Passage),
    ) -> ChunkProgress {
        let Self { text, strategy, pos, packer, emitted, dropped, done } = self;
        let mut out = |span: Span| {
            if *emitted < MAX_PASSAGES_PER_DOCUMENT {
                emit(Passage { ordinal: *emitted as u32, start: span.start, end: span.end });
                *emitted += 1;
            } else {
                *dropped += 1;
            }
        };
        if *done {
            return ChunkProgress::Done;
        }
        if *strategy == Strategy::Array {
            if !text.is_empty() {
                out(Span { start: 0, end: text.len() });
            }
            *done = true;
            return ChunkProgress::Done;
        }
        let stop = pos.saturating_add(budget.max(1));
        while *pos < text.len() && *pos < stop {
            let end = unit_end(text, *pos, text.len());
            let tokens = counter.count(&text[*pos..end]);
            packer.push(Atom { start: *pos, end, tokens, hard: false }, &mut out);
            *pos = end;
        }
        if *pos < text.len() {
            return ChunkProgress::Pending;
        }
        packer.finish(&mut out);
        *done = true;
        ChunkProgress::Done
    }
}

/// The passages of the whole of `text`.
pub fn chunk_text(text: &str, config: &ChunkConfig, counter: &mut impl TokenCounter) -> Chunked {
    let mut chunker = Chunker::new(text, config);
    let mut passages = Vec::new();
    while chunker.step(counter, usize::MAX, &mut |p| passages.push(p)) == ChunkProgress::Pending {}
    Chunked { passages, dropped: chunker.dropped() }
}
