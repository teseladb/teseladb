//! The level-2 models of `embed` and the oracle's own computation of them (026 T330, FR-110).
//!
//! The workload builds two small graph models from the weights here, imports them as the server
//! imports a model and runs them on its simulated inference threads with the code's encoder: an
//! embedding model (the rows of a table for the tokens, masked, times a square weight, mean
//! pooling and normalization) and a cross encoder (the masked sum of the rows of a table, times a
//! head of one column, plus a bias). The oracle computes both on its own, token by token on the
//! scalar path. Every weight is a multiple of a power of two small enough that each product and
//! each sum of the graphs is exact in `f32`, so the order in which a kernel adds gives the same
//! bits: the oracle's vectors and scores are the code's bit for bit.

use teseladb_hlc::Hlc;

use super::{NAME, WORDS, Write, visible_at};
use crate::checkers::Violation;

/// The padding token of the models' tokenizer.
pub const PAD: u32 = 0;
/// Its unknown token: any word that is not in the vocabulary.
pub const UNKNOWN: u32 = 1;
/// The token before a text.
pub const CLS: u32 = 2;
/// The token after a text, and between the two texts of a pair.
pub const SEP: u32 = 3;
/// The first token of [`WORDS`].
const FIRST_WORD: u32 = 4;
/// The word whose row of the embedding model's table is not a number: the encoder fails with
/// every text that has it (026 FR-069), and its version gets «no vector».
pub const BROKEN_WORD: &str = "roto";
/// Its token.
pub const BROKEN_TOKEN: u32 = FIRST_WORD + WORDS.len() as u32;
/// Rows of the tables: the special tokens, [`WORDS`] and [`BROKEN_WORD`].
pub const VOCABULARY: usize = BROKEN_TOKEN as usize + 1;
/// Width of the tables, the dimensions of the embedding model's vectors.
pub const WIDTH: usize = 4;
/// The head of the cross encoder, one weight per column of its table.
pub const CROSS_HEAD: [f32; WIDTH] = [0.5, -0.25, 0.125, 1.0];
/// Its bias.
pub const CROSS_BIAS: f32 = 0.75;
/// The floor of the norm a vector is divided by, the code's (`contracts/encoder.md`).
const NORM_FLOOR: f32 = 1e-12;

/// The pieces of the vocabulary, by token.
pub fn pieces() -> Vec<&'static str> {
    let mut out = vec!["[PAD]", "[UNK]", "[CLS]", "[SEP]"];
    out.extend(WORDS);
    out.push(BROKEN_WORD);
    out
}

/// The embedding model's table, row by row: multiples of 1/16 in [-1/2, 1/2], the row of
/// [`BROKEN_WORD`] not a number.
pub fn embedding_table() -> Vec<f32> {
    (0..VOCABULARY * WIDTH)
        .map(|i| match i / WIDTH {
            r if r == BROKEN_TOKEN as usize => f32::NAN,
            _ => ((i % 17) as f32 - 8.0) / 16.0,
        })
        .collect()
}

/// The embedding model's square weight, row by row: multiples of 1/4 in [-1/2, 1/2].
pub fn square() -> Vec<f32> {
    (0..WIDTH * WIDTH).map(|i| (i % 5) as f32 / 4.0 - 0.5).collect()
}

/// The cross encoder's table, row by row: multiples of 1/32 in [-3/16, 3/16].
pub fn cross_table() -> Vec<f32> {
    (0..VOCABULARY * WIDTH).map(|i| ((i % 13) as f32 - 6.0) / 32.0).collect()
}

/// The oracle's tokens of `text`: each word, split at the spaces, is one token of the vocabulary
/// or the unknown token.
pub fn word_tokens(text: &str) -> Vec<u32> {
    let id = |w: &str| match WORDS.iter().position(|x| *x == w) {
        Some(i) => FIRST_WORD + i as u32,
        None if w == BROKEN_WORD => BROKEN_TOKEN,
        None => UNKNOWN,
    };
    text.split_whitespace().map(id).collect()
}

/// The oracle's vector of `text` with the embedding model: the start token, the words and the end
/// token, each row times the square weight, their mean and the vector normalized; `None` when a
/// word is [`BROKEN_WORD`].
pub fn oracle_vector(text: &str) -> Option<Vec<f32>> {
    let mut ids = vec![CLS];
    ids.extend(word_tokens(text));
    ids.push(SEP);
    if ids.contains(&BROKEN_TOKEN) {
        return None;
    }
    let (table, square) = (embedding_table(), square());
    let mut sum = [0.0f32; WIDTH];
    for (t, id) in ids.iter().enumerate() {
        let row = &table[*id as usize * WIDTH..][..WIDTH];
        for (k, out) in sum.iter_mut().enumerate() {
            let mut x = 0.0f32;
            for (j, r) in row.iter().enumerate() {
                x += r * square[j * WIDTH + k];
            }
            // The first token's value starts the sum, as the code's pooling does.
            *out = if t == 0 { x } else { *out + x };
        }
    }
    let count = ids.len() as f32;
    let mean: Vec<f32> = sum.iter().map(|s| s / count).collect();
    let norm = mean.iter().map(|x| x * x).sum::<f32>().sqrt().max(NORM_FLOOR);
    Some(mean.iter().map(|x| x / norm).collect())
}

/// The oracle's score of the pair `query`, `text` with the cross encoder: the start token, the
/// query, a separator, the text and a separator, the sum of their rows times the head, plus the
/// bias.
pub fn oracle_score(query: &str, text: &str) -> f32 {
    let mut ids = vec![CLS];
    ids.extend(word_tokens(query));
    ids.push(SEP);
    ids.extend(word_tokens(text));
    ids.push(SEP);
    let table = cross_table();
    let mut pooled = [0.0f32; WIDTH];
    for id in ids {
        for (k, p) in pooled.iter_mut().enumerate() {
            *p += table[id as usize * WIDTH + k];
        }
    }
    let logit: f32 = pooled.iter().zip(CROSS_HEAD).map(|(p, h)| p * h).sum();
    logit + CROSS_BIAS
}

/// A reranking a searcher ran over what its search of the graph index found, at the search's mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RerankLog {
    /// The search's mark.
    pub mark: Hlc,
    /// Its text.
    pub query: String,
    /// How many of the documents it scores.
    pub num_docs: usize,
    /// The documents it received, in their order.
    pub input: Vec<Vec<u8>>,
    /// What it gave: each document with the bits of its score, `None` for one it did not score.
    pub output: Vec<(Vec<u8>, Option<u64>)>,
}

/// The bits of `x`, a zero of either sign the same.
pub fn value_bits(x: f64) -> u64 {
    if x == 0.0 { 0 } else { x.to_bits() }
}

/// What the oracle gives a reranking of `log`'s input (`contracts/rerank.md`): the first
/// [`RerankLog::num_docs`] documents scored with [`oracle_score`] against the text of their newest
/// committed version at the mark, highest first and in the order they came on a tie, then the
/// others unscored in the order they came; `None` for an input document with no text at the mark.
pub fn expected_rerank(writes: &[Write], log: &RerankLog) -> Option<Vec<(Vec<u8>, Option<u64>)>> {
    let visible = visible_at(writes, log.mark);
    let mut scored = Vec::new();
    for key in log.input.iter().take(log.num_docs) {
        let text = visible.get(key.as_slice())?;
        scored.push((key.clone(), f64::from(oracle_score(&log.query, text))));
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let rest = log.input.iter().skip(log.num_docs).map(|k| (k.clone(), None));
    Some(scored.into_iter().map(|(k, s)| (k, Some(value_bits(s)))).chain(rest).collect())
}

/// Checks each reranking against the oracle over the committed `writes`.
pub fn check_reranks(writes: &[Write], logs: &[RerankLog]) -> Result<(), Violation> {
    for log in logs {
        let want = expected_rerank(writes, log);
        if want.as_ref() != Some(&log.output) {
            let detail = format!(
                "a reranking of {:x?} for {:?} at {:?} with the first {} gave {:x?}; the oracle \
                 gives {:x?}",
                log.input, log.query, log.mark, log.num_docs, log.output, want
            );
            return Err(Violation::safety(NAME, detail));
        }
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_rerank_is_checked_against_the_oracles_scores_and_order() {
        let at = |p| Hlc { physical: p, logical: 0 };
        let writes = vec![
            Write { key: b"a".to_vec(), ts: at(5), text: Some("w1 lago".into()) },
            Write { key: b"b".to_vec(), ts: at(6), text: Some("w2 rio rio".into()) },
            Write { key: b"c".to_vec(), ts: at(6), text: Some("w3 isla".into()) },
        ];
        let mut log = RerankLog {
            mark: at(7),
            query: "rio".into(),
            num_docs: 2,
            input: vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()],
            output: Vec::new(),
        };
        let want = expected_rerank(&writes, &log).expect("every document has text");
        assert_eq!(want.len(), 3);
        assert_eq!(want[2], (b"c".to_vec(), None), "past the first, unscored");
        let score = |t: &str| Some(value_bits(f64::from(oracle_score("rio", t))));
        assert!(want.contains(&(b"a".to_vec(), score("w1 lago"))));
        log.output = want.clone();
        assert_eq!(check_reranks(&writes, std::slice::from_ref(&log)), Ok(()));
        // Another score, or the two scored documents swapped.
        let mut other = log.clone();
        other.output[0].1 = Some(1);
        assert!(check_reranks(&writes, &[other]).is_err());
        let mut swapped = log.clone();
        swapped.output.swap(0, 1);
        assert!(check_reranks(&writes, &[swapped]).is_err());
        // A document with no text at the mark.
        let early = RerankLog { mark: at(5), ..log };
        assert!(check_reranks(&writes, &[early]).is_err());
    }

    #[test]
    fn the_oracle_tokenizes_words_of_the_vocabulary_and_the_rest_as_unknown() {
        assert_eq!(word_tokens("w7 rio  roto desierto"), vec![UNKNOWN, 4, BROKEN_TOKEN, 15]);
        assert_eq!(pieces().len(), VOCABULARY);
        assert_eq!(pieces()[BROKEN_TOKEN as usize], BROKEN_WORD);
    }

    #[test]
    fn the_oracle_vector_is_normalized_and_none_with_the_broken_word() {
        let v = oracle_vector("w1 rio lago").expect("a vector");
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-6, "{norm}");
        assert_ne!(Some(v), oracle_vector("w1 rio monte"));
        assert_eq!(oracle_vector("w2 roto"), None);
    }

    #[test]
    fn the_oracle_score_sums_the_rows_of_the_pair() {
        let table = cross_table();
        let row = |id: u32| -> f32 {
            (0..WIDTH).map(|k| table[id as usize * WIDTH + k] * CROSS_HEAD[k]).sum()
        };
        let want = row(CLS) + row(4) + row(SEP) + row(UNKNOWN) + row(SEP) + CROSS_BIAS;
        assert_eq!(oracle_score("rio", "w9").to_bits(), want.to_bits());
        assert_ne!(oracle_score("rio", "w9 rio"), oracle_score("rio", "w9 lago"));
    }
}
