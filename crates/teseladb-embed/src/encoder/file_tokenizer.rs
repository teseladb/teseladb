//! The tokenizer a node runs for a graph model, read from its model file (026 FR-020, FR-080, `contracts/encoder.md`,
//! «Entrada»): the settings of the descriptor and the tensors of the tokenizer, borrowed from the file, with the merges
//! of a BPE tokenizer read once ([`merges_of`]).
//!
//! The graph tokenizer puts the model's special tokens around the ids of each text; the input step takes them apart
//! ([`TextTokenizer::special_tokens`]) so that the prefix of the role goes inside them and the cut to `maxTokens`
//! keeps both ends.

use std::cell::RefCell;

use super::input::TextTokenizer;
use crate::executor::{
    TENSOR_ADDED_TOKENS, TENSOR_BPE_MERGES, TENSOR_CHARSMAP, TENSOR_UNIGRAM_SCORES,
    TENSOR_VOCABULARY,
};
use crate::tokenizer::bpe::Merges;
use crate::tokenizer::graph::{GraphScratch, GraphTokenizer, TokenizerTensors};
use crate::tokenizer::graph_settings::GraphTokenizerSettings;
use crate::tokenizer::stream::Scratch;
use crate::tokenizer::vocab::Vocab;
use crate::weights::descriptor::TokenizerKind;
use crate::weights::model_file::ModelFile;

/// The merges of the BPE tokenizer of `file`; `None` for a tokenizer of another kind.
///
/// # Errors
///
/// Why the vocabulary or the merges do not read.
pub fn merges_of(file: &ModelFile<'_>) -> Result<Option<Merges>, String> {
    if file.descriptor().tokenizer != TokenizerKind::Bpe {
        return Ok(None);
    }
    let vocabulary = tensor(file, TENSOR_VOCABULARY).ok_or("the file has no vocabulary")?;
    let pieces = Vocab::from_bytes(vocabulary).map_err(|e| e.to_string())?.len();
    let merges = tensor(file, TENSOR_BPE_MERGES).ok_or("the file has no BPE merges")?;
    Merges::from_bytes(merges, pieces).map(Some).map_err(|e| e.to_string())
}

fn tensor<'a>(file: &ModelFile<'a>, name: &str) -> Option<&'a [u8]> {
    file.tensor(name).map(|t| t.bytes())
}

/// The tokenizer of a graph model over its file.
pub struct FileTokenizer<'a> {
    tokenizer: GraphTokenizer<'a>,
    before: Vec<u32>,
    after: Vec<u32>,
    scratch: RefCell<GraphScratch>,
}

impl<'a> FileTokenizer<'a> {
    /// The tokenizer of `file`, with the `merges` [`merges_of`] read for a BPE one.
    ///
    /// # Errors
    ///
    /// Why the settings or the tensors of the tokenizer do not read.
    pub fn new(
        file: &ModelFile<'a>,
        merges: Option<&'a Merges>,
    ) -> Result<FileTokenizer<'a>, String> {
        let d = file.descriptor();
        let settings = GraphTokenizerSettings::from_descriptor(d).map_err(|e| e.to_string())?;
        let tensors = TokenizerTensors {
            vocabulary: tensor(file, TENSOR_VOCABULARY).ok_or("the file has no vocabulary")?,
            added_tokens: tensor(file, TENSOR_ADDED_TOKENS)
                .ok_or("the file has no added tokens")?,
            unigram_scores: tensor(file, TENSOR_UNIGRAM_SCORES),
            charsmap: tensor(file, TENSOR_CHARSMAP),
            merges,
        };
        let tokenizer =
            GraphTokenizer::new(&settings, d.max_tokens, tensors).map_err(|e| e.to_string())?;
        Ok(FileTokenizer {
            tokenizer,
            before: settings.post.cls_id.into_iter().collect(),
            after: settings.post.sep_id.into_iter().collect(),
            scratch: RefCell::new(GraphScratch::new()),
        })
    }
}

impl TextTokenizer for FileTokenizer<'_> {
    fn encode(&self, text: &str, max_tokens: usize, _: &mut Scratch, out: &mut Vec<u32>) -> bool {
        let mut ids = Vec::new();
        let summary = self.tokenizer.encode(text, &mut self.scratch.borrow_mut(), &mut ids);
        let end = ids.len().saturating_sub(self.after.len());
        let body = ids.get(self.before.len()..end).unwrap_or_default();
        out.extend_from_slice(&body[..body.len().min(max_tokens)]);
        summary.truncated || body.len() > max_tokens
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&self.before, &self.after)
    }
}
