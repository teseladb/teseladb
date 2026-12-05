use super::*;
use crate::static_model::kernels::RowSums;
use crate::tokenizer::added::AddedTokens;
use crate::tokenizer::max_length::Limits;
use crate::tokenizer::normalize::BertNormalizer;
use crate::tokenizer::stream::{Pipeline, Scratch, Tokenizer};
use crate::tokenizer::vocab::{Vocab, build};
use crate::tokenizer::wordpiece::WordPiece;

const UNK: u32 = 0;
const QUERY: u32 = 1;
const GATO: u32 = 2;
const NEGRO: u32 = 3;

/// Rows of the test table: the unknown token, «query:», «gato» and «negro», two dimensions each.
const ROWS: [i8; 8] = [0, 0, 0, 2, 3, 0, 0, 4];
const WEIGHTS: [u8; 4] = [1, 1, 1, 1];

fn vocab() -> Vec<u8> {
    let keys: [(&[u8], u32); 4] =
        [(b"[UNK]", UNK), (b"query", QUERY), (b"gato", GATO), (b"negro", NEGRO)];
    build(&keys).unwrap()
}

/// Embeds `text` with a model of at most `max_tokens` tokens (`None`: no cap) and `prefix`, in `dimensions`.
fn embed(
    vocab: &[u8],
    max_tokens: Option<usize>,
    prefix: &str,
    text: &str,
    dimensions: usize,
) -> Result<Vec<f32>, QueryEmbedError> {
    let model = WordPiece {
        vocab: Vocab::from_bytes(vocab).unwrap(),
        unk_id: UNK,
        prefix: b"##",
        max_input_chars_per_word: 100,
    };
    let limits = Limits { max_tokens, chars_per_token: 16, drop_unk: true };
    let tokenizer = Tokenizer::new(
        Pipeline::WordPiece { normalizer: BertNormalizer::BERT, model },
        AddedTokens::new(&[]).unwrap(),
        limits,
    )
    .unwrap();
    let table = StaticTableView::new(&ROWS, &WEIGHTS, 2, 1.0, true).unwrap();
    let model =
        StaticQueryModel { tokenizer, table, query_prefix: prefix, kernel: RowSums::scalar() };
    let mut scratch = QueryScratch { tokens: Scratch::new(), ids: Vec::new(), text: String::new() };
    model.embed(text, dimensions, &mut scratch)
}

#[test]
fn a_query_is_the_normalized_sum_of_its_rows() {
    let v = vocab();
    // «gato negro»: [3, 0] + [0, 4] = [3, 4], norm 5.
    assert_eq!(embed(&v, None, "", "gato negro", 2), Ok(vec![0.6, 0.8]));
}

#[test]
fn the_query_prefix_goes_before_the_text() {
    let v = vocab();
    // «query: gato»: [0, 2] + [3, 0] = [3, 2]; the colon is a word of its own, unknown and dropped.
    let norm = 13f64.sqrt();
    let want = vec![(3.0 / norm) as f32, (2.0 / norm) as f32];
    assert_eq!(embed(&v, None, "query: ", "gato", 2), Ok(want));
}

#[test]
fn a_text_longer_than_the_model_is_refused_and_not_cut() {
    let v = vocab();
    assert_eq!(embed(&v, Some(2), "", "gato negro", 2), Ok(vec![0.6, 0.8]));
    assert_eq!(
        embed(&v, Some(2), "", "gato negro gato", 2),
        Err(QueryEmbedError::TooLong { max_tokens: 2 })
    );
    // The prefix counts within the model's longest input.
    assert_eq!(
        embed(&v, Some(2), "query ", "gato negro", 2),
        Err(QueryEmbedError::TooLong { max_tokens: 2 })
    );
}

#[test]
fn a_text_without_known_tokens_gives_no_vector() {
    let v = vocab();
    assert_eq!(embed(&v, None, "", "perro", 2), Err(QueryEmbedError::NoVector));
}

#[test]
fn fewer_dimensions_keep_the_first_ones_normalized_again() {
    let v = vocab();
    assert_eq!(embed(&v, None, "", "gato negro", 1), Ok(vec![1.0]));
    assert_eq!(
        embed(&v, None, "", "gato negro", 3),
        Err(QueryEmbedError::Dimensions { asked: 3, model: 2 })
    );
}

#[test]
fn the_cut_of_dimensions_of_a_model_that_does_not_normalize_keeps_the_values() {
    assert_eq!(cut_dimensions(vec![3.0, 4.0, 5.0], 2, false), Some(vec![3.0, 4.0]));
    assert_eq!(cut_dimensions(vec![3.0, 4.0, 5.0], 2, true), Some(vec![0.6, 0.8]));
    assert_eq!(cut_dimensions(vec![0.0, 0.0, 5.0], 2, true), None);
    assert_eq!(cut_dimensions(vec![3.0, 4.0], 2, true), Some(vec![3.0, 4.0]));
}
