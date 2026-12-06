//! A document's text read after its model's document prefix without the two copied together (026 FR-024, FR-028,
//! T138).
//!
//! The ids of `prefix + text` come from two strings: a head, the prefix and the first bytes of the text, which the
//! caller copies into a buffer whose size does not depend on the text, and the rest of the text, read in place. The
//! head ends where the joined string has a unit boundary (a character, a grapheme cluster the charsmap reads whole,
//! or an added token) past the prefix: [`Tokenizer::fill_head`] finds it by reading the joined head one unit at a
//! time. The stream reads the head up to that boundary and only looks past it ([`Tokenizer::start_head`]), the bytes
//! after it being those of the joined string; there the word in progress, the part and the charsmap's cursor go on
//! into the rest ([`Tokenizer::continue_into`]) as they go on in the joined string, and what comes after the boundary
//! looks only forward. The cut in characters counts the head's characters before the rest's.

use super::{LOOKAHEAD, Place, Progress, Scratch, Tokenizer};

/// Bytes past a unit's start that a step reads besides an added token that starts there: the charsmap's lookahead
/// and the longest character.
const UNIT_READ: usize = LOOKAHEAD + 4;

/// Where [`Tokenizer::fill_head`] cut a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadCut {
    /// The byte of the text where the rest starts.
    pub rest_from: usize,
    /// The byte of the head where the rest goes on; `None` when the head holds all of the text that is read.
    stop: Option<usize>,
}

impl Tokenizer<'_> {
    /// Fills `head` with `prefix` and the first bytes of `text`, and says where the rest of `text` goes on. The head
    /// holds at most `prefix` and twice the bytes a unit reads ahead; `scratch` is left as a new text leaves it.
    pub fn fill_head(
        &self,
        prefix: &str,
        text: &str,
        scratch: &mut Scratch,
        head: &mut String,
    ) -> HeadCut {
        head.clear();
        head.push_str(prefix);
        let margin = UNIT_READ + self.added.longest();
        let mut take = text.len().min(2 * margin);
        while !text.is_char_boundary(take) {
            take += 1;
        }
        head.push_str(&text[..take]);
        let whole = HeadCut { rest_from: text.len(), stop: None };
        // The whole text, or every character the cut keeps, is in the head.
        if take == text.len() || self.limits.char_cut(head).1 {
            return whole;
        }
        let mut stream = self.stream(head, scratch);
        loop {
            if stream.pos >= prefix.len() {
                let at = stream.pos;
                return HeadCut { rest_from: at - prefix.len(), stop: Some(at) };
            }
            // One unit a step. The cap on the ids ends the text inside the head.
            if let Progress::Done(_) = stream.step(self, 1, &mut |_| {}) {
                return whole;
            }
        }
    }

    /// The place at the start of `head`, which [`Tokenizer::fill_head`] filled and cut as `cut`.
    pub fn start_head(&self, head: &str, cut: HeadCut, scratch: &mut Scratch) -> Place {
        Place { stop: cut.stop, ..self.start(head, scratch) }
    }

    /// The place at the start of `rest`, the text past the head's stop, from `place`, where the stream over `head`
    /// stopped. The cut in characters keeps of `rest` what the head's characters left of it.
    pub fn continue_into(&self, place: Place, head: &str, rest: &str) -> Place {
        let read = &head[..place.pos];
        let (kept, char_cut) = match self.limits.max_chars() {
            None => (rest.len(), false),
            Some(max) => {
                let left = max.saturating_sub(read.chars().count());
                rest.char_indices().nth(left).map_or((rest.len(), false), |(at, _)| (at, true))
            }
        };
        Place { end: kept, pos: 0, char_cut, stop: None, ..place }
    }
}

impl Place {
    /// Whether the stream over a head stopped where the rest of the text goes on.
    pub fn at_stop(&self) -> bool {
        self.stop.is_some_and(|stop| self.pos >= stop)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
