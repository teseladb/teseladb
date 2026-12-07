//! A static model built from its model file (026 FR-013, FR-019, FR-039, `contracts/model-catalog.md`, «Tensores de
//! cada ejecutor»): the level-1 tokenizer and the table of rows, over the file's bytes.
//!
//! [`StaticModelFile::from_model`] checks once, when the node loads the file, everything the reader does not: that
//! the vocabulary, the Unigram scores, the character map and the added tokens are what their readers take, that the
//! pieces and the added tokens are rows of the table, and that the tokenizer and the table build. It keeps where each
//! tensor lies in the file and the settings, and no byte of the tensors. [`StaticModelFile::tokenizer`],
//! [`StaticModelFile::table`] and [`StaticModelFile::query_model`] then lend views of the same bytes in constant time
//! for each query or document: no tensor is copied, and the lowest Unigram score and the UTF-8 of the character map
//! are not computed again.

use std::fmt;
use std::ops::Range;

use super::kernels::{RowSums, int8_rows};
use super::{StaticModelError, StaticTableView};
use crate::executor::{
    Executor, PARAM_SCALE, TENSOR_ADDED_TOKENS, TENSOR_CHARSMAP, TENSOR_EMBEDDINGS,
    TENSOR_TOKEN_WEIGHTS, TENSOR_UNIGRAM_SCORES, TENSOR_VOCABULARY,
};
use crate::query::StaticQueryModel;
use crate::tokenizer::added::{AddedTokenError, AddedTokens};
use crate::tokenizer::max_length::Limits;
use crate::tokenizer::normalize::{BertNormalizer, Charsmap, CharsmapError, MetaspaceNormalizer};
use crate::tokenizer::settings::{TokenizerSettings, ascii_mask};
use crate::tokenizer::stream::{Pipeline, Tokenizer, TokenizerError};
use crate::tokenizer::unigram::{Scores, Unigram, UnigramError};
use crate::tokenizer::vocab::{Vocab, VocabError};
use crate::tokenizer::wordpiece::WordPiece;
use crate::weights::model_file::{ModelFile, ModelFileError};

/// Why a model file does not give a static model.
#[derive(Debug, Clone, PartialEq)]
pub enum StaticFileError {
    /// The file's executor is not `static`.
    NotStatic(String),
    /// The reader refused the file, or a setting of its tokenizer.
    File(ModelFileError),
    /// The vocabulary is not a trie this node reads.
    Vocab(VocabError),
    /// The Unigram scores do not make a model.
    Unigram(UnigramError),
    /// The character map is not one this node reads.
    Charsmap(CharsmapError),
    /// The added tokens are not a list this node reads.
    AddedTokens(AddedTokenError),
    /// The tokenizer does not build.
    Tokenizer(TokenizerError),
    /// The table does not build.
    Table(StaticModelError),
    /// The vocabulary has more pieces than the table has rows.
    VocabularyOverRows {
        /// Pieces of the vocabulary.
        pieces: usize,
        /// Rows of the table.
        rows: usize,
    },
    /// An added token's id is not a row of the table.
    AddedTokenOutOfRange {
        /// The id.
        id: u32,
        /// Rows of the table.
        rows: usize,
    },
    /// The bytes lent are not those of the file the model was read from.
    OtherBytes,
}

impl fmt::Display for StaticFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StaticFileError::NotStatic(e) => write!(f, "executor {e} is not the static model's"),
            StaticFileError::File(e) => write!(f, "{e}"),
            StaticFileError::Vocab(e) => write!(f, "vocabulary: {e}"),
            StaticFileError::Unigram(e) => write!(f, "Unigram scores: {e}"),
            StaticFileError::Charsmap(e) => write!(f, "character map: {e}"),
            StaticFileError::AddedTokens(e) => write!(f, "added tokens: {e}"),
            StaticFileError::Tokenizer(e) => write!(f, "tokenizer: {e}"),
            StaticFileError::Table(e) => write!(f, "table: {e}"),
            StaticFileError::VocabularyOverRows { pieces, rows } => {
                write!(f, "a vocabulary of {pieces} pieces for a table of {rows} rows")
            }
            StaticFileError::AddedTokenOutOfRange { id, rows } => {
                write!(f, "added token {id} outside a table of {rows} rows")
            }
            StaticFileError::OtherBytes => {
                f.write_str("the bytes are not those of the model file that was read")
            }
        }
    }
}

impl std::error::Error for StaticFileError {}

impl From<ModelFileError> for StaticFileError {
    fn from(e: ModelFileError) -> StaticFileError {
        StaticFileError::File(e)
    }
}

/// The tokenizer's part that differs by kind, with what it borrows as places in the file.
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    WordPiece {
        normalizer: BertNormalizer,
        prefix: Box<[u8]>,
        max_word_chars: usize,
    },
    Unigram {
        scores: Range<usize>,
        /// `None` for a tokenizer without a character map (an empty tensor).
        charsmap: Option<Range<usize>>,
        min_score: f64,
        spaced_ascii: u128,
        collapse_whitespace: bool,
        words_apart: bool,
    },
}

/// A static model read from its model file: where its tensors lie in the file and its settings.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticModelFile {
    len: usize,
    digest: [u8; 32],
    rows: Range<usize>,
    weights: Range<usize>,
    vocab: Range<usize>,
    added: Range<usize>,
    kind: Kind,
    unk_id: u32,
    limits: Limits,
    dimensions: usize,
    matryoshka: Vec<u32>,
    scale: f32,
    normalize: bool,
    query_prefix: Box<str>,
    document_prefix: Box<str>,
}

impl StaticModelFile {
    /// Reads and checks a static model's file whole ([`ModelFile::parse`], its SHA-256 included).
    ///
    /// # Errors
    ///
    /// The first reason the file is refused, see [`StaticFileError`].
    pub fn read(data: &[u8]) -> Result<StaticModelFile, StaticFileError> {
        let model = ModelFile::parse(data)?;
        StaticModelFile::from_model(&model, data)
    }

    /// The static model of `model`, which [`ModelFile::parse`] read from `data`.
    ///
    /// # Errors
    ///
    /// The first reason the file is refused, see [`StaticFileError`].
    pub fn from_model(
        model: &ModelFile<'_>,
        data: &[u8],
    ) -> Result<StaticModelFile, StaticFileError> {
        if model.executor() != Executor::Static {
            return Err(StaticFileError::NotStatic(model.executor().name().to_owned()));
        }
        let d = model.descriptor();
        let place = |name: &'static str| -> Result<Range<usize>, StaticFileError> {
            let t = model.tensor(name).ok_or(ModelFileError::MissingTensor(name))?;
            let start = usize::try_from(t.offset())
                .map_err(|_| ModelFileError::TensorOutOfBounds(name.to_owned()))?;
            let range = start..start + t.bytes().len();
            // The tensor is a view of `data` at its offset: `model` was read from these very bytes.
            match data.get(range.clone()) {
                Some(b) if std::ptr::eq(b, t.bytes()) => Ok(range),
                _ => Err(StaticFileError::OtherBytes),
            }
        };
        let settings = TokenizerSettings::from_descriptor(d)?;
        let kind = match &settings {
            TokenizerSettings::WordPiece {
                normalizer,
                continuation_prefix,
                max_word_chars,
                ..
            } => Kind::WordPiece {
                normalizer: *normalizer,
                prefix: continuation_prefix.as_bytes().into(),
                max_word_chars: *max_word_chars as usize,
            },
            TokenizerSettings::Unigram {
                spaced_ascii, collapse_whitespace, words_apart, ..
            } => {
                let charsmap = place(TENSOR_CHARSMAP)?;
                Kind::Unigram {
                    scores: place(TENSOR_UNIGRAM_SCORES)?,
                    charsmap: (!charsmap.is_empty()).then_some(charsmap),
                    // Set below, once the scores are read.
                    min_score: 0.0,
                    spaced_ascii: ascii_mask(spaced_ascii).ok_or(
                        ModelFileError::InvalidParameter(
                            crate::executor::PARAM_TOKENIZER_SPACED_ASCII,
                        ),
                    )?,
                    collapse_whitespace: *collapse_whitespace,
                    words_apart: *words_apart,
                }
            }
        };
        let scale = d
            .parameter(PARAM_SCALE)
            .and_then(|v| v.as_f32())
            .ok_or(ModelFileError::InvalidParameter(PARAM_SCALE))?;
        let mut file = StaticModelFile {
            len: data.len(),
            digest: *model.digest(),
            rows: place(TENSOR_EMBEDDINGS)?,
            weights: place(TENSOR_TOKEN_WEIGHTS)?,
            vocab: place(TENSOR_VOCABULARY)?,
            added: place(TENSOR_ADDED_TOKENS)?,
            kind,
            unk_id: settings.common().unknown_id,
            limits: settings.limits(d.max_tokens),
            dimensions: d.dimensions as usize,
            matryoshka: d.matryoshka_dimensions.clone(),
            scale,
            normalize: d.normalize,
            query_prefix: d.query_prefix.into(),
            document_prefix: d.document_prefix.into(),
        };
        file.check(data)?;
        Ok(file)
    }

    /// The checks the views skip, run once: every reader over the whole of its bytes.
    fn check(&mut self, data: &[u8]) -> Result<(), StaticFileError> {
        let rows = self.table(data)?.vocabulary();
        let vocab = Vocab::from_bytes(&data[self.vocab.clone()]).map_err(StaticFileError::Vocab)?;
        if vocab.len() > rows {
            return Err(StaticFileError::VocabularyOverRows { pieces: vocab.len(), rows });
        }
        let added = AddedTokens::from_bytes(&data[self.added.clone()])
            .map_err(StaticFileError::AddedTokens)?;
        if let Some(t) = added.iter().find(|t| t.id as usize >= rows) {
            return Err(StaticFileError::AddedTokenOutOfRange { id: t.id, rows });
        }
        if let Kind::Unigram { scores, charsmap, min_score, .. } = &mut self.kind {
            let s = Scores::from_bytes(&data[scores.clone()]).map_err(StaticFileError::Unigram)?;
            *min_score = s.min();
            if let Some(c) = charsmap {
                Charsmap::from_bytes(&data[c.clone()]).map_err(StaticFileError::Charsmap)?;
            }
        }
        self.tokenizer(data)?;
        Ok(())
    }

    fn bytes<'b>(&self, data: &'b [u8], range: &Range<usize>) -> Result<&'b [u8], StaticFileError> {
        if data.len() != self.len {
            return Err(StaticFileError::OtherBytes);
        }
        data.get(range.clone()).ok_or(StaticFileError::OtherBytes)
    }

    /// The level-1 tokenizer over `data`, the bytes of the file this model was read from, with the model's longest
    /// input as its cap.
    ///
    /// # Errors
    ///
    /// [`StaticFileError::OtherBytes`] when `data` is not that file, and the error of a reader if it is not either.
    pub fn tokenizer<'b>(&'b self, data: &'b [u8]) -> Result<Tokenizer<'b>, StaticFileError> {
        let vocab =
            Vocab::from_bytes(self.bytes(data, &self.vocab)?).map_err(StaticFileError::Vocab)?;
        let added = AddedTokens::from_bytes(self.bytes(data, &self.added)?)
            .map_err(StaticFileError::AddedTokens)?;
        let pipeline = match &self.kind {
            Kind::WordPiece { normalizer, prefix, max_word_chars } => Pipeline::WordPiece {
                normalizer: *normalizer,
                model: WordPiece {
                    vocab,
                    unk_id: self.unk_id,
                    prefix,
                    max_input_chars_per_word: *max_word_chars,
                },
            },
            Kind::Unigram {
                scores,
                charsmap,
                min_score,
                spaced_ascii,
                collapse_whitespace,
                words_apart,
            } => {
                let scores = Scores::from_bytes(self.bytes(data, scores)?)
                    .map_err(StaticFileError::Unigram)?;
                let charsmap = match charsmap {
                    Some(c) => Some(
                        Charsmap::from_checked_bytes(self.bytes(data, c)?)
                            .map_err(StaticFileError::Charsmap)?,
                    ),
                    None => None,
                };
                Pipeline::Unigram {
                    normalizer: MetaspaceNormalizer {
                        charsmap,
                        spaced_ascii: *spaced_ascii,
                        collapse_whitespace: *collapse_whitespace,
                    },
                    model: Unigram::with_min_score(vocab, scores, self.unk_id, *min_score)
                        .map_err(StaticFileError::Unigram)?
                        .with_words_apart(*words_apart),
                }
            }
        };
        Tokenizer::new(pipeline, added, self.limits).map_err(StaticFileError::Tokenizer)
    }

    /// The rows and weights of the tokens over `data`, the bytes of the file this model was read from.
    ///
    /// # Errors
    ///
    /// [`StaticFileError::OtherBytes`] when `data` is not that file.
    pub fn table<'b>(&self, data: &'b [u8]) -> Result<StaticTableView<'b>, StaticFileError> {
        StaticTableView::new(
            int8_rows(self.bytes(data, &self.rows)?),
            self.bytes(data, &self.weights)?,
            self.dimensions,
            self.scale,
            self.normalize,
        )
        .map_err(StaticFileError::Table)
    }

    /// The model as a query embeds with it, over `data`, the bytes of the file this model was read from.
    ///
    /// # Errors
    ///
    /// [`StaticFileError::OtherBytes`] when `data` is not that file.
    pub fn query_model<'b>(
        &'b self,
        data: &'b [u8],
        kernel: RowSums,
    ) -> Result<StaticQueryModel<'b>, StaticFileError> {
        Ok(StaticQueryModel {
            tokenizer: self.tokenizer(data)?,
            table: self.table(data)?,
            query_prefix: &self.query_prefix,
            kernel,
        })
    }

    /// The SHA-256 of the file, its identity in the catalog.
    #[must_use]
    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// Dimensions of the output.
    #[must_use]
    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    /// The Matryoshka dimensions, increasing; empty if the model has none.
    #[must_use]
    pub fn matryoshka_dimensions(&self) -> &[u32] {
        &self.matryoshka
    }

    /// The prefix of a document.
    #[must_use]
    pub fn document_prefix(&self) -> &str {
        &self.document_prefix
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
