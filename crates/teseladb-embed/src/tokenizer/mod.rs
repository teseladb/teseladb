//! Tokenizers: normalization, vocabulary, WordPiece, BPE and Unigram, run in steps.
//!
//! - [`tables`], the Unicode tables the generator writes (026 T064), and [`unicode`], their lookups.
//! - [`grapheme`], the grapheme clusters of UAX #29, the unit the precompiled normalizer maps.
//! - [`vocab`], the vocabulary as a double-array trie over the model file's bytes.
//! - [`normalize`], the BERT normalizer, the precompiled charsmap and the spacing of the Unigram models (026 T065).
//! - [`wordpiece`] and [`unigram`], the two algorithms of the level-1 list (026 T067).
//! - [`added`], the special tokens found in the raw text, and [`stream`], the tokenizer run in steps (026 T068).
//! - [`max_length`], the cut to the model's maximum length and the count of cut texts (026 T069).
//! - [`settings`], the scalar settings of a static model's tokenizer as its model file holds them, and
//!   [`graph_settings`], those of a graph model's.

use crate::weights::descriptor::TokenizerKind;

/// The version of this crate's WordPiece tokenizer (026 FR-017, FR-019): a model file's descriptor and an index's pin
/// carry it with the algorithm, and it goes up whenever some text would get other ids.
pub const WORDPIECE_VERSION: u32 = 1;
/// The version of this crate's Unigram tokenizer, under the same rule.
pub const UNIGRAM_VERSION: u32 = 1;
/// The version of this crate's BPE tokenizer, under the same rule.
pub const BPE_VERSION: u32 = 1;
/// The tokenizers a node announces and an index pins, each algorithm with its version. BPE, which only graph models
/// run, joins them when the node runs graph models (the server's list of tokenizers changes with it).
pub const IMPLEMENTED: [(TokenizerKind, u32); 2] =
    [(TokenizerKind::WordPiece, WORDPIECE_VERSION), (TokenizerKind::Unigram, UNIGRAM_VERSION)];

pub mod added;
pub mod bpe;
pub mod graph;
pub mod graph_settings;
pub mod grapheme;
pub mod max_length;
pub mod normalize;
pub mod settings;
pub mod split;
pub mod stream;
#[rustfmt::skip]
pub mod tables;
pub mod unicode;
pub mod unigram;
pub mod vocab;
pub mod wordpiece;

#[cfg(test)]
pub(crate) mod tests;
