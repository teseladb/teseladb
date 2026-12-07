//! The scalar settings of a static model's tokenizer, as the model file holds them in `architecture` under the keys
//! `tokenizer.*` (`contracts/model-catalog.md`, «Tensores de cada ejecutor»).
//!
//! Every tokenizer has the id of its unknown token and its cap (the characters per token of the cut before
//! tokenizing, 0 for none, and whether the unknown token is dropped); WordPiece has the four switches of the BERT
//! normalizer, the continuation prefix and the longest word; Unigram has the ASCII characters it spaces apart and
//! whether it folds white space, and, only when set, whether it cuts each word on its own. The conversion writes them with [`TokenizerSettings::parameters`] in a fixed order,
//! and the node reads them back with [`TokenizerSettings::from_descriptor`] from a file the reader already checked.

use super::max_length::Limits;
use super::normalize::BertNormalizer;
use crate::executor::{
    self, PARAM_TOKENIZER_CHARS_PER_TOKEN, PARAM_TOKENIZER_CHINESE_CHARS,
    PARAM_TOKENIZER_CLEAN_TEXT, PARAM_TOKENIZER_COLLAPSE_WHITESPACE,
    PARAM_TOKENIZER_CONTINUATION_PREFIX, PARAM_TOKENIZER_DROP_UNKNOWN, PARAM_TOKENIZER_LOWERCASE,
    PARAM_TOKENIZER_MAX_WORD_CHARS, PARAM_TOKENIZER_SPACED_ASCII, PARAM_TOKENIZER_STRIP_ACCENTS,
    PARAM_TOKENIZER_UNKNOWN_ID, PARAM_TOKENIZER_WORDS_APART,
};
use crate::weights::descriptor::{Descriptor, ParamValue, Parameter, TokenizerKind};
use crate::weights::model_file::ModelFileError;

/// The settings both tokenizers have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Common {
    /// Id of the unknown token.
    pub unknown_id: u32,
    /// Characters per token of the cut before tokenizing, 0 for a tokenizer without a cap.
    pub chars_per_token: u32,
    /// Whether the unknown token is dropped from the ids.
    pub drop_unknown: bool,
}

/// The settings of a static model's tokenizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenizerSettings<'a> {
    /// BERT normalizer, BERT pre-tokenizer and WordPiece.
    WordPiece {
        /// What both have.
        common: Common,
        /// The BERT normalizer's switches.
        normalizer: BertNormalizer,
        /// Prefix of a piece that continues a word.
        continuation_prefix: &'a str,
        /// Longest word in characters.
        max_word_chars: u32,
    },
    /// Charsmap and spacing, Metaspace and Unigram.
    Unigram {
        /// What both have.
        common: Common,
        /// The ASCII characters spaced apart, each once ([`ascii_mask`] gives their mask).
        spaced_ascii: &'a str,
        /// Fold runs of white space and strip the ends.
        collapse_whitespace: bool,
        /// Cut each word on its own, from score 0, as the original does after a split on white space.
        words_apart: bool,
    },
}

fn uint(key: &'static str, value: u64) -> Parameter<'static> {
    Parameter { key, value: ParamValue::UInt(value) }
}

fn flag(key: &'static str, value: bool) -> Parameter<'static> {
    uint(key, u64::from(value))
}

impl<'a> TokenizerSettings<'a> {
    /// The algorithm.
    #[must_use]
    pub fn kind(&self) -> TokenizerKind {
        match self {
            TokenizerSettings::WordPiece { .. } => TokenizerKind::WordPiece,
            TokenizerSettings::Unigram { .. } => TokenizerKind::Unigram,
        }
    }

    /// What both tokenizers have.
    #[must_use]
    pub fn common(&self) -> Common {
        match self {
            TokenizerSettings::WordPiece { common, .. }
            | TokenizerSettings::Unigram { common, .. } => *common,
        }
    }

    /// The caps of a model whose longest input is `max_tokens`: its ids are capped there, and the text is cut in
    /// characters first only when the tokenizer has a cut.
    #[must_use]
    pub fn limits(&self, max_tokens: u32) -> Limits {
        let c = self.common();
        Limits {
            max_tokens: Some(max_tokens as usize),
            chars_per_token: c.chars_per_token as usize,
            drop_unk: c.drop_unknown,
        }
    }

    /// The settings as parameters of `architecture`, in the order the conversion writes them.
    #[must_use]
    pub fn parameters(&self) -> Vec<Parameter<'a>> {
        let c = self.common();
        let mut out = vec![
            uint(PARAM_TOKENIZER_UNKNOWN_ID, u64::from(c.unknown_id)),
            uint(PARAM_TOKENIZER_CHARS_PER_TOKEN, u64::from(c.chars_per_token)),
            flag(PARAM_TOKENIZER_DROP_UNKNOWN, c.drop_unknown),
        ];
        match self {
            TokenizerSettings::WordPiece {
                normalizer,
                continuation_prefix,
                max_word_chars,
                ..
            } => {
                out.extend([
                    flag(PARAM_TOKENIZER_LOWERCASE, normalizer.lowercase),
                    flag(PARAM_TOKENIZER_STRIP_ACCENTS, normalizer.strip_accents),
                    flag(PARAM_TOKENIZER_CLEAN_TEXT, normalizer.clean_text),
                    flag(PARAM_TOKENIZER_CHINESE_CHARS, normalizer.handle_chinese_chars),
                    Parameter {
                        key: PARAM_TOKENIZER_CONTINUATION_PREFIX,
                        value: ParamValue::Text(continuation_prefix),
                    },
                    uint(PARAM_TOKENIZER_MAX_WORD_CHARS, u64::from(*max_word_chars)),
                ]);
            }
            TokenizerSettings::Unigram {
                spaced_ascii, collapse_whitespace, words_apart, ..
            } => {
                out.extend([
                    Parameter {
                        key: PARAM_TOKENIZER_SPACED_ASCII,
                        value: ParamValue::Text(spaced_ascii),
                    },
                    flag(PARAM_TOKENIZER_COLLAPSE_WHITESPACE, *collapse_whitespace),
                ]);
                // Written only when set, so that the files of the tokenizers that carry the sums are unchanged.
                if *words_apart {
                    out.push(flag(PARAM_TOKENIZER_WORDS_APART, true));
                }
            }
        }
        out
    }

    /// The settings of a static model's descriptor.
    ///
    /// # Errors
    ///
    /// [`ModelFileError::TokenizerNotRun`] for a tokenizer other than WordPiece and Unigram, and
    /// [`ModelFileError::MissingParameter`] or [`ModelFileError::InvalidParameter`] for a setting that is missing or
    /// out of its range, which a file the reader accepted does not have.
    pub fn from_descriptor(d: &Descriptor<'a>) -> Result<TokenizerSettings<'a>, ModelFileError> {
        let uint = |key: &'static str| {
            d.parameter(key)
                .ok_or(ModelFileError::MissingParameter(key))?
                .as_uint()
                .ok_or(ModelFileError::InvalidParameter(key))
        };
        let u32_of = |key: &'static str| {
            uint(key)
                .and_then(|v| u32::try_from(v).map_err(|_| ModelFileError::InvalidParameter(key)))
        };
        let flag = |key: &'static str| match uint(key)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ModelFileError::InvalidParameter(key)),
        };
        let common = Common {
            unknown_id: u32_of(PARAM_TOKENIZER_UNKNOWN_ID)?,
            chars_per_token: u32_of(PARAM_TOKENIZER_CHARS_PER_TOKEN)?,
            drop_unknown: flag(PARAM_TOKENIZER_DROP_UNKNOWN)?,
        };
        match d.tokenizer {
            TokenizerKind::WordPiece => {
                let continuation_prefix = d
                    .parameter(PARAM_TOKENIZER_CONTINUATION_PREFIX)
                    .ok_or(ModelFileError::MissingParameter(PARAM_TOKENIZER_CONTINUATION_PREFIX))?
                    .as_text()
                    .ok_or(ModelFileError::InvalidParameter(PARAM_TOKENIZER_CONTINUATION_PREFIX))?;
                Ok(TokenizerSettings::WordPiece {
                    common,
                    normalizer: BertNormalizer {
                        clean_text: flag(PARAM_TOKENIZER_CLEAN_TEXT)?,
                        handle_chinese_chars: flag(PARAM_TOKENIZER_CHINESE_CHARS)?,
                        strip_accents: flag(PARAM_TOKENIZER_STRIP_ACCENTS)?,
                        lowercase: flag(PARAM_TOKENIZER_LOWERCASE)?,
                    },
                    continuation_prefix,
                    max_word_chars: u32_of(PARAM_TOKENIZER_MAX_WORD_CHARS)?,
                })
            }
            TokenizerKind::Unigram => Ok(TokenizerSettings::Unigram {
                common,
                spaced_ascii: executor::spaced_ascii(d)?,
                collapse_whitespace: flag(PARAM_TOKENIZER_COLLAPSE_WHITESPACE)?,
                words_apart: match d.parameter(PARAM_TOKENIZER_WORDS_APART) {
                    None => false,
                    Some(_) => flag(PARAM_TOKENIZER_WORDS_APART)?,
                },
            }),
            TokenizerKind::Bpe => Err(ModelFileError::TokenizerNotRun {
                executor: executor::STATIC_NAME,
                tokenizer: d.tokenizer.code(),
            }),
        }
    }
}

/// The mask of code points of a text of distinct ASCII characters, `None` for any other text.
#[must_use]
pub fn ascii_mask(text: &str) -> Option<u128> {
    let mut mask = 0u128;
    for b in text.bytes() {
        if !b.is_ascii() || mask & (1 << b) != 0 {
            return None;
        }
        mask |= 1 << b;
    }
    Some(mask)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::executor::PARAM_SCALE;
    use crate::weights::descriptor::{Kind, Level, Pooling};

    fn descriptor<'a>(tokenizer: TokenizerKind, params: Vec<Parameter<'a>>) -> Descriptor<'a> {
        let mut architecture = vec![Parameter { key: PARAM_SCALE, value: ParamValue::Float(1.0) }];
        architecture.extend(params);
        Descriptor {
            name: "teseladb/settings-test",
            version: 1,
            level: Level::Static,
            kind: Kind::Embedding,
            executor: executor::STATIC_NAME,
            architecture,
            dimensions: 2,
            matryoshka_dimensions: vec![],
            tokenizer,
            tokenizer_version: 1,
            max_tokens: 512,
            pooling: Pooling::Mean,
            normalize: true,
            query_prefix: "",
            document_prefix: "",
            license: "MIT",
            origin: "test",
        }
    }

    fn wordpiece() -> TokenizerSettings<'static> {
        TokenizerSettings::WordPiece {
            common: Common { unknown_id: 100, chars_per_token: 0, drop_unknown: false },
            normalizer: BertNormalizer { strip_accents: false, ..BertNormalizer::BERT },
            continuation_prefix: "##",
            max_word_chars: 100,
        }
    }

    fn unigram() -> TokenizerSettings<'static> {
        TokenizerSettings::Unigram {
            common: Common { unknown_id: 1, chars_per_token: 7, drop_unknown: true },
            spaced_ascii: "!,.",
            collapse_whitespace: true,
            words_apart: false,
        }
    }

    fn unigram_words_apart() -> TokenizerSettings<'static> {
        match unigram() {
            TokenizerSettings::Unigram { common, spaced_ascii, collapse_whitespace, .. } => {
                TokenizerSettings::Unigram {
                    common,
                    spaced_ascii,
                    collapse_whitespace,
                    words_apart: true,
                }
            }
            other => other,
        }
    }

    #[test]
    fn the_settings_go_through_the_descriptor_unchanged() {
        for s in [wordpiece(), unigram(), unigram_words_apart()] {
            let d = descriptor(s.kind(), s.parameters());
            assert_eq!(TokenizerSettings::from_descriptor(&d).unwrap(), s);
        }
    }

    #[test]
    fn the_settings_are_written_in_a_fixed_order() {
        let keys: Vec<&str> = unigram().parameters().iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            [
                PARAM_TOKENIZER_UNKNOWN_ID,
                PARAM_TOKENIZER_CHARS_PER_TOKEN,
                PARAM_TOKENIZER_DROP_UNKNOWN,
                PARAM_TOKENIZER_SPACED_ASCII,
                PARAM_TOKENIZER_COLLAPSE_WHITESPACE,
            ]
        );
        assert_eq!(wordpiece().parameters().len(), 9);
        let keys: Vec<&str> = unigram_words_apart().parameters().iter().map(|p| p.key).collect();
        assert_eq!(keys.last(), Some(&PARAM_TOKENIZER_WORDS_APART));
        assert_eq!(keys.len(), 6);
    }

    #[test]
    fn words_apart_is_a_switch() {
        let mut params = unigram().parameters();
        params.push(Parameter { key: PARAM_TOKENIZER_WORDS_APART, value: ParamValue::UInt(2) });
        let d = descriptor(TokenizerKind::Unigram, params);
        assert_eq!(
            TokenizerSettings::from_descriptor(&d),
            Err(ModelFileError::InvalidParameter(PARAM_TOKENIZER_WORDS_APART))
        );
    }

    #[test]
    fn a_tokenizer_without_a_cut_caps_its_ids_only() {
        assert_eq!(
            wordpiece().limits(512),
            Limits { max_tokens: Some(512), chars_per_token: 0, drop_unk: false }
        );
        assert_eq!(
            unigram().limits(512),
            Limits { max_tokens: Some(512), chars_per_token: 7, drop_unk: true }
        );
    }

    #[test]
    fn the_mask_of_the_spaced_characters() {
        assert_eq!(ascii_mask("!."), Some((1 << b'!') | (1 << b'.')));
        assert_eq!(ascii_mask(""), Some(0));
        assert_eq!(ascii_mask("!!"), None);
        assert_eq!(ascii_mask("é"), None);
    }
}
