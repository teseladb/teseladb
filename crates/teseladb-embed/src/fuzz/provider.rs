//! The reader of a provider's answers against generated and damaged bodies (026 FR-061, FR-113,
//! `contracts/provider.md`). A well-formed answer, its vectors as lists of numbers or as base64 and its items in any
//! order, reads as the vectors it carries in the order of the texts; a damaged one reads as a vector per text with the
//! batch's dimensions and finite values, or is refused. The detail of an error carries no control character and no more
//! than its bound. Every reading holds memory bounded by the body.

use teseladb_sqltest::fuzz;
use teseladb_sqltest::rand::StdRng;

use super::{bounded, run, texts};
use crate::provider::response::{
    FIELD_DATA, FIELD_EMBEDDING, FIELD_INDEX, FIELD_TOTAL_TOKENS, FIELD_USAGE, MAX_DETAIL_BYTES,
    detail, parse_embeddings,
};

const CASES: u64 = 2000;
const MOST_TEXTS: usize = 32;
const MOST_DIMENSIONS: u32 = 96;
/// Bytes a reading may hold for each byte of the body, and besides that.
const PER_BYTE: usize = 64;
const SLACK: usize = 64 << 10;

/// The base64 of `bytes` with its padding (RFC 4648, section 4).
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word =
            chunk.iter().enumerate().fold(0u32, |w, (i, b)| w | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(word >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A finite value drawn at random: small, large, tiny, negative or zero.
fn value(rng: &mut StdRng) -> f32 {
    let x = match rng.random_range(0..4u8) {
        0 => rng.random_range(-1.0..1.0),
        1 => f64::from(rng.random::<f32>()) * 1e30,
        2 => f64::from(f32::MIN_POSITIVE) * rng.random_range(0.0..4.0),
        _ => 0.0,
    };
    x as f32
}

/// A well-formed answer of `texts` vectors of `dimensions` and the vectors it carries.
fn well_formed(rng: &mut StdRng, texts: usize, dimensions: u32) -> (String, Vec<Vec<f32>>, u64) {
    let vectors: Vec<Vec<f32>> =
        (0..texts).map(|_| (0..dimensions).map(|_| value(rng)).collect()).collect();
    let mut order: Vec<usize> = (0..texts).collect();
    for i in (1..order.len()).rev() {
        order.swap(i, rng.random_range(0..=i));
    }
    let items: Vec<String> = order
        .iter()
        .map(|&i| {
            let embedding = if rng.random_bool(0.5) {
                let numbers: Vec<String> = vectors[i].iter().map(f32::to_string).collect();
                format!("[{}]", numbers.join(","))
            } else {
                let bytes: Vec<u8> = vectors[i].iter().flat_map(|x| x.to_le_bytes()).collect();
                format!("\"{}\"", base64(&bytes))
            };
            format!(
                r#"{{"object":"embedding","{FIELD_INDEX}":{i},"{FIELD_EMBEDDING}":{embedding}}}"#
            )
        })
        .collect();
    let tokens: u64 = rng.random_range(0..1_000_000);
    let body = format!(
        r#"{{"object":"list","{FIELD_DATA}":[{}],"model":"m","{FIELD_USAGE}":{{"prompt_tokens":1,"{FIELD_TOTAL_TOKENS}":{tokens}}}}}"#,
        items.join(",")
    );
    (body, vectors, tokens)
}

fn shape(rng: &mut StdRng) -> (usize, u32) {
    (rng.random_range(1..=MOST_TEXTS), rng.random_range(1..=MOST_DIMENSIONS))
}

#[test]
fn a_well_formed_answer_reads_as_its_vectors_in_the_order_of_the_texts() {
    run(0x5052_0001, CASES, |rng| {
        let (texts, dimensions) = shape(rng);
        let (body, vectors, tokens) = well_formed(rng, texts, dimensions);
        let read =
            parse_embeddings(body.as_bytes(), texts, dimensions).expect("a well-formed answer");
        assert_eq!(read.tokens, tokens);
        let bits = |v: &[Vec<f32>]| -> Vec<Vec<u32>> {
            v.iter().map(|x| x.iter().map(|f| f.to_bits()).collect()).collect()
        };
        assert_eq!(bits(&read.vectors), bits(&vectors), "{body}");
    });
}

#[test]
fn a_damaged_answer_reads_as_a_whole_batch_or_is_refused() {
    run(0x5052_0002, CASES, |rng| {
        let (texts, dimensions) = shape(rng);
        let (body, _, _) = well_formed(rng, texts, dimensions);
        let (other, _, _) = well_formed(rng, 1, dimensions);
        let damaged = fuzz::damage(rng, body.as_bytes(), 6, other.as_bytes());
        let (asked, dims) = if rng.random_bool(0.8) { (texts, dimensions) } else { shape(rng) };
        let read = bounded(damaged.len(), PER_BYTE, SLACK, "a damaged answer", || {
            parse_embeddings(&damaged, asked, dims)
        });
        if let Ok(read) = read {
            assert_eq!(read.vectors.len(), asked);
            for v in &read.vectors {
                assert_eq!(v.len(), dims as usize);
                assert!(v.iter().all(|x| x.is_finite()), "{v:?}");
            }
        }
    });
}

#[test]
fn the_detail_of_an_error_is_bounded_and_has_no_control_characters() {
    run(0x5052_0003, CASES, |rng| {
        let body = if rng.random_bool(0.5) {
            fuzz::random_bytes(rng, 4096)
        } else {
            texts::any(rng, 4096).into_bytes()
        };
        let status: u16 = rng.random();
        let text = detail(status, &body);
        let prefix = status.to_string();
        assert!(text.starts_with(&prefix), "{text:?}");
        assert!(text.len() <= prefix.len() + 2 + MAX_DETAIL_BYTES, "{} bytes", text.len());
        assert!(!text.chars().any(char::is_control), "{text:?}");
    });
}
