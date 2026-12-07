//! The cut to the model's maximum length (026 T069, FR-021), as the reference library of the static models makes it.
//!
//! For a model with a cap of `max_tokens`, the reference first keeps the first `max_tokens × chars_per_token`
//! characters of the text, `chars_per_token` being the median length in characters of the vocabulary's pieces (7 for the
//! two capped models of the list), then tokenizes that, keeps the first `max_tokens` ids, the unknown token counted
//! among them, and then drops the unknown token if the model says so. That is the order of the reference's pinned
//! environment (its library's Rust tokenizer 0.6.0), measured on texts with unknown words before the cap: the source
//! of version 0.2.1 that research.md R6 reads drops first and caps after, which keeps more ids. A text is counted as
//! cut when either step leaves something out: characters past the first cut, or an id past the cap. The models
//! without a cap (the other two static models of the list, which the reference runs through a library that does not
//! cap) keep every id, the unknown token included.
//!
//! [`TruncatedTexts`] is the counter of cut texts the index publishes; it is a plain count owned by the core that
//! embeds, with nothing shared between threads.

/// The caps of a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most ids kept per text, or `None` for no cap.
    pub max_tokens: Option<usize>,
    /// Characters per token of the cut before tokenizing: the median length in characters of the vocabulary's pieces.
    pub chars_per_token: usize,
    /// Whether the unknown token is dropped from the ids.
    pub drop_unk: bool,
}

impl Limits {
    /// No cap, the unknown token kept.
    pub const NONE: Self = Self { max_tokens: None, chars_per_token: 0, drop_unk: false };

    /// The most characters of a text that are tokenized, or `None` for all of them: without a cap, or with
    /// `chars_per_token` 0, a model the reference tokenizes whole whose ids are still capped.
    pub fn max_chars(&self) -> Option<usize> {
        let per_token = Some(self.chars_per_token).filter(|&c| c > 0)?;
        self.max_tokens.map(|max| max.saturating_mul(per_token))
    }

    /// The part of `text` that is tokenized, and whether characters were left out.
    pub fn char_cut<'t>(&self, text: &'t str) -> (&'t str, bool) {
        let Some(max) = self.max_chars() else {
            return (text, false);
        };
        match text.char_indices().nth(max) {
            Some((at, _)) => (&text[..at], true),
            None => (text, false),
        }
    }
}

/// The median length in characters of the pieces, as the reference computes it for [`Limits::chars_per_token`]: the
/// lengths sorted, the one at half the count. The pieces are those of the model's vocabulary, the added tokens left
/// out. Characters, not bytes: measured on the reference's pinned environment, the multilingual Unigram vocabulary of
/// the list gives 7, its median in characters, where its median in bytes is 11 («▁» is three bytes).
pub fn median_piece_chars<'p>(pieces: impl Iterator<Item = &'p str>) -> usize {
    let mut lens: Vec<usize> = pieces.map(|p| p.chars().count()).collect();
    lens.sort_unstable();
    lens.get(lens.len() / 2).copied().unwrap_or(1)
}

/// What becomes of an id the model gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// It is kept.
    Keep,
    /// It is within the cap, but it is the unknown token and the model drops it.
    Drop,
    /// The cap is full and this id is past it: the text is cut and nothing more is kept.
    Full,
}

/// The ids of one text so far: those within the cap and those of them kept.
#[derive(Debug, Clone, Copy)]
pub struct Counter {
    limits: Limits,
    unk_id: u32,
    seen: usize,
    kept: usize,
    full: bool,
}

impl Counter {
    /// A text that starts, for a model whose unknown token is `unk_id`.
    pub fn new(limits: Limits, unk_id: u32) -> Self {
        Self { limits, unk_id, seen: 0, kept: 0, full: false }
    }

    /// What becomes of `id`, the next id of the text.
    pub fn offer(&mut self, id: u32) -> Offer {
        if self.full {
            return Offer::Full;
        }
        if self.limits.max_tokens.is_some_and(|max| self.seen >= max) {
            self.full = true;
            return Offer::Full;
        }
        self.seen += 1;
        if self.limits.drop_unk && id == self.unk_id {
            return Offer::Drop;
        }
        self.kept += 1;
        Offer::Keep
    }

    /// Ids kept.
    pub fn kept(&self) -> usize {
        self.kept
    }

    /// Whether an id came past the cap.
    pub fn is_full(&self) -> bool {
        self.full
    }
}

/// The count of cut texts that the index publishes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TruncatedTexts {
    texts: u64,
}

impl TruncatedTexts {
    /// Counts one text, if it was cut.
    pub fn record(&mut self, truncated: bool) {
        self.texts += u64::from(truncated);
    }

    /// Cut texts so far.
    pub fn get(&self) -> u64 {
        self.texts
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
