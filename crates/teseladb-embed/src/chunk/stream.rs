//! The chunker run in steps (026 T128, FR-024): [`Chunker::step`] reads about a byte budget of the text and gives
//! the passages it closes as they come.
//!
//! Between steps it keeps where it is, the end of the block and sentence it is in, the units of a sentence or block
//! that may still fit a window (at most `maxTokens + 1` of them with a token) and the atoms of the window: none of it
//! grows with the document. Each unit is counted once with the model's tokenizer. Past
//! [`MAX_PASSAGES_PER_DOCUMENT`] the passages are not emitted and are counted in [`Chunker::dropped`].

use super::fixed::{Atom, Packer, Span, unit_end};
use super::sentence::{Groups, Unit};
use super::sentences::next_break;
use super::structure::BlockReader;
use super::{ChunkConfig, MAX_PASSAGES_PER_DOCUMENT, Passage, Strategy, TokenCounter};

/// The most bytes read to find the end of a sentence; a longer sentence goes on in the next piece, which starts
/// no sentence.
pub const SENTENCE_SCAN_BYTES: usize = 64 * 1024;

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
    /// The blocks of `structure`.
    blocks: Option<BlockReader>,
    /// The block in progress (the whole text without `structure`), and whether it is a heading.
    block: Piece,
    heading: bool,
    /// The sentence in progress.
    sentence: Piece,
    groups: Groups,
    packer: Packer,
    /// The most passages emitted.
    cap: usize,
    emitted: usize,
    dropped: usize,
    done: bool,
}

/// The sentence or block in progress: where it ends and whether the next unit is its first.
#[derive(Debug, Clone, Copy, Default)]
struct Piece {
    end: usize,
    first: bool,
    /// It ends where a search stopped, not at a boundary: the piece after it goes on with it.
    cut: bool,
}

impl<'t> Chunker<'t> {
    /// A chunker over `text` with `config` and the cap of passages per document.
    pub fn new(text: &'t str, config: &ChunkConfig) -> Self {
        Self::with_cap(text, config, MAX_PASSAGES_PER_DOCUMENT)
    }

    /// A chunker that emits at most `cap` passages, such as what is left of an index's `maxPassagesPerIndex` when
    /// that is below the cap per document.
    pub fn with_cap(text: &'t str, config: &ChunkConfig, cap: usize) -> Self {
        let sentences = config.strategy != Strategy::Fixed;
        let structure = config.strategy == Strategy::Structure;
        Self {
            text,
            strategy: config.strategy,
            pos: 0,
            blocks: structure.then(|| BlockReader::new(config.format)),
            block: Piece::default(),
            heading: false,
            sentence: Piece::default(),
            groups: Groups::new(config.max_tokens, sentences, structure),
            packer: Packer::new(config.max_tokens, config.overlap_tokens),
            cap: cap.min(MAX_PASSAGES_PER_DOCUMENT),
            emitted: 0,
            dropped: 0,
            done: false,
        }
    }

    /// The byte of the text the next step reads from.
    pub fn position(&self) -> usize {
        self.pos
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
        self.packer.held() + self.groups.held()
    }

    /// Reads about `budget` bytes (at least one unit) with `counter` and gives the passages it closes to `emit`.
    pub fn step(
        &mut self,
        counter: &mut impl TokenCounter,
        budget: usize,
        emit: &mut impl FnMut(Passage),
    ) -> ChunkProgress {
        let Self {
            text,
            strategy,
            pos,
            blocks,
            block,
            heading,
            sentence,
            groups,
            packer,
            cap,
            emitted,
            dropped,
            done,
        } = self;
        let mut out = |span: Span| {
            if *emitted < *cap {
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
        let mut to_packer = |atom: Atom| packer.push(atom, &mut out);
        let sentences = *strategy != Strategy::Fixed;
        while *pos < text.len() && *pos < stop {
            if *pos >= block.end {
                let first = !block.cut;
                *block = match blocks {
                    Some(reader) => {
                        let b = reader.next(text, *pos);
                        *heading = b.heading && first;
                        Piece { end: b.end, first, cut: b.continues }
                    }
                    None => Piece { end: text.len(), first: true, cut: false },
                };
            }
            if *pos >= sentence.end {
                let first = block.first || !sentence.cut;
                *sentence = Piece { first, ..next_sentence(text, *pos, block.end, sentences) };
            }
            let end = unit_end(text, *pos, sentence.end);
            let tokens = counter.count(&text[*pos..end]);
            let atom = Atom { start: *pos, end, tokens, hard: block.first && *heading };
            let unit = Unit { atom, sentence_start: sentence.first, block_start: block.first };
            sentence.first = false;
            block.first = false;
            groups.push(unit, &mut to_packer);
            *pos = end;
        }
        if *pos < text.len() {
            return ChunkProgress::Pending;
        }
        groups.finish(&mut to_packer);
        packer.finish(&mut out);
        *done = true;
        ChunkProgress::Done
    }
}

/// The sentence that starts at `from`, within `text[..limit]`: the next break of UAX #29 if `sentences`, the whole
/// span if not. The search stops after [`SENTENCE_SCAN_BYTES`]; the piece that goes on from there starts no sentence.
fn next_sentence(text: &str, from: usize, limit: usize, sentences: bool) -> Piece {
    if !sentences {
        return Piece { end: limit, first: true, cut: false };
    }
    let scan = text.floor_char_boundary(from.saturating_add(SENTENCE_SCAN_BYTES).min(limit));
    let end = next_break(&text[..scan], from);
    Piece { end, first: true, cut: end == scan && scan < limit }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

/// The passages of the whole of `text`.
pub fn chunk_text(text: &str, config: &ChunkConfig, counter: &mut impl TokenCounter) -> Chunked {
    let mut chunker = Chunker::new(text, config);
    let mut passages = Vec::new();
    while chunker.step(counter, usize::MAX, &mut |p| passages.push(p)) == ChunkProgress::Pending {}
    Chunked { passages, dropped: chunker.dropped() }
}
