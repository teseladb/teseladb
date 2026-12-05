//! The tokenizer of a level-1 model as the reference data hold it (026 T063, T070, T075), read into the crate's
//! tokenizer.
//!
//! The compatibility repository writes these records from each model's `tokenizer.json`
//! (`embed/differential/tokenizer/model_data.py`) and reads them through this file too. Layout, little-endian, a blob
//! being a `u32` length and its bytes: the name (blob), the algorithm (`u32`: 0 WordPiece, 1 Unigram), the unknown
//! token's id, the token cap (0 for none), the characters per token of the cut before tokenizing, whether the unknown
//! token is dropped (all `u32`); the added tokens (`u32` count, each a blob and its `u32` id); the pieces (`u32` count,
//! each its `u32` id, its score as `f64` and the piece as a blob); the lowest score of the whole vocabulary (`f64`);
//! the precompiled charsmap of a Unigram model as the original's blob (empty for WordPiece).
//!
//! A record may carry only the pieces that some texts reach: WordPiece and Unigram look up only pieces that are
//! substrings of the normalized text, so the subset gives the same ids for those texts as the whole vocabulary.

use teseladb_embed::tokenizer::added::{AddedToken, AddedTokens};
use teseladb_embed::tokenizer::max_length::Limits;
use teseladb_embed::tokenizer::normalize::{BertNormalizer, Charsmap, MetaspaceNormalizer};
use teseladb_embed::tokenizer::stream::{Pipeline, Tokenizer};
use teseladb_embed::tokenizer::unigram::{Scores, Unigram};
use teseladb_embed::tokenizer::vocab::{Vocab, build};
use teseladb_embed::tokenizer::wordpiece::WordPiece;

/// The WordPiece continuation prefix of the BERT vocabularies of the list.
pub const CONTINUATION: &[u8] = b"##";
/// The longest word WordPiece takes, in characters, in the BERT vocabularies of the list.
pub const MAX_WORD_CHARS: usize = 100;
/// The algorithm code of WordPiece in a record.
pub const KIND_WORDPIECE: u32 = 0;
/// The algorithm code of Unigram in a record.
pub const KIND_UNIGRAM: u32 = 1;

/// A cursor over little-endian bytes.
pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// A reader at the start of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    /// The next `n` bytes.
    pub fn take(&mut self, n: usize) -> &'a [u8] {
        let out = &self.bytes[self.at..self.at + n];
        self.at += n;
        out
    }

    /// A `u32`.
    pub fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().unwrap())
    }

    /// A `u64`.
    pub fn u64(&mut self) -> u64 {
        u64::from_le_bytes(self.take(8).try_into().unwrap())
    }

    /// An `f64`.
    pub fn f64(&mut self) -> f64 {
        f64::from_le_bytes(self.take(8).try_into().unwrap())
    }

    /// A blob: a `u32` length and its bytes.
    pub fn blob(&mut self) -> &'a [u8] {
        let n = self.u32() as usize;
        self.take(n)
    }

    /// A blob that is UTF-8.
    pub fn string(&mut self) -> String {
        String::from_utf8(self.blob().to_vec()).unwrap()
    }

    /// An unsigned LEB128 number.
    pub fn varint(&mut self) -> u64 {
        let mut value = 0u64;
        let mut shift = 0;
        loop {
            let byte = self.take(1)[0];
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }

    /// Whether every byte was read.
    pub fn at_end(&self) -> bool {
        self.at == self.bytes.len()
    }
}

/// The tokenizer data of one model.
pub struct ModelData {
    /// The record's name.
    pub name: String,
    /// Whether the algorithm is Unigram (WordPiece otherwise).
    pub unigram: bool,
    /// The unknown token's id.
    pub unk_id: u32,
    /// The caps.
    pub limits: Limits,
    /// The added tokens with their ids.
    pub added: Vec<(String, u32)>,
    /// The pieces with their ids and scores.
    pub pieces: Vec<(Vec<u8>, u32, f64)>,
    /// The lowest score of the whole vocabulary.
    pub min_score: f64,
    /// The charsmap blob of a Unigram model.
    pub charsmap: Vec<u8>,
}

/// A model record read without its pieces, which [`Pending::keep`] reads: where each piece lies in the bytes.
pub struct Pending<'a> {
    data: ModelData,
    bytes: &'a [u8],
    /// Each piece's id and where its record starts.
    pieces_at: Vec<(u32, usize)>,
}

/// One model record, its pieces not read yet: under Miri, which interprets every byte, a test reads only the pieces
/// its texts use.
pub fn read_model_pending<'a>(r: &mut Reader<'a>) -> Pending<'a> {
    let name = r.string();
    let kind = r.u32();
    assert!(kind == KIND_WORDPIECE || kind == KIND_UNIGRAM, "{name}: algorithm {kind}");
    let unk_id = r.u32();
    let max_tokens = r.u32() as usize;
    let chars_per_token = r.u32() as usize;
    let drop_unk = r.u32() == 1;
    let limits =
        Limits { max_tokens: (max_tokens > 0).then_some(max_tokens), chars_per_token, drop_unk };
    let added = (0..r.u32()).map(|_| (r.string(), r.u32())).collect();
    let count = r.u32() as usize;
    // Each piece is its id, its score and its blob: 16 bytes and the piece. Read with plain indexing, which under Miri
    // costs a fraction of the reader's calls.
    let le32 = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let mut pieces_at = Vec::with_capacity(count);
    let mut at = r.at;
    for _ in 0..count {
        pieces_at.push((le32(r.bytes, at), at));
        at += 16 + le32(r.bytes, at + 12) as usize;
    }
    r.at = at;
    let min_score = r.f64();
    let charsmap = r.blob().to_vec();
    let data = ModelData {
        name,
        unigram: kind == KIND_UNIGRAM,
        unk_id,
        limits,
        added,
        pieces: Vec::new(),
        min_score,
        charsmap,
    };
    Pending { data, bytes: r.bytes, pieces_at }
}

impl Pending<'_> {
    /// The record's name.
    pub fn name(&self) -> &str {
        &self.data.name
    }

    /// The unknown token's id.
    pub fn unk_id(&self) -> u32 {
        self.data.unk_id
    }

    /// The model with the pieces whose id `keep` keeps.
    pub fn keep(mut self, keep: impl Fn(u32) -> bool) -> ModelData {
        let mut r = Reader::new(self.bytes);
        for &(id, at) in &self.pieces_at {
            if keep(id) {
                r.at = at + 4;
                let score = r.f64();
                self.data.pieces.push((r.blob().to_vec(), id, score));
            }
        }
        self.data
    }
}

/// The built vocabulary and scores of a model, which its tokenizer borrows.
pub struct Built {
    vocab: Vec<u8>,
    scores: Vec<u8>,
}

impl ModelData {
    /// The added tokens as the tokenizer takes them.
    pub fn added_tokens(&self) -> Vec<AddedToken<'_>> {
        self.added.iter().map(|(content, id)| AddedToken { content, id: *id }).collect()
    }

    /// The vocabulary trie and the scores of the pieces that `keep` keeps.
    pub fn build(&self, keep: impl Fn(&[u8]) -> bool) -> Built {
        let kept: Vec<&(Vec<u8>, u32, f64)> = self.pieces.iter().filter(|p| keep(&p.0)).collect();
        let keys: Vec<(&[u8], u32)> = kept.iter().map(|p| (p.0.as_slice(), p.1)).collect();
        let vocab = build(&keys).unwrap();
        let mut scores = Vec::new();
        if self.unigram {
            let len = kept.iter().map(|p| p.1 as usize + 1).max().unwrap_or(0);
            scores = vec![0u8; len * 8];
            for p in &kept {
                let at = p.1 as usize * 8;
                scores[at..at + 8].copy_from_slice(&p.2.to_le_bytes());
            }
        }
        Built { vocab, scores }
    }

    /// The normalizer of a Unigram model, or the BERT one.
    pub fn charsmap(&self) -> Option<Charsmap<'_>> {
        (!self.charsmap.is_empty()).then(|| Charsmap::from_bytes(&self.charsmap).unwrap())
    }

    /// The model's tokenizer over `built`.
    pub fn tokenizer<'d>(&'d self, built: &'d Built, added: &'d [AddedToken<'d>]) -> Tokenizer<'d> {
        let vocab = Vocab::from_bytes(&built.vocab).unwrap();
        let pipeline = if self.unigram {
            Pipeline::Unigram {
                normalizer: MetaspaceNormalizer {
                    charsmap: self.charsmap(),
                    spaced_ascii: MetaspaceNormalizer::ASCII_PUNCTUATION,
                    collapse_whitespace: true,
                },
                // The scores past the record's pieces are zeros, so the lowest is the record's own.
                model: Unigram::with_min_score(
                    vocab,
                    Scores::from_bytes(&built.scores).unwrap(),
                    self.unk_id,
                    self.min_score,
                )
                .unwrap(),
            }
        } else {
            Pipeline::WordPiece {
                normalizer: BertNormalizer::BERT,
                model: WordPiece {
                    vocab,
                    unk_id: self.unk_id,
                    prefix: CONTINUATION,
                    max_input_chars_per_word: MAX_WORD_CHARS,
                },
            }
        };
        Tokenizer::new(pipeline, AddedTokens::new(added).unwrap(), self.limits).unwrap()
    }

    /// The text as the model's normalizer leaves it, which every piece the text reaches is a substring of (once a
    /// Unigram piece's «▁» is read as a space).
    pub fn normalize(&self, text: &str) -> String {
        let mut out = String::new();
        if self.unigram {
            let normalizer = MetaspaceNormalizer {
                charsmap: self.charsmap(),
                spaced_ascii: MetaspaceNormalizer::ASCII_PUNCTUATION,
                collapse_whitespace: true,
            };
            normalizer.normalize_str(text, &mut out);
        } else {
            BertNormalizer::BERT.normalize_str(text, &mut out);
        }
        out
    }

    /// Whether `piece` can be reached by a text whose normalized form is `normalized`: its bytes, without the
    /// continuation prefix or with «▁» read as a space, are a substring of it.
    pub fn reachable(&self, piece: &[u8], normalized: &str) -> bool {
        let Ok(piece) = std::str::from_utf8(piece) else {
            return false;
        };
        if self.unigram {
            let spaced = piece.replace('\u{2581}', " ");
            let core = spaced.trim_start_matches(' ');
            core.is_empty() || normalized.contains(core)
        } else {
            let core = piece.strip_prefix("##").unwrap_or(piece);
            normalized.contains(core)
        }
    }
}
