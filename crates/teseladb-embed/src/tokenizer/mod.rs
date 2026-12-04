//! Tokenizers: normalization, vocabulary, WordPiece, BPE and Unigram, run in steps.
//!
//! - [`tables`], the Unicode tables the generator writes (026 T064), and [`unicode`], their lookups.
//! - [`grapheme`], the grapheme clusters of UAX #29, the unit the precompiled normalizer maps.
//! - [`vocab`], the vocabulary as a double-array trie over the model file's bytes.
//! - [`normalize`], the BERT normalizer, the precompiled charsmap and the spacing of the Unigram models (026 T065).

pub mod grapheme;
pub mod normalize;
#[rustfmt::skip]
pub mod tables;
pub mod unicode;
pub mod vocab;

#[cfg(test)]
mod tests;
