//! The sentences of UAX #29 (026 T123, FR-022), over Sentence_Break of Unicode 17.0.0 in
//! [`tables::SENTENCE`], which `tools/teseladb-unicodegen` writes from the files of `scripts/unicode-embed.sha256`.
//!
//! [`next_break`] reads forward from a boundary with the rules SB3 to SB11 and keeps no more than the rules look at:
//! whether the sentence ends in a terminator, whether that one is ATerm and had a letter before it, and whether
//! closing marks or spaces followed. SB8 looks ahead for a lowercase letter; the look is cut at
//! [`LOOKAHEAD_BYTES`], past which the text is read as if no lowercase letter came, so a step never reads more than
//! that beyond the boundary it finds. The official `SentenceBreakTest.txt` passes whole.
//!
//! [`tables::SENTENCE`]: crate::tokenizer::tables::SENTENCE

use crate::tokenizer::tables::{
    SB_ATERM, SB_CLOSE, SB_CR, SB_EXTEND, SB_FORMAT, SB_LF, SB_LOWER, SB_NUMERIC, SB_OLETTER,
    SB_SCONTINUE, SB_SEP, SB_SP, SB_STERM, SB_UPPER,
};
use crate::tokenizer::unicode::sentence_break;

/// The most bytes SB8 reads ahead for a lowercase letter. Under Miri, which interprets the tests one instruction at a
/// time and takes milliseconds per character, 512, so that a test of a text past the look-ahead reads half a kilobyte
/// and not the 4 KiB of a build.
pub const LOOKAHEAD_BYTES: usize = if cfg!(miri) { 512 } else { 4096 };

/// What follows the terminator of a sentence that may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum After {
    /// The terminator itself.
    Term,
    /// Closing marks after it.
    Close,
    /// Spaces after it and its closing marks.
    Sp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Inside a sentence.
    Other,
    /// After CR: LF joins it, anything else breaks.
    Cr,
    /// After a paragraph separator: the next character starts a sentence.
    ParaSep,
    /// After an STerm or ATerm.
    Term {
        /// The terminator is ATerm.
        aterm: bool,
        /// An Upper or Lower letter came right before the ATerm (SB7).
        letter_before: bool,
        /// What came after it.
        after: After,
    },
}

fn is_para_sep(p: u8) -> bool {
    p == SB_SEP || p == SB_CR || p == SB_LF
}

fn is_sterm(p: u8) -> bool {
    p == SB_STERM || p == SB_ATERM
}

/// SB8: from `from`, the first character that is not OLetter, Upper, Lower, ParaSep or SATerm is Lower.
fn lowercase_ahead(text: &str, from: usize) -> bool {
    let end = from.saturating_add(LOOKAHEAD_BYTES);
    for (at, c) in text[from..].char_indices() {
        if from + at >= end {
            return false;
        }
        let p = sentence_break(c);
        if p == SB_LOWER {
            return true;
        }
        if p == SB_OLETTER || p == SB_UPPER || is_para_sep(p) || is_sterm(p) {
            return false;
        }
    }
    false
}

/// Whether there is no break before a character of property `p` at `at`, after a terminator (SB6 to SB11).
fn joins_after_term(
    text: &str,
    at: usize,
    p: u8,
    aterm: bool,
    letter_before: bool,
    after: After,
) -> bool {
    if aterm && after == After::Term && (p == SB_NUMERIC || (letter_before && p == SB_UPPER)) {
        return true;
    }
    if aterm && lowercase_ahead(text, at) {
        return true;
    }
    if p == SB_SCONTINUE || is_sterm(p) {
        return true;
    }
    if after != After::Sp && (p == SB_CLOSE || p == SB_SP || is_para_sep(p)) {
        return true;
    }
    p == SB_SP || is_para_sep(p)
}

/// The state after a character of property `p` that did not break.
fn next_state(state: State, p: u8, last: u8) -> State {
    match p {
        SB_CR => State::Cr,
        SB_LF | SB_SEP => State::ParaSep,
        SB_ATERM => State::Term {
            aterm: true,
            letter_before: last == SB_UPPER || last == SB_LOWER,
            after: After::Term,
        },
        SB_STERM => State::Term { aterm: false, letter_before: false, after: After::Term },
        SB_CLOSE => match state {
            State::Term { aterm, letter_before, after: After::Term | After::Close } => {
                State::Term { aterm, letter_before, after: After::Close }
            }
            _ => State::Other,
        },
        SB_SP => match state {
            State::Term { aterm, letter_before, .. } => {
                State::Term { aterm, letter_before, after: After::Sp }
            }
            _ => State::Other,
        },
        _ => State::Other,
    }
}

/// The end of the sentence that starts at `from`, a boundary of `text`: the next sentence boundary, or the length
/// of the text. `from` at the end gives the end.
pub fn next_break(text: &str, from: usize) -> usize {
    let mut chars = text[from..].char_indices();
    let Some((_, first)) = chars.next() else {
        return text.len();
    };
    let p = sentence_break(first);
    let mut state = next_state(State::Other, p, 0);
    let mut last = p;
    for (offset, c) in chars {
        let at = from + offset;
        let p = sentence_break(c);
        match state {
            State::ParaSep => return at,
            State::Cr if p != SB_LF => return at,
            _ => {}
        }
        // SB5: Extend and Format belong to the character before them.
        if (p == SB_EXTEND || p == SB_FORMAT) && state != State::Cr {
            continue;
        }
        if let State::Term { aterm, letter_before, after } = state
            && !joins_after_term(text, at, p, aterm, letter_before, after)
        {
            return at;
        }
        state = next_state(state, p, last);
        last = p;
    }
    text.len()
}
