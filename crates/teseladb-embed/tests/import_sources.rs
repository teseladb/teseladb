//! The importer's readers of `tokenizer.json` and `config.json` on the published files of the list (026 T301, FR-089,
//! FR-090), as `scripts/fetch-pinned.sh scripts/embed-weights.sha256` brings them to `.tools/embed/`. Each file is
//! found by its SHA-256 in that list, so no model is named here.

use std::path::{Path, PathBuf};

use teseladb_embed::convert::tokenizer::Cap;
use teseladb_embed::import::{ImportTokenizer, TokenizerConfig, read_config};
use teseladb_embed::weights::descriptor::TokenizerKind;

/// The tokenizer of the English BERT vocabulary, uncased, of the level-2 cross encoder of the list.
const ENGLISH_BERT_TOKENIZER: &str =
    "d241a60d5e8f04cc1b2b3e9ef7a4921b27bf526d9f6050ab90f9267a1f9e5c66";
/// The configuration of the English static model of 512 dimensions of the list.
const STATIC_CONFIG: &str = "63c00d90824c832c04ec1d02b6a983fb90489bf049f29fbff15ba481b8a432ee";
/// The tokenizer of that static model.
const STATIC_TOKENIZER: &str = "7d75cbc54318138807c401b0f0c9721117c628b39de8e8e0edb6cb17e0ee7d18";

fn pinned_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tools/embed")
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Every file called `name` under `dir`.
fn files_named(dir: &Path, name: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_named(&path, name, out);
        } else if path.file_name().is_some_and(|n| n == name) {
            out.push(path);
        }
    }
}

/// The bytes of the pinned file called `name` whose SHA-256 is `sha256`.
fn pinned(name: &str, sha256: &str) -> Vec<u8> {
    let mut paths = Vec::new();
    files_named(&pinned_dir(), name, &mut paths);
    paths
        .iter()
        .filter_map(|p| std::fs::read(p).ok())
        .find(|bytes| hex(&teseladb_hash::sha256(bytes)) == sha256)
        .unwrap_or_else(|| {
            panic!("no {name} of SHA-256 {sha256}; run scripts/fetch-pinned.sh scripts/embed-weights.sha256")
        })
}

#[test]
fn reads_the_tokenizer_of_a_published_cross_encoder() {
    let json = pinned("tokenizer.json", ENGLISH_BERT_TOKENIZER);
    let t = TokenizerConfig::from_json(&json, Cap::None).unwrap();
    assert_eq!(t.kind(), TokenizerKind::WordPiece);
    assert_eq!(t.vocabulary_size(), 30_522);
    assert_eq!(t.padding_token(), 0);
    assert_eq!(t.special_tokens(), (&[101u32][..], &[102u32][..]));
    // The ids of the English BERT vocabulary: [CLS] hello world ! [SEP].
    assert_eq!(t.encode("Hello world!", 512), [101, 7592, 2088, 999, 102]);
}

#[test]
fn reads_the_configuration_and_the_tokenizer_of_a_published_static_model() {
    let config = read_config(&pinned("config.json", STATIC_CONFIG)).unwrap();
    assert_eq!(config.dimensions, 512);
    assert_eq!(config.normalize, Some(true));
    assert_eq!(config.cap, Cap::Capped);
    let t = TokenizerConfig::from_json(&pinned("tokenizer.json", STATIC_TOKENIZER), config.cap)
        .unwrap();
    assert_eq!(t.kind(), TokenizerKind::WordPiece);
    assert_eq!(t.vocabulary_size(), 63_091);
}
