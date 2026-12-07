//! The tokenizer of a level-1 model, run in steps (026 T068, FR-028).
//!
//! A [`Stream`] reads a borrowed text in steps of a byte budget. Between steps it keeps where it is and the state of
//! the word in progress, nothing of the text behind it: the word's normalized characters (at most
//! `max_input_chars_per_word` for WordPiece, which only counts past that; the Unigram word between two «▁», bounded
//! by the model's cut in characters), the grapheme cluster being read, the spaces waiting to be written and the best
//! Unigram score at the last «▁». A step stops at the first unit boundary past its budget, so the ids do not depend
//! on where the steps cut. The ids go to the caller's closure as they come; [`Scratch`] holds the word and the
//! Unigram nodes and is reused from text to text, so a steady stream allocates nothing.
//!
//! The order is the reference's: the cut in characters of the capped models first ([`max_length`]), then the added
//! tokens in the raw text, each part between them normalized, pre-tokenized and cut into pieces on its own, then the
//! cap on the ids with the unknown token counted, and last the unknown token dropped.
//!
//! - WordPiece: the BERT normalizer, the BERT pre-tokenizer (white space splits, punctuation is a word of its own)
//!   and WordPiece.
//! - Unigram: the charsmap by grapheme cluster, the spacing and folding of [`MetaspaceNormalizer`], Metaspace (each
//!   space a «▁», one more at the start unless the part starts with one) and Unigram word by word between «▁».
//!
//! [`max_length`]: super::max_length

use std::fmt;

use super::added::AddedTokens;
use super::max_length::{Counter, Limits, Offer};
use super::normalize::{
    BertNormalizer, BertOut, CharsmapCursor, MetaspaceNormalizer, SpaceFolder, push_ordered,
};
use super::tables::{CLASS_BERT_PUNCTUATION, CLASS_WHITE_SPACE};
use super::unicode::class;
use super::unigram::{Lattice, Unigram};
use super::wordpiece::WordPiece;

/// The character Metaspace puts for a space and before a part.
pub const METASPACE: char = '\u{2581}';
/// Bytes past a position within which an added token can end the string the charsmap reads: the whole grapheme
/// cluster it looks up is under six bytes, plus the character that reaches past them.
const LOOKAHEAD: usize = 16;

/// The normalizer, pre-tokenizer and model of a tokenizer.
#[derive(Debug, Clone, Copy)]
pub enum Pipeline<'a> {
    /// BERT normalizer, BERT pre-tokenizer and WordPiece.
    WordPiece {
        /// The normalizer.
        normalizer: BertNormalizer,
        /// The model.
        model: WordPiece<'a>,
    },
    /// Charsmap and spacing, Metaspace and Unigram.
    Unigram {
        /// The normalizer.
        normalizer: MetaspaceNormalizer<'a>,
        /// The model.
        model: Unigram<'a>,
    },
}

/// Why a tokenizer cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenizerError {
    /// A Unigram model without a cut in characters: its words, and the memory they take, would have no bound.
    UnboundedWord,
}

impl fmt::Display for TokenizerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnboundedWord => {
                write!(f, "a Unigram tokenizer needs a maximum length to bound its words")
            }
        }
    }
}

impl std::error::Error for TokenizerError {}

/// A tokenizer over borrowed model bytes.
#[derive(Debug, Clone, Copy)]
pub struct Tokenizer<'a> {
    pipeline: Pipeline<'a>,
    added: AddedTokens<'a>,
    limits: Limits,
}

/// What a text gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// Ids kept.
    pub tokens: usize,
    /// Whether the text was cut, in characters or in ids.
    pub truncated: bool,
}

/// Where a step left the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// There is more to read.
    Pending,
    /// The text is done.
    Done(Summary),
}

/// The memory of a stream that is reused from text to text: the word in progress and the Unigram nodes.
#[derive(Debug, Default)]
pub struct Scratch {
    word: String,
    lattice: Lattice,
}

impl Scratch {
    /// Empty scratch memory.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes of the memory it holds: the room of the word and of the Unigram nodes.
    pub fn bytes(&self) -> usize {
        self.word.capacity() + self.lattice.bytes()
    }
}

impl<'a> Tokenizer<'a> {
    /// The tokenizer of `pipeline` with its added tokens and caps.
    pub fn new(
        pipeline: Pipeline<'a>,
        added: AddedTokens<'a>,
        limits: Limits,
    ) -> Result<Self, TokenizerError> {
        if matches!(pipeline, Pipeline::Unigram { .. }) && limits.max_chars().is_none() {
            return Err(TokenizerError::UnboundedWord);
        }
        Ok(Self { pipeline, added, limits })
    }

    /// The normalizer, pre-tokenizer and model.
    pub fn pipeline(&self) -> &Pipeline<'a> {
        &self.pipeline
    }

    /// The caps.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The id of the unknown token.
    pub fn unk_id(&self) -> u32 {
        match &self.pipeline {
            Pipeline::WordPiece { model, .. } => model.unk_id,
            Pipeline::Unigram { model, .. } => model.unk_id(),
        }
    }

    /// A stream over `text`, which `step` reads with this tokenizer.
    pub fn stream<'t, 's>(&self, text: &'t str, scratch: &'s mut Scratch) -> Stream<'t, 's> {
        let place = self.start(text, scratch);
        self.resume(text, place, scratch)
    }

    /// The place of a new text at its start, with the word in progress of `scratch` emptied. The cut in characters
    /// is the only pass over the text that is not a step, and it reads at most the characters that are kept.
    pub fn start(&self, text: &str, scratch: &mut Scratch) -> Place {
        let (kept, char_cut) = self.limits.char_cut(text);
        scratch.word.clear();
        Place {
            end: kept.len(),
            pos: 0,
            char_cut,
            counter: Counter::new(self.limits, self.unk_id()),
            finished: false,
            stop: None,
            run: 0,
            word_chars: 0,
            too_long: false,
            content: false,
            base: 0.0,
            folder: SpaceFolder::default(),
            cursor: CharsmapCursor::default(),
        }
    }

    /// The stream over `text` at `place`, which [`Tokenizer::start`] or [`Stream::park`] gave for this same text
    /// with this tokenizer and `scratch`. It goes on from there without reading again what is behind.
    ///
    /// # Panics
    ///
    /// If `text` is shorter than the place's text, or its end is not a character boundary of `text`: the text is
    /// not the one the place belongs to.
    pub fn resume<'t, 's>(
        &self,
        text: &'t str,
        place: Place,
        scratch: &'s mut Scratch,
    ) -> Stream<'t, 's> {
        let Place {
            end,
            pos,
            char_cut,
            counter,
            finished,
            stop,
            run,
            word_chars,
            too_long,
            content,
            base,
            folder,
            cursor,
        } = place;
        Stream {
            text: &text[..end],
            pos,
            char_cut,
            scratch,
            counter,
            finished,
            stop,
            run,
            word_chars,
            too_long,
            content,
            base,
            folder,
            cursor,
        }
    }

    /// Appends the ids of the whole of `text` to `out`, in one go.
    pub fn encode(&self, text: &str, scratch: &mut Scratch, out: &mut Vec<u32>) -> Summary {
        let mut stream = self.stream(text, scratch);
        loop {
            if let Progress::Done(summary) = stream.step(self, usize::MAX, &mut |id| out.push(id)) {
                return summary;
            }
        }
    }
}

/// Where a stream stands in its text, without the text or the scratch memory: what a caller keeps between steps that
/// each borrow the text again (the embedding job, 026 T076). It is a few words; the word in progress stays in the
/// [`Scratch`].
#[derive(Debug, Clone, Copy)]
pub struct Place {
    /// The length in bytes of the text after the cut in characters.
    end: usize,
    pos: usize,
    char_cut: bool,
    counter: Counter,
    finished: bool,
    /// Where the text goes on in another string (a document's prefix and the head of its text, [`chain`]): the
    /// stream stops there with the word and the part open, and reads past it only as lookahead.
    stop: Option<usize>,
    run: usize,
    word_chars: usize,
    too_long: bool,
    content: bool,
    base: f64,
    folder: SpaceFolder,
    cursor: CharsmapCursor,
}

/// A text being tokenized in steps.
#[derive(Debug)]
pub struct Stream<'t, 's> {
    /// The text after the cut in characters.
    text: &'t str,
    pos: usize,
    char_cut: bool,
    scratch: &'s mut Scratch,
    counter: Counter,
    finished: bool,
    /// Where the text goes on in another string.
    stop: Option<usize>,
    /// WordPiece: where the run of marks since the last starter begins in the word.
    run: usize,
    /// WordPiece: characters of the word, counted past the cap too.
    word_chars: usize,
    /// WordPiece: the word is past the cap and is the unknown token.
    too_long: bool,
    /// Unigram: the part has had a character, so no «▁» is prepended any more.
    content: bool,
    /// Unigram: the best score at the last «▁» of the part.
    base: f64,
    folder: SpaceFolder,
    cursor: CharsmapCursor,
}

impl Stream<'_, '_> {
    /// The byte of the text the next step reads from.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Where the stream stands, to go on later with [`Tokenizer::resume`] over the same text.
    pub fn park(self) -> Place {
        Place {
            end: self.text.len(),
            pos: self.pos,
            char_cut: self.char_cut,
            counter: self.counter,
            finished: self.finished,
            stop: self.stop,
            run: self.run,
            word_chars: self.word_chars,
            too_long: self.too_long,
            content: self.content,
            base: self.base,
            folder: self.folder,
            cursor: self.cursor,
        }
    }

    /// Reads about `budget` bytes of the text (at least one unit, and the unit that crosses the budget whole) with
    /// `tokenizer`, the one that made the stream, and gives the ids that come out to `emit`.
    pub fn step<F: FnMut(u32)>(
        &mut self,
        tokenizer: &Tokenizer<'_>,
        budget: usize,
        emit: &mut F,
    ) -> Progress {
        let stop = self.pos.saturating_add(budget.max(1));
        loop {
            if self.counter.is_full() {
                self.finished = true;
            }
            if self.finished {
                return Progress::Done(Summary {
                    tokens: self.counter.kept(),
                    truncated: self.char_cut || self.counter.is_full(),
                });
            }
            if self.stop.is_some_and(|stop| self.pos >= stop) {
                // The text goes on in the next string ([`chain`]): the word and the part stay open.
                return Progress::Pending;
            }
            if self.pos >= self.text.len() {
                self.end_part(tokenizer, emit);
                self.finished = true;
                continue;
            }
            if self.pos >= stop {
                return Progress::Pending;
            }
            if let Some((len, id)) = tokenizer.added.match_at(self.text, self.pos) {
                self.end_part(tokenizer, emit);
                if self.counter.offer(id) == Offer::Keep {
                    emit(id);
                }
                self.pos += len;
                continue;
            }
            match tokenizer.pipeline {
                Pipeline::WordPiece { normalizer, model } => {
                    self.wordpiece_char(&normalizer, &model, emit)
                }
                Pipeline::Unigram { normalizer, model } => {
                    self.unigram_unit(tokenizer, &normalizer, &model, emit)
                }
            }
        }
    }

    /// The end of a part between added tokens: the word in progress is cut and the part's state starts over.
    fn end_part<F: FnMut(u32)>(&mut self, tokenizer: &Tokenizer<'_>, emit: &mut F) {
        match tokenizer.pipeline {
            Pipeline::WordPiece { model, .. } => self.flush_wordpiece(&model, emit),
            Pipeline::Unigram { model, .. } => {
                let Scratch { word, lattice } = &mut *self.scratch;
                flush_unigram(&model, word, lattice, &mut self.base, &mut self.counter, emit);
            }
        }
        self.content = false;
        self.base = 0.0;
        self.folder = SpaceFolder::default();
        self.cursor.reset();
    }

    fn wordpiece_char<F: FnMut(u32)>(
        &mut self,
        normalizer: &BertNormalizer,
        model: &WordPiece<'_>,
        emit: &mut F,
    ) {
        let Some(c) = self.text[self.pos..].chars().next() else {
            return;
        };
        self.pos += c.len_utf8();
        for item in normalizer.normalize_char(c) {
            match item {
                BertOut::Starter => self.run = self.scratch.word.len(),
                BertOut::Char { c, ccc } => {
                    let k = class(c);
                    if k & CLASS_WHITE_SPACE != 0 {
                        self.flush_wordpiece(model, emit);
                    } else if k & CLASS_BERT_PUNCTUATION != 0 {
                        self.flush_wordpiece(model, emit);
                        self.add_to_word(model, c, ccc);
                        self.flush_wordpiece(model, emit);
                    } else {
                        self.add_to_word(model, c, ccc);
                    }
                }
            }
        }
    }

    fn add_to_word(&mut self, model: &WordPiece<'_>, c: char, ccc: u8) {
        self.word_chars += 1;
        if self.word_chars > model.max_input_chars_per_word {
            self.too_long = true;
            return;
        }
        push_ordered(&mut self.scratch.word, &mut self.run, c, ccc);
    }

    fn flush_wordpiece<F: FnMut(u32)>(&mut self, model: &WordPiece<'_>, emit: &mut F) {
        if self.word_chars == 0 {
            return;
        }
        let counter = &mut self.counter;
        let mut keep = |id| {
            if counter.offer(id) == Offer::Keep {
                emit(id);
            }
        };
        if self.too_long {
            keep(model.unk_id);
        } else {
            model.tokenize_word(&self.scratch.word, &mut keep);
        }
        self.scratch.word.clear();
        self.word_chars = 0;
        self.too_long = false;
        self.run = 0;
    }

    fn unigram_unit<F: FnMut(u32)>(
        &mut self,
        tokenizer: &Tokenizer<'_>,
        normalizer: &MetaspaceNormalizer<'_>,
        model: &Unigram<'_>,
        emit: &mut F,
    ) {
        let Self { text, pos, scratch, counter, content, base, folder, cursor, .. } = self;
        let Scratch { word, lattice } = &mut **scratch;
        let mut metaspace = |c: char| {
            if c == ' ' || c == METASPACE {
                flush_unigram(model, word, lattice, base, counter, emit);
                word.push(METASPACE);
            } else {
                if !*content {
                    word.push(METASPACE);
                }
                word.push(c);
            }
            *content = true;
        };
        let mut push = |c: char| normalizer.fold(folder, c, &mut metaspace);
        match &normalizer.charsmap {
            Some(map) => {
                let end = tokenizer
                    .added
                    .next_match(text, *pos + 1, pos.saturating_add(LOOKAHEAD))
                    .unwrap_or(text.len());
                *pos = cursor.step(map, &text[..end], *pos, &mut push);
            }
            None => {
                if let Some(c) = text[*pos..].chars().next() {
                    *pos += c.len_utf8();
                    push(c);
                }
            }
        }
    }
}

/// Cuts the Unigram word in progress, if any, and carries its best score into `base`.
fn flush_unigram<F: FnMut(u32)>(
    model: &Unigram<'_>,
    word: &mut String,
    lattice: &mut Lattice,
    base: &mut f64,
    counter: &mut Counter,
    emit: &mut F,
) {
    if word.is_empty() {
        return;
    }
    *base = model.tokenize_word(word, *base, lattice, &mut |id| {
        if counter.offer(id) == Offer::Keep {
            emit(id);
        }
    });
    word.clear();
}

mod chain;
pub use chain::HeadCut;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
