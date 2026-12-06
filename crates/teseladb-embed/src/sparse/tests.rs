//! The terms of a sparse model on both sides (026 FR-095): the document's, from the model's output, and the query's,
//! from the tokenizer and the table of query weights, with no model run.

use super::*;
use crate::tokenizer::stream::Scratch;

/// A tokenizer of whole words with the special tokens of a template around each text.
struct Words;

const BEFORE: [u32; 1] = [101];
const AFTER: [u32; 1] = [102];

impl TextTokenizer for Words {
    fn encode(&self, text: &str, max_tokens: usize, _: &mut Scratch, out: &mut Vec<u32>) -> bool {
        let ids: Vec<u32> = text
            .split_whitespace()
            .map(|w| match w {
                "gato" => 5,
                "perro" => 7,
                "raton" => 9,
                _ => 300,
            })
            .collect();
        out.extend(ids.iter().take(max_tokens));
        ids.len() > max_tokens
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&BEFORE, &AFTER)
    }
}

/// A table of 200 weights: gato 1.5, perro 0.25, raton 0 and the special tokens 9.
fn table() -> Vec<f32> {
    let mut t = vec![0.0; 200];
    t[5] = 1.5;
    t[7] = 0.25;
    t[101] = 9.0;
    t[102] = 9.0;
    t
}

fn owned(list: &[(&str, f32)]) -> Vec<(String, f32)> {
    list.iter().map(|(t, w)| ((*t).to_owned(), *w)).collect()
}

#[test]
fn a_query_takes_the_weight_of_each_distinct_token_once_without_special_tokens() {
    let got = query_terms(&Words, 512, &table(), "gato perro gato raton");
    assert_eq!(got, owned(&[("5", 1.5), ("7", 0.25)]));
    // A token past the table or of weight 0 adds nothing.
    assert_eq!(query_terms(&Words, 512, &table(), "casa raton"), Vec::new());
    assert_eq!(query_terms(&Words, 512, &table(), ""), Vec::new());
}

#[test]
fn a_query_is_cut_to_the_models_max_tokens() {
    assert_eq!(query_terms(&Words, 1, &table(), "gato perro"), owned(&[("5", 1.5)]));
    assert_eq!(query_terms(&Words, 0, &table(), "gato perro"), Vec::new());
}

#[test]
fn a_documents_terms_are_the_ids_the_model_gave_with_their_weights() {
    assert_eq!(expanded(&[(3, 0.5), (10, 1.0)]), owned(&[("3", 0.5), ("10", 1.0)]));
    assert_eq!(term_of(30_521), "30521");
    assert_eq!(expanded(&[]), Vec::new());
}

#[test]
fn the_table_of_query_weights_reads_as_little_endian_floats() {
    let bytes: Vec<u8> = [1.5f32, 0.0, 0.25].iter().flat_map(|x| x.to_le_bytes()).collect();
    assert_eq!(weights_of_bytes(&bytes), Ok(vec![1.5, 0.0, 0.25]));
    assert!(weights_of_bytes(&bytes[..5]).is_err());
}
